// src/markdown.rs

use crate::theme::Theme;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};

#[derive(Clone, Debug)]
pub struct CodeBlockRange {
    pub index: usize,
    /// Índice de la primera línea lógica (antes del wrap) del bloque.
    pub start_line: usize,
    /// Índice exclusivo de la última línea lógica del bloque.
    pub end_line: usize,
}

/// Devuelve el Text renderizado + los rangos de cada bloque de código.
pub fn render_markdown_with_ranges(
    input: &str,
    theme: &Theme,
    selected: Option<usize>,
) -> (Text<'static>, Vec<CodeBlockRange>) {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(input, options);
    let mut renderer = Renderer::new(theme, selected);
    for event in parser {
        renderer.handle(event);
    }
    renderer.finish()
}

// ─── Tipos internos ───────────────────────────────────────────────────────────

struct ListFrame {
    ordered: bool,
    next: u64,
}

struct TableBuf {
    rows: Vec<Vec<String>>,
    header_rows: usize,
}

struct Renderer<'a> {
    theme: &'a Theme,
    lines: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    style_stack: Vec<Style>,
    heading_style: Option<Style>,
    lists: Vec<ListFrame>,
    quote_depth: usize,
    pending_marker: bool,
    in_code: bool,
    in_cell: bool,
    cell_buf: String,
    row: Vec<String>,
    table: Option<TableBuf>,
    skip_depth: u32,
    link_url: Vec<String>,
    selected: Option<usize>,
    code_block_index: usize,
    current_block_start: Option<usize>,
    ranges: Vec<CodeBlockRange>,
    force_selected_style: bool,
}

impl<'a> Renderer<'a> {
    fn new(theme: &'a Theme, selected: Option<usize>) -> Self {
        Self {
            theme,
            lines: Vec::new(),
            spans: Vec::new(),
            style_stack: Vec::new(),
            heading_style: None,
            lists: Vec::new(),
            quote_depth: 0,
            pending_marker: false,
            in_code: false,
            in_cell: false,
            cell_buf: String::new(),
            row: Vec::new(),
            table: None,
            skip_depth: 0,
            link_url: Vec::new(),
            selected,
            code_block_index: 0,
            current_block_start: None,
            ranges: Vec::new(),
            force_selected_style: false,
        }
    }

