use crate::conn::ConnId;
use std::collections::VecDeque;
use tokio::sync::mpsc;

pub struct Agente {
    pub id: ConnId,
    pub ip: String,
    /// Sender hacia el writer loop de conn.rs.
    /// Dropearlo cierra la conexión con CloseReason::ClosedByUi.
    pub tx_out: mpsc::Sender<Vec<u8>>,
    pub nombre: String,
    pub backup_nombre: Option<String>,
    pub terminal_output: String,
    pub terminal_input: String,
    pub cursor_pos: usize,
    pub scroll_offset: u16,
    pub auto_scroll: bool,
    pub ai_response: String,
    pub ai_loading: bool,
    pub binary_mode: bool,
    pub history: VecDeque<String>,
    pub history_index: usize,
    pub ai_code_blocks: Vec<String>,
    pub ai_code_selection: usize,
    /// Mensaje breve de feedback de copia (se muestra en el panel IA).
    pub ai_clipboard_feedback: Option<String>,
    /// Resumen acumulado generado por la IA tras cada análisis.
    /// Se reinyecta como contexto en la siguiente petición.
    pub ai_context: String,
}

/// Índice "ninguno seleccionado (codigo de ia)".
pub const NO_CODE_SELECTION: usize = usize::MAX;

impl Agente {
    /// Inserta `c` en la posición del cursor y avanza cursor_pos por los bytes que ocupa el char.
    pub fn insert_char(&mut self, c: char) {
        self.terminal_input.insert(self.cursor_pos, c);
        self.cursor_pos += c.len_utf8();
    }

    pub fn history_up(&mut self) -> Option<String> {
        if self.history.is_empty() {
            return None;
        }
        // Nos movemos hacia atrás (hacia comandos más viejos)
        // Solo restamos si no estamos ya en el primer comando (índice 0)
        if self.history_index > 0 {
            self.history_index -= 1;
        }
        self.history.get(self.history_index).cloned()
    }

    pub fn history_down(&mut self) -> Option<String> {
        if self.history.is_empty() {
            return None;
        }
        // Nos movemos hacia adelante (hacia comandos más nuevos o el prompt vacío)
        // Solo sumamos si no estamos ya en el prompt vacío (índice == len)
        if self.history_index < self.history.len() {
            self.history_index += 1;
        }

        // Si llegamos al final, significa que estamos en la "línea en blanco" actual
        if self.history_index == self.history.len() {
            Some(String::new())
        } else {
            self.history.get(self.history_index).cloned()
        }
    }

    /// Elimina el carácter anterior al cursor (Backspace).
    pub fn backspace(&mut self) {
        if self.cursor_pos > 0 {
            let prev_len = self.terminal_input[..self.cursor_pos]
                .chars()
                .next_back()
                .map(|c| c.len_utf8())
                .unwrap_or(0);
            self.cursor_pos -= prev_len;
            self.terminal_input.remove(self.cursor_pos);
        }
    }

