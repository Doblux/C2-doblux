// src/agente.rs

use crate::conn::ConnId;
use std::collections::VecDeque;
use tokio::sync::mpsc;

// ── Constantes de buffer ──────────────────────────────────────────────────────
//
// Vivir aquí (y no como literales dentro de los métodos) permite que los tests
// usen las mismas constantes que el código de producción: si cambian, los tests
// reflejan el cambio automáticamente.

/// Tamaño máximo del buffer de salida de terminal (en bytes UTF-8).
pub const MAX_OUTPUT_BYTES: usize = 100_000;

/// Cuántos bytes de cola conservamos después de un recorte.
/// Debe ser menor que MAX_OUTPUT_BYTES - ARCHIVE_NOTICE.len().
const KEEP_OUTPUT_BYTES: usize = MAX_OUTPUT_BYTES / 2; // ~50 KB

/// Aviso que se inserta al principio del buffer tras cada recorte.
const ARCHIVE_NOTICE: &str = "[!] [SISTEMA] Buffer de 100 KB alcanzado.\n\
                              [!] [SISTEMA] Output anterior guardado en disco.\n\
                              [!] [SISTEMA] Pantalla limpiada.\n\n";

// ─────────────────────────────────────────────────────────────────────────────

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
    /// Scroll vertical del panel IA, en filas visuales (tras el wrap).
    pub ai_scroll_offset: u16,
    /// Si true, el panel IA sigue el final del contenido automáticamente.
    /// Se desactiva en cuanto el usuario hace scroll manual hacia arriba.
    pub ai_auto_scroll: bool,
    /// Texto descartado por recortes, pendiente de que main lo persista.
    /// Se acumula en orden y se vacía con `take_pending_archive`.
    pub(crate) pending_archive: String,
}

