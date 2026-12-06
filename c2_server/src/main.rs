// src/main.rs

mod agente;
mod ai_agent;
mod app;
mod config;
mod conn;
mod events;
mod log;
mod markdown;
mod theme;
mod ui;

use ai_agent::{AiAgent, AiEvent};
use app::{App, LayoutRects, StatusKind};
use config::{Keymap, load_config};
use events::{AppEvent, EventOutcome, handle_key, handle_mouse};
use ratatui::{crossterm::event, prelude::*};
use std::env;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval};

// ── TerminalGuard ─────────────────────────────────────────────────────────────
//
// RAII wrapper que restaura la terminal al salir, incluso si hay un panic.
//
// Problema original: enable_raw_mode / EnterAlternateScreen se llaman al
// inicio de main(), pero la restauración estaba solo al final del loop.
// Si terminal.draw() paniceaba, o si color_eyre formateaba un error antes
// de llegar a la restauración, la terminal quedaba rota (raw mode activo,
// sin input visible, sin alternate screen limpio).
//
// Solución: encapsulamos la inicialización en TerminalGuard y implementamos
// Drop para garantizar la limpieza en todos los caminos de salida.
//
// También registramos un panic hook que restaura la terminal antes de que
// color_eyre o el runtime de tokio impriman el mensaje de pánico, para que
// el texto del error sea legible en el modo normal de la terminal.

struct TerminalGuard;

impl TerminalGuard {
    /// Habilita el modo raw y el alternate screen.
    /// Registra el panic hook de restauración antes de retornar.
    fn new() -> color_eyre::Result<Self> {
        ratatui::crossterm::terminal::enable_raw_mode()?;

        // A partir de acá hay estado de terminal que limpiar. Creamos el guard
        // antes de execute! para que su Drop corra si la inicialización falla
        // a mitad de camino (raw mode activo, alternate screen parcial, etc.).
        let guard = Self;

        // Hook de pánico: restaura la terminal antes de imprimir el mensaje.
        let hook_original = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Intentamos restaurar; si falla, seguimos para mostrar el mensaje.
            let _ = ratatui::crossterm::terminal::disable_raw_mode();
            let _ = ratatui::crossterm::execute!(
                std::io::stdout(),
                ratatui::crossterm::terminal::LeaveAlternateScreen,
                event::DisableMouseCapture,
            );
            hook_original(info);
        }));

        ratatui::crossterm::execute!(
            std::io::stdout(),
            ratatui::crossterm::terminal::EnterAlternateScreen,
            event::EnableMouseCapture,
        )?;

        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        // Ignoramos errores: si ya no tenemos la terminal (ej. otra instancia
        // la restauró en el panic hook), estos fallan silenciosamente.
        let _ = ratatui::crossterm::terminal::disable_raw_mode();
        let _ = ratatui::crossterm::execute!(
            std::io::stdout(),
            ratatui::crossterm::terminal::LeaveAlternateScreen,
            event::DisableMouseCapture,
        );
    }
}

// ─────────────────────────────────────────────────────────────────────────────

/// Default conservador: 30 minutos. Antes eran 5 minutos fijos, que mataban
/// sesiones interactivas idle (shells esperando input, comandos largos, etc.).
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 30 * 60;

/// Interpreta `C2_IDLE_TIMEOUT_SECS`.
///
/// - ausente o vacío: default de 30 minutos;
/// - `0`, `off` o `none`: deshabilitado;
/// - entero positivo: segundos.
fn parse_idle_timeout(raw: Option<&str>) -> Result<Option<Duration>, String> {
    let Some(raw) = raw else {
        return Ok(Some(Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS)));
    };

    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Some(Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS)));
    }

    if raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("none") {
        return Ok(None);
    }

    match raw.parse::<u64>() {
        Ok(0) => Ok(None),
        Ok(secs) => Ok(Some(Duration::from_secs(secs))),
        Err(_) => Err(format!("C2_IDLE_TIMEOUT_SECS inválido: {raw:?}")),
    }
}

