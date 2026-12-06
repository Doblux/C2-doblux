use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

// ── tipos públicos ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnId(u64); // campo privado: forzamos construcción controlada

impl ConnId {
    /// Devuelve el ID interno como u64 (por si se necesita para logs o persistencia).
    #[allow(dead_code)]
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
impl ConnId {
    /// Constructor para tests de otros módulos; no existe en builds normales.
    pub(crate) fn test(value: u64) -> Self {
        Self(value)
    }
}

impl std::fmt::Display for ConnId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "conn#{}", self.0)
    }
}

/// Motivos de cierre que el caller puede distinguir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// El peer cerró la conexión limpiamente (EOF).
    Eof,
    /// Error de lectura en el socket.
    ReadError,
    /// Error de escritura en el socket.
    WriteError,
    /// El caller dropeó / cerró el `tx_out`: cierre deliberado por la UI.
    ClosedByUi,
    /// Sin actividad durante el timeout configurado.
    IdleTimeout,
    /// Canal interno cerrado (el listener se está apagando).
    ChannelClosed,
}

#[derive(Debug)]
pub enum ConnEvent {
    Connected {
        id: ConnId,
        peer: SocketAddr,
        tx_out: mpsc::Sender<Vec<u8>>,
    },
    Disconnected {
        id: ConnId,
        peer: SocketAddr,
        reason: CloseReason,
    },
    Data {
        id: ConnId,
        data: Vec<u8>,
    },
}

// ── listener ───────────────────────────────────────────────────────────────

/// Escucha en un `TcpListener` ya bindeado, emite eventos en `tx`.
///
/// El bind se hace en `main` para que un puerto ocupado falle antes de
/// inicializar la TUI y no quede un banner diciendo "ESCUCHANDO" sin servidor.
///
/// # Parámetros
/// - `max_connections`: máximo de conexiones simultáneas (mínimo efectivo: 1).
/// - `idle_timeout`: tiempo sin actividad (lectura **o** escritura) antes de
///   cerrar la conexión. `None` deshabilita el timeout. Las escrituras también
///   renuevan el plazo para no matar una sesión que el operador está usando.
pub async fn listen(
    listener: TcpListener,
    tx: mpsc::Sender<ConnEvent>,
    max_connections: usize,
    idle_timeout: Option<Duration>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let limiter = Arc::new(Semaphore::new(max_connections.max(1)));
    let next_id = AtomicU64::new(1);
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut backoff = Duration::from_millis(5);

    loop {
        // Recolectamos tareas terminadas; logueamos panics en lugar de tirarlos.
        while let Some(result) = tasks.try_join_next() {
            if let Err(e) = result {
                crate::log::error(format_args!("[conn] tarea finalizó con panic: {e}"));
            }
        }

        let permit = match limiter.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => break,
        };

        let (socket, peer) = match listener.accept().await {
            Ok(pair) => {
                backoff = Duration::from_millis(5);
                pair
            }
            Err(e) => {
                crate::log::warn(format_args!("[conn] error en accept: {e}"));
                drop(permit);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(1));
                continue;
            }
        };

        if let Err(e) = socket.set_nodelay(true) {
            crate::log::warn(format_args!("[conn] set_nodelay falló para {peer}: {e}"));
        }

        let id = ConnId(next_id.fetch_add(1, Ordering::Relaxed));
        let (mut reader, writer) = socket.into_split();
        let (tx_out, rx_out) = mpsc::channel::<Vec<u8>>(64);

        if tx
            .send(ConnEvent::Connected { id, peer, tx_out })
            .await
            .is_err()
        {
            break;
        }

        let tx_clone = tx.clone();
        let stop = CancellationToken::new();
        let stop_w = stop.clone();

        // La actividad de escritura también renueva el idle timeout. El canal
        // `watch` solo guarda el último instante; al lector le alcanza con
        // despertarse y recalcular su deadline.
        let (activity_tx, activity_rx) = watch::channel(Instant::now());

        tasks.spawn(async move {
            let _permit = permit;

            // ── writer: corre independiente, NO dentro del select! ──────────
            //
            // Garantía: `write_all` nunca se cancela a mitad. La cancelación
            // solo interrumpe la espera por el próximo chunk; si hay datos en
            // cola, los drena antes de salir.
            let mut writer_task =
                tokio::spawn(writer_loop(writer, id, rx_out, stop_w, activity_tx));

            // ── lector y writer en carrera ─────────────────────────────────
            //
            // Si el writer termina primero (error de escritura o la UI dropeó
            // tx_out), cancelamos también al lector. Antes el lector seguía
            // leyendo hasta EOF o hasta el idle timeout y la conexión quedaba
            // medio viva aunque ya no hubiera forma de responder.
            let mut writer_reason = None;
            let read_reason = tokio::select! {
                reason = pump(&mut reader, id, &tx_clone, idle_timeout, activity_rx) => reason,
                result = &mut writer_task => {
                    let reason = match result {
                        Ok(r) => r,
                        Err(e) => {
                            crate::log::error(format_args!(
                                "[conn] {id} writer panic: {e}"
                            ));
                            CloseReason::WriteError
                        }
                    };
                    writer_reason = Some(reason);
                    reason
                }
            };

            // Señalamos al writer que puede terminar en cuanto vacíe la cola.
            stop.cancel();

            // Esperamos al writer con un timeout de cortesía. En el caso
            // normal (cola vacía) el writer sale inmediatamente al ver el
            // token cancelado; el timeout solo cubre un `write_all` realmente
            // bloqueado por un peer que no lee. Si el writer ya terminó (rama
            // anterior del select), no lo volvemos a esperar.
            let write_reason = match writer_reason {
                Some(r) => r,
                None => {
                    let wait =
                        tokio::time::timeout(Duration::from_millis(500), &mut writer_task).await;
                    match wait {
                        Ok(Ok(r)) => r,
                        Ok(Err(e)) => {
                            crate::log::error(format_args!("[conn] {id} writer panic: {e}"));
                            CloseReason::WriteError
                        }
                        Err(_) => {
                            // Dropear el JoinHandle dejaría la tarea detached y
                            // con el socket a medio cerrar; abortarla libera el
                            // writer y el fd.
                            writer_task.abort();
                            CloseReason::WriteError
                        }
                    }
                }
            };

            // El motivo final: si el lector terminó por razón propia la
            // reportamos; si fue el writer quien disparó primero, lo usamos.
            let reason = match read_reason {
                // El lector vio EOF o idle, pero el writer ya había reportado
                // un error de escritura: el write_error es más informativo.
                CloseReason::Eof | CloseReason::IdleTimeout
                    if write_reason == CloseReason::WriteError =>
                {
                    write_reason
                }
                r => r,
            };

            let _ = tx_clone
                .send(ConnEvent::Disconnected { id, peer, reason })
                .await;
        });
    }

    // Apagado ordenado: esperamos a que terminen las tareas activas.
    let drain = async {
        while let Some(result) = tasks.join_next().await {
            if let Err(e) = result {
                crate::log::error(format_args!(
                    "[conn] tarea (shutdown) finalizó con panic: {e}"
                ));
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), drain).await;

    Ok(())
}