/// Índice "ninguno seleccionado" para bloques de código IA.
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
        if self.history_index > 0 {
            self.history_index -= 1;
        }
        self.history.get(self.history_index).cloned()
    }

    pub fn history_down(&mut self) -> Option<String> {
        if self.history.is_empty() {
            return None;
        }
        if self.history_index < self.history.len() {
            self.history_index += 1;
        }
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
        self.terminal_input.drain(self.cursor_pos..end_pos);
    }

    /// Único punto de escritura sobre `terminal_output`.
    ///
    /// Garantiza el invariante `terminal_output.len() <= MAX_OUTPUT_BYTES` en
    /// todos los caminos: salida de red, avisos binarios, eco de comandos,
    /// errores de envío y mensaje de desconexión. Si hay recorte, el texto
    /// descartado se acumula en `pending_archive` para que main lo persista.
    pub(crate) fn push_output(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }

        self.terminal_output.push_str(text);

        if let Some(archived) = archive_old_output(&mut self.terminal_output) {
            self.pending_archive.push_str(&archived);
        }
    }

    /// Extrae y vacía el texto pendiente de archivar.
    pub(crate) fn take_pending_archive(&mut self) -> Option<String> {
        if self.pending_archive.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.pending_archive))
        }
    }

    /// Envía el contenido de terminal_input al agente remoto.
    ///
    /// Solo bloquea si terminal_input está literalmente vacío (sin ningún
    /// carácter). Esto permite enviar líneas en blanco (\n insertado por
    /// Action::Newline) y whitespace, que tienen semántica real en prompts
    /// interactivos (bash esperando confirmación, python REPL, etc.).
    pub fn send_command(&mut self) -> Result<(), String> {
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
        self.push_output(&format!("[>] {}\n", texto_enviado));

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
            self.history.push_back(texto_enviado);
            if self.history.len() > MAX_HISTORY {
                self.history.pop_front();
            }
            self.history_index = self.history.len();
        }
    }

    /// Agrega datos de red al buffer de salida del terminal.
    ///
    /// Todos los writes pasan por `push_output`, que garantiza
    /// `self.terminal_output.len() <= MAX_OUTPUT_BYTES`. El texto descartado
    /// queda en `pending_archive`; main lo drena y lo persiste en disco.
    pub fn append_terminal_output(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }

        if Self::looks_binary(data) {
            if !self.binary_mode {
                self.binary_mode = true;
                self.push_output(
                    "\n[!] <BINARY> Stream binario detectado. Contenido omitido.\n\
                     [!] <BINARY> Si esperabas texto, revisá tu comando (ej: no hagas `cat` de un binario).\n",
                );
            }
            return;
        }

        if self.binary_mode {
            self.binary_mode = false;
            self.push_output("\n[!] <FIN BINARIO> Volviendo a salida de texto.\n");
        }

        let texto = Self::bytes_to_terminal_text(data);
        if !texto.is_empty() {
            self.push_output(&texto);
        }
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

    // ── PRIVADO ──────────────────────────────────────────────────────────────

    fn looks_binary(data: &[u8]) -> bool {
        if data.is_empty() {
            return false;
        }
        if data.contains(&0) {
            return true;
        }
        let lossy = String::from_utf8_lossy(data);
        let replacement_chars = lossy.chars().filter(|&c| c == '\u{FFFD}').count();
        if replacement_chars > 0 {
            return replacement_chars as f32 / lossy.len() as f32 > 0.10;
        }
        false
    }

    /// Convierte bytes de red a texto limpio para el terminal.
    ///
    /// - Usa `from_utf8_lossy`: bytes inválidos → U+FFFD (sin panic).
    /// - Descarta secuencias ANSI CSI (ESC [) y OSC (ESC ]).
    /// - Descarta \r y \b (sin semántica en nuestro widget de texto plano).
    /// - Reemplaza otros caracteres de control por espacio.
    fn bytes_to_terminal_text(data: &[u8]) -> String {
        let lossy = String::from_utf8_lossy(data);
        let mut out = String::with_capacity(lossy.len());
        let mut chars = lossy.chars().peekable();

        while let Some(c) = chars.next() {
            match c {
                '\n' | '\t' => out.push(c),
                '\r' | '\u{0008}' => {}
                '\u{1b}' => match chars.peek().copied() {
                    Some('[') => {
                        chars.next();
                        for ch in chars.by_ref() {
                            if ch.is_ascii_alphabetic() || ch == '~' || ch == '@' || ch == '`' {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        while let Some(ch) = chars.next() {
                            if ch == '\u{0007}' {
                                break;
                            }
                            if ch == '\u{1b}' && chars.peek() == Some(&'\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    _ => {
                        chars.next();
                    }
                },
                c if c.is_control() => out.push(' '),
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

// ── Funciones libres de gestión del buffer ────────────────────────────────────
//
// Se declaran fuera del impl para poder testearlas directamente sin construir
// un Agente (que requiere ConnId + mpsc::Sender).
//
// archive_old_output es el único punto de entrada público; archive_split_index
// se expone como pub para que los tests puedan verificar el índice de corte
// sin mutar el buffer.

/// Calcula el byte de corte para archivar la parte vieja del buffer.
///
/// **Garantía de tamaño:** elige el corte de forma que
///   `buffer.len() - split + ARCHIVE_NOTICE.len() <= MAX_OUTPUT_BYTES`.
///
/// Algoritmo:
///   1. `adjusted_start` = punto de corte candidato ajustado a char boundary.
///   2. Busca el último '\n' antes de `adjusted_start` para evitar partir líneas.
///   3. Verifica que el buffer resultante quedaría dentro del límite.
///      Si el '\n' está demasiado atrás, usa `adjusted_start` directamente.
///
/// Retorna `None` si el buffer ya está dentro del límite.
pub fn archive_split_index(buffer: &str) -> Option<usize> {
    if buffer.len() <= MAX_OUTPUT_BYTES {
        return None;
    }

    let raw_keep_start = buffer.len().saturating_sub(KEEP_OUTPUT_BYTES);

    // Ajustamos al byte de inicio del carácter UTF-8 más cercano.
    // Sin esto, `buffer[..pos]` puede entrar en panic si pos cae en el
    // interior de un carácter multibyte (ej. byte 1 de "中" = 3 bytes).
    let adjusted_start = {
        let mut pos = raw_keep_start.min(buffer.len());
        while pos > 0 && !buffer.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    };

    // Intentamos refinar el corte buscando el último '\n'.
    // Lo usamos SOLO si el resultado final queda dentro del límite;
    // si el '\n' está tan atrás que el buffer resultante seguiría superando
    // MAX_OUTPUT_BYTES, cortamos en adjusted_start aunque eso parta una línea.
    let split = if let Some(nl_idx) = buffer[..adjusted_start].rfind('\n') {
        let newline_split = nl_idx + 1;
        let cola_len = buffer.len() - newline_split;
        let total_tras_recorte = cola_len + ARCHIVE_NOTICE.len();

        if total_tras_recorte <= MAX_OUTPUT_BYTES {
            newline_split // corte limpio y dentro del límite
        } else {
            adjusted_start // '\n' muy atrás: cortamos igualmente
        }
    } else {
        adjusted_start // sin '\n': cortamos en la char boundary
    };

    Some(split)
}

/// Recorta `buffer` si supera `MAX_OUTPUT_BYTES`, inserta el aviso de sistema
/// al principio y retorna el texto archivado (la parte descartada).
///
/// **Invariante:** `buffer.len() <= MAX_OUTPUT_BYTES` al retornar.
/// Retorna `None` si no fue necesario recortar.
pub fn archive_old_output(buffer: &mut String) -> Option<String> {
    let split = archive_split_index(buffer)?;

    let archived = buffer[..split].to_string();
    let cola = buffer[split..].to_string();

    buffer.clear();
    buffer.push_str(ARCHIVE_NOTICE);
    buffer.push_str(&cola);

    debug_assert!(
        buffer.len() <= MAX_OUTPUT_BYTES,
        "BUG: buffer quedó en {} bytes tras el recorte (máx {})",
        buffer.len(),
        MAX_OUTPUT_BYTES
    );

    Some(archived)
}

// ── Tests unitarios ───────────────────────────────────────────────────────────
//
// Los tests llaman a las funciones libres archive_split_index y
// archive_old_output directamente, no a una copia local. Si la lógica de
// producción cambia, los tests lo detectan.
//
// Ejecutar con:  cargo test -p c2_server agente

#[cfg(test)]
mod tests {
    use super::{
        ARCHIVE_NOTICE, Agente, MAX_OUTPUT_BYTES, archive_old_output, archive_split_index,
    };
    use std::collections::VecDeque;

    /// Construye un Agente mínimo para tests de buffer, sin red real.
    fn test_agente() -> Agente {
        let (tx_out, _rx_out) = tokio::sync::mpsc::channel(1);

        Agente {
            id: crate::conn::ConnId::test(1),
            ip: "127.0.0.1:1".to_string(),
            tx_out,
            nombre: "test".to_string(),
            backup_nombre: None,
            terminal_output: String::new(),
            terminal_input: String::new(),
            cursor_pos: 0,
            scroll_offset: 0,
            auto_scroll: true,
            ai_response: String::new(),
            ai_loading: false,
            binary_mode: false,
            history: VecDeque::new(),
            history_index: 0,
            ai_code_blocks: Vec::new(),
            ai_code_selection: usize::MAX,
            ai_clipboard_feedback: None,
            ai_context: String::new(),
            ai_scroll_offset: 0,
            ai_auto_scroll: true,
            pending_archive: String::new(),
        }
    }

    #[test]
    fn push_output_mantiene_limite_y_acumula_archivo() {
        let mut agente = test_agente();

        agente.push_output(&"a".repeat(MAX_OUTPUT_BYTES + 10));

        assert!(
            agente.terminal_output.len() <= MAX_OUTPUT_BYTES,
            "buffer quedó en {} bytes",
            agente.terminal_output.len()
        );

        let archived = agente
            .take_pending_archive()
            .expect("el recorte debe dejar texto pendiente");
        assert!(!archived.is_empty());
        assert!(agente.take_pending_archive().is_none());
    }

    #[test]
    fn aviso_binario_tambien_respeta_limite() {
        let mut agente = test_agente();

        // Llenamos el buffer justo hasta el límite, sin recorte.
        agente.push_output(&"x".repeat(MAX_OUTPUT_BYTES));
        assert_eq!(agente.terminal_output.len(), MAX_OUTPUT_BYTES);

        // El aviso binario empuja el buffer sobre el límite y debe recortarse.
        agente.append_terminal_output(b"\0");

        assert!(
            agente.terminal_output.len() <= MAX_OUTPUT_BYTES,
            "buffer quedó en {} bytes",
            agente.terminal_output.len()
        );
        assert!(agente.binary_mode);
        assert!(agente.take_pending_archive().is_some());
    }

    // ── Test 1: dentro del límite → no recorta ────────────────────────────
    #[test]
    fn no_recorta_si_esta_dentro_del_limite() {
        let buffer = "a".repeat(MAX_OUTPUT_BYTES);
        assert!(
            archive_split_index(&buffer).is_none(),
            "No debe recortar con len == MAX_OUTPUT_BYTES"
        );
    }

    // ── Test 2: un byte sobre el límite → recorta ─────────────────────────
    #[test]
    fn recorta_con_un_byte_de_exceso() {
        let buffer = "a".repeat(MAX_OUTPUT_BYTES + 1);
        assert!(
            archive_split_index(&buffer).is_some(),
            "Debe recortar con len == MAX_OUTPUT_BYTES + 1"
        );
    }

    // ── Test 3: invariante de tamaño en los tres casos críticos ──────────
    //
    // Este test fallaría con la implementación anterior porque:
    // - Caso A: '\n' al principio → rfind lo encontraba y el buffer final
    //   quedaba casi tan grande como el original (> MAX_OUTPUT_BYTES).
    // - Caso B: sin '\n' → split_byte = 0 → no recortaba nada.
    #[test]
    fn buffer_queda_dentro_del_limite_siempre() {
        // Caso A: único '\n' muy atrás (peor caso del bug original)
        let mut buffer_a = format!("x\n{}", "a".repeat(MAX_OUTPUT_BYTES));
        archive_old_output(&mut buffer_a).expect("debe archivar");
        assert!(
            buffer_a.len() <= MAX_OUTPUT_BYTES,
            "CASO A: buffer quedó en {} bytes (máx {})",
            buffer_a.len(),
            MAX_OUTPUT_BYTES
        );

        // Caso B: sin ningún '\n'
        let mut buffer_b = "z".repeat(MAX_OUTPUT_BYTES + 10_000);
        archive_old_output(&mut buffer_b).expect("debe archivar");
        assert!(
            buffer_b.len() <= MAX_OUTPUT_BYTES,
            "CASO B: buffer quedó en {} bytes (máx {})",
            buffer_b.len(),
            MAX_OUTPUT_BYTES
        );

        // Caso C: muchos '\n' normales (caso habitual)
        let mut buffer_c = "output de ls -la\n".repeat(3_500); // ~60 KB → supera limite
        // aseguramos que supere el límite
        buffer_c.push_str(&"extra".repeat(10_000));
        archive_old_output(&mut buffer_c).expect("debe archivar");
        assert!(
            buffer_c.len() <= MAX_OUTPUT_BYTES,
            "CASO C: buffer quedó en {} bytes (máx {})",
            buffer_c.len(),
            MAX_OUTPUT_BYTES
        );
    }

    // ── Test 4: UTF-8 multibyte sin ningún '\n' ───────────────────────────
    //
    // "中" ocupa 3 bytes. `len - KEEP_OUTPUT_BYTES` puede caer en el byte 1
    // ó 2 de un carácter, lo que causaba panic con `buffer[..offset]`.
    #[test]
    fn multibyte_sin_newline_no_panica_y_queda_dentro_del_limite() {
        // 7000 * 18 bytes = 126_000 bytes, sin ningún '\n'
        let mut buffer = "中文字符测试".repeat(7_000);
        assert!(buffer.len() > MAX_OUTPUT_BYTES);
        assert!(!buffer.contains('\n'));

        let archived = archive_old_output(&mut buffer).expect("debe archivar");

        // Si llegamos aquí sin panic, el slice fue seguro.
        assert!(!archived.is_empty());
        assert!(buffer.len() <= MAX_OUTPUT_BYTES);
        // Ambas partes son UTF-8 válido (invariante de String, pero lo hacemos explícito)
        assert!(std::str::from_utf8(archived.as_bytes()).is_ok());
        assert!(std::str::from_utf8(buffer.as_bytes()).is_ok());
    }

    // ── Test 5: offset exactamente en medio de un carácter multibyte ──────
    //
    // 33334 * 3 = 100_002 bytes; + '!' = 100_003 bytes.
    // 100_003 - 50_000 = 50_003; 50_003 % 3 = 2 → byte 2 (interior) de "中".
    #[test]
    fn offset_en_medio_de_multibyte_no_panica() {
        let mut buffer = "中".repeat(33_334);
        buffer.push('!');
        assert!(buffer.len() > MAX_OUTPUT_BYTES);

        let result = archive_old_output(&mut buffer);

        assert!(result.is_some());
        assert!(buffer.len() <= MAX_OUTPUT_BYTES);
    }

    // ── Test 6: el aviso aparece al principio del buffer recortado ────────
    #[test]
    fn aviso_esta_presente_despues_del_recorte() {
        let mut buffer = "a".repeat(MAX_OUTPUT_BYTES + 1);
        archive_old_output(&mut buffer).unwrap();
        // ARCHIVE_NOTICE tiene espacios de indentación al inicio de las líneas 2 y 3;
        // verificamos solo la primera línea que es la más distintiva.
        assert!(
            buffer.starts_with("[!] [SISTEMA] Buffer"),
            "El aviso debe aparecer al principio del buffer recortado"
        );
    }

    // ── Test 7: múltiples recortes consecutivos ───────────────────────────
    //
    // Simula un agente que manda datos en chunks continuos.
    // Cada vez que el buffer supera el límite se recorta.
    #[test]
    fn multiples_recortes_consecutivos_mantienen_invariante() {
        let mut buffer = String::new();

        for i in 0..20 {
            // Cada chunk agrega ~15 KB de texto ASCII
            let chunk = format!("chunk_{:03}_datos_de_red_", i).repeat(600);
            buffer.push_str(&chunk);

            if buffer.len() > MAX_OUTPUT_BYTES {
                archive_old_output(&mut buffer);
            }

            assert!(
                buffer.len() <= MAX_OUTPUT_BYTES,
                "Tras chunk {i}: buffer quedó en {} bytes",
                buffer.len()
            );
        }
    }

    // ── Test 8: archive_split_index garantiza que la cola + aviso caben ───
    #[test]
    fn split_index_garantiza_que_la_cola_mas_aviso_caben() {
        let buffer = format!("x\n{}", "y".repeat(MAX_OUTPUT_BYTES));
        let split = archive_split_index(&buffer).expect("debe haber split");

        let cola_len = buffer.len() - split;
        let total = cola_len + ARCHIVE_NOTICE.len();

        assert!(
            total <= MAX_OUTPUT_BYTES,
            "cola ({cola_len}) + aviso ({}) = {total} > {MAX_OUTPUT_BYTES}",
            ARCHIVE_NOTICE.len()
        );
    }
}