    fn handle(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start_tag(tag),
            Event::End(tag) => self.end_tag(tag),
            Event::Text(text) => self.write_text(&text),
            Event::Code(code) => self.write_inline_code(&code),
            Event::InlineMath(text) | Event::DisplayMath(text) => self.write_inline_code(&text),
            Event::Html(html) | Event::InlineHtml(html) => self.write_html(&html),
            Event::FootnoteReference(name) => {
                let label = format!("[^{name}]");
                self.write_plain(&label, self.theme.help);
            }
            Event::SoftBreak => self.soft_break(),
            Event::HardBreak => self.hard_break(),
            Event::Rule => self.horizontal_rule(),
            Event::TaskListMarker(checked) => self.task_marker(checked),
        }
    }

    fn start_tag(&mut self, tag: Tag<'_>) {
        match &tag {
            Tag::FootnoteDefinition(_) | Tag::MetadataBlock(_) => {
                self.skip_depth += 1;
                return;
            }
            _ => {}
        }
        if self.skipping() {
            return;
        }

        match tag {
            Tag::Paragraph => {}
            Tag::Heading { level, .. } => self.start_heading(level),
            Tag::BlockQuote(_) => {
                self.flush_line();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => self.start_code(kind),
            Tag::HtmlBlock => {}
            Tag::List(start) => {
                self.lists.push(ListFrame {
                    ordered: start.is_some(),
                    next: start.unwrap_or(1),
                });
            }
            Tag::Item => {
                self.flush_line();
                self.pending_marker = true;
            }
            Tag::FootnoteDefinition(_) | Tag::MetadataBlock(_) => {}
            Tag::DefinitionList | Tag::DefinitionListDefinition => {}
            Tag::DefinitionListTitle => {
                self.flush_line();
                self.style_stack.push(self.theme.title);
            }
            Tag::Table(_) => {
                self.flush_line();
                self.table = Some(TableBuf {
                    rows: Vec::new(),
                    header_rows: 0,
                });
            }
            Tag::TableHead => {}
            Tag::TableRow => {
                self.row.clear();
            }
            Tag::TableCell => {
                self.in_cell = true;
                self.cell_buf.clear();
            }
            Tag::Emphasis => self.push_modifier(Modifier::ITALIC),
            Tag::Strong => self.push_modifier(Modifier::BOLD),
            Tag::Strikethrough => self.push_modifier(Modifier::CROSSED_OUT),
            Tag::Superscript | Tag::Subscript => {}
            Tag::Link { dest_url, .. } => self.start_link(&dest_url),
            Tag::Image { dest_url, .. } => {
                self.write_plain("[img] ", self.theme.help);
                self.start_link(&dest_url);
            }
        }
    }

    fn end_tag(&mut self, tag: TagEnd) {
        match &tag {
            TagEnd::FootnoteDefinition | TagEnd::MetadataBlock(_) => {
                if self.skip_depth > 0 {
                    self.skip_depth -= 1;
                }
                return;
            }
            _ => {}
        }
        if self.skipping() {
            return;
        }

        match tag {
            TagEnd::Paragraph => self.end_paragraph(),
            TagEnd::Heading(_) => self.end_heading(),
            TagEnd::BlockQuote(_) => {
                self.flush_line();
                if self.quote_depth > 0 {
                    self.quote_depth -= 1;
                }
                if self.quote_depth == 0 && self.lists.is_empty() {
                    self.push_blank();
                }
            }
            TagEnd::CodeBlock => self.end_code(),
            TagEnd::HtmlBlock => {}
            TagEnd::List(_) => {
                self.flush_line();
                self.lists.pop();
                if self.lists.is_empty() && self.quote_depth == 0 {
                    self.push_blank();
                }
            }
            TagEnd::Item => self.close_item(),
            TagEnd::FootnoteDefinition | TagEnd::MetadataBlock(_) => {}
            TagEnd::DefinitionList | TagEnd::DefinitionListDefinition => {}
            TagEnd::DefinitionListTitle => {
                self.flush_line();
                self.style_stack.pop();
            }
            TagEnd::Table => self.end_table(),
            TagEnd::TableHead => {
                self.commit_row();
                if let Some(table) = self.table.as_mut() {
                    table.header_rows = table.rows.len();
                }
            }
            TagEnd::TableRow => self.commit_row(),
            TagEnd::TableCell => self.commit_cell(),
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.style_stack.pop();
            }
            TagEnd::Superscript | TagEnd::Subscript => {}
            TagEnd::Link | TagEnd::Image => self.end_link(),
        }
    }

    fn start_heading(&mut self, level: HeadingLevel) {
        self.flush_line();
        self.heading_style = Some(self.theme.title);

        // Indentamos según nivel: H1 sin indentación, H2 += 2, H3 += 4, etc.
        let espacios = match level {
            HeadingLevel::H1 => 0,
            HeadingLevel::H2 => 2,
            HeadingLevel::H3 => 4,
            HeadingLevel::H4 => 6,
            HeadingLevel::H5 => 8,
            HeadingLevel::H6 => 10,
        };

        if espacios > 0 {
            let indent = " ".repeat(espacios);
            self.spans.push(Span::styled(indent, self.theme.title));
        }
    }

    fn end_heading(&mut self) {
        self.flush_line();
        self.heading_style = None;
        self.push_blank();
    }

    fn end_paragraph(&mut self) {
        if self.skipping() {
            self.spans.clear();
            return;
        }
        self.flush_line();
        if self.lists.is_empty() {
            self.push_blank();
        }
    }

    fn close_item(&mut self) {
        if self.pending_marker {
            self.emit_marker(None);
        }
        self.flush_line();
    }

    fn start_code(&mut self, kind: CodeBlockKind<'_>) {
        // Extraemos el nombre del lenguaje del bloque de código (si tiene)
        let lang = if let CodeBlockKind::Fenced(raw) = kind {
            raw.chars()
                .take_while(|ch| !ch.is_whitespace())
                .collect::<String>()
        } else {
            String::new()
        };

        self.force_selected_style = self.selected == Some(self.code_block_index);

        if self.in_cell {
            self.in_code = true;
            if !lang.is_empty() {
                self.cell_buf.push_str(&lang);
                self.cell_buf.push(' ');
            }
            return;
        }

        // El marcador y el texto pendiente del ítem de lista se vuelcan antes
        // de abrir el bloque; el rango debe empezar en la línea "┌", no en la
        // línea previa del ítem.
        self.emit_marker(None);
        self.flush_line();
        self.in_code = true;
        self.current_block_start = Some(self.lines.len());

        let encabezado = if lang.is_empty() {
            "  ┌".to_string()
        } else {
            format!("  ┌ {lang}")
        };

        let estilo_encabezado = if self.force_selected_style {
            self.theme.code_selected
        } else {
            self.theme.help
        };

        self.lines
            .push(Line::from(Span::styled(encabezado, estilo_encabezado)));
    }

    fn end_code(&mut self) {
        if self.in_cell {
            self.in_code = false;
            return;
        }

        if !self.spans.is_empty() {
            self.flush_line();
        }

        let estilo_cierre = if self.force_selected_style {
            self.theme.code_selected
        } else {
            self.theme.help
        };

        self.lines
            .push(Line::from(Span::styled("  └", estilo_cierre)));

        if let Some(start) = self.current_block_start.take() {
            let end = self.lines.len(); // ya incluye la línea "  └"
            self.ranges.push(CodeBlockRange {
                index: self.code_block_index,
                start_line: start,
                end_line: end,
            });
            self.code_block_index += 1;
        }

        self.force_selected_style = false;
        self.in_code = false;

        if self.lists.is_empty() {
            self.push_blank();
        }
    }

    fn start_link(&mut self, url: &str) {
        self.link_url.push(url.to_string());
        self.style_stack.push(self.theme.help_key);
    }

    fn end_link(&mut self) {
        self.style_stack.pop();
        let url = match self.link_url.pop() {
            Some(url) => url,
            None => return,
        };
        if self.skipping() {
            return;
        }
        if self.in_cell {
            self.cell_buf.push_str(" (");
            self.cell_buf.push_str(&url);
            self.cell_buf.push(')');
            return;
        }
        // Solo mostramos la URL si el texto del enlace ya no es la URL misma
        let texto_es_la_url = self
            .spans
            .last()
            .map(|s| s.content.as_ref() == url)
            .unwrap_or(false);

        if !texto_es_la_url {
            self.spans
                .push(Span::styled(format!(" ({url})"), self.theme.help));
        }
    }

    fn task_marker(&mut self, checked: bool) {
        if self.skipping() {
            return;
        }
        if self.pending_marker {
            self.emit_marker(Some(checked));
            return;
        }
        let mark = if checked { "[x] " } else { "[ ] " };
        let style = if checked {
            self.theme.success
        } else {
            self.style()
        };
        self.write_plain(mark, style);
    }

    fn soft_break(&mut self) {
        if self.skipping() {
            return;
        }
        if self.in_code {
            self.write_code_chunk("\n");
            return;
        }
        if self.in_cell {
            self.cell_buf.push(' ');
            return;
        }
        self.ensure_prefix();
        self.spans.push(Span::styled(" ", self.style()));
    }

    fn hard_break(&mut self) {
        if self.skipping() {
            return;
        }
        if self.in_code {
            self.write_code_chunk("\n");
            return;
        }
        if self.in_cell {
            self.cell_buf.push(' ');
            return;
        }
        self.flush_line();
    }

    fn horizontal_rule(&mut self) {
        if self.skipping() {
            return;
        }
        self.flush_line();
        let mut linea = self.continuation_prefix();
        linea.push_str("────────");
        self.lines
            .push(Line::from(Span::styled(linea, self.theme.help)));
    }

    fn write_text(&mut self, text: &str) {
        if self.skipping() || text.is_empty() {
            return;
        }
        if self.in_code {
            if self.in_cell {
                self.cell_buf.push_str(text);
            } else {
                self.write_code_chunk(text);
            }
            return;
        }
        if self.in_cell {
            self.cell_buf.push_str(text);
            return;
        }
        self.ensure_prefix();
        self.spans
            .push(Span::styled(text.to_string(), self.style()));
    }

    fn write_inline_code(&mut self, code: &str) {
        if self.skipping() {
            return;
        }
        // Aplanamos saltos de línea dentro de código inline
        let plano: String = code
            .chars()
            .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
            .collect();

        if self.in_cell {
            self.cell_buf.push('`');
            self.cell_buf.push_str(&plano);
            self.cell_buf.push('`');
            return;
        }
        if self.in_code {
            self.write_code_chunk(&plano);
            return;
        }
        self.ensure_prefix();
        self.spans
            .push(Span::styled(format!("`{plano}`"), self.theme.help_key));
    }

    fn write_html(&mut self, html: &str) {
        if self.skipping() || html.is_empty() {
            return;
        }
        self.write_plain(html, self.theme.help);
    }

    fn write_plain(&mut self, text: &str, style: Style) {
        if self.skipping() || text.is_empty() {
            return;
        }
        if self.in_cell {
            self.cell_buf.push_str(text);
            return;
        }
        self.ensure_prefix();
        self.spans.push(Span::styled(text.to_string(), style));
    }

    fn write_code_chunk(&mut self, text: &str) {
        let estilo_borde = if self.force_selected_style {
            self.theme.code_selected
        } else {
            self.theme.help
        };

        let bytes = text.as_bytes();
        let mut inicio = 0;
        let mut i = 0;

        while i < bytes.len() {
            let es_cr = bytes[i] == b'\r';
            let es_lf = bytes[i] == b'\n';

            if es_cr || es_lf {
                self.write_code_piece(&text[inicio..i]);
                // Nos aseguramos de que la línea tenga el prefijo "│"
                if self.spans.is_empty() {
                    self.spans.push(Span::styled("  │ ", estilo_borde));
                }
                self.flush_line();
                // Saltamos el LF que sigue a un CR (CRLF)
                if es_cr && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 1;
                }
                inicio = i + 1;
            }
            i += 1;
        }

        if inicio < text.len() {
            self.write_code_piece(&text[inicio..]);
        }
    }

    fn write_code_piece(&mut self, piece: &str) {
        if piece.is_empty() {
            return;
        }
        let style = self.style();
        // Añadimos el prefijo "│" si es la primera pieza de la línea
        if self.spans.is_empty() {
            self.spans.push(Span::styled("  │ ", style));
        }
        self.spans.push(Span::styled(piece.to_string(), style));
    }

    fn commit_cell(&mut self) {
        self.in_cell = false;
        let text = self.cell_buf.trim().to_string();
        self.cell_buf.clear();
        self.row.push(text);
    }

    fn commit_row(&mut self) {
        if self.in_cell {
            self.commit_cell();
        }
        if self.row.is_empty() {
            return;
        }
        if let Some(table) = self.table.as_mut() {
            table.rows.push(std::mem::take(&mut self.row));
        } else {
            self.row.clear();
        }
    }

    fn end_table(&mut self) {
        self.commit_row();
        let table = match self.table.take() {
            Some(t) => t,
            None => return,
        };

        // Calculamos el ancho máximo de cada columna
        let mut anchos: Vec<usize> = Vec::new();
        for fila in &table.rows {
            for (col_idx, celda) in fila.iter().enumerate() {
                let ancho_celda = celda.chars().count();
                if col_idx >= anchos.len() {
                    anchos.push(ancho_celda);
                } else if ancho_celda > anchos[col_idx] {
                    anchos[col_idx] = ancho_celda;
                }
            }
        }

        for (num_fila, fila) in table.rows.iter().enumerate() {
            let es_encabezado = num_fila < table.header_rows;
            let estilo = if es_encabezado {
                self.theme.title
            } else {
                self.theme.ai_text
            };

            self.lines.push(Line::from(Span::styled(
                join_cells(fila, &anchos, " │ "),
                estilo,
            )));

            if es_encabezado {
                self.lines.push(Line::from(Span::styled(
                    table_separator(&anchos),
                    self.theme.help,
                )));
            }
        }

        self.push_blank();
    }

    fn emit_marker(&mut self, task: Option<bool>) {
        if !self.pending_marker {
            return;
        }
        self.pending_marker = false;

        let prefijo_cita = self.quote_prefix();
        if !prefijo_cita.is_empty() {
            self.spans.push(Span::styled(prefijo_cita, self.theme.help));
        }

        // Indentamos según la profundidad de la lista
        let profundidad = self.lists.len();
        let indent = "  ".repeat(profundidad.saturating_sub(1));

        // Calculamos el marcador (numerado u ordenado)
        let numero_ordered = match self.lists.last_mut() {
            Some(lista) if lista.ordered => {
                let n = lista.next;
                lista.next += 1;
                Some(n)
            }
            _ => None,
        };

        let mut marcador = indent;
        if let Some(n) = numero_ordered {
            marcador.push_str(&format!("{n}. "));
        }
        if let Some(checked) = task {
            marcador.push_str(if checked { "[x] " } else { "[ ] " });
        } else if numero_ordered.is_none() {
            marcador.push_str("• ");
        }

        let estilo = if task == Some(true) {
            self.theme.success
        } else {
            self.theme.ai_text
        };

        self.spans.push(Span::styled(marcador, estilo));
    }

    fn ensure_prefix(&mut self) {
        if self.pending_marker {
            self.emit_marker(None);
        }
        if !self.spans.is_empty() {
            return;
        }
        let prefijo = self.continuation_prefix();
        if prefijo.is_empty() {
            return;
        }
        let estilo = if self.quote_depth > 0 {
            self.theme.help
        } else {
            self.theme.ai_text
        };
        self.spans.push(Span::styled(prefijo, estilo));
    }

    fn quote_prefix(&self) -> String {
        "│ ".repeat(self.quote_depth)
    }

    fn continuation_prefix(&self) -> String {
        let mut prefijo = self.quote_prefix();
        prefijo.push_str(&"  ".repeat(self.lists.len()));
        prefijo
    }

    fn push_modifier(&mut self, modifier: Modifier) {
        let estilo = self.style().add_modifier(modifier);
        self.style_stack.push(estilo);
    }

    fn style(&self) -> Style {
        if self.force_selected_style {
            return self.theme.code_selected;
        }
        if let Some(estilo) = self.style_stack.last() {
            return *estilo;
        }
        if let Some(estilo) = self.heading_style {
            return estilo;
        }
        self.theme.ai_text
    }

    fn skipping(&self) -> bool {
        self.skip_depth > 0
    }

    fn flush_line(&mut self) {
        if self.spans.is_empty() {
            return;
        }
        let linea = Line::from(std::mem::take(&mut self.spans));
        self.lines.push(linea);
    }

    fn push_blank(&mut self) {
        self.flush_line();
        if self.lines.is_empty() {
            return;
        }
        // No duplicamos líneas en blanco
        if let Some(ultima) = self.lines.last()
            && ultima.spans.is_empty()
        {
            return;
        }
        self.lines.push(Line::default());
    }

    fn finish(mut self) -> (Text<'static>, Vec<CodeBlockRange>) {
        if self.pending_marker {
            self.emit_marker(None);
        }
        self.flush_line();

        // Quitamos líneas en blanco al inicio y al final
        while self.lines.first().is_some_and(|l| l.spans.is_empty()) {
            self.lines.remove(0);
        }
        while self.lines.last().is_some_and(|l| l.spans.is_empty()) {
            self.lines.pop();
        }

        let text = if self.lines.is_empty() {
            Text::default()
        } else {
            Text::from(self.lines)
        };

        (text, self.ranges)
    }
}

