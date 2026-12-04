use crate::agente::NO_CODE_SELECTION;
use crate::app::{App, VisualCodeBlock};
use crate::markdown::{render_markdown_with_ranges, CodeBlockRange};
use crate::theme::Theme;
use ratatui::{prelude::*, widgets::*};

// ─────────────────────────────────────────────────────────────────────────────
// SCROLL HELPERS
// ─────────────────────────────────────────────────────────────────────────────

/// Calcula el offset de scroll máximo (en filas) para un Paragraph renderizado
/// con `Wrap { trim: false }`, dado el texto completo y el Rect del bloque
/// (que incluye bordes de 1 celda por lado).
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
                u16::try_from((n + inner_width - 1) / inner_width)
                    .unwrap_or(u16::MAX / 2)
            }
        })
        .fold(0u16, |acc, l| acc.saturating_add(l));
    total_lines.saturating_sub(inner_height)
}

// ─────────────────────────────────────────────────────────────────────────────
// AI CODE BLOCK LAYOUT HELPERS
// ─────────────────────────────────────────────────────────────────────────────

/// Calcula cuántas filas visuales ocupa una línea lógica con el mismo
/// algoritmo que ratatui usa para Wrap { trim: true }.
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
fn logical_to_visual(
    text: &Text,
    ranges: &[CodeBlockRange],
    inner_width: usize,
) -> Vec<VisualCodeBlock> {
    // Pre-calculamos la fila visual de inicio de cada línea lógica
    let mut visual_starts = Vec::with_capacity(text.lines.len() + 1);
    let mut acc: u16 = 0;
    for line in &text.lines {
        visual_starts.push(acc);
        // Concatenamos el contenido de los spans para medir longitud
        let content: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        acc = acc.saturating_add(visual_height(&content, inner_width));
    }
    visual_starts.push(acc); // end sentinel

    ranges
        .iter()
        .filter_map(|r| {
            if r.start_line >= visual_starts.len() - 1 {
                return None;
            }
            let start = visual_starts[r.start_line];
            let end = visual_starts.get(r.end_line).copied().unwrap_or(acc);
            Some(VisualCodeBlock {
                index: r.index,
                start_row: start,
                end_row: end,
            })
        })
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// SPINNER (animación de carga de la IA)
// ─────────────────────────────────────────────────────────────────────────────

/// Devuelve el frame de spinner correspondiente al instante actual.
fn spinner_char() -> &'static str {
    const FRAMES: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as usize;
    FRAMES[(ms / 120) % FRAMES.len()]
}

// ─────────────────────────────────────────────────────────────────────────────
// DRAW
// ─────────────────────────────────────────────────────────────────────────────