    pub fn supr_char(&mut self) {
        if self.cursor_pos < self.terminal_input.len() {
            self.terminal_input.remove(self.cursor_pos);
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor_pos > 0 {
            let prev_len = self.terminal_input[..self.cursor_pos]
                .chars()
                .next_back()
                .map(|c| c.len_utf8())
                .unwrap_or(0);
            self.cursor_pos -= prev_len;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor_pos < self.terminal_input.len() {
            let next_len = self.terminal_input[self.cursor_pos..]
                .chars()
                .next()
                .map(|c| c.len_utf8())
                .unwrap_or(0);
            self.cursor_pos += next_len;
        }
    }

    pub fn move_up(&mut self) {
        let current_start = self.line_start_at(self.cursor_pos);
        if current_start == 0 {
            return;
        }
        let column = self.terminal_input[current_start..self.cursor_pos]
            .chars()
            .count();
        let prev_newline_byte = current_start - 1;
        let prev_start = self.line_start_at(prev_newline_byte);
        let prev_len_chars = self.terminal_input[prev_start..prev_newline_byte]
            .chars()
            .count();
        let target_col = column.min(prev_len_chars);
        let byte_offset = self.terminal_input[prev_start..]
            .char_indices()
            .nth(target_col)
            .map(|(i, _)| i)
            .unwrap_or(prev_newline_byte - prev_start);
        self.cursor_pos = prev_start + byte_offset;
    }

    pub fn move_down(&mut self) {
        let current_start = self.line_start_at(self.cursor_pos);
        let current_end = self.line_end_at(current_start);
        if current_end >= self.terminal_input.len() {
            return;
        }
        let column = self.terminal_input[current_start..self.cursor_pos]
            .chars()
            .count();
        let next_start = current_end + 1;
        let next_end = self.line_end_at(next_start);
        let next_len_chars = self.terminal_input[next_start..next_end].chars().count();
        let target_col = column.min(next_len_chars);
        let byte_offset = self.terminal_input[next_start..]
            .char_indices()
            .nth(target_col)
            .map(|(i, _)| i)
            .unwrap_or(next_end - next_start);
        self.cursor_pos = next_start + byte_offset;
    }

    pub fn move_home(&mut self) {
        self.cursor_pos = self.line_start_at(self.cursor_pos);
    }

    pub fn move_end(&mut self) {
        let current_start = self.line_start_at(self.cursor_pos);
        self.cursor_pos = self.line_end_at(current_start);
    }

    pub fn add_char_to_name(&mut self, c: char) {
        self.nombre.push(c);
    }

    pub fn del_char_to_name(&mut self) {
        self.nombre.pop();
    }

    pub fn validate_or_restore_name(&mut self) {
        if self.nombre.trim().is_empty() {
            if let Some(respaldo) = &self.backup_nombre {
                self.nombre = respaldo.clone();
            }
        }
        self.backup_nombre = None;
    }

    pub fn backupear_nombre(&mut self) {
        self.backup_nombre = Some(self.nombre.clone());
    }

    pub fn move_word_left(&mut self) {
        if self.cursor_pos == 0 {
            return;
        }
        let mut pos = self.cursor_pos;
        while pos > 0 {
            let ch = self.terminal_input[..pos].chars().next_back().unwrap();
            if !ch.is_whitespace() {
                break;
            }
            pos -= ch.len_utf8();
        }
        while pos > 0 {
            let ch = self.terminal_input[..pos].chars().next_back().unwrap();
            if ch.is_whitespace() {
                break;
            }
            pos -= ch.len_utf8();
        }
        self.cursor_pos = pos;
    }

    pub fn move_word_right(&mut self) {
        let len = self.terminal_input.len();
        if self.cursor_pos >= len {
            return;
        }
        let mut pos = self.cursor_pos;
        while pos < len {
            let ch = self.terminal_input[pos..].chars().next().unwrap();
            if ch.is_whitespace() {
                break;
            }
            pos += ch.len_utf8();
        }
        while pos < len {
            let ch = self.terminal_input[pos..].chars().next().unwrap();
            if !ch.is_whitespace() {
                break;
            }
            pos += ch.len_utf8();
        }
        self.cursor_pos = pos;
    }

    pub fn delete_word_forward(&mut self) {
        let len = self.terminal_input.len();
        if self.cursor_pos >= len {
            return;
        }
        let mut end_pos = self.cursor_pos;
        while end_pos < len {
            let ch = self.terminal_input[end_pos..].chars().next().unwrap();
            if !ch.is_whitespace() {
                break;
            }
            end_pos += ch.len_utf8();
        }
        while end_pos < len {
            let ch = self.terminal_input[end_pos..].chars().next().unwrap();
            if ch.is_whitespace() {
                break;
            }
            end_pos += ch.len_utf8();
        }
        if end_pos > self.cursor_pos {
            self.terminal_input.drain(self.cursor_pos..end_pos);
        }
    }

    pub async fn send_input(&mut self) -> Result<(), String> {
        if self.terminal_input.is_empty() {
            return Ok(());
        }

        let cmd = self.terminal_input.trim().to_string();
        if matches!(cmd.as_str(), "clear" | "cls") {
            self.terminal_output.clear();
            self.scroll_offset = 0;
            self.auto_scroll = true;
            self.binary_mode = false;
            self.terminal_input.clear();
            self.cursor_pos = 0;
            self.guardar_en_historial(cmd);
            return Ok(());
        }

        let mut payload = self.terminal_input.as_bytes().to_vec();
        if payload.last() != Some(&b'\n') {
            payload.push(b'\n');
        }

        // tx_out.send es barato (no bloquea el socket directamente).
        // Si falla, el writer ya cerró → la conexión está muerta.

        match self.tx_out.try_send(payload) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                return Err("cola de envío llena (agente saturado)".to_string());
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                return Err("conexión cerrada (tx_out)".to_string());
            }
        }

        let texto_enviado = self.terminal_input.trim_end_matches('\n').to_string();
        self.terminal_output
            .push_str(&format!("[>] {}\n", texto_enviado));

        self.guardar_en_historial(texto_enviado);

        self.terminal_input.clear();
        self.cursor_pos = 0;
        self.auto_scroll = true;
        self.binary_mode = false;
        Ok(())
    }