fn idle_timeout_from_env() -> Option<Duration> {
    match parse_idle_timeout(env::var("C2_IDLE_TIMEOUT_SECS").ok().as_deref()) {
        Ok(timeout) => {
            match timeout {
                Some(t) => log::info(format_args!(
                    "[conn] idle timeout configurado en {}s",
                    t.as_secs()
                )),
                None => log::info(format_args!("[conn] idle timeout deshabilitado")),
            }
            timeout
        }
        Err(e) => {
            log::warn(format_args!("[conn] {e}; usando 30 minutos"));
            Some(Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS))
        }
    }
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;

    if let Err(e) = log::init("c2_server.log") {
        // Todavía no estamos en raw mode: stderr es seguro.
        eprintln!("[log] no se pudo abrir c2_server.log: {e}");
    }

    let puerto: u16 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(4444);

    // Bind antes de entrar a la TUI: si el puerto está ocupado, el error se
    // muestra en la terminal normal y no arrancamos mostrando "ESCUCHANDO".
    let addr = format!("0.0.0.0:{puerto}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    // TerminalGuard inicializa raw mode + alternate screen y garantiza la
    // restauración al salir (via Drop), incluso si hay un panic.
    let _guard = TerminalGuard::new()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;

    let mut app = App::new(puerto);
    let cfg = load_config();
    let mut keymap = Keymap::from_config(&cfg);

    // Si el JSON es válido pero algún atajo no se puede parsear, el usuario
    // merece saberlo: de lo contrario el atajo simplemente "no funciona".
    let config_warnings = config::validate_config(&cfg);
    if !config_warnings.is_empty() {
        for warning in &config_warnings {
            log::warn(format_args!("[config] {warning}"));
        }
        app.set_status(
            StatusKind::Warning,
            format!("Config: {}", config_warnings.join("; ")),
        );
    }

    // Copiamos las labels de teclas al App para que ui.rs las pueda mostrar
    app.key_prefix = cfg.prefix_key.clone();
    app.key_rename = cfg.rename.clone();
    app.key_analyze = cfg.analyze.clone();
    app.key_toggle_ai = cfg.toggle_ai.clone();
    app.key_theme = cfg.theme.clone();
    app.key_select_prev = cfg.select_prev.clone();
    app.key_select_next = cfg.select_next.clone();

    // Si la IA no está configurada, el panel puede seguir visible pero
    // mostrará el estado "sin análisis" en lugar de quedar bloqueado en
    // "Analizando..." para siempre. Además dejamos el motivo real visible
    // en la barra de estado y en el log.
    let ai = match AiAgent::from_env() {
        Ok(agent) => Some(agent),
        Err(e) => {
            log::warn(format_args!("[AI] deshabilitada: {e}"));
            app.set_status(StatusKind::Warning, format!("IA deshabilitada: {e}"));
            None
        }
    };

    let (tx_ai, mut rx_ai) = mpsc::channel::<AiEvent>(8);
    let (tx_red, mut rx_red) = mpsc::channel(32);
    let (tx_input, mut rx_input) = mpsc::channel::<AppEvent>(32);

    // Un único worker de archivado preserva el orden de los recortes y permite
    // hacer flush antes de salir, en vez de lanzar un spawn por cada escritura.
    let (tx_archive, rx_archive) = mpsc::channel::<ArchiveMessage>(64);
    let archive_task = tokio::spawn(archive_worker(rx_archive));

    // Servidor TCP en segundo plano. El listener ya está bindeado; si algo
    // falla a partir de acá, queda en el log (no rompemos el frame).
    const MAX_CONNECTIONS: usize = 64;
    let idle_timeout = idle_timeout_from_env();
    tokio::spawn(async move {
        if let Err(e) = conn::listen(listener, tx_red, MAX_CONNECTIONS, idle_timeout).await {
            log::error(format_args!("[conn] listener terminó: {e}"));
        }
    });

    // Hilo de entrada: captura teclas y eventos de ratón.
    std::thread::spawn(move || {
        loop {
            match event::read() {
                Ok(event::Event::Key(key)) if key.kind == event::KeyEventKind::Press => {
                    if tx_input.blocking_send(AppEvent::Key(key)).is_err() {
                        break;
                    }
                }
                Ok(event::Event::Mouse(mouse))
                    if tx_input.blocking_send(AppEvent::Mouse(mouse)).is_err() =>
                {
                    break;
                }
                _ => {}
            }
        }
    });

    let mut tick = interval(Duration::from_millis(60));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    // layout guarda los Rects calculados en el último frame de render.
    // Se pasa a los event handlers para hit-testing y cálculo de scroll.
    let mut layout = LayoutRects::default();

    loop {
        tokio::select! {

            // ── Eventos de red ────────────────────────────────────────────
            Some(evento) = rx_red.recv() => {
                handle_network_event(&mut app, evento, &tx_archive);
            }

            // ── Eventos de IA ─────────────────────────────────────────────
            Some(ai_event) = rx_ai.recv() => {
                match ai_event {
                    AiEvent::Response { id, request_id, text } => {
                        app.apply_ai_response(id, request_id, text);
                    }
                    AiEvent::Error { id, request_id, err } => {
                        app.apply_ai_error(id, request_id, err);
                    }
                }
            }

            // ── Eventos de entrada ────────────────────────────────────────
            Some(evento_input) = rx_input.recv() => {
                let outcome = match evento_input {
                    AppEvent::Mouse(mouse) => handle_mouse(&mut app, mouse, &layout),
                    AppEvent::Key(key) => handle_key(&mut app, key, &mut keymap, &layout),
                };

                match outcome {
                    EventOutcome::Quit => app.quit(),
                    EventOutcome::RequestAiAnalysis { id, request_id, ip, nombre, terminal_output, ai_context } => {
                        if let Some(ai_agent) = &ai {
                            ai_agent.request_analysis(
                                tx_ai.clone(),
                                id,
                                request_id,
                                ip,
                                nombre,
                                &terminal_output,
                                &ai_context,
                            );
                        } else {
                            // IA no configurada: limpiamos el estado de "Analizando..."
                            // para que el panel no quede bloqueado.
                            app.apply_ai_error(
                                id,
                                request_id,
                                "IA no configurada. Definí AI_API_KEY para habilitar el análisis.".to_string(),
                            );
                        }
                    }
                    EventOutcome::Continue => {}
                }
            }

            // ── Tick del cursor (parpadeo) ─────────────────────────────────
            _ = tick.tick() => {
                app.update_cursor_blink();
                app.update_status();
            }
        }

        // Persistimos cualquier recorte acumulado por los writes de este tick.
        drain_pending_archives(&mut app, &tx_archive);

        // Dibujamos y actualizamos el layout calculado por ui::draw.
        // Si terminal.draw() falla, restauramos la terminal (Drop del guard)
        // y mostramos el error real en modo normal en vez de salir en silencio.
        if let Err(e) = terminal.draw(|f| {
            layout = ui::draw(f, &app);
        }) {
            log::error(format_args!("[ui] terminal.draw: {e}"));
            return Err(e.into());
        }

        if app.should_quit {
            break;
        }
    }

    // Flush final: drenamos lo que quede y esperamos al worker de archivado.
    // Así un quit inmediato después de una salida grande no pierde el recorte.
    drain_pending_archives(&mut app, &tx_archive);
    drop(tx_archive);
    match tokio::time::timeout(Duration::from_secs(2), archive_task).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => log::error(format_args!("[archive] el worker falló: {e}")),
        Err(_) => log::warn(format_args!(
            "[archive] el worker no terminó en 2s; puede quedar un archivo a medias"
        )),
    }

    // _guard se dropea aquí y restaura la terminal.
    // No hace falta llamar disable_raw_mode / LeaveAlternateScreen manualmente.
    Ok(())
}

