use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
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
/// - `idle_timeout`: tiempo sin recibir datos antes de cerrar la conexión.
///   `None` deshabilita el timeout (no recomendado en producción).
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
        let (mut reader, mut writer) = socket.into_split();
        let (tx_out, mut rx_out) = mpsc::channel::<Vec<u8>>(64);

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

        tasks.spawn(async move {
            let _permit = permit;

            // ── writer: corre independiente, NO dentro del select! ──────────
            //
            // Garantía: `write_all` nunca se cancela a mitad.
            // Entre chunks comprueba si debe parar (el lector ya terminó y la
            // cola está vacía), para no quedar bloqueado esperando más datos.
            let writer_task = tokio::spawn(async move {
                loop {
                    match rx_out.recv().await {
                        Some(chunk) => {
                            if let Err(e) = writer.write_all(&chunk).await {
                                crate::log::warn(format_args!("[conn] {id} write: {e}"));
                                let _ = writer.shutdown().await;
                                return CloseReason::WriteError;
                            }
                            // Entre chunks: si el lector ya paró y no hay más
                            // datos, salimos ordenadamente.
                            if stop_w.is_cancelled() && rx_out.is_empty() {
                                break;
                            }
                        }
                        None => {
                            // tx_out dropeado por la UI: cierre deliberado.
                            let _ = writer.shutdown().await;
                            return CloseReason::ClosedByUi;
                        }
                    }
                }
                let _ = writer.shutdown().await;
                CloseReason::ClosedByUi
            });

            // ── lector con timeout de inactividad opcional ──────────────────
            let read_reason = pump(&mut reader, id, &tx_clone, idle_timeout).await;

            // Señalamos al writer que puede terminar en cuanto vacíe la cola.
            stop.cancel();

            // Esperamos al writer con un timeout de cortesía.
            let write_reason =
                match tokio::time::timeout(Duration::from_millis(500), writer_task).await {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => {
                        crate::log::error(format_args!("[conn] {id} writer panic: {e}"));
                        CloseReason::WriteError
                    }
                    Err(_) => CloseReason::WriteError, // timeout: algo se trabó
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

async fn pump(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    id: ConnId,
    tx: &mpsc::Sender<ConnEvent>,
    idle_timeout: Option<Duration>,
) -> CloseReason {
    // Buffer reutilizado: una sola asignación por conexión, cero por chunk.
    let mut buf = vec![0u8; 16_384];

    loop {
        let read_fut = reader.read(&mut buf);

        let result = match idle_timeout {
            Some(timeout) => match tokio::time::timeout(timeout, read_fut).await {
                Ok(r) => r,
                Err(_) => {
                    crate::log::info(format_args!("[conn] {id} idle timeout ({timeout:?})"));
                    return CloseReason::IdleTimeout;
                }
            },
            None => read_fut.await,
        };

        match result {
            Ok(0) => return CloseReason::Eof,
            Ok(n) => {
                // Bytes::copy_from_slice sería zero-copy con bytes::Bytes,
                // pero mantenemos Vec<u8> para no introducir dependencias.
                let data = buf[..n].to_vec();
                if tx.send(ConnEvent::Data { id, data }).await.is_err() {
                    return CloseReason::ChannelClosed;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                crate::log::warn(format_args!("[conn] {id} read: {e}"));
                return CloseReason::ReadError;
            }
        }
    }
}
