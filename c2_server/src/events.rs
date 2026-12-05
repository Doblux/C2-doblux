// src/events.rs

use crate::agente::NO_CODE_SELECTION;
use crate::app::{App, LayoutRects};
use crate::config::{Action, Keymap};
use crate::conn::ConnId;
use crate::ui;
use ratatui::crossterm::event::{self, KeyEvent, MouseEvent};

pub enum EventOutcome {
    Continue,
    Quit,
    RequestAiAnalysis {
        id: ConnId,
        ip: String,
        nombre: String,
        terminal_output: String,
        ai_context: String,
    },
}

pub enum AppEvent {
    Key(ratatui::crossterm::event::KeyEvent),
    Mouse(ratatui::crossterm::event::MouseEvent),
}

// ─────────────────────────────────────────────────────────────────────────────
// Decide si las coordenadas del ratón caen dentro del panel IA.
// ─────────────────────────────────────────────────────────────────────────────

fn mouse_en_panel_ia(mouse_col: u16, mouse_row: u16, layout: &LayoutRects) -> bool {
    let Some(rect) = layout.ai_panel_rect else {
        return false;
    };
    mouse_col >= rect.x
        && mouse_col < rect.x + rect.width
        && mouse_row >= rect.y
        && mouse_row < rect.y + rect.height
}

// ─────────────────────────────────────────────────────────────────────────────
// MANEJADOR DE RATÓN
// ─────────────────────────────────────────────────────────────────────────────

