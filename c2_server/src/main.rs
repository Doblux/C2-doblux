mod agente;
mod ai_agent;
mod app;
mod config;
mod conn;
mod markdown;
mod theme;
mod ui;

use agente::NO_CODE_SELECTION;
use ai_agent::{AiAgent, AiEvent};
use app::App;
use config::{load_config, Action, Keymap};
use ratatui::{crossterm::event, prelude::*};
use std::env;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{interval, MissedTickBehavior};

/// Evento de entrada unificado: teclado o ratón.
enum AppEvent {
    Key(event::KeyEvent),
    Mouse(event::MouseEvent),
}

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

    // Labels para la UI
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
    // max_connections limita cuántas conexiones simultáneas acepta el listener
    const MAX_CONNECTIONS: usize = 64;
    tokio::spawn(async move {
        let addr = format!("0.0.0.0:{}", puerto);
        if let Err(e) = conn::listen(
            &addr,
            tx_red,
            MAX_CONNECTIONS,
            Some(std::time::Duration::from_secs(300)),
        )
        .await
        {
            eprintln!("Error en el servidor de red: {}", e);
        }
    });

    // Hilo de entrada: captura teclas Y eventos de ratón
    std::thread::spawn(move || loop {
        match event::read() {
            Ok(event::Event::Key(key)) => {
                if key.kind == event::KeyEventKind::Press {
                    if tx_input.blocking_send(AppEvent::Key(key)).is_err() {
                        break;
                    }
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

    loop {
        tokio::select! {
            // ── EVENTOS DE RED ────────────────────────────────────────────────
            Some(evento_red) = rx_red.recv() => {
                match evento_red {
                    conn::ConnEvent::Connected { id, peer, tx_out } => {
                        app.add_agent(id, peer, tx_out);
                    }
                    conn::ConnEvent::Disconnected { id, peer, reason } => {
                        eprintln!("[conn] desconectado id={} peer={} motivo={:?}", id, peer, reason);
                        if let Some(index) = app.agentes.iter().position(|a| a.id == id) {
                            // Mostramos el motivo en la terminal del agente antes de sacarlo.
                            let msg = match reason {
                                conn::CloseReason::Eof          => "[*] Agente desconectado (EOF).\n",
                                conn::CloseReason::ReadError    => "[!] Agente desconectado (error de lectura).\n",
                                conn::CloseReason::WriteError   => "[!] Agente desconectado (error de escritura).\n",
                                conn::CloseReason::ClosedByUi   => "[*] Agente eliminado por el operador.\n",
                                conn::CloseReason::IdleTimeout  => "[*] Agente desconectado (timeout de inactividad).\n",
                                conn::CloseReason::ChannelClosed => "[!] Agente desconectado (canal interno cerrado).\n",
                            };
                            if let Some(agente) = app.agentes.get_mut(index) {
                                agente.terminal_output.push_str(msg);
                            }
                            app.remove_agent(index);
                        }
                    }
                    conn::ConnEvent::Data { id, data } => {
                        if let Some(agente) = app.agentes.iter_mut().find(|a| a.id == id) {
                            // append_terminal_output nos devuelve el texto a archivar
                            if let Some(to_archive) = agente.append_terminal_output(&data) {
                                let filename = format!("agent_{}_output.log", id.as_u64());
                                // Spawneamos una tarea asíncrona para guardar en disco
                                tokio::spawn(async move {
                                    use tokio::io::AsyncWriteExt;
                                    // OpenOptions con append(true) asegura que NO se borre lo anterior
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

            // Eventos de Inteligencia Artificial ------------------------------------------------------------
            Some(ai_event) = rx_ai.recv() => {
                match ai_event {
                    AiEvent::Response { id, text } => {
                        app.apply_ai_response(id, text);
                    }
                    AiEvent::Error { id, err } => {
                        app.apply_ai_error(id, err);
                    }
                }
            }

            // ── EVENTOS DE ENTRADA ────────────────────────────────────────────
            Some(evento_input) = rx_input.recv() => {
                match evento_input {

                    // ── RATÓN ─────────────────────────────────────────────────
                    AppEvent::Mouse(mouse) => {
                        match mouse.kind {

                            // ── Rueda arriba ──────────────────────────────────
                            event::MouseEventKind::ScrollUp => {
                                let rect = app.output_rect.get();
                                if let Some(agente) = app.current_agent_mut() {
                                    if agente.auto_scroll {
                                        agente.scroll_offset = rect
                                            .map(|r| ui::compute_max_scroll(&agente.terminal_output, r))
                                            .unwrap_or(0);
                                        agente.auto_scroll = false;
                                    }
                                    agente.scroll_offset = agente.scroll_offset.saturating_sub(3);
                                }
                            }

                            // ── Rueda abajo ───────────────────────────────────
                            event::MouseEventKind::ScrollDown => {
                                let rect = app.output_rect.get();
                                if let Some(agente) = app.current_agent_mut() {
                                    let max = rect
                                        .map(|r| ui::compute_max_scroll(&agente.terminal_output, r))
                                        .unwrap_or(0);
                                    agente.scroll_offset =
                                        agente.scroll_offset.saturating_add(3).min(max);
                                    if agente.scroll_offset >= max {
                                        agente.auto_scroll = true;
                                    }
                                }
                            }

                            // ── Hover: selección de bloque de código ──────────
                            event::MouseEventKind::Moved => {
                                if app.show_ai_panel && !app.renaming {
                                    let hit = app.hit_test_code_block(mouse.column, mouse.row);
                                    if let Some(agente) = app.current_agent_mut() {
                                        if let Some(idx) = hit {
                                            if agente.ai_code_selection != idx {
                                                agente.set_code_selection(idx);
                                            }
                                        } else if agente.ai_code_selection != NO_CODE_SELECTION {
                                            agente.clear_code_selection();
                                        }
                                    }
                                }
                            }

                            // ── Click izquierdo ───────────────────────────────
                            event::MouseEventKind::Down(event::MouseButton::Left) => {
                                // 1. Botón Enviar
                                if !app.agentes.is_empty() && !app.renaming && !app.ctrl_b_prefix {
                                    if let Some(rect) = app.send_button_rect.get() {
                                        let dentro_del_boton = mouse.column >= rect.x
                                            && mouse.column < rect.x + rect.width
                                            && mouse.row >= rect.y
                                            && mouse.row < rect.y + rect.height;

                                        if dentro_del_boton {
                                            if let Some(agente) = app.current_agent_mut() {
                                                if let Err(e) = agente.send_input().await {
                                                    agente.terminal_output.push_str(
                                                        &format!("[!] Error de envío: {e}\n"),
                                                    );
                                                }
                                            }
                                            app.force_cursor_visible();
                                        }
                                    }
                                }

                                // 2. Click sobre bloque de código del panel IA
                                if app.show_ai_panel && !app.renaming {
                                    if let Some(idx) = app.hit_test_code_block(mouse.column, mouse.row) {
                                        let code_opt = app
                                            .current_agent()
                                            .and_then(|a| a.ai_code_blocks.get(idx).cloned());

                                        if let Some(code) = code_opt {
                                            let copy_result = app.copy_to_clipboard(&code);

                                            if let Some(agente) = app.current_agent_mut() {
                                                match copy_result {
                                                    Ok(()) => {
                                                        let n = code.chars().count();
                                                        agente.set_clipboard_feedback(format!(
                                                            "✓ Copiado al portapapeles ({n} chars)"
                                                        ));
                                                    }
                                                    Err(e) => {
                                                        agente.set_clipboard_feedback(format!(
                                                            "✗ {e}"
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            _ => {}
                        }
                    }

                    // ── TECLADO ───────────────────────────────────────────────
                    AppEvent::Key(key) => {
                        // ── 1. Modo renaming (modal, fuera del Keymap) ──────────────
                        if app.renaming {
                            match key.code {
                                event::KeyCode::Esc => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        if let Some(respaldo) = &agente.backup_nombre {
                                            agente.nombre = respaldo.clone();
                                        }
                                    }
                                    app.renaming = false;
                                }
                                event::KeyCode::Enter => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        agente.validate_or_restore_name();
                                    }
                                    app.renaming = false;
                                }
                                event::KeyCode::Char(c) => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        agente.add_char_to_name(c);
                                    }
                                }
                                event::KeyCode::Backspace => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        agente.del_char_to_name();
                                    }
                                }
                                _ => {}
                            }
                            continue;
                        }

                        // ── 2. Ctrl+C siempre sale (seguridad, aunque quit esté en config) ──
                        if key.modifiers.contains(event::KeyModifiers::CONTROL)
                            && key.code == event::KeyCode::Char('c')
                        {
                            app.quit();
                            continue;
                        }

                        // ── 3. Keymap ───────────────────────────────────────────────
                        if let Some(action) = keymap.handle_key_event(key) {
                            match action {
                                Action::Quit => app.quit(),

                                Action::Send => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        if let Err(e) = agente.send_input().await {
                                            agente.terminal_output.push_str(&format!("[!] Error de envío: {e}\n"));
                                        }
                                    }
                                    app.force_cursor_visible();
                                }

                                Action::Newline => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        agente.insert_char('\n');
                                    }
                                    app.force_cursor_visible();
                                }

                                Action::ToggleAi => {
                                    app.show_ai_panel = !app.show_ai_panel;
                                }

                                Action::Analyze => {
                                    if let (Some(ai_agent), Some(agente)) = (&ai, app.current_agent()) {
                                        let id = agente.id;
                                        let ip = agente.ip.clone();
                                        let nombre = agente.nombre.clone();
                                        let output = agente.terminal_output.clone();

                                        if let Some(ag) = app.current_agent_mut() {
                                            ag.ai_loading = true;
                                            ag.ai_response = String::from("Analizando...");
                                            ag.clear_clipboard_feedback();
                                        }

                                        ai_agent.request_analysis(tx_ai.clone(), id, ip, nombre, &output);
                                    }
                                }

                                Action::Rename => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        agente.backupear_nombre();
                                        app.renaming = true;
                                    }
                                }

                                Action::Theme => app.next_theme(),

                                Action::SelectPrev => {
                                    if app.agente_seleccionado > 0 {
                                        app.agente_seleccionado -= 1;
                                    }
                                }

                                Action::SelectNext => {
                                    if !app.agentes.is_empty()
                                        && app.agente_seleccionado < app.agentes.len() - 1
                                    {
                                        app.agente_seleccionado += 1;
                                    }
                                }
                            }
                            // Sincronizar estado del prefix para la UI
                            app.ctrl_b_prefix = keymap.awaiting_prefix;
                            continue;
                        }

                        // Si el keymap consumió el prefix (awaiting_prefix pasó a true) y no hubo acción
                        app.ctrl_b_prefix = keymap.awaiting_prefix;
                        if keymap.awaiting_prefix {
                            continue;
                        }

                        // ── 4. History Alt+Up / Alt+Down (no están en el Keymap) ────
                        if key.modifiers.contains(event::KeyModifiers::ALT) {
                            match key.code {
                                event::KeyCode::Up => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        if let Some(cmd) = agente.history_up() {
                                            agente.terminal_input = cmd;
                                            agente.cursor_pos = agente.terminal_input.len();
                                        }
                                    }
                                    app.force_cursor_visible();
                                    continue;
                                }
                                event::KeyCode::Down => {
                                    if let Some(agente) = app.current_agent_mut() {
                                        if let Some(cmd) = agente.history_down() {
                                            agente.terminal_input = cmd;
                                            agente.cursor_pos = agente.terminal_input.len();
                                        }
                                    }
                                    app.force_cursor_visible();
                                    continue;
                                }
                                _ => {}
                            }
                        }

                        // ── 5. Input normal del agente (Char, flechas, PageUp/Down…) ─
                        let output_rect_snap = app.output_rect.get();

                        if let Some(actual_agente) = app.current_agent_mut() {
                            match key.code {
                                event::KeyCode::Char(c) => {
                                    if !key.modifiers.intersects(
                                        event::KeyModifiers::CONTROL | event::KeyModifiers::ALT
                                    ) {
                                        actual_agente.insert_char(c);
                                        app.force_cursor_visible();
                                    }
                                }
                                event::KeyCode::Backspace => {
                                    actual_agente.backspace();
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::Left => {
                                    if key.modifiers.contains(event::KeyModifiers::CONTROL) {
                                        actual_agente.move_word_left();
                                    } else {
                                        actual_agente.move_left();
                                    }
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::Right => {
                                    if key.modifiers.contains(event::KeyModifiers::CONTROL) {
                                        actual_agente.move_word_right();
                                    } else {
                                        actual_agente.move_right();
                                    }
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::Up => {
                                    actual_agente.move_up();
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::Down => {
                                    actual_agente.move_down();
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::Home => {
                                    if key.modifiers.contains(event::KeyModifiers::ALT) {
                                        actual_agente.scroll_offset = 0;
                                        actual_agente.auto_scroll = false;
                                    } else {
                                        actual_agente.move_home();
                                    }
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::End => {
                                    if key.modifiers.contains(event::KeyModifiers::ALT) {
                                        actual_agente.auto_scroll = true;
                                    } else {
                                        actual_agente.move_end();
                                    }
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::Delete => {
                                    if key.modifiers.contains(event::KeyModifiers::CONTROL) {
                                        actual_agente.delete_word_forward();
                                    } else {
                                        actual_agente.supr_char();
                                    }
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::PageUp => {
                                    if actual_agente.auto_scroll {
                                        actual_agente.scroll_offset = output_rect_snap
                                            .map(|r| ui::compute_max_scroll(&actual_agente.terminal_output, r))
                                            .unwrap_or(0);
                                        actual_agente.auto_scroll = false;
                                    }
                                    let page = output_rect_snap
                                        .map(|r| r.height.saturating_sub(2).max(1))
                                        .unwrap_or(10);
                                    actual_agente.scroll_offset =
                                        actual_agente.scroll_offset.saturating_sub(page);
                                    app.force_cursor_visible();
                                }
                                event::KeyCode::PageDown => {
                                    let max = output_rect_snap
                                        .map(|r| ui::compute_max_scroll(&actual_agente.terminal_output, r))
                                        .unwrap_or(0);
                                    let page = output_rect_snap
                                        .map(|r| r.height.saturating_sub(2).max(1))
                                        .unwrap_or(10);
                                    actual_agente.scroll_offset =
                                        actual_agente.scroll_offset.saturating_add(page).min(max);
                                    if actual_agente.scroll_offset >= max {
                                        actual_agente.auto_scroll = true;
                                    }
                                    app.force_cursor_visible();
                                }
                                _ => {}
                            }
                        }
                    }
                } // fin match evento_input
            }

            // ── Tick del cursor (parpadeo) ─────────────────────────────────
            _ = tick.tick() => {
                app.update_cursor_blink();
            }
        }

        // Dibujar
        terminal.draw(|f| ui::draw(f, &app))?;
        if app.should_quit {
            break;
        }
    }

    // Restaurar terminal
    ratatui::crossterm::terminal::disable_raw_mode()?;
    ratatui::crossterm::execute!(
        std::io::stdout(),
        ratatui::crossterm::terminal::LeaveAlternateScreen,
        event::DisableMouseCapture,
    )?;
    Ok(())
}