// ── pump ───────────────────────────────────────────────────────────────────

async fn pump<R>(
    reader: &mut R,
    id: ConnId,
    tx: &mpsc::Sender<ConnEvent>,
    idle_timeout: Option<Duration>,
    mut activity: watch::Receiver<Instant>,
) -> CloseReason
where
    R: AsyncRead + Unpin,
{
    // Buffer reutilizado: una sola asignación por conexión, cero por chunk.
    let mut buf = vec![0u8; 16_384];
    let mut last_activity = *activity.borrow_and_update();
    let mut activity_alive = true;

    loop {
        let result = match idle_timeout {
            None => reader.read(&mut buf).await,
            Some(timeout) => {
                let deadline = last_activity + timeout;
                let read_fut = reader.read(&mut buf);

                tokio::select! {
                    result = read_fut => result,
                    changed = activity.changed(), if activity_alive => {
                        // Una escritura renovó el plazo. Descartamos el read
                        // pendiente (es cancel-safe) y recalculamos el deadline
                        // en la próxima vuelta.
                        if changed.is_ok() {
                            last_activity = *activity.borrow_and_update();
                        } else {
                            // El writer terminó: seguimos sin renovación externa.
                            activity_alive = false;
                        }
                        continue;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        crate::log::info(format_args!(
                            "[conn] {id} idle timeout ({timeout:?})"
                        ));
                        return CloseReason::IdleTimeout;
                    }
                }
            }
        };

        match result {
            Ok(0) => return CloseReason::Eof,
            Ok(n) => {
                last_activity = Instant::now();
                // Bytes::copy_from_slice sería zero-copy con bytes::Bytes,
                // pero mantenemos Vec<u8> para no introducir dependencias.
                let data = buf[..n].to_vec();
                if tx.send(ConnEvent::Data { id, data }).await.is_err() {
                    return CloseReason::ChannelClosed;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                last_activity = Instant::now();
                continue;
            }
            Err(e) => {
                crate::log::warn(format_args!("[conn] {id} read: {e}"));
                return CloseReason::ReadError;
            }
        }
    }
}

/// Loop del writer, separado del lector para no cancelar un `write_all` a mitad.
///
/// La cancelación despierta la espera por el próximo chunk, pero no una
/// escritura en curso. Si hay datos en cola al cancelar, se drenan antes de
/// salir; si la cola está vacía, sale inmediatamente (sin esperar 500 ms).
async fn writer_loop<W>(
    mut writer: W,
    id: ConnId,
    mut rx_out: mpsc::Receiver<Vec<u8>>,
    stop: CancellationToken,
    activity: watch::Sender<Instant>,
) -> CloseReason
where
    W: AsyncWrite + Unpin,
{
    loop {
        let chunk = tokio::select! {
            biased;
            _ = stop.cancelled() => match rx_out.try_recv() {
                Ok(chunk) => chunk,
                Err(_) => break,
            },
            next = rx_out.recv() => match next {
                Some(chunk) => chunk,
                None => {
                    // tx_out dropeado por la UI: cierre deliberado.
                    let _ = writer.shutdown().await;
                    return CloseReason::ClosedByUi;
                }
            },
        };

        if let Err(e) = writer.write_all(&chunk).await {
            crate::log::warn(format_args!("[conn] {id} write: {e}"));
            let _ = writer.shutdown().await;
            return CloseReason::WriteError;
        }

        // Renueva el idle timeout del lector.
        activity.send_replace(Instant::now());
    }

    let _ = writer.shutdown().await;
    CloseReason::ClosedByUi
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn pump_renueva_el_timeout_con_actividad_de_escritura() {
        let (_client, mut server) = tokio::io::duplex(64);
        let (tx, _rx) = mpsc::channel(1);
        let (activity_tx, activity_rx) = watch::channel(Instant::now());

        let handle = tokio::spawn(async move {
            pump(
                &mut server,
                ConnId::test(1),
                &tx,
                Some(Duration::from_secs(3)),
                activity_rx,
            )
            .await
        });

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(2)).await;
        activity_tx.send_replace(Instant::now());
        tokio::task::yield_now().await;

        // Pasaron 4s desde el inicio, pero solo 2 desde la última escritura.
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(!handle.is_finished(), "el timeout no se renovó");

        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(handle.await.unwrap(), CloseReason::IdleTimeout);
    }

    #[tokio::test(start_paused = true)]
    async fn pump_expira_por_inactividad() {
        let (_client, mut server) = tokio::io::duplex(64);
        let (tx, _rx) = mpsc::channel(1);
        let (_activity_tx, activity_rx) = watch::channel(Instant::now());

        let handle = tokio::spawn(async move {
            pump(
                &mut server,
                ConnId::test(1),
                &tx,
                Some(Duration::from_secs(5)),
                activity_rx,
            )
            .await
        });

        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(6)).await;

        assert_eq!(handle.await.unwrap(), CloseReason::IdleTimeout);
    }

    #[tokio::test]
    async fn writer_sale_sin_timeout_si_la_cola_esta_vacia() {
        let (tx, rx) = mpsc::channel(4);
        let stop = CancellationToken::new();
        let (activity_tx, _activity_rx) = watch::channel(Instant::now());

        let handle = tokio::spawn(writer_loop(
            tokio::io::sink(),
            ConnId::test(1),
            rx,
            stop.clone(),
            activity_tx,
        ));

        stop.cancel();

        let reason = tokio::time::timeout(Duration::from_millis(100), handle)
            .await
            .expect("el writer no debe esperar el timeout de cortesía")
            .unwrap();

        assert_eq!(reason, CloseReason::ClosedByUi);
        drop(tx);
    }

    #[tokio::test]
    async fn writer_drena_la_cola_antes_de_salir() {
        let (mut client, server) = tokio::io::duplex(1024);
        let (tx, rx) = mpsc::channel(4);
        let stop = CancellationToken::new();
        let (activity_tx, _activity_rx) = watch::channel(Instant::now());

        tx.send(b"hola".to_vec()).await.unwrap();
        // Cancelamos antes de que el writer arranque: debe drenar lo que ya
        // estaba en cola y recién después salir.
        stop.cancel();
        drop(tx);

        let reason = tokio::spawn(writer_loop(server, ConnId::test(1), rx, stop, activity_tx))
            .await
            .unwrap();

        assert_eq!(reason, CloseReason::ClosedByUi);

        let mut recibido = Vec::new();
        client.read_to_end(&mut recibido).await.unwrap();
        assert_eq!(recibido, b"hola");
    }
}