pub async fn handle_mouse(
    app: &mut App,
    mouse: MouseEvent,
    layout: &LayoutRects,
) -> EventOutcome {
    match mouse.kind {
        // ── Rueda arriba ──────────────────────────────────────────────────
        event::MouseEventKind::ScrollUp => {
            if app.show_ai_panel
                && !app.renaming
                && mouse_en_panel_ia(mouse.column, mouse.row, layout)
            {
                // Scroll en el panel IA
                if let Some(agente) = app.current_agent_mut() {
                    if agente.ai_auto_scroll {
                        // Materializamos el offset antes de decrementarlo
                        agente.ai_scroll_offset = layout
                            .ai_panel_rect
                            .map(|r| {
                                // Usamos md_text del último render; como no lo
                                // tenemos aquí, conservamos el valor actual sin
                                // cambios: el primer ScrollUp desactiva
                                // ai_auto_scroll y el siguiente ya tiene el
                                // offset correcto.
                                let _ = r;
                                agente.ai_scroll_offset
                            })
                            .unwrap_or(agente.ai_scroll_offset);
                        agente.ai_auto_scroll = false;
                    }
                    agente.ai_scroll_offset = agente.ai_scroll_offset.saturating_sub(3);
                    if agente.ai_scroll_offset == 0 {
                        // No tiene sentido auto-scroll al principio, pero lo
                        // dejamos en false para que el usuario no pierda la pos.
                    }
                }
            } else {
                // Scroll en el panel de terminal
                if let Some(agente) = app.current_agent_mut() {
                    if agente.auto_scroll {
                        agente.scroll_offset = layout
                            .output_rect
                            .map(|r| ui::compute_max_scroll(&agente.terminal_output, r))
                            .unwrap_or(0);
                        agente.auto_scroll = false;
                    }
                    agente.scroll_offset = agente.scroll_offset.saturating_sub(3);
                }
            }
        }

        // ── Rueda abajo ───────────────────────────────────────────────────
        event::MouseEventKind::ScrollDown => {
            if app.show_ai_panel
                && !app.renaming
                && mouse_en_panel_ia(mouse.column, mouse.row, layout)
            {
                // Scroll en el panel IA
                if let Some(agente) = app.current_agent_mut() {
                    // El max_scroll real lo calcula ui::draw en cada frame;
                    // aquí usamos un valor conservador: si ya teníamos
                    // ai_auto_scroll no hay nada más que bajar.
                    if !agente.ai_auto_scroll {
                        agente.ai_scroll_offset = agente.ai_scroll_offset.saturating_add(3);
                        // ui::draw clampea al máximo real en cada frame, así que
                        // sobrepasar no rompe nada; lo haremos igual por claridad.
                        // Activamos auto_scroll si llegamos al final aproximado.
                        // Como no tenemos el max aquí, lo dejamos al frame de ui.
                    }
                    // Si ya estamos en auto_scroll, no hay acción: ya estamos al final.
                }
            } else {
                // Scroll en el panel de terminal
                if let Some(agente) = app.current_agent_mut() {
                    let max = layout
                        .output_rect
                        .map(|r| ui::compute_max_scroll(&agente.terminal_output, r))
                        .unwrap_or(0);
                    agente.scroll_offset = agente.scroll_offset.saturating_add(3).min(max);
                    if agente.scroll_offset >= max {
                        agente.auto_scroll = true;
                    }
                }
            }
        }

        // ── Hover: selección de bloque de código ──────────────────────────
        event::MouseEventKind::Moved => {
            if app.show_ai_panel && !app.renaming {
                // Pasamos ai_scroll_offset y ai_feedback_offset para que
                // hit_test_code_block use el sistema de coordenadas correcto.
                let (scroll, feedback_off) = app
                    .current_agent()
                    .map(|a| (a.ai_scroll_offset, layout.ai_feedback_offset))
                    .unwrap_or((0, 0));

                let hit = layout.hit_test_code_block(
                    mouse.column,
                    mouse.row,
                    scroll,
                    feedback_off,
                );

                if let Some(agente) = app.current_agent_mut() {
                    match hit {
                        Some(idx) if agente.ai_code_selection != idx => {
                            agente.set_code_selection(idx);
                        }
                        None if agente.ai_code_selection != NO_CODE_SELECTION => {
                            agente.clear_code_selection();
                        }
                        _ => {}
                    }
                }
            }
        }

        // ── Click izquierdo ───────────────────────────────────────────────
        event::MouseEventKind::Down(event::MouseButton::Left) => {
            // 1. Botón Enviar
            if !app.agentes.is_empty() && !app.renaming && !app.ctrl_b_prefix {
                if let Some(btn_rect) = layout.send_button_rect {
                    let dentro = mouse.column >= btn_rect.x
                        && mouse.column < btn_rect.x + btn_rect.width
                        && mouse.row >= btn_rect.y
                        && mouse.row < btn_rect.y + btn_rect.height;

                    if dentro {
                        if let Some(agente) = app.current_agent_mut() {
                            if let Err(e) = agente.send_input().await {
                                agente
                                    .terminal_output
                                    .push_str(&format!("[!] Error de envío: {e}\n"));
                            }
                        }
                        app.force_cursor_visible();
                    }
                }
            }

            // 2. Click sobre bloque de código del panel IA
            if app.show_ai_panel && !app.renaming {
                // Usamos los mismos offsets que en Moved para garantizar
                // que el índice devuelto coincide exactamente con lo que
                // el usuario ve en pantalla.
                let (scroll, feedback_off) = app
                    .current_agent()
                    .map(|a| (a.ai_scroll_offset, layout.ai_feedback_offset))
                    .unwrap_or((0, 0));

                if let Some(idx) = layout.hit_test_code_block(
                    mouse.column,
                    mouse.row,
                    scroll,
                    feedback_off,
                ) {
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
                                    // Mantenemos la selección actual: el usuario
                                    // sigue con el cursor encima del bloque.
                                    // set_code_selection ya fue llamado por Moved.
                                }
                                Err(e) => {
                                    agente.set_clipboard_feedback(format!("✗ {e}"));
                                }
                            }
                        }
                    }
                }
            }
        }

        _ => {}
    }

    EventOutcome::Continue
}

// ─────────────────────────────────────────────────────────────────────────────
// MANEJADOR DE TECLADO
// ─────────────────────────────────────────────────────────────────────────────

pub async fn handle_key(
    app: &mut App,
    key: KeyEvent,
    keymap: &mut Keymap,
    layout: &LayoutRects,
) -> EventOutcome {
    if app.renaming {
        handle_rename_key(app, key);
        return EventOutcome::Continue;
    }

    let ctrl_c = key.modifiers.contains(event::KeyModifiers::CONTROL)
        && key.code == event::KeyCode::Char('c');
    if ctrl_c {
        return EventOutcome::Quit;
    }

    if let Some(action) = keymap.handle_key_event(key) {
        let outcome = handle_action(app, action).await;
        app.ctrl_b_prefix = keymap.awaiting_prefix;
        return outcome;
    }

    app.ctrl_b_prefix = keymap.awaiting_prefix;
    if keymap.awaiting_prefix {
        return EventOutcome::Continue;
    }

    // Alt+Up / Alt+Down: historial de comandos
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
                return EventOutcome::Continue;
            }
            event::KeyCode::Down => {
                if let Some(agente) = app.current_agent_mut() {
                    if let Some(cmd) = agente.history_down() {
                        agente.terminal_input = cmd;
                        agente.cursor_pos = agente.terminal_input.len();
                    }
                }
                app.force_cursor_visible();
                return EventOutcome::Continue;
            }
            _ => {}
        }
    }

    handle_input_key(app, key, layout);

    EventOutcome::Continue
}

