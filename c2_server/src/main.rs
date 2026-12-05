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
use std::time::Duration;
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

    // Servidor TCP en segundo plano. El listener ya está bindeado; si algo
    // falla a partir de acá, queda en el log (no rompemos el frame).
    const MAX_CONNECTIONS: usize = 64;
    tokio::spawn(async move {
        if let Err(e) = conn::listen(
            listener,
            tx_red,
            MAX_CONNECTIONS,
            Some(Duration::from_secs(300)),
        )
        .await
        {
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
                Ok(event::Event::Mouse(mouse)) => {
                    if tx_input.blocking_send(AppEvent::Mouse(mouse)).is_err() {
                        break;
                    }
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
                handle_network_event(&mut app, evento).await;
            }

            // ── Eventos de IA ─────────────────────────────────────────────
            Some(ai_event) = rx_ai.recv() => {
                match ai_event {
                    AiEvent::Response { id, text } => app.apply_ai_response(id, text),
                    AiEvent::Error { id, err } => app.apply_ai_error(id, err),
                }
            }

            // ── Eventos de entrada ────────────────────────────────────────
            Some(evento_input) = rx_input.recv() => {
                let outcome = match evento_input {
                    AppEvent::Mouse(mouse) => handle_mouse(&mut app, mouse, &layout).await,
                    AppEvent::Key(key) => handle_key(&mut app, key, &mut keymap, &layout).await,
                };

                match outcome {
                    EventOutcome::Quit => app.quit(),
                    EventOutcome::RequestAiAnalysis { id, ip, nombre, terminal_output, ai_context } => {
                        if let Some(ai_agent) = &ai {
                            ai_agent.request_analysis(
                                tx_ai.clone(),
                                id,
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
        drain_pending_archives(&mut app);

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

    // _guard se dropea aquí y restaura la terminal.
    // No hace falta llamar disable_raw_mode / LeaveAlternateScreen manualmente.
    Ok(())
}

async fn handle_network_event(app: &mut App, evento: conn::ConnEvent) {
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
                    spawn_archive_write(id, data);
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
fn drain_pending_archives(app: &mut App) {
    let mut pendientes = Vec::new();

    for agente in &mut app.agentes {
        if let Some(data) = agente.take_pending_archive() {
            pendientes.push((agente.id, data));
        }
    }

    for (id, data) in pendientes {
        spawn_archive_write(id, data);
    }
}

fn spawn_archive_write(id: conn::ConnId, data: String) {
    let filename = format!("agent_{}_output.log", id.as_u64());

    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;

        match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&filename)
            .await
        {
            Ok(mut file) => {
                if let Err(e) = file.write_all(data.as_bytes()).await {
                    log::error(format_args!("[archive] {filename}: {e}"));
                }
            }
            Err(e) => {
                log::error(format_args!("[archive] no se pudo abrir {filename}: {e}"));
            }
        }
    });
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