    pub fn guardar_en_historial(&mut self, texto_enviado: String) {
        const MAX_HISTORY: usize = 100;

        if !texto_enviado.is_empty() {
            self.history.push_back(texto_enviado); // O(1)

            // Si nos pasamos del límite, sacamos el más viejo del frente en O(1)
            // arreglo circular
            if self.history.len() > MAX_HISTORY {
                self.history.pop_front(); // O(1) (magia del VecDeque)
            }
            // Reseteamos el índice al final para el próximo comando
            self.history_index = self.history.len();
        }
    }

    pub fn append_terminal_output(&mut self, data: &[u8]) -> Option<String> {
        if data.is_empty() {
            return None;
        }

        if Self::looks_binary(data) {
            if !self.binary_mode {
                self.binary_mode = true;
                self.terminal_output.push_str(
                    "\n[!] <BINARY> Stream binario detectado. Contenido omitido.\n\
                     [!] <BINARY> Si esperabas texto, revisá tu comando (ej: no hagas `cat` de un binario).\n",
                );
            }
            return None;
        }

        if self.binary_mode {
            self.binary_mode = false;
            self.terminal_output
                .push_str("\n[!] <FIN BINARIO> Volviendo a salida de texto.\n");
        }

        let texto = Self::bytes_to_terminal_text(data);
        if texto.is_empty() {
            return None;
        }

        // Agregamos el nuevo texto al buffer de la terminal
        self.terminal_output.push_str(&texto);

        const MAX_BYTES: usize = 100_000;

        if self.terminal_output.len() > MAX_BYTES {
            // Buscamos el último salto de línea antes de llegar al límite
            // para no cortar una línea a la mitad.
            let mut split_byte = 0;
            let search_start = self.terminal_output.len() - 50_000; // Dejamos los últimos 50 KB

            if let Some(idx) = self.terminal_output[..search_start].rfind('\n') {
                split_byte = idx + 1;
            }

            if split_byte > 0 {
                // 1. Extraemos lo viejo
                let to_archive = self.terminal_output[..split_byte].to_string();

                // 2. Dejamos solo lo nuevo
                self.terminal_output = self.terminal_output[split_byte..].to_string();

                // 3. Avisamos en la UI
                self.terminal_output.insert_str(
                    0,
                    "[!] [SISTEMA] Buffer de 100 KB alcanzado.\n\
                     [!] [SISTEMA] Output anterior guardado en disco.\n\
                     [!] [SISTEMA] Pantalla limpiada.\n\n",
                );

                return Some(to_archive);
            }
        }

        None
    }