/// Punto de entrada del render.
pub fn draw(f: &mut Frame, app: &App) {
    let theme = &app.theme;
    app.send_button_rect.set(None);
    app.ai_panel_rect.set(None);
    app.ai_code_layout.set(Vec::new());

    // ── Layout principal ──────────────────────────────────────────────────────
    let chunks = if app.show_ai_panel {
        Layout::horizontal([
            Constraint::Percentage(18),
            Constraint::Percentage(52),
            Constraint::Percentage(30),
        ])
        .split(f.area())
    } else {
        Layout::horizontal([Constraint::Percentage(20), Constraint::Percentage(80)])
            .split(f.area())
    };

    // ── PANEL IZQUIERDO: lista de agentes ─────────────────────────────────────
    let max_width = chunks[0].width.saturating_sub(4) as usize;

    let items: Vec<ListItem> = app
        .agentes
        .iter()
        .map(|agente| ListItem::new(wrap_text(&agente.nombre, max_width)))
        .collect();

    let agentes_list = List::new(items)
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
    f.render_stateful_widget(agentes_list, chunks[0], &mut list_state);

    // ── PANEL CENTRAL ─────────────────────────────────────────────────────────
    if app.agentes.is_empty() {
        // Sin agentes: banner de bienvenida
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
            chunks[1],
        );
    } else {
        // ── Ancho interior del input (para calcular el wrap manual) ───────────
        let input_inner_width = chunks[1]
            .width
            .saturating_sub(12)
            .saturating_sub(2)
            .max(1) as usize;

        // ── Altura dinámica del input (basada en líneas VISUALES) ─────────────
        let (_, input_lines_count) = app
            .current_agent()
            .map(|a| {
                build_input_lines(
                    &a.terminal_input,
                    a.cursor_pos,
                    input_inner_width,
                    theme,
                    false,
                )
            })
            .unwrap_or((vec![], 1));

        let input_height = (input_lines_count as u16 + 2).clamp(3, 10);

        let center_chunks =
            Layout::vertical([Constraint::Min(0), Constraint::Length(input_height)])
                .split(chunks[1]);

        app.output_rect.set(Some(center_chunks[0]));

        // ── Hint Ctrl+B en la barra inferior del bloque terminal ──────────────
        let bottom_title = if app.ctrl_b_prefix {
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
        } else {
            Line::from("")
        };

        // ── Terminal output ───────────────────────────────────────────────────
        let terminal_widget = if let Some(agente) = app.current_agent() {
            let display_scroll = if agente.auto_scroll {
                compute_max_scroll(&agente.terminal_output, center_chunks[0])
            } else {
                agente.scroll_offset
            };

            let lines: Vec<Line> = agente
                .terminal_output
                .split('\n')
                .map(|line| {
                    // Truncamos a 300 caracteres. Es más que suficiente para ver
                    // cualquier cosa en la terminal. Evita el cálculo de wrap.
                    let safe_line = if line.chars().count() > 300 {
                        let mut s: String = line.chars().take(300).collect();
                        s.push_str("... [truncado]");
                        s
                    } else {
                        line.to_string()
                    };
                    style_output_line(&safe_line, theme)
                })
                .collect();

            Paragraph::new(Text::from(lines))
                .block(
                    Block::bordered()
                        .border_style(theme.border)
                        .title(Span::styled(" Terminal ", theme.title))
                        .title_bottom(bottom_title),
                )
                // ¡QUITAMOS EL WRAP! Ratatui dibuja la línea y si se pasa, la corta.
                // Sin esto, la CPU se quema calculando los puntos de corte.
                .scroll((display_scroll, 0))
        } else {
            Paragraph::new(app.current_terminal_output())
                .block(
                    Block::bordered()
                        .border_style(theme.border)
                        .title(Span::styled(" Terminal ", theme.title)),
                )
                .style(theme.banner)
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: false })
        };
        f.render_widget(terminal_widget, center_chunks[0]);

        // ── Sub-layout inferior: input + botón ────────────────────────────────
        let input_and_button =
            Layout::horizontal([Constraint::Min(10), Constraint::Length(12)])
                .split(center_chunks[1]);

        app.send_button_rect.set(Some(input_and_button[1]));

        // ── Widget de input con cursor inline ─────────────────────────────────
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
            input_and_button[0],
        );

        // ── Botón Enviar ──────────────────────────────────────────────────────
        f.render_widget(
            Paragraph::new(Span::styled(" Enviar ", theme.button))
                .block(
                    Block::bordered()
                        .border_style(theme.border)
                        .title(Span::styled(" Acción ", theme.title)),
                )
                .alignment(Alignment::Center),
            input_and_button[1],
        );
    }

    // ── PANEL DERECHO: IA ─────────────────────────────────────────────────────
    if app.show_ai_panel {
        let ai_area = chunks[2];
        app.ai_panel_rect.set(Some(ai_area));

        let ai_loading = app.current_agent().map(|a| a.ai_loading).unwrap_or(false);

        let (title_style, border_style) = if ai_loading {
            (theme.ai_loading, theme.ai_loading)
        } else {
            (theme.title, theme.border)
        };

        let ai_title = if ai_loading {
            format!(" IA {} ", spinner_char())
        } else {
            " IA ".to_string()
        };

        let ai_block = Block::bordered()
            .border_style(border_style)
            .title(Span::styled(ai_title, title_style));

        let ai_widget = if let Some(agente) = app.current_agent() {
            if agente.ai_loading {
                app.ai_code_layout.set(Vec::new());
                let preview = if agente.ai_response.is_empty() {
                    String::new()
                } else {
                    format!("\n\n── Análisis anterior ──\n{}", agente.ai_response)
                };
                Paragraph::new(format!(
                    "{} Analizando salida del agente...{}",
                    spinner_char(),
                    preview
                ))
                .block(ai_block)
                .style(theme.ai_loading)
                .wrap(Wrap { trim: true })
            } else if agente.ai_response.is_empty() {
                app.ai_code_layout.set(Vec::new());
                Paragraph::new(format!(
                    " Sin análisis.\n\n Presioná {} → {} para analizar la salida del agente seleccionado.",
                    display_key(&app.key_prefix),
                    display_key(&app.key_analyze),
                ))
                .block(ai_block)
                .style(theme.help)
                .wrap(Wrap { trim: true })
            } else if agente.ai_response.starts_with("[Error IA]") {
                app.ai_code_layout.set(Vec::new());
                Paragraph::new(agente.ai_response.clone())
                    .block(ai_block)
                    .style(theme.error)
                    .wrap(Wrap { trim: true })
            } else {
                // Respuesta normal con markdown
                let selected = if agente.ai_code_selection == NO_CODE_SELECTION {
                    None
                } else {
                    Some(agente.ai_code_selection)
                };

                let (md_text, ranges) =
                    render_markdown_with_ranges(&agente.ai_response, theme, selected);

                let inner_width = ai_area.width.saturating_sub(2) as usize;
                let visual = logical_to_visual(&md_text, &ranges, inner_width);
                app.ai_code_layout.set(visual);

                // Feedback de clipboard arriba del análisis, si hay.
                let ai_body = if let Some(ref fb) = agente.ai_clipboard_feedback {
                    let style = if fb.starts_with('✗') {
                        theme.error
                    } else {
                        theme.success
                    };
                    let mut lines = vec![
                        Line::from(Span::styled(fb.clone(), style)),
                        Line::from(""),
                    ];
                    lines.extend(md_text.lines);
                    Text::from(lines)
                } else {
                    md_text
                };

                Paragraph::new(ai_body)
                    .block(ai_block)
                    .wrap(Wrap { trim: true })
            }
        } else {
            app.ai_panel_rect.set(None);
            app.ai_code_layout.set(Vec::new());
            Paragraph::new(" Sin agente seleccionado.")
                .block(ai_block)
                .style(theme.help)
                .wrap(Wrap { trim: true })
        };

        f.render_widget(ai_widget, ai_area);
    } else {
        app.ai_panel_rect.set(None);
        app.ai_code_layout.set(Vec::new());
    }

    // ── POPUP: renombrar agente ───────────────────────────────────────────────
    if app.renaming {
        f.render_widget(
            Block::default().style(Style::default().bg(Color::DarkGray)),
            f.area(),
        );

        let nombre_actual = app
            .current_agent()
            .map(|a| format!("{}_", a.nombre))
            .unwrap_or_default();

        let titulo = " Renombrar Agente (Enter: guardar, Esc: cancelar) ";
        let ancho_max = (f.area().width as f32 * 0.8) as u16;
        let ancho_titulo = titulo.len() as u16 + 4;
        let ancho_texto = nombre_actual.len() as u16 + 4;
        let ancho_popup = ancho_texto.max(ancho_titulo).min(ancho_max);

        let ancho_interno = ancho_popup.saturating_sub(2);
        let lineas = if ancho_interno > 0 {
            (nombre_actual.len() as u16 + ancho_interno - 1) / ancho_interno
        } else {
            1
        };
        let alto_popup = lineas + 2;

        let area = centered_rect_abs(ancho_popup, alto_popup, f.area());
        f.render_widget(Clear, area);

        f.render_widget(
            Paragraph::new(nombre_actual)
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
}

// ─────────────────────────────────────────────────────────────────────────────
// FUNCIONES AUXILIARES
// ─────────────────────────────────────────────────────────────────────────────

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
    let s = s.trim().to_lowercase();
    match s.as_str() {
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        "esc" | "escape" => "Esc".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "tab" => "Tab".to_string(),
        "space" => "Space".to_string(),
        other if other.contains('+') => other
            .split('+')
            .map(|part| {
                let p = part.trim();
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
        other if other.chars().count() == 1 => other.to_uppercase(),
        other => other.to_string(),
    }
}

fn build_input_lines(
    text: &str,
    cursor_pos: usize,
    inner_width: usize,
    theme: &crate::theme::Theme,
    show_cursor: bool,
) -> (Vec<Line<'static>>, usize) {
    let inner_width = inner_width.max(3);
    let cont_width = inner_width.saturating_sub(2); // "↪ " ocupa 2 columnas

    let mut lines = Vec::new();
    let mut spans: Vec<Span> = Vec::new();
    let mut used = 0;
    let mut is_cont = false;
    let mut cursor_drawn = false;

    for (byte_i, c) in text.char_indices() {
        if c == '\n' {
            if byte_i == cursor_pos && show_cursor && !cursor_drawn {
                spans.push(Span::styled(" ", theme.cursor));
                cursor_drawn = true;
            }
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
            is_cont = false;
            continue;
        }

        let cap = if is_cont { cont_width } else { inner_width };
        if used >= cap {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
            is_cont = true;
            spans.push(Span::styled("↪ ", theme.help));
        }

        let is_cursor = byte_i == cursor_pos && show_cursor;
        if is_cursor {
            spans.push(Span::styled(c.to_string(), theme.cursor));
            cursor_drawn = true;
        } else {
            spans.push(Span::styled(c.to_string(), theme.input_text));
        }
        used += 1;
    }

    // Cursor al final del texto
    if show_cursor && !cursor_drawn {
        let cap = if is_cont { cont_width } else { inner_width };
        if used >= cap {
            lines.push(Line::from(std::mem::take(&mut spans)));
            spans.push(Span::styled("↪ ", theme.help));
        }
        spans.push(Span::styled("█", theme.highlight_symbol));
    }

    if !spans.is_empty() || lines.is_empty() {
        lines.push(Line::from(spans));
    }

    let count = lines.len();
    (lines, count)
}

/// Estiliza una línea completa del output.
/// Devuelve un `Line` con múltiples `Span` para resaltar elementos
/// como carpetas, ejecutables, SUID o rutas de `find` dentro de un mismo renglón.
fn style_output_line(line: &str, theme: &Theme) -> Line<'static> {
    // ── 1. Prioridades altas (toda la línea) ─────────────────────────────
    if line.starts_with("[>]") {
        return Line::from(Span::styled(line.to_string(), theme.title));
    }

    if line.contains("Conexión establecida") || line.contains("[FIN BINARIO]") {
        return Line::from(Span::styled(line.to_string(), theme.success));
    }

    if line.contains("<BINARY>") {
        return Line::from(Span::styled(line.to_string(), theme.ai_loading));
    }

    // NUEVO: Colores para LinPEAS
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
    let looks_like_error = lower.contains("error")
        || lower.contains("permission denied")
        || lower.contains("no such file")
        || lower.contains("command not found")
        || lower.contains("failed")
        || lower.contains("timed out")
        || lower.contains("timeout");

    if looks_like_error {
        return Line::from(Span::styled(line.to_string(), theme.error));
    }

    if line.starts_with("[*]") {
        return Line::from(Span::styled(line.to_string(), theme.help));
    }

    // ── 2. Detección de `find` (rutas absolutas solas) ────────────────────
    let trimmed = line.trim();
    if !trimmed.is_empty()
        && !trimmed.contains(' ')
        && (trimmed.starts_with('/') || trimmed.starts_with("./"))
    {
        // Es una ruta (ej. salida de `find`)
        if trimmed.starts_with("/usr/bin/")
            || trimmed.starts_with("/usr/sbin/")
            || trimmed.starts_with("/bin/")
            || trimmed.starts_with("/sbin/")
        {
            // Probable binario SUID / privilegiado (peligroso)
            return Line::from(Span::styled(line.to_string(), theme.error));
        }
        // Otras rutas (ej. /usr/lib, /opt)
        return Line::from(Span::styled(line.to_string(), theme.success));
    }

    // ── 3. Detección de `ls -lah` (bloque de permisos al inicio) ──────────
    // Tokenizamos preservando los espacios originales
    let mut tokens = Vec::new();
    let mut start = 0;
    for (i, c) in line.char_indices() {
        if c == ' ' {
            tokens.push(&line[start..=i]);
            start = i + 1;
        }
    }
    if start < line.len() {
        tokens.push(&line[start..]);
    }

    let first_token = tokens.first().map(|t| t.trim()).unwrap_or("");

    // Heurística para ver si es una línea de `ls -l`
    let is_ls_lah = first_token.len() >= 10
        && (first_token.starts_with('d') || first_token.starts_with('-') || first_token.starts_with('l'))
        && first_token
            .chars()
            .skip(1)
            .all(|c| c.is_ascii_alphabetic() || c == '-');

    if is_ls_lah {
        let chars: Vec<char> = first_token.chars().collect();
        let is_dir = chars[0] == 'd';
        let is_link = chars[0] == 'l';
        let has_suid = matches!(chars.get(3), Some('s' | 'S'));
        let has_sgid = matches!(chars.get(6), Some('s' | 'S'));
        let has_x = first_token.contains('x');

        // Determinamos el color que tendrá el NOMBRE del archivo
        let mut file_style = theme.output_text;
        if is_dir {
            file_style = theme.title;
        } else if is_link {
            file_style = theme.help_key;
        } else if has_suid || has_sgid {
            file_style = theme.error;
        } else if has_x {
            file_style = theme.success;
        }

        let mut spans = Vec::new();
        for (i, token) in tokens.iter().enumerate() {
            let word = token.trim();
            if word.is_empty() {
                spans.push(Span::styled(token.to_string(), theme.output_text));
                continue;
            }

            let style = if i == 0 {
                // El bloque de permisos
                if is_dir {
                    theme.title
                } else if has_suid || has_sgid {
                    theme.error
                } else if has_x {
                    theme.success
                } else {
                    theme.help
                }
            } else if word == "." || word == ".." {
                // Los directorios ocultos actual y padre
                theme.title
            } else if word == "->" {
                // Flecha de enlace simbólico
                theme.help
            } else if i == tokens.len() - 1 && !is_link {
                // El nombre del archivo (último token) en un archivo normal
                file_style
            } else if is_link && i == tokens.len() - 1 {
                // El destino del enlace simbólico
                theme.help_key
            } else {
                // Otros tokens (dueño, tamaño, fecha) o marcadores ls -F
                if word.ends_with('/') {
                    theme.title
                } else if word.ends_with('*') {
                    theme.success
                } else if word.ends_with('@') {
                    theme.help_key
                } else {
                    theme.output_text
                }
            };
            spans.push(Span::styled(token.to_string(), style));
        }
        return Line::from(spans);
    }

    // ── 4. Fallback general (para `ls` sin -l, `whoami`, etc.) ─────────────
    let mut spans = Vec::new();
    for token in tokens {
        let word = token.trim();
        if word.is_empty() {
            spans.push(Span::styled(token.to_string(), theme.output_text));
            continue;
        }

        let style = if word == "." || word == ".." {
            theme.title
        } else if word.ends_with('/') {
            theme.title
        } else if word.ends_with('*') {
            theme.success
        } else if word.ends_with('@') {
            theme.help_key
        } else {
            theme.output_text
        };
        spans.push(Span::styled(token.to_string(), style));
    }

    if spans.is_empty() {
        return Line::default();
    }

    Line::from(spans)
}