// ─── Helpers de tabla ─────────────────────────────────────────────────────────

fn join_cells(cells: &[String], widths: &[usize], sep: &str) -> String {
    let mut linea = String::from(" ");

    for (i, celda) in cells.iter().enumerate() {
        if i > 0 {
            linea.push_str(sep);
        }
        linea.push_str(celda);

        // Rellenamos con espacios para alinear las columnas
        let ancho_col = if i < widths.len() { widths[i] } else { 0 };
        let len_celda = celda.chars().count();
        for _ in len_celda..ancho_col {
            linea.push(' ');
        }
    }

    linea
}

fn table_separator(widths: &[usize]) -> String {
    let mut linea = String::from(" ");

    for (i, &ancho) in widths.iter().enumerate() {
        if i > 0 {
            linea.push_str("─┼─");
        }
        let ancho_efectivo = ancho.max(1);
        for _ in 0..ancho_efectivo {
            linea.push('─');
        }
    }

    linea
}

#[cfg(test)]
mod tests {
    use super::render_markdown_with_ranges;
    use crate::theme::Theme;

    #[test]
    fn bloque_de_codigo_en_lista_empieza_en_el_borde() {
        let (text, ranges) =
            render_markdown_with_ranges("- item\n  ```\n  code\n  ```\n", &Theme::dark(), None);

        assert_eq!(ranges.len(), 1);
        let inicio = ranges[0].start_line;
        let linea: String = text.lines[inicio]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();

        assert!(linea.contains('┌'), "el rango empieza en {linea:?}");
        assert!(
            !linea.contains("item"),
            "el rango incluye el ítem de lista: {linea:?}"
        );
    }
}
