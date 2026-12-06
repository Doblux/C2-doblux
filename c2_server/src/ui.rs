// src/ui.rs

use crate::agente::NO_CODE_SELECTION;
use crate::app::{App, LayoutRects, StatusKind, VisualCodeBlock};
use crate::markdown::{CodeBlockRange, render_markdown_with_ranges};
use crate::theme::Theme;
use ratatui::buffer::CellWidth;
use ratatui::{prelude::*, widgets::*};
use std::collections::VecDeque;

// ─────────────────────────────────────────────────────────────────────────────
// PUNTO DE ENTRADA
// ─────────────────────────────────────────────────────────────────────────────

pub fn draw(f: &mut Frame, app: &App) -> LayoutRects {
    let mut layout = LayoutRects::default();

    // La barra de estado ocupa una fila al fondo. El resto de la UI conserva
    // sus coordenadas relativas a `main_area`, no a la pantalla completa.
    let main_area = if app.status.is_some() && f.area().height > 1 {
        let areas = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(f.area());
        draw_status_bar(f, app, areas[1]);
        areas[0]
    } else {
        f.area()
    };

    let columnas = if app.show_ai_panel {
        Layout::horizontal([
            Constraint::Percentage(18),
            Constraint::Percentage(52),
            Constraint::Percentage(30),
        ])
        .split(main_area)
    } else {
        Layout::horizontal([Constraint::Percentage(20), Constraint::Percentage(80)])
            .split(main_area)
    };

    draw_agents_panel(f, app, columnas[0]);
    draw_terminal_panel(f, app, columnas[1], &mut layout);

    if app.show_ai_panel {
        draw_ai_panel(f, app, columnas[2], &mut layout);
    }

    if app.renaming {
        draw_rename_popup(f, app);
    }

    layout
}

fn draw_status_bar(f: &mut Frame, app: &App, area: Rect) {
    let Some(status) = &app.status else {
        return;
    };

    let style = match status.kind {
        StatusKind::Info => app.theme.help,
        StatusKind::Warning => app.theme.ai_loading,
        StatusKind::Error => app.theme.error,
    };

    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" {} ", status.text),
            style,
        ))),
        area,
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// PANEL IZQUIERDO: lista de agentes
// ─────────────────────────────────────────────────────────────────────────────

fn draw_agents_panel(f: &mut Frame, app: &App, area: Rect) {
    let theme = &app.theme;
    let max_width = area.width.saturating_sub(4) as usize;

    let items: Vec<ListItem> = app
        .agentes
        .iter()
        .map(|agente| ListItem::new(wrap_text(&agente.nombre, max_width)))
        .collect();

    let lista = List::new(items)
        .block(
            Block::bordered()
                .border_style(theme.border)
                .title(Span::styled(" Agentes ", theme.title)),
        )
        .highlight_style(theme.highlight)
        .highlight_symbol("> ");

    let mut list_state = ListState::default();
    if !app.agentes.is_empty() {
        list_state.select(Some(app.agente_seleccionado));
    }

    f.render_stateful_widget(lista, area, &mut list_state);
}

// ─────────────────────────────────────────────────────────────────────────────
// PANEL CENTRAL: terminal output + input + botón enviar
// ─────────────────────────────────────────────────────────────────────────────

fn draw_terminal_panel(f: &mut Frame, app: &App, area: Rect, layout: &mut LayoutRects) {
    let theme = &app.theme;

    if app.agentes.is_empty() {
        draw_banner(f, app, area);
        return;
    }

    let input_inner_width = area.width.saturating_sub(12).saturating_sub(2).max(1) as usize;

    let input_line_count = app
        .current_agent()
        .map(|a| {
            let (_, count) = build_input_lines(
                &a.terminal_input,
                a.cursor_pos,
                input_inner_width,
                theme,
                false,
            );
            count
        })
        .unwrap_or(1);

    let input_height = (input_line_count as u16 + 2).clamp(3, 10);

    let sub_areas =
        Layout::vertical([Constraint::Min(0), Constraint::Length(input_height)]).split(area);

    let output_area = sub_areas[0];
    let input_area = sub_areas[1];

    layout.output_rect = Some(output_area);

    draw_terminal_output(f, app, output_area, theme, layout);
    draw_input_row(f, app, input_area, input_inner_width, layout, theme);
}

