// src/main.rs

mod agente;
mod ai_agent;
mod app;
mod config;
mod conn;
mod events;
mod markdown;
mod theme;
mod ui;

use ai_agent::{AiAgent, AiEvent};
use app::{App, LayoutRects};
use config::{load_config, Keymap};
use events::{handle_key, handle_mouse, AppEvent, EventOutcome};
use ratatui::{crossterm::event, prelude::*};
use std::env;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{interval, MissedTickBehavior};

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    color_eyre::install()?;

    ratatui::crossterm::terminal::enable_raw_mode()?;
    ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::terminal::EnterAlternateScreen,
        event::EnableMouseCapture,
    )?;
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout()))?;

    let puerto: u16 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(4444);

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

    let ai = match AiAgent::from_env() {
        Ok(agent) => Some(agent),
        Err(e) => {
            eprintln!("[AI] No se pudo inicializar: {e}");
            eprintln!("     Definí AI_API_KEY (y opcionalmente AI_BASE_URL / AI_MODEL)");
            None
        }
    };

    let (tx_ai, mut rx_ai) = mpsc::channel::<AiEvent>(8);
    let (tx_red, mut rx_red) = mpsc::channel(32);
    let (tx_input, mut rx_input) = mpsc::channel::<AppEvent>(32);

    // Servidor TCP en segundo plano
    const MAX_CONNECTIONS: usize = 64;
    tokio::spawn(async move {
        let addr = format!("0.0.0.0:{}", puerto);
        if let Err(e) = conn::listen(
            &addr,
            tx_red,
            MAX_CONNECTIONS,
            Some(Duration::from_secs(300)),
        )
        .await
        {
            eprintln!("Error en el servidor de red: {}", e);
        }
    });

    // Hilo de entrada: captura teclas y eventos de ratón
    std::thread::spawn(move || loop {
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
    });

    let mut tick = interval(Duration::from_millis(60));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    // layout guarda los Rects calculados en el último frame de render.
    // Se pasa a los event handlers para que puedan hacer hit-testing y
    // calcular el scroll sin necesitar acceso al Frame.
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
                        }
                    }
                    EventOutcome::Continue => {}
                }
            }

            // ── Tick del cursor (parpadeo) ─────────────────────────────────
            _ = tick.tick() => {
                app.update_cursor_blink();
            }
        }

        // Dibujamos y actualizamos el layout calculado por ui::draw
        terminal.draw(|f| {
            layout = ui::draw(f, &app);
        })?;

        if app.should_quit {
            break;
        }
    }

    ratatui::crossterm::terminal::disable_raw_mode()?;
    ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::terminal::LeaveAlternateScreen,
        event::DisableMouseCapture,
    )?;
    Ok(())
}

async fn handle_network_event(app: &mut App, evento: conn::ConnEvent) {
    match evento {
        conn::ConnEvent::Connected { id, peer, tx_out } => {
            app.add_agent(id, peer, tx_out);
        }

        conn::ConnEvent::Disconnected { id, peer, reason } => {
            eprintln!(
                "[conn] desconectado id={} peer={} motivo={:?}",
                id, peer, reason
            );

            if let Some(index) = app.agentes.iter().position(|a| a.id == id) {
                let msg = disconnection_message(reason);
                if let Some(agente) = app.agentes.get_mut(index) {
                    agente.terminal_output.push_str(msg);
                }
                app.remove_agent(index);
            }
        }

        conn::ConnEvent::Data { id, data } => {
            if let Some(agente) = app.agentes.iter_mut().find(|a| a.id == id) {
                if let Some(to_archive) = agente.append_terminal_output(&data) {
                    let filename = format!("agent_{}_output.log", id.as_u64());
                    tokio::spawn(async move {
                        use tokio::io::AsyncWriteExt;
                        if let Ok(mut file) = tokio::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&filename)
                            .await
                        {
                            let _ = file.write_all(to_archive.as_bytes()).await;
                        }
                    });
                }
            }
        }
    }
}

fn disconnection_message(reason: conn::CloseReason) -> &'static str {
    match reason {
        conn::CloseReason::Eof => "[*] Agente desconectado (EOF).\n",
        conn::CloseReason::ReadError => "[!] Agente desconectado (error de lectura).\n",
        conn::CloseReason::WriteError => "[!] Agente desconectado (error de escritura).\n",
        conn::CloseReason::ClosedByUi => "[*] Agente eliminado por el operador.\n",
        conn::CloseReason::IdleTimeout => {
            "[*] Agente desconectado (timeout de inactividad).\n"
        }
        conn::CloseReason::ChannelClosed => {
            "[!] Agente desconectado (canal interno cerrado).\n"
        }
    }
}