fn handle_network_event(
    app: &mut App,
    evento: conn::ConnEvent,
    tx_archive: &mpsc::Sender<ArchiveMessage>,
) {
    match evento {
        conn::ConnEvent::Connected { id, peer, tx_out } => {
            app.add_agent(id, peer, tx_out);
            app.set_status(StatusKind::Info, format!("Agente conectado: {peer}"));
        }

        conn::ConnEvent::Disconnected { id, peer, reason } => {
            if let Some(index) = app.agentes.iter().position(|a| a.id == id) {
                let msg = disconnection_message(reason);

                // Guardamos el mensaje y drenamos el archivo ANTES de borrar
                // al agente: si se borra en el mismo tick, su terminal_output
                // nunca llega a verse. La barra de estado conserva el aviso.
                let pending = app.agentes.get_mut(index).and_then(|agente| {
                    agente.push_output(msg);
                    agente.take_pending_archive().map(|data| (agente.id, data))
                });

                if let Some((id, data)) = pending {
                    queue_archive_write(tx_archive, id, data);
                }

                log::info(format_args!(
                    "[conn] {id} ({peer}) desconectado: {reason:?}"
                ));
                app.set_status(StatusKind::Warning, format!("{} ({peer})", msg.trim()));
                app.remove_agent(index);
            }
        }

        conn::ConnEvent::Data { id, data } => {
            if let Some(agente) = app.agentes.iter_mut().find(|a| a.id == id) {
                agente.append_terminal_output(&data);
            }
        }
    }
}

/// Persiste los recortes acumulados por escrituras que no son de red
/// (eco de comandos, avisos binarios, errores de envío, etc.).
fn drain_pending_archives(app: &mut App, tx_archive: &mpsc::Sender<ArchiveMessage>) {
    let mut pendientes = Vec::new();

    for agente in &mut app.agentes {
        if let Some(data) = agente.take_pending_archive() {
            pendientes.push((agente.id, data));
        }
    }

    for (id, data) in pendientes {
        queue_archive_write(tx_archive, id, data);
    }
}