fn draw_banner(f: &mut Frame, app: &App, area: Rect) {
    let theme = &app.theme;
    f.render_widget(
        Paragraph::new(app.current_terminal_output())
            .block(
                Block::bordered()
                    .border_style(theme.border)
                    .title(Span::styled(" Terminal ", theme.title)),
            )
            .style(theme.banner)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn draw_terminal_output(
    f: &mut Frame,
    app: &App,
    area: Rect,
    theme: &Theme,
    layout: &mut LayoutRects,
) {
    let agente = match app.current_agent() {
        Some(a) => a,
        None => {
            layout.terminal_max_scroll = 0;
            layout.terminal_rendered_scroll = 0;
            draw_banner(f, app, area);
            return;
        }
    };

    // El Paragraph no hace wrap horizontal: cada línea lógica ocupa una fila.
    // compute_max_scroll usa el mismo modelo para que el auto-scroll no se pase
    // del final y para que el hit-test de la rueda sea consistente.
    let max_scroll = compute_max_scroll(&agente.terminal_output, area);
    let display_scroll = if agente.auto_scroll {
        max_scroll
    } else {
        agente.scroll_offset.min(max_scroll)
    };

    layout.terminal_max_scroll = max_scroll;
    layout.terminal_rendered_scroll = display_scroll;

    let lines: Vec<Line> = agente
        .terminal_output
        .split('\n')
        .map(|line| {
            let linea_segura = if line.chars().count() > 300 {
                let truncada: String = line.chars().take(300).collect();
                format!("{truncada}... [truncado]")
            } else {
                line.to_string()
            };
            style_output_line(&linea_segura, theme)
        })
        .collect();

    let bottom_title = build_bottom_title(app, theme);

    f.render_widget(
        Paragraph::new(Text::from(lines))
            .block(
                Block::bordered()
                    .border_style(theme.border)
                    .title(Span::styled(" Terminal ", theme.title))
                    .title_bottom(bottom_title),
            )
            .scroll((display_scroll, 0)),
        area,
    );
}

fn draw_input_row(
    f: &mut Frame,
    app: &App,
    area: Rect,
    input_inner_width: usize,
    layout: &mut LayoutRects,
    theme: &Theme,
) {
    let sub_areas = Layout::horizontal([Constraint::Min(10), Constraint::Length(12)]).split(area);

    let input_area = sub_areas[0];
    let button_area = sub_areas[1];

    layout.send_button_rect = Some(button_area);

    let input_widget = if let Some(agente) = app.current_agent() {
        let (lines, _) = build_input_lines(
            &agente.terminal_input,
            agente.cursor_pos,
            input_inner_width,
            theme,
            app.cursor_visible,
        );
        Paragraph::new(Text::from(lines))
    } else {
        Paragraph::new("")
    };

    f.render_widget(
        input_widget.block(
            Block::bordered()
                .border_style(theme.border)
                .title(Span::styled(" Input ", theme.title)),
        ),
        input_area,
    );

    f.render_widget(
        Paragraph::new(Span::styled(" Enviar ", theme.button))
            .block(
                Block::bordered()
                    .border_style(theme.border)
                    .title(Span::styled(" Acción ", theme.title)),
            )
            .alignment(Alignment::Center),
        button_area,
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// PANEL DERECHO: análisis de IA
// ─────────────────────────────────────────────────────────────────────────────

fn draw_ai_panel(f: &mut Frame, app: &App, area: Rect, layout: &mut LayoutRects) {
    let theme = &app.theme;

    let agente = match app.current_agent() {
        Some(a) => a,
        None => {
            layout.ai_panel_rect = None;
            layout.ai_code_layout = Vec::new();
            layout.ai_feedback_offset = 0;
            layout.ai_max_scroll = 0;
            layout.ai_rendered_scroll = 0;
            let bloque = Block::bordered()
                .border_style(theme.border)
                .title(Span::styled(" IA ", theme.title));
            f.render_widget(
                Paragraph::new(" Sin agente seleccionado.")
                    .block(bloque)
                    .style(theme.help)
                    .wrap(Wrap { trim: true }),
                area,
            );
            return;
        }
    };

    layout.ai_panel_rect = Some(area);

    let cargando = agente.ai_loading;
    let (title_style, border_style) = if cargando {
        (theme.ai_loading, theme.ai_loading)
    } else {
        (theme.title, theme.border)
    };

    let titulo_texto = if cargando {
        format!(" IA {} ", spinner_char())
    } else {
        " IA ".to_string()
    };

    let bloque = Block::bordered()
        .border_style(border_style)
        .title(Span::styled(titulo_texto, title_style));

    if cargando {
        layout.ai_code_layout = Vec::new();
        layout.ai_feedback_offset = 0;
        layout.ai_max_scroll = 0;
        layout.ai_rendered_scroll = 0;
        let preview = if agente.ai_response.is_empty() {
            String::new()
        } else {
            format!("\n\n── Análisis anterior ──\n{}", agente.ai_response)
        };
        f.render_widget(
            Paragraph::new(format!(
                "{} Analizando salida del agente...{}",
                spinner_char(),
                preview
            ))
            .block(bloque)
            .style(theme.ai_loading)
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    if agente.ai_response.is_empty() {
        layout.ai_code_layout = Vec::new();
        layout.ai_feedback_offset = 0;
        layout.ai_max_scroll = 0;
        layout.ai_rendered_scroll = 0;
        f.render_widget(
            Paragraph::new(format!(
                " Sin análisis.\n\n Presioná {} → {} para analizar la salida del agente seleccionado.",
                display_key(&app.key_prefix),
                display_key(&app.key_analyze),
            ))
            .block(bloque)
            .style(theme.help)
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    if agente.ai_response.starts_with("[Error IA]") {
        layout.ai_code_layout = Vec::new();
        layout.ai_feedback_offset = 0;
        layout.ai_max_scroll = 0;
        layout.ai_rendered_scroll = 0;
        f.render_widget(
            Paragraph::new(agente.ai_response.clone())
                .block(bloque)
                .style(theme.error)
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    // ── Respuesta normal con markdown renderizado ─────────────────────────

    let selected_block = if agente.ai_code_selection == NO_CODE_SELECTION {
        None
    } else {
        Some(agente.ai_code_selection)
    };

    let (md_text, ranges) = render_markdown_with_ranges(&agente.ai_response, theme, selected_block);

    let inner_width = area.width.saturating_sub(2) as usize;

    // El feedback de clipboard ocupa una o más filas (según el ancho) más una
    // línea en blanco. Hay que contarlas en el máximo; si no, el auto-scroll
    // deja las últimas líneas del markdown fuera de la pantalla.
    let feedback_offset =
        clipboard_feedback_rows(agente.ai_clipboard_feedback.as_deref(), inner_width);
    // El máximo se calcula sobre el contenido completo (feedback + markdown).
    // Sumar el offset al resultado de md por separado era incorrecto cuando el
    // markdown entraba justo en el panel: el auto-scroll bajaba dos filas de
    // más y dejaba la parte superior oculta sin necesidad.
    let max_ai_scroll =
        compute_ai_max_scroll_with_feedback(&md_text, area, inner_width, feedback_offset);
    let display_ai_scroll = if agente.ai_auto_scroll {
        max_ai_scroll
    } else {
        agente.ai_scroll_offset.min(max_ai_scroll)
    };

    // ── Bloques de código (hit-testing) ───────────────────────────────────
    //
    // logical_to_visual produce coordenadas absolutas dentro del contenido
    // markdown (fila 0 = primera línea del md, independiente de scroll y feedback).
    // LayoutRects guarda el scroll realmente aplicado para que events.rs haga
    // el hit-test con las mismas coordenadas que el render.
    let visual_blocks = logical_to_visual(&md_text, &ranges, inner_width);
    layout.ai_code_layout = visual_blocks;
    layout.ai_feedback_offset = feedback_offset;
    layout.ai_max_scroll = max_ai_scroll;
    layout.ai_rendered_scroll = display_ai_scroll;

    // ── Feedback de clipboard ─────────────────────────────────────────────
    //
    // Se muestra arriba, antes del markdown, con el texto (posiblemente
    // envuelto) y una línea en blanco. El Paragraph es uno solo, así que el
    // scroll es global; al bajar, el feedback se oculta.
    let cuerpo = if let Some(ref feedback) = agente.ai_clipboard_feedback {
        let estilo = if feedback.starts_with('✗') {
            theme.error
        } else {
            theme.success
        };
        let mut lineas = vec![
            Line::from(Span::styled(feedback.clone(), estilo)),
            Line::from(""),
        ];
        lineas.extend(md_text.lines.clone());
        Text::from(lineas)
    } else {
        md_text
    };

    f.render_widget(
        Paragraph::new(cuerpo)
            .block(bloque)
            .wrap(Wrap { trim: true })
            .scroll((display_ai_scroll, 0)),
        area,
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// POPUP: renombrar agente
// ─────────────────────────────────────────────────────────────────────────────

fn draw_rename_popup(f: &mut Frame, app: &App) {
    let theme = &app.theme;

    f.render_widget(
        Block::default().style(Style::default().bg(Color::DarkGray)),
        f.area(),
    );

    let nombre_con_cursor = app
        .current_agent()
        .map(|a| format!("{}_", a.nombre))
        .unwrap_or_default();

    let titulo = " Renombrar Agente (Enter: guardar, Esc: cancelar) ";
    let ancho_max = (f.area().width as f32 * 0.8) as u16;
    let ancho_titulo = titulo.len() as u16 + 4;
    let ancho_texto = nombre_con_cursor.len() as u16 + 4;
    let ancho_popup = ancho_texto.max(ancho_titulo).min(ancho_max);

    let ancho_interno = ancho_popup.saturating_sub(2);
    let lineas = if ancho_interno > 0 {
        (nombre_con_cursor.len() as u16).div_ceil(ancho_interno)
    } else {
        1
    };
    let alto_popup = lineas + 2;

    let area = centered_rect_abs(ancho_popup, alto_popup, f.area());
    f.render_widget(Clear, area);

    f.render_widget(
        Paragraph::new(nombre_con_cursor)
            .block(
                Block::bordered()
                    .border_style(theme.border)
                    .title(Span::styled(titulo, theme.title))
                    .style(Style::default().bg(Color::Rgb(10, 12, 20))),
            )
            .style(theme.input_text)
            .alignment(Alignment::Left)
            .wrap(Wrap { trim: false }),
        area,
    );
}

// ─────────────────────────────────────────────────────────────────────────────
// SCROLL
// ─────────────────────────────────────────────────────────────────────────────

/// Scroll máximo para el panel de terminal.
///
/// El render no usa `Wrap`: cada línea lógica del buffer ocupa exactamente una
/// fila visual (las líneas largas se truncan al ancho del panel). Por eso el
/// máximo se calcula contando líneas lógicas, no dividiendo por el ancho.
pub(crate) fn compute_max_scroll(text: &str, rect: Rect) -> u16 {
    let inner_height = rect.height.saturating_sub(2);
    let total_lines = text.split('\n').count();
    let total_lines = u16::try_from(total_lines).unwrap_or(u16::MAX / 2);

    total_lines.saturating_sub(inner_height)
}

/// Scroll máximo para el panel IA (con `Wrap { trim: true }`).
///
/// Recibe el `Text` ya renderizado (tras `render_markdown_with_ranges`) y el
/// Rect del panel completo (con bordes). Tiene en cuenta el wrap real de cada
/// línea lógica usando el mismo `visual_height` que `logical_to_visual`.
///
/// `extra_lines` suma filas fijas al principio del contenido, como las que
/// ocupa el feedback de clipboard.
pub(crate) fn compute_ai_max_scroll_with_feedback(
    text: &Text,
    rect: Rect,
    inner_width: usize,
    extra_lines: u16,
) -> u16 {
    let inner_height = rect.height.saturating_sub(2);

    if inner_width == 0 || inner_height == 0 {
        return 0;
    }

    total_ai_visual_lines(text, inner_width)
        .saturating_add(extra_lines)
        .saturating_sub(inner_height)
}

/// Filas visuales que ocupa el texto markdown tras el wrap.
pub(crate) fn total_ai_visual_lines(text: &Text, inner_width: usize) -> u16 {
    text.lines
        .iter()
        .map(|linea| visual_height(linea, inner_width))
        .fold(0u16, |acc, h| acc.saturating_add(h))
}

// ─────────────────────────────────────────────────────────────────────────────
// LAYOUT DE BLOQUES DE CÓDIGO (hit-testing en el panel IA)
// ─────────────────────────────────────────────────────────────────────────────

/// Calcula cuántas filas visuales ocupa una línea lógica tras el wrap.
///
/// Replica el conteo de `WordWrapper` de ratatui con `trim: true`: usa el
/// ancho de celda de cada grapheme, descarta los espacios iniciales y corta
/// por palabras (partiendo las palabras más largas que el ancho).
fn visual_height(line: &Line, width: usize) -> u16 {
    if width == 0 {
        return 1;
    }

    let mut rows: u16 = 0;
    let mut line_width = 0usize;
    let mut line_has_content = false;
    let mut word_width = 0usize;
    let mut word_has_content = false;
    let mut whitespace_width = 0usize;
    let mut pending_whitespace: VecDeque<usize> = VecDeque::new();
    let mut non_whitespace_previous = false;

    for grapheme in line.styled_graphemes(Style::default()) {
        let is_whitespace = grapheme.is_whitespace();
        let symbol_width = usize::from(grapheme.symbol.cell_width());

        if symbol_width > width {
            continue;
        }

        let word_found = non_whitespace_previous && is_whitespace;
        let trimmed_overflow = !line_has_content && word_width + symbol_width > width;
        let whitespace_overflow = !line_has_content && whitespace_width + symbol_width > width;

        if word_found || trimmed_overflow || whitespace_overflow {
            if line_has_content {
                line_width += whitespace_width;
            }
            if word_has_content {
                line_width += word_width;
                line_has_content = true;
            }
            whitespace_width = 0;
            pending_whitespace.clear();
            word_width = 0;
            word_has_content = false;
        }

        let line_full = line_width >= width;
        let pending_word_overflow =
            symbol_width > 0 && line_width + whitespace_width + word_width >= width;

        if line_full || pending_word_overflow {
            let mut remaining_width = width.saturating_sub(line_width);
            rows = rows.saturating_add(1);
            line_width = 0;
            line_has_content = false;

            while let Some(&ws_width) = pending_whitespace.front() {
                if ws_width > remaining_width {
                    break;
                }
                whitespace_width -= ws_width;
                remaining_width -= ws_width;
                pending_whitespace.pop_front();
            }

            if is_whitespace && pending_whitespace.is_empty() {
                continue;
            }
        }

        if is_whitespace {
            whitespace_width += symbol_width;
            pending_whitespace.push_back(symbol_width);
        } else {
            word_width += symbol_width;
            word_has_content = true;
        }

        non_whitespace_previous = !is_whitespace;
    }

    if line_has_content || word_has_content || !pending_whitespace.is_empty() {
        rows = rows.saturating_add(1);
    }
    if rows == 0 { 1 } else { rows }
}

/// Filas que ocupa el feedback de clipboard al principio del panel IA,
/// incluyendo la línea en blanco que lo separa del markdown.
fn clipboard_feedback_rows(feedback: Option<&str>, inner_width: usize) -> u16 {
    match feedback {
        None => 0,
        Some(_) if inner_width == 0 => 0,
        Some(texto) => visual_height(&Line::from(texto), inner_width).saturating_add(1),
    }
}

/// Convierte rangos lógicos (antes del wrap) en rangos visuales (después del wrap).
///
/// Las coordenadas resultantes son **absolutas dentro del contenido markdown**:
/// fila 0 es la primera línea visual del markdown, independientemente del
/// scroll y del feedback de clipboard. `LayoutRects::hit_test_code_block`
/// compensa ambos valores al hacer el hit-test.
fn logical_to_visual(
    text: &Text,
    ranges: &[CodeBlockRange],
    inner_width: usize,
) -> Vec<VisualCodeBlock> {
    let mut visual_starts: Vec<u16> = Vec::with_capacity(text.lines.len() + 1);
    let mut acumulado: u16 = 0;

    for linea in &text.lines {
        visual_starts.push(acumulado);
        acumulado = acumulado.saturating_add(visual_height(linea, inner_width));
    }
    visual_starts.push(acumulado); // centinela final

    ranges
        .iter()
        .filter_map(|rango| {
            if rango.start_line >= visual_starts.len() - 1 {
                return None;
            }
            let start = visual_starts[rango.start_line];
            let end = visual_starts
                .get(rango.end_line)
                .copied()
                .unwrap_or(acumulado);
            Some(VisualCodeBlock {
                index: rango.index,
                start_row: start,
                end_row: end,
            })
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// SPINNER
// ─────────────────────────────────────────────────────────────────────────────

fn spinner_char() -> &'static str {
    const FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as usize;
    FRAMES[(ms / 120) % FRAMES.len()]
}

// ─────────────────────────────────────────────────────────────────────────────
// FUNCIONES AUXILIARES
// ─────────────────────────────────────────────────────────────────────────────

fn build_bottom_title<'a>(app: &App, theme: &Theme) -> Line<'a> {
    let mut line = build_prefix_hint(app, theme);

    if app.current_agent().is_some_and(|a| a.waiting_output) {
        line.spans.insert(
            0,
            Span::styled(
                format!(" {} Esperando output ", spinner_char()),
                theme.ai_loading,
            ),
        );
    }

    line
}

fn build_prefix_hint<'a>(app: &App, theme: &Theme) -> Line<'a> {
    if !app.ctrl_b_prefix {
        return Line::from("");
    }

    let prev = display_key(&app.key_select_prev);
    let next = display_key(&app.key_select_next);
    let rename = display_key(&app.key_rename);
    let analyze = display_key(&app.key_analyze);
    let toggle = display_key(&app.key_toggle_ai);
    let theme_key = display_key(&app.key_theme);
    let prefix = display_key(&app.key_prefix);

    Line::from(vec![
        Span::styled(format!(" {prefix}: "), theme.help_key),
        Span::styled(format!("{prev}/{next}"), theme.help_key),
        Span::styled(" Agente | ", theme.help),
        Span::styled(rename, theme.help_key),
        Span::styled(" Renombrar | ", theme.help),
        Span::styled(analyze, theme.help_key),
        Span::styled(" Analizar | ", theme.help),
        Span::styled(toggle, theme.help_key),
        Span::styled(" IA | ", theme.help),
        Span::styled(theme_key, theme.help_key),
        Span::styled(format!(" Tema ({}) ", theme.name), theme.help),
    ])
}

fn centered_rect_abs(width: u16, height: u16, r: Rect) -> Rect {
    let safe_w = width.min(r.width.saturating_sub(2)).max(12);
    let safe_h = height.min(r.height.saturating_sub(2)).max(3);

    let vertical = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(safe_h),
        Constraint::Fill(1),
    ])
    .split(r);

    Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(safe_w),
        Constraint::Fill(1),
    ])
    .split(vertical[1])[1]
}

fn wrap_text(text: &str, width: usize) -> String {
    if width == 0 {
        return text.to_string();
    }
    let mut result = String::with_capacity(text.len() + text.len() / width);
    for (i, c) in text.chars().enumerate() {
        if i > 0 && i % width == 0 {
            result.push('\n');
        }
        result.push(c);
    }
    result
}

fn display_key(s: &str) -> String {
    let normalizado = s.trim().to_lowercase();
    match normalizado.as_str() {
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        "esc" | "escape" => "Esc".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "tab" => "Tab".to_string(),
        "space" => "Space".to_string(),
        combo if combo.contains('+') => combo
            .split('+')
            .map(|parte| {
                let p = parte.trim();
                match p {
                    "ctrl" | "control" => "Ctrl".to_string(),
                    "alt" => "Alt".to_string(),
                    "shift" => "Shift".to_string(),
                    c if c.len() == 1 => c.to_uppercase(),
                    _ => p.to_string(),
                }
            })
            .collect::<Vec<_>>()
            .join("+"),
        una_tecla if una_tecla.chars().count() == 1 => una_tecla.to_uppercase(),
        otra => otra.to_string(),
    }
}

fn build_input_lines(
    text: &str,
    cursor_pos: usize,
    inner_width: usize,
    theme: &Theme,
    show_cursor: bool,
) -> (Vec<Line<'static>>, usize) {
    let inner_width = inner_width.max(3);
    let continuation_width = inner_width.saturating_sub(2);

    let mut lines: Vec<Line> = Vec::new();
    let mut spans: Vec<Span> = Vec::new();
    let mut columnas_usadas = 0usize;
    let mut es_continuacion = false;
    let mut cursor_dibujado = false;

    for (byte_i, c) in text.char_indices() {
        if c == '\n' {
            if byte_i == cursor_pos && show_cursor && !cursor_dibujado {
                spans.push(Span::styled(" ", theme.cursor));
                cursor_dibujado = true;
            }
            lines.push(Line::from(std::mem::take(&mut spans)));
            columnas_usadas = 0;
            es_continuacion = false;
            continue;
        }

        let capacidad_actual = if es_continuacion {
            continuation_width
        } else {
            inner_width
        };

        if columnas_usadas >= capacidad_actual {
            lines.push(Line::from(std::mem::take(&mut spans)));
            columnas_usadas = 0;
            es_continuacion = true;
            spans.push(Span::styled("↪ ", theme.help));
        }

        let es_cursor = byte_i == cursor_pos && show_cursor;
        if es_cursor {
            spans.push(Span::styled(c.to_string(), theme.cursor));
            cursor_dibujado = true;
        } else {
            spans.push(Span::styled(c.to_string(), theme.input_text));
        }
        columnas_usadas += 1;
    }

    if show_cursor && !cursor_dibujado {
        let capacidad_actual = if es_continuacion {
            continuation_width
        } else {
            inner_width
        };
        if columnas_usadas >= capacidad_actual {
            lines.push(Line::from(std::mem::take(&mut spans)));
            spans.push(Span::styled("↪ ", theme.help));
        }
        spans.push(Span::styled("█", theme.highlight_symbol));
    }

    if !spans.is_empty() || lines.is_empty() {
        lines.push(Line::from(spans));
    }

    let total_lineas = lines.len();
    (lines, total_lineas)
}

/// Estiliza una línea completa del output de terminal.
fn style_output_line(line: &str, theme: &Theme) -> Line<'static> {
    if line.starts_with("[>]") {
        return Line::from(Span::styled(line.to_string(), theme.title));
    }

    if line.contains("Conexión establecida") || line.contains("[FIN BINARIO]") {
        return Line::from(Span::styled(line.to_string(), theme.success));
    }

    if line.contains("<BINARY>") {
        return Line::from(Span::styled(line.to_string(), theme.ai_loading));
    }

    if line.starts_with("[+]") {
        return Line::from(Span::styled(line.to_string(), theme.success));
    }
    if line.starts_with("[-]") || line.starts_with("[!]") {
        return Line::from(Span::styled(line.to_string(), theme.error));
    }
    if line.starts_with("[?]") {
        return Line::from(Span::styled(line.to_string(), theme.help_key));
    }

    let lower = line.to_lowercase();
    let parece_error = lower.contains("error")
        || lower.contains("permission denied")
        || lower.contains("no such file")
        || lower.contains("command not found")
        || lower.contains("failed")
        || lower.contains("timed out")
        || lower.contains("timeout");

    if parece_error {
        return Line::from(Span::styled(line.to_string(), theme.error));
    }

    if line.starts_with("[*]") {
        return Line::from(Span::styled(line.to_string(), theme.help));
    }

    let recortada = line.trim();
    let es_ruta_sola = !recortada.is_empty()
        && !recortada.contains(' ')
        && (recortada.starts_with('/') || recortada.starts_with("./"));

    if es_ruta_sola {
        let es_binario_privilegiado = recortada.starts_with("/usr/bin/")
            || recortada.starts_with("/usr/sbin/")
            || recortada.starts_with("/bin/")
            || recortada.starts_with("/sbin/");

        let estilo = if es_binario_privilegiado {
            theme.error
        } else {
            theme.success
        };
        return Line::from(Span::styled(line.to_string(), estilo));
    }

    let tokens = tokenize_line(line);
    let primer_token = tokens.first().map(|t| t.trim()).unwrap_or("");

    let es_ls_lah = primer_token.len() >= 10
        && (primer_token.starts_with('d')
            || primer_token.starts_with('-')
            || primer_token.starts_with('l'))
        && primer_token
            .chars()
            .skip(1)
            .all(|c| c.is_ascii_alphabetic() || c == '-');

    if es_ls_lah {
        return style_ls_line(line, &tokens, primer_token, theme);
    }

    style_generic_line(&tokens, theme)
}

fn tokenize_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut inicio = 0;

    for (i, c) in line.char_indices() {
        if c == ' ' {
            tokens.push(line[inicio..=i].to_string());
            inicio = i + 1;
        }
    }
    if inicio < line.len() {
        tokens.push(line[inicio..].to_string());
    }
    tokens
}

fn style_ls_line(
    _line: &str,
    tokens: &[String],
    primer_token: &str,
    theme: &Theme,
) -> Line<'static> {
    let chars: Vec<char> = primer_token.chars().collect();
    let es_dir = chars[0] == 'd';
    let es_link = chars[0] == 'l';
    let tiene_suid = matches!(chars.get(3), Some('s' | 'S'));
    let tiene_sgid = matches!(chars.get(6), Some('s' | 'S'));
    let tiene_x = primer_token.contains('x');

    let estilo_nombre = if es_dir {
        theme.title
    } else if es_link {
        theme.help_key
    } else if tiene_suid || tiene_sgid {
        theme.error
    } else if tiene_x {
        theme.success
    } else {
        theme.output_text
    };

    let total = tokens.len();
    let mut spans = Vec::new();

    for (i, token) in tokens.iter().enumerate() {
        let palabra = token.trim();

        if palabra.is_empty() {
            spans.push(Span::styled(token.clone(), theme.output_text));
            continue;
        }

        let estilo = if i == 0 {
            if es_dir {
                theme.title
            } else if tiene_suid || tiene_sgid {
                theme.error
            } else if tiene_x {
                theme.success
            } else {
                theme.help
            }
        } else if palabra == "." || palabra == ".." {
            theme.title
        } else if palabra == "->" {
            theme.help
        } else if i == total - 1 && !es_link {
            estilo_nombre
        } else if es_link && i == total - 1 {
            theme.help_key
        } else if palabra.ends_with('/') {
            theme.title
        } else if palabra.ends_with('*') {
            theme.success
        } else if palabra.ends_with('@') {
            theme.help_key
        } else {
            theme.output_text
        };

        spans.push(Span::styled(token.clone(), estilo));
    }

    Line::from(spans)
}

fn style_generic_line(tokens: &[String], theme: &Theme) -> Line<'static> {
    if tokens.is_empty() {
        return Line::default();
    }

    let spans: Vec<Span> = tokens
        .iter()
        .map(|token| {
            let palabra = token.trim();
            let estilo = if palabra.is_empty() {
                theme.output_text
            } else if palabra == "." || palabra == ".." || palabra.ends_with('/') {
                theme.title
            } else if palabra.ends_with('*') {
                theme.success
            } else if palabra.ends_with('@') {
                theme.help_key
            } else {
                theme.output_text
            };
            Span::styled(token.clone(), estilo)
        })
        .collect();

    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::text::Text;

    #[test]
    fn indicador_esperando_output_solo_para_el_agente_seleccionado() {
        use crate::app::App;
        use crate::conn::ConnId;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        fn pantalla(terminal: &Terminal<TestBackend>) -> String {
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect()
        }

        let mut app = App::new(0);
        let (tx1, _rx1) = tokio::sync::mpsc::channel(1);
        let (tx2, _rx2) = tokio::sync::mpsc::channel(1);
        app.add_agent(ConnId::test(1), "127.0.0.1:1".parse().unwrap(), tx1);
        app.add_agent(ConnId::test(2), "127.0.0.1:2".parse().unwrap(), tx2);
        app.agentes[0].waiting_output = true;

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let dibujar = |app: &App, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|f| {
                    draw(f, app);
                })
                .unwrap();
        };

        dibujar(&app, &mut terminal);
        assert!(pantalla(&terminal).contains("Esperando output"));

        // Otro agente seleccionado: el indicador del primero no se filtra.
        app.agente_seleccionado = 1;
        dibujar(&app, &mut terminal);
        assert!(!pantalla(&terminal).contains("Esperando output"));

        // Al volver al agente que sigue esperando, el indicador reaparece.
        app.agente_seleccionado = 0;
        dibujar(&app, &mut terminal);
        assert!(pantalla(&terminal).contains("Esperando output"));

        app.agentes[0].waiting_output = false;
        dibujar(&app, &mut terminal);
        assert!(!pantalla(&terminal).contains("Esperando output"));
    }

    #[test]
    fn terminal_scroll_cuenta_lineas_logicas_sin_wrap() {
        // inner_height = 4 - 2 = 2.
        let rect = Rect::new(0, 0, 10, 4);
        assert_eq!(compute_max_scroll("a\nb", rect), 0);
        assert_eq!(compute_max_scroll("a\nb\nc", rect), 1);

        // Una línea larga sigue ocupando una sola fila porque el render no
        // hace wrap horizontal.
        assert_eq!(compute_max_scroll("0123456789abcdef\nb", rect), 0);
    }

    #[test]
    fn ai_scroll_cuenta_filas_visuales() {
        let text = Text::from("uno\ndos\ntres");
        // inner_height = 4 - 2 = 2; total visual = 3.
        assert_eq!(
            compute_ai_max_scroll_with_feedback(&text, Rect::new(0, 0, 22, 4), 20, 0),
            1
        );

        let largo = Text::from("0123456789");
        // width 5 => 2 filas; inner_height = 3 - 2 = 1.
        assert_eq!(
            compute_ai_max_scroll_with_feedback(&largo, Rect::new(0, 0, 7, 3), 5, 0),
            1
        );
    }

    #[test]
    fn feedback_de_clipboard_cuenta_filas_visuales() {
        assert_eq!(clipboard_feedback_rows(None, 20), 0);
        assert_eq!(clipboard_feedback_rows(Some("ok"), 20), 2);
        // 10 caracteres en ancho 5 => 2 filas + línea en blanco.
        assert_eq!(clipboard_feedback_rows(Some("0123456789"), 5), 3);
    }

    #[test]
    fn ai_scroll_suma_feedback_sin_pasarse_del_contenido() {
        let text = Text::from("uno\ndos\ntres");

        // 3 filas de markdown + 2 de feedback = 5; inner_height = 10 - 2 = 8.
        // Todo entra: no hay scroll posible.
        let rect = Rect::new(0, 0, 22, 10);
        assert_eq!(compute_ai_max_scroll_with_feedback(&text, rect, 20, 2), 0);

        // inner_height = 4 - 2 = 2; 5 - 2 = 3.
        let rect = Rect::new(0, 0, 22, 4);
        assert_eq!(compute_ai_max_scroll_with_feedback(&text, rect, 20, 2), 3);
    }

    /// Renderiza una línea seguida de un centinela y devuelve la fila en la
    /// que cae el centinela, es decir, las filas que ocupó la línea.
    fn rendered_visual_height(linea: &str, width: u16) -> u16 {
        const HEIGHT: u16 = 64;
        let text = Text::from(vec![Line::from(linea), Line::from("ZZ")]);
        let backend = ratatui::backend::TestBackend::new(width, HEIGHT);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();

        terminal
            .draw(|frame| {
                frame.render_widget(
                    Paragraph::new(text).wrap(Wrap { trim: true }),
                    Rect::new(0, 0, width, HEIGHT),
                );
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        (0..HEIGHT)
            .find(|&y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .contains("ZZ")
            })
            .expect("el centinela debe quedar visible")
    }

    #[test]
    fn visual_height_coincide_con_el_wrap_de_ratatui() {
        let casos = [
            ("", 10),
            ("    abcdefg", 10),
            ("中文中文中文", 10),
            ("aaaa bbbbbbbbbbb", 10),
            ("  │ code line", 10),
            ("1234567890", 10),
            ("12345678901", 10),
            ("a b c d e f", 5),
            ("  con   espacios   internos  ", 8),
            ("┌──────────", 5),
        ];

        for (linea, ancho) in casos {
            let calculado = visual_height(&Line::from(linea), ancho as usize);
            let renderizado = rendered_visual_height(linea, ancho);
            assert_eq!(
                calculado, renderizado,
                "filas distintas para {linea:?} con ancho {ancho}"
            );
        }

        // Casos que el cálculo viejo resolvía mal.
        assert_eq!(visual_height(&Line::from("中文中文中文"), 10), 2);
        assert_eq!(visual_height(&Line::from("aaaa bbbbbbbbbbb"), 10), 3);
        assert_eq!(visual_height(&Line::from("  │ code line"), 10), 2);
    }
}
