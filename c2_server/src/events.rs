// src/events.rs

use crate::agente::NO_CODE_SELECTION;
use crate::app::{App, LayoutRects, StatusKind};
use crate::config::{Action, Keymap};
use crate::conn::ConnId;
use ratatui::crossterm::event::{self, KeyEvent, MouseEvent};

pub enum EventOutcome {
    Continue,
    Quit,
    RequestAiAnalysis {
        id: ConnId,
        request_id: u64,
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

pub fn handle_mouse(app: &mut App, mouse: MouseEvent, layout: &LayoutRects) -> EventOutcome {
    match mouse.kind {
        // ── Rueda arriba ──────────────────────────────────────────────────
        event::MouseEventKind::ScrollUp => {
            if app.show_ai_panel
                && !app.renaming
                && mouse_en_panel_ia(mouse.column, mouse.row, layout)
            {
                // Scroll en el panel IA. Partimos del scroll que realmente
                // aplicó el frame anterior, no del offset crudo.
                if layout.ai_max_scroll == 0 {
                    // Todo entra en pantalla: no desactivamos auto-scroll.
                    return EventOutcome::Continue;
                }
                if let Some(agente) = app.current_agent_mut() {
                    if agente.ai_auto_scroll {
                        agente.ai_scroll_offset = layout.ai_max_scroll;
                        agente.ai_auto_scroll = false;
                    } else {
                        agente.ai_scroll_offset = layout.ai_rendered_scroll;
                    }
                    agente.ai_scroll_offset = agente.ai_scroll_offset.saturating_sub(3);
                }
            } else {
                // Scroll en el panel de terminal.
                if layout.terminal_max_scroll == 0 {
                    return EventOutcome::Continue;
                }
                if let Some(agente) = app.current_agent_mut() {
                    if agente.auto_scroll {
                        agente.scroll_offset = layout.terminal_max_scroll;
                        agente.auto_scroll = false;
                    } else {
                        agente.scroll_offset = layout.terminal_rendered_scroll;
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
                // Scroll en el panel IA.
                if let Some(agente) = app.current_agent_mut() {
                    let max = layout.ai_max_scroll;
                    let base = if agente.ai_auto_scroll {
                        max
                    } else {
                        layout.ai_rendered_scroll
                    };
                    agente.ai_scroll_offset = base.saturating_add(3).min(max);
                    agente.ai_auto_scroll = agente.ai_scroll_offset >= max;
                }
            } else {
                // Scroll en el panel de terminal.
                if let Some(agente) = app.current_agent_mut() {
                    let max = layout.terminal_max_scroll;
                    let base = if agente.auto_scroll {
                        max
                    } else {
                        layout.terminal_rendered_scroll
                    };
                    agente.scroll_offset = base.saturating_add(3).min(max);
                    agente.auto_scroll = agente.scroll_offset >= max;
                }
            }
        }

        // ── Hover: selección de bloque de código ──────────────────────────
        event::MouseEventKind::Moved => {
            if app.show_ai_panel && !app.renaming {
                let hit = layout.hit_test_code_block(mouse.column, mouse.row);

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
            if !app.agentes.is_empty()
                && !app.renaming
                && !app.ctrl_b_prefix
                && let Some(btn_rect) = layout.send_button_rect
            {
                let dentro = mouse.column >= btn_rect.x
                    && mouse.column < btn_rect.x + btn_rect.width
                    && mouse.row >= btn_rect.y
                    && mouse.row < btn_rect.y + btn_rect.height;

                if dentro {
                    if let Some(agente) = app.current_agent_mut()
                        && let Err(e) = agente.send_command()
                    {
                        agente.push_output(&format!("[!] Error de envío: {e}\n"));
                    }
                    app.force_cursor_visible();
                }
            }

            // 2. Click sobre bloque de código del panel IA
            if app.show_ai_panel
                && !app.renaming
                && let Some(idx) = layout.hit_test_code_block(mouse.column, mouse.row)
            {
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

        _ => {}
    }

    EventOutcome::Continue
}

// ─────────────────────────────────────────────────────────────────────────────
// MANEJADOR DE TECLADO
// ─────────────────────────────────────────────────────────────────────────────

pub fn handle_key(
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
        let outcome = handle_action(app, action);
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
                if let Some(agente) = app.current_agent_mut()
                    && let Some(cmd) = agente.history_up()
                {
                    agente.terminal_input = cmd;
                    agente.cursor_pos = agente.terminal_input.len();
                }
                app.force_cursor_visible();
                return EventOutcome::Continue;
            }
            event::KeyCode::Down => {
                if let Some(agente) = app.current_agent_mut()
                    && let Some(cmd) = agente.history_down()
                {
                    agente.terminal_input = cmd;
                    agente.cursor_pos = agente.terminal_input.len();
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
            if let Some(agente) = app.current_agent_mut()
                && let Some(respaldo) = &agente.backup_nombre
            {
                agente.nombre = respaldo.clone();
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

fn handle_action(app: &mut App, action: Action) -> EventOutcome {
    match action {
        Action::Quit => return EventOutcome::Quit,

        Action::Send => {
            if let Some(agente) = app.current_agent_mut()
                && let Err(e) = agente.send_command()
            {
                agente.push_output(&format!("[!] Error de envío: {e}\n"));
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
            if app.current_agent().is_some_and(|agente| agente.ai_loading) {
                app.set_status(StatusKind::Info, "Ya hay un análisis de IA en curso");
            } else if let Some(analysis) = app.begin_ai_analysis() {
                return EventOutcome::RequestAiAnalysis {
                    id: analysis.id,
                    request_id: analysis.request_id,
                    ip: analysis.ip,
                    nombre: analysis.nombre,
                    terminal_output: analysis.terminal_output,
                    ai_context: analysis.ai_context,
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
            if !app.agentes.is_empty() && app.agente_seleccionado < app.agentes.len() - 1 {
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
            let page_height = output_rect
                .map(|r| r.height.saturating_sub(2).max(1))
                .unwrap_or(10);

            if agente.auto_scroll {
                // Si todo entra en pantalla no hay a dónde subir; mantener
                // auto-scroll evita que la salida nueva quede fuera de vista.
                if layout.terminal_max_scroll > 0 {
                    agente.scroll_offset = layout.terminal_max_scroll.saturating_sub(page_height);
                    agente.auto_scroll = false;
                }
            } else {
                agente.scroll_offset = layout.terminal_rendered_scroll.saturating_sub(page_height);
            }
            app.force_cursor_visible();
        }

        event::KeyCode::PageDown => {
            let max = layout.terminal_max_scroll;
            let base = if agente.auto_scroll {
                max
            } else {
                layout.terminal_rendered_scroll
            };
            let page_height = output_rect
                .map(|r| r.height.saturating_sub(2).max(1))
                .unwrap_or(10);
            agente.scroll_offset = base.saturating_add(page_height).min(max);
            agente.auto_scroll = agente.scroll_offset >= max;
            app.force_cursor_visible();
        }

        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;

    fn app_con_agente() -> App {
        let mut app = App::new(0);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        app.add_agent(ConnId::test(1), "127.0.0.1:1".parse().unwrap(), tx);
        app
    }

    fn rueda(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn terminal_wheel_usa_el_scroll_renderizado_y_restaura_auto_scroll() {
        let mut app = app_con_agente();
        let mut layout = LayoutRects {
            terminal_max_scroll: 10,
            terminal_rendered_scroll: 10,
            ..LayoutRects::default()
        };

        handle_mouse(&mut app, rueda(MouseEventKind::ScrollUp), &layout);
        assert_eq!(app.agentes[0].scroll_offset, 7);
        assert!(!app.agentes[0].auto_scroll);

        layout.terminal_rendered_scroll = 7;
        handle_mouse(&mut app, rueda(MouseEventKind::ScrollDown), &layout);
        assert_eq!(app.agentes[0].scroll_offset, 10);
        assert!(app.agentes[0].auto_scroll);
    }

    #[test]
    fn rueda_arriba_sin_contenido_scrolleable_no_desactiva_auto_scroll() {
        let mut app = app_con_agente();
        let layout = LayoutRects::default();

        handle_mouse(&mut app, rueda(MouseEventKind::ScrollUp), &layout);

        assert_eq!(app.agentes[0].scroll_offset, 0);
        assert!(app.agentes[0].auto_scroll);
    }

    #[test]
    fn wheel_en_panel_ia_parte_del_scroll_renderizado() {
        let mut app = app_con_agente();
        app.show_ai_panel = true;
        let layout = LayoutRects {
            ai_panel_rect: Some(Rect::new(30, 0, 10, 10)),
            ai_max_scroll: 8,
            ai_rendered_scroll: 8,
            ..LayoutRects::default()
        };
        let mut mouse = rueda(MouseEventKind::ScrollUp);
        mouse.column = 31;

        handle_mouse(&mut app, mouse, &layout);

        // No salta al principio: baja 3 filas desde el final.
        assert_eq!(app.agentes[0].ai_scroll_offset, 5);
        assert!(!app.agentes[0].ai_auto_scroll);
    }

    #[test]
    fn page_up_sin_scroll_no_desactiva_auto_scroll() {
        let mut app = app_con_agente();
        let layout = LayoutRects::default();

        handle_input_key(
            &mut app,
            KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
            &layout,
        );

        assert_eq!(app.agentes[0].scroll_offset, 0);
        assert!(app.agentes[0].auto_scroll);
    }
}