struct ArchiveMessage {
    filename: String,
    data: String,
}

/// Nombre de archivo único por ejecución. Los IDs de conexión reinician en 1
/// cada vez que arranca el servidor; sin este sufijo, una corrida nueva
/// apendearía su salida al log de una corrida anterior.
fn archive_filename(id: conn::ConnId) -> String {
    static RUN_ID: OnceLock<String> = OnceLock::new();

    let run = RUN_ID.get_or_init(|| {
        let epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        format!("{epoch}_{}", std::process::id())
    });

    format!("agent_{}_output_{run}.log", id.as_u64())
}

/// Encola un recorte. El worker único conserva el orden entre recortes del
/// mismo agente. Si la cola está llena, se loguea: preferimos no bloquear la
/// TUI, pero el operador debe poder ver que se perdió un fragmento.
fn queue_archive_write(tx_archive: &mpsc::Sender<ArchiveMessage>, id: conn::ConnId, data: String) {
    if data.is_empty() {
        return;
    }

    let filename = archive_filename(id);
    match tx_archive.try_send(ArchiveMessage { filename, data }) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(msg)) => {
            log::error(format_args!(
                "[archive] cola llena; se descartaron {} bytes para {}",
                msg.data.len(),
                msg.filename
            ));
        }
        Err(mpsc::error::TrySendError::Closed(msg)) => {
            log::error(format_args!(
                "[archive] worker cerrado; se descartaron {} bytes para {}",
                msg.data.len(),
                msg.filename
            ));
        }
    }
}

async fn archive_worker(mut rx: mpsc::Receiver<ArchiveMessage>) {
    while let Some(msg) = rx.recv().await {
        if let Err(e) = append_archive(&msg.filename, &msg.data).await {
            log::error(format_args!("[archive] {}: {e}", msg.filename));
        }
    }
}

async fn append_archive(filename: &str, data: &str) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;

    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(filename)
        .await?;
    file.write_all(data.as_bytes()).await?;
    file.flush().await?;
    Ok(())
}

fn disconnection_message(reason: conn::CloseReason) -> &'static str {
    match reason {
        conn::CloseReason::Eof => "[*] Agente desconectado (EOF).\n",
        conn::CloseReason::ReadError => "[!] Agente desconectado (error de lectura).\n",
        conn::CloseReason::WriteError => "[!] Agente desconectado (error de escritura).\n",
        conn::CloseReason::ClosedByUi => "[*] Agente eliminado por el operador.\n",
        conn::CloseReason::IdleTimeout => "[*] Agente desconectado (timeout de inactividad).\n",
        conn::CloseReason::ChannelClosed => "[!] Agente desconectado (canal interno cerrado).\n",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn idle_timeout_default_es_conservador() {
        assert_eq!(
            parse_idle_timeout(None).unwrap(),
            Some(Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS))
        );
        assert_eq!(
            parse_idle_timeout(Some("")).unwrap(),
            Some(Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS))
        );
    }

    #[test]
    fn idle_timeout_se_puede_deshabilitar() {
        for raw in ["0", "00", "off", "none", " OFF "] {
            assert_eq!(parse_idle_timeout(Some(raw)).unwrap(), None);
        }
    }

    #[test]
    fn idle_timeout_parsea_segundos() {
        assert_eq!(
            parse_idle_timeout(Some("90")).unwrap(),
            Some(Duration::from_secs(90))
        );
        assert!(parse_idle_timeout(Some("noventa")).is_err());
    }

    #[tokio::test]
    async fn archive_worker_respeta_el_orden() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "c2_archive_test_{}_{}.log",
            std::process::id(),
            unique
        ));
        let filename = path.to_string_lossy().into_owned();

        let (tx, rx) = mpsc::channel(4);
        let worker = tokio::spawn(archive_worker(rx));

        tx.send(ArchiveMessage {
            filename: filename.clone(),
            data: "uno\n".to_string(),
        })
        .await
        .unwrap();
        tx.send(ArchiveMessage {
            filename: filename.clone(),
            data: "dos\n".to_string(),
        })
        .await
        .unwrap();
        drop(tx);

        worker.await.unwrap();
        let contenido = std::fs::read_to_string(&path).unwrap();
        assert_eq!(contenido, "uno\ndos\n");

        let _ = std::fs::remove_file(path);
    }
}