// ─── Sub-handlers privados ────────────────────────────────────────────────────

fn handle_rename_key(app: &mut App, key: KeyEvent) {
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
}

async fn handle_action(app: &mut App, action: Action) -> EventOutcome {
    match action {
        Action::Quit => return EventOutcome::Quit,

        Action::Send => {
            if let Some(agente) = app.current_agent_mut() {
                if let Err(e) = agente.send_input().await {
                    agente
                        .terminal_output
                        .push_str(&format!("[!] Error de envío: {e}\n"));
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
            let analysis_data = app.current_agent().map(|agente| {
                (
                    agente.id,
                    agente.ip.clone(),
                    agente.nombre.clone(),
                    agente.terminal_output.clone(),
                    agente.ai_context.clone(),
                )
            });

            if let Some((id, ip, nombre, terminal_output, ai_context)) = analysis_data {
                if let Some(agente) = app.current_agent_mut() {
                    agente.ai_loading = true;
                    agente.ai_response = String::from("Analizando...");
                    agente.clear_clipboard_feedback();
                }
                return EventOutcome::RequestAiAnalysis {
                    id,
                    ip,
                    nombre,
                    terminal_output,
                    ai_context,
                };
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

    EventOutcome::Continue
}

fn handle_input_key(app: &mut App, key: KeyEvent, layout: &LayoutRects) {
    let output_rect = layout.output_rect;

    let agente = match app.current_agent_mut() {
        Some(a) => a,
        None => return,
    };

    match key.code {
        event::KeyCode::Char(c) => {
            let tiene_modificador = key
                .modifiers
                .intersects(event::KeyModifiers::CONTROL | event::KeyModifiers::ALT);
            if !tiene_modificador {
                agente.insert_char(c);
                app.force_cursor_visible();
            }
        }

        event::KeyCode::Backspace => {
            agente.backspace();
            app.force_cursor_visible();
        }

        event::KeyCode::Left => {
            if key.modifiers.contains(event::KeyModifiers::CONTROL) {
                agente.move_word_left();
            } else {
                agente.move_left();
            }
            app.force_cursor_visible();
        }

        event::KeyCode::Right => {
            if key.modifiers.contains(event::KeyModifiers::CONTROL) {
                agente.move_word_right();
            } else {
                agente.move_right();
            }
            app.force_cursor_visible();
        }

        event::KeyCode::Up => {
            agente.move_up();
            app.force_cursor_visible();
        }

        event::KeyCode::Down => {
            agente.move_down();
            app.force_cursor_visible();
        }

        event::KeyCode::Home => {
            if key.modifiers.contains(event::KeyModifiers::ALT) {
                agente.scroll_offset = 0;
                agente.auto_scroll = false;
            } else {
                agente.move_home();
            }
            app.force_cursor_visible();
        }

        event::KeyCode::End => {
            if key.modifiers.contains(event::KeyModifiers::ALT) {
                agente.auto_scroll = true;
            } else {
                agente.move_end();
            }
            app.force_cursor_visible();
        }

        event::KeyCode::Delete => {
            if key.modifiers.contains(event::KeyModifiers::CONTROL) {
                agente.delete_word_forward();
            } else {
                agente.supr_char();
            }
            app.force_cursor_visible();
        }

        event::KeyCode::PageUp => {
            if agente.auto_scroll {
                agente.scroll_offset = output_rect
                    .map(|r| ui::compute_max_scroll(&agente.terminal_output, r))
                    .unwrap_or(0);
                agente.auto_scroll = false;
            }
            let page_height = output_rect
                .map(|r| r.height.saturating_sub(2).max(1))
                .unwrap_or(10);
            agente.scroll_offset = agente.scroll_offset.saturating_sub(page_height);
            app.force_cursor_visible();
        }

        event::KeyCode::PageDown => {
            let max = output_rect
                .map(|r| ui::compute_max_scroll(&agente.terminal_output, r))
                .unwrap_or(0);
            let page_height = output_rect
                .map(|r| r.height.saturating_sub(2).max(1))
                .unwrap_or(10);
            agente.scroll_offset = agente.scroll_offset.saturating_add(page_height).min(max);
            if agente.scroll_offset >= max {
                agente.auto_scroll = true;
            }
            app.force_cursor_visible();
        }

        _ => {}
    }
}