    /// Extrae todos los fenced code blocks del markdown (en orden).
    pub fn extract_code_blocks(md: &str) -> Vec<String> {
        use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

        let mut options = Options::empty();
        options.insert(Options::ENABLE_TABLES);
        options.insert(Options::ENABLE_STRIKETHROUGH);
        options.insert(Options::ENABLE_TASKLISTS);

        let mut blocks = Vec::new();
        let mut current = String::new();
        let mut in_code = false;

        for event in Parser::new_ext(md, options) {
            match event {
                Event::Start(Tag::CodeBlock(_)) => {
                    in_code = true;
                    current.clear();
                }
                Event::End(TagEnd::CodeBlock) => {
                    if in_code {
                        // Quitamos el salto final que suele dejar pulldown
                        let cleaned = current.trim_end_matches('\n').to_string();
                        if !cleaned.is_empty() {
                            blocks.push(cleaned);
                        }
                        in_code = false;
                    }
                }
                Event::Text(t) if in_code => {
                    current.push_str(&t);
                }
                _ => {}
            }
        }
        blocks
    }

    pub fn clear_code_selection(&mut self) {
        self.ai_code_selection = NO_CODE_SELECTION;
    }

    pub fn set_code_selection(&mut self, idx: usize) {
        if idx < self.ai_code_blocks.len() {
            self.ai_code_selection = idx;
        } else {
            self.ai_code_selection = NO_CODE_SELECTION;
        }
    }

    pub fn set_clipboard_feedback(&mut self, msg: impl Into<String>) {
        self.ai_clipboard_feedback = Some(msg.into());
    }

    pub fn clear_clipboard_feedback(&mut self) {
        self.ai_clipboard_feedback = None;
    }

    // PRIVADO =====================================================================

    fn looks_binary(data: &[u8]) -> bool {
        if data.is_empty() {
            return false;
        }

        // 1. Si hay bytes nulos, es 100% binario (ej. ejecutables, imágenes)
        if data.contains(&0) {
            return true;
        }

        // 2. Verificamos si es UTF-8 válido
        let lossy = String::from_utf8_lossy(data);

        // Los códigos ANSI son UTF-8 válidos, así que no cuentan como error.
        // Si hay caracteres de reemplazo (â€¦), significa que los bytes no son texto.
        let replacement_chars = lossy.chars().filter(|&c| c == '\u{FFFD}').count();

        if replacement_chars > 0 {
            // Si más del 10% del texto es basura inválida, es binario.
            return replacement_chars as f32 / lossy.len() as f32 > 0.10;
        }

        false
    }

    /// Procesa bytes de texto: descarta ANSI/OSC, procesa `\b` y filtra `\r`.
    fn bytes_to_terminal_text(data: &[u8]) -> String {
        let lossy = String::from_utf8_lossy(data);
        let mut out = String::with_capacity(lossy.len());
        let mut chars = lossy.chars().peekable();

        while let Some(c) = chars.next() {
            match c {
                '\n' | '\t' => out.push(c),
                // Descartamos '\r' y retrocesos
                '\r' | '\u{0008}' => { /* descartado */ }
                '\u{1b}' => {
                    match chars.peek().copied() {
                        Some('[') => {
                            // Secuencia de Control de Terminal (CSI) ej: \x1b[0;34m
                            chars.next();
                            while let Some(&n) = chars.peek() {
                                chars.next();
                                // Las secuencias CSI terminan con una letra o caracteres especiales
                                if n.is_ascii_alphabetic() || n == '~' || n == '@' || n == '`' {
                                    break;
                                }
                            }
                        }
                        Some(']') => {
                            // Secuencia OSC (títulos de ventana, etc.)
                            chars.next();
                            while let Some(n) = chars.next() {
                                if n == '\u{0007}' {
                                    break;
                                }
                                if n == '\u{1b}' && chars.peek() == Some(&'\\') {
                                    chars.next();
                                    break;
                                }
                            }
                        }
                        _ => {
                            chars.next();
                        }
                    }
                }
                c if c.is_control() => out.push(' '), // Otros controles se vuelven espacio
                c => out.push(c),
            }
        }
        out
    }

    fn line_start_at(&self, index: usize) -> usize {
        let clamped = index.min(self.terminal_input.len());
        match self.terminal_input[..clamped].rfind('\n') {
            Some(pos) => pos + 1,
            None => 0,
        }
    }

    fn line_end_at(&self, line_start: usize) -> usize {
        match self.terminal_input[line_start..].find('\n') {
            Some(pos) => line_start + pos,
            None => self.terminal_input.len(),
        }
    }
}
