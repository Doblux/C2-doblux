// src/ui.rs

use crate::agente::NO_CODE_SELECTION;
use crate::app::{App, LayoutRects, StatusKind, VisualCodeBlock};
use crate::markdown::{CodeBlockRange, render_markdown_with_ranges};
use crate::theme::Theme;
use ratatui::{prelude::*, widgets::*};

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

    draw_terminal_output(f, app, output_area, theme);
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

fn draw_terminal_output(f: &mut Frame, app: &App, area: Rect, theme: &Theme) {
    let agente = match app.current_agent() {
        Some(a) => a,
        None => {
            draw_banner(f, app, area);
            return;
        }
    };

    let display_scroll = if agente.auto_scroll {
        compute_max_scroll(&agente.terminal_output, area)
    } else {
        agente.scroll_offset
    };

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

    let bottom_title = build_prefix_hint(app, theme);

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

    // Calculamos el scroll: ai_auto_scroll sigue el final del contenido.
    // El contenido que entra en el Paragraph es: [feedback_lines] + md_text.
    // Para el cálculo de max_scroll usamos solo md_text porque el feedback
    // siempre está fijo al principio (encima del markdown); el scroll desplaza
    // únicamente el bloque markdown.
    let max_ai_scroll = compute_ai_max_scroll(&md_text, area, inner_width);
    let display_ai_scroll = if agente.ai_auto_scroll {
        max_ai_scroll
    } else {
        agente.ai_scroll_offset.min(max_ai_scroll)
    };

    // ── Bloques de código (hit-testing) ───────────────────────────────────
    //
    // logical_to_visual produce coordenadas absolutas dentro del contenido
    // markdown (fila 0 = primera línea del md, independiente de scroll y feedback).
    // hit_test_code_block compensará scroll y feedback en events.rs usando los
    // valores que guardamos en LayoutRects.
    let visual_blocks = logical_to_visual(&md_text, &ranges, inner_width);
    layout.ai_code_layout = visual_blocks;

    // ── Feedback de clipboard ─────────────────────────────────────────────
    //
    // Si hay feedback lo mostramos arriba, antes del markdown, con 2 filas
    // (texto + línea en blanco). Registramos el offset en LayoutRects para
    // que hit_test_code_block lo compense correctamente.
    let (cuerpo, feedback_offset) = if let Some(ref feedback) = agente.ai_clipboard_feedback {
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
        (Text::from(lineas), 2u16)
    } else {
        (md_text, 0u16)
    };

    layout.ai_feedback_offset = feedback_offset;

    // El Paragraph aplica scroll solo sobre el cuerpo completo (feedback + md).
    // Para que el feedback quede fijo y el scroll afecte solo al md tendríamos
    // que separar en dos Paragraphs; eso complica mucho el layout sin ganancia
    // práctica (el feedback desaparece al próximo análisis). La solución simple:
    // compensamos el scroll para que el feedback nunca salga de pantalla,
    // aplicando el display_ai_scroll únicamente al bloque md dentro del Paragraph.
    //
    // Como el Paragraph es uno solo, aplicamos el scroll global:
    //   scroll_total = display_ai_scroll
    // El feedback va en las primeras `feedback_offset` filas visuales.
    // Con scroll > 0, esas filas se ocultan. Para mantener el feedback visible
    // lo reproducimos siempre SIN aplicar scroll: lo colocamos ANTES del md
    // y aplicamos scroll = display_ai_scroll al párrafo entero. Cuando el
    // usuario scrollea hacia abajo, el feedback desaparece —esto es el
    // comportamiento esperado en un panel con scroll propio.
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
        (nombre_con_cursor.len() as u16 + ancho_interno - 1) / ancho_interno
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

/// Scroll máximo para el panel de terminal (sin wrap).
pub(crate) fn compute_max_scroll(text: &str, rect: Rect) -> u16 {
    let inner_width = rect.width.saturating_sub(2) as usize;
    let inner_height = rect.height.saturating_sub(2);

    if inner_width == 0 {
        return 0;
    }

    let total_lines: u16 = text
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                1u16
            } else {
                let n = line.chars().count();
                u16::try_from((n + inner_width - 1) / inner_width).unwrap_or(u16::MAX / 2)
            }
        })
        .fold(0u16, |acc, l| acc.saturating_add(l));

    total_lines.saturating_sub(inner_height)
}

/// Scroll máximo para el panel IA (con Wrap { trim: true }).
///
/// Recibe el `Text` ya renderizado (tras `render_markdown_with_ranges`) y el
/// Rect del panel completo (con bordes). Tiene en cuenta el wrap real de cada
/// línea lógica usando el mismo `visual_height` que `logical_to_visual`.
///
/// No incluye el feedback de clipboard porque events.rs lo tiene en cuenta
/// por separado a través de `ai_feedback_offset`.
pub(crate) fn compute_ai_max_scroll(text: &Text, rect: Rect, inner_width: usize) -> u16 {
    let inner_height = rect.height.saturating_sub(2);

    if inner_width == 0 || inner_height == 0 {
        return 0;
    }

    let total_visual: u16 = text
        .lines
        .iter()
        .map(|linea| {
            let contenido: String = linea.spans.iter().map(|s| s.content.as_ref()).collect();
            visual_height(&contenido, inner_width)
        })
        .fold(0u16, |acc, h| acc.saturating_add(h));

    total_visual.saturating_sub(inner_height)
}

// ─────────────────────────────────────────────────────────────────────────────
// LAYOUT DE BLOQUES DE CÓDIGO (hit-testing en el panel IA)
// ─────────────────────────────────────────────────────────────────────────────

/// Calcula cuántas filas visuales ocupa una línea lógica tras el wrap.
fn visual_height(line: &str, width: usize) -> u16 {
    if width == 0 {
        return 1;
    }
    let len = line.chars().count();
    if len == 0 {
        return 1;
    }
    ((len + width - 1) / width) as u16
}

/// Convierte rangos lógicos (antes del wrap) en rangos visuales (después del wrap).
///
/// Las coordenadas resultantes son **absolutas dentro del contenido markdown**:
/// fila 0 es la primera línea visual del markdown, independientemente del
/// scroll y del feedback de clipboard. events.rs compensará ambos valores al
/// hacer el hit-test.
fn logical_to_visual(
    text: &Text,
    ranges: &[CodeBlockRange],
    inner_width: usize,
) -> Vec<VisualCodeBlock> {
    let mut visual_starts: Vec<u16> = Vec::with_capacity(text.lines.len() + 1);
    let mut acumulado: u16 = 0;

    for linea in &text.lines {
        visual_starts.push(acumulado);
        let contenido: String = linea.spans.iter().map(|s| s.content.as_ref()).collect();
        acumulado = acumulado.saturating_add(visual_height(&contenido, inner_width));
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
