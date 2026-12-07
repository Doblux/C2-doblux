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

/// Marcador de fin de comando emitido por c2_client. El cliente lo escribe
/// como `\n__C2_CMD_END__:<code>\n`; el parser tolera que el `\n` inicial
/// haya quedado en un chunk anterior.
const CMD_END_MARKER: &[u8] = b"__C2_CMD_END__:";

/// Un exit code nunca es tan largo. Si no aparece `\n` después de esto, el
/// texto no era un marcador y se muestra en vez de retenerlo para siempre.
const MAX_CMD_CODE_LEN: usize = 16;

// ── Detección de salida binaria ───────────────────────────────────────────────
//
// El detector es incremental: los reads de TCP no respetan límites de UTF-8 ni
// de secuencias ANSI. Por eso no alcanza con mirar cada chunk aislado. El estado
// se conserva por agente y se resetea al limpiar o al enviar un comando nuevo.

/// Máximo de bytes que ignoramos dentro de una misma secuencia de escape.
/// Evita que un ESC suelto seguido de datos binarios silencie el detector
/// durante todo el resto del stream.
const MAX_ESCAPE_SEQ_BYTES: u32 = 16_384;

/// Ventana de evidencia. Al llenarse sin decidir, se descarta para no acumular
/// controles aislados durante horas.
const BINARY_WINDOW_BYTES: u32 = 4_096;

/// Mínimo de bytes completos antes de decidir por proporción. Las muestras
/// chicas solo se marcan si la evidencia es muy fuerte.
const BINARY_MIN_SAMPLE_BYTES: u32 = 64;

// Umbrales conservadores: el texto normal no tiene controles raros y, si es
// UTF-8, no tiene bytes inválidos. Un texto en encoding legacy (por ejemplo
// Latin-1) puede tener bytes inválidos, pero no controles; por eso se exige
// una proporción muy alta de inválidos para marcarlo sin otras señales.
const CONTROL_RATIO_PERCENT: u32 = 10;
const INVALID_UTF8_RATIO_PERCENT: u32 = 60;
const MIXED_RATIO_PERCENT: u32 = 5;
const STRONG_EVIDENCE_BYTES: u32 = 4;
const STRONG_EVIDENCE_PERCENT: u32 = 30;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum EscapeState {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    OscEscape,
    ControlString,
    ControlStringEscape,
}

/// Clasificador de binario con estado entre chunks.
///
/// No es un emulador de terminal: solo distingue bytes que pertenecen a texto
/// UTF-8/ANSI válido de bytes de control o UTF-8 inválido que sugieren datos
/// binarios.
#[derive(Debug, Default)]
pub(crate) struct BinaryDetector {
    /// Bytes de una secuencia UTF-8 que quedó incompleta al final del chunk.
    pending_utf8: Vec<u8>,
    /// Continuaciones UTF-8 que todavía faltan para completar la secuencia.
    utf8_need: u8,
    /// Rango permitido para la primera continuación (evita overlong/surrogates).
    utf8_second_min: u8,
    utf8_second_max: u8,
    utf8_check_second: bool,
    /// Estado del parser ANSI, persistente entre chunks.
    escape: EscapeState,
    escape_len: u32,
    /// Evidencia acumulada en la ventana actual.
    control_bytes: u32,
    invalid_utf8_bytes: u32,
    scanned_bytes: u32,
}

impl BinaryDetector {
    /// Descarta todo el estado. Se usa al limpiar la pantalla o al enviar un
    /// comando nuevo, para no arrastrar evidencia de una salida anterior.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Procesa un chunk y devuelve `true` si debe tratarse como binario.
    pub(crate) fn feed(&mut self, data: &[u8]) -> bool {
        let mut i = 0;

        while i < data.len() {
            let byte = data[i];

            // NUL no aparece en salida de terminal de texto y es la señal más
            // fuerte. No depende de la ventana ni del estado del parser.
            if byte == 0 {
                // El NUL invalida cualquier secuencia a medias: arrancamos de
                // cero para el próximo chunk, que decidirá si vuelve el texto.
                self.reset();
                return true;
            }

            // Dentro de una secuencia ANSI no se valida UTF-8 byte a byte:
            // OSC y DCS pueden contener texto o payloads que no son UTF-8.
            if self.escape != EscapeState::Ground {
                self.scan_ansi_byte(byte);
                i += 1;
                continue;
            }

            // Continuación de una secuencia UTF-8 empezada en un chunk previo.
            if self.utf8_need > 0 {
                let in_range = if self.utf8_check_second {
                    (self.utf8_second_min..=self.utf8_second_max).contains(&byte)
                } else {
                    (0x80..=0xBF).contains(&byte)
                };

                if in_range {
                    self.pending_utf8.push(byte);
                    self.utf8_need -= 1;
                    self.utf8_check_second = false;
                    if self.utf8_need == 0 {
                        self.scanned_bytes += self.pending_utf8.len() as u32;
                        self.pending_utf8.clear();
                    }
                    i += 1;
                    continue;
                }

                // La secuencia quedó truncada por un byte que no es
                // continuación válida: contamos lo pendiente como inválido y
                // reprocesamos el byte actual como si fuera un inicio nuevo.
                self.invalid_utf8_bytes += self.pending_utf8.len() as u32;
                self.scanned_bytes += self.pending_utf8.len() as u32;
                self.pending_utf8.clear();
                self.utf8_need = 0;
                self.utf8_check_second = false;
                continue;
            }

            match byte {
                b'\x1b' => {
                    self.scanned_bytes += 1;
                    self.escape = EscapeState::Escape;
                    self.escape_len = 0;
                }
                // Controles con semántica de texto/terminal esperada.
                0x07..=0x0D => {
                    self.scanned_bytes += 1;
                }
                0x20..=0x7E => {
                    self.scanned_bytes += 1;
                }
                // Controles C0 no esperados y DEL: evidencia, no decisión
                // inmediata (un chunk chico puede traer uno solo).
                0x01..=0x06 | 0x0E..=0x1A | 0x1C..=0x1F | 0x7F => {
                    self.scanned_bytes += 1;
                    self.control_bytes += 1;
                }
                // Inicios UTF-8 válidos. Se cuentan recién al completarse.
                0xC2..=0xDF => self.start_utf8(byte, 1, 0x80, 0xBF),
                0xE0 => self.start_utf8(byte, 2, 0xA0, 0xBF),
                0xE1..=0xEC | 0xEE..=0xEF => self.start_utf8(byte, 2, 0x80, 0xBF),
                0xED => self.start_utf8(byte, 2, 0x80, 0x9F),
                0xF0 => self.start_utf8(byte, 3, 0x90, 0xBF),
                0xF1..=0xF3 => self.start_utf8(byte, 3, 0x80, 0xBF),
                0xF4 => self.start_utf8(byte, 3, 0x80, 0x8F),
                // 0x80..=0xC1 y 0xF5..=0xFF no son inicios UTF-8 válidos.
                _ => {
                    self.scanned_bytes += 1;
                    self.invalid_utf8_bytes += 1;
                }
            }

            i += 1;
        }

        self.evaluate()
    }

    fn start_utf8(&mut self, byte: u8, need: u8, second_min: u8, second_max: u8) {
        self.pending_utf8.clear();
        self.pending_utf8.push(byte);
        self.utf8_need = need;
        self.utf8_second_min = second_min;
        self.utf8_second_max = second_max;
        self.utf8_check_second = true;
    }

    fn scan_ansi_byte(&mut self, byte: u8) {
        self.scanned_bytes += 1;
        self.escape_len = self.escape_len.saturating_add(1);

        if self.escape_len > MAX_ESCAPE_SEQ_BYTES {
            self.escape = EscapeState::Ground;
            self.escape_len = 0;
            return;
        }

        // Los controles C0 que no son parte normal de una secuencia ANSI
        // también son evidencia. NUL ya se manejó antes de entrar acá.
        if byte != 0x1B && ((byte < 0x20 && !is_allowed_text_control(byte)) || byte == 0x7F) {
            self.control_bytes += 1;
        }

        // CSI y los escapes cortos deben ser ASCII. Un byte alto ahí indica
        // corrupción o datos binarios. En OSC/DCS no se valida: pueden llevar
        // texto UTF-8 legítimo o payloads de aplicaciones.
        if byte >= 0x80
            && matches!(
                self.escape,
                EscapeState::Escape | EscapeState::EscapeIntermediate | EscapeState::Csi
            )
        {
            self.invalid_utf8_bytes += 1;
        }

        self.escape = match self.escape {
            EscapeState::OscEscape => match byte {
                b'\\' => EscapeState::Ground,
                0x1B => EscapeState::OscEscape,
                _ => EscapeState::Osc,
            },
            EscapeState::ControlStringEscape => match byte {
                b'\\' => EscapeState::Ground,
                0x1B => EscapeState::ControlStringEscape,
                _ => EscapeState::ControlString,
            },
            EscapeState::Ground => EscapeState::Ground,
            EscapeState::Osc => match byte {
                0x07 => EscapeState::Ground,
                0x1B => EscapeState::OscEscape,
                _ => EscapeState::Osc,
            },
            EscapeState::ControlString => match byte {
                0x1B => EscapeState::ControlStringEscape,
                _ => EscapeState::ControlString,
            },
            _ if byte == 0x1B => {
                self.escape_len = 0;
                EscapeState::Escape
            }
            EscapeState::Escape => match byte {
                b'[' => EscapeState::Csi,
                b']' => EscapeState::Osc,
                b'P' | b'X' | b'^' | b'_' => EscapeState::ControlString,
                0x20..=0x2F => EscapeState::EscapeIntermediate,
                0x30..=0x7E => EscapeState::Ground,
                _ => EscapeState::Ground,
            },
            EscapeState::EscapeIntermediate => match byte {
                0x20..=0x2F => EscapeState::EscapeIntermediate,
                0x30..=0x7E => EscapeState::Ground,
                _ => EscapeState::Ground,
            },
            EscapeState::Csi => {
                if (0x40..=0x7E).contains(&byte) {
                    EscapeState::Ground
                } else {
                    EscapeState::Csi
                }
            }
        };

        if self.escape == EscapeState::Ground {
            self.escape_len = 0;
        }
    }

    fn evaluate(&mut self) -> bool {
        let total = self.scanned_bytes;
        if total == 0 {
            return false;
        }

        let suspicious = self.control_bytes.saturating_add(self.invalid_utf8_bytes);
        let control_pct = self.control_bytes.saturating_mul(100) / total;
        let invalid_pct = self.invalid_utf8_bytes.saturating_mul(100) / total;

        let strong = suspicious >= STRONG_EVIDENCE_BYTES
            && suspicious.saturating_mul(100) >= total.saturating_mul(STRONG_EVIDENCE_PERCENT);

        let by_ratio = total >= BINARY_MIN_SAMPLE_BYTES
            && (control_pct >= CONTROL_RATIO_PERCENT
                || invalid_pct >= INVALID_UTF8_RATIO_PERCENT
                || (control_pct >= MIXED_RATIO_PERCENT && invalid_pct >= MIXED_RATIO_PERCENT));

        let binary = strong || by_ratio;

        if binary {
            // Un chunk marcado como binario invalida secuencias a medias:
            // el próximo chunk se evalúa desde cero.
            self.reset();
        } else if total >= BINARY_WINDOW_BYTES {
            self.reset_evidence();
        }

        binary
    }

    fn reset_evidence(&mut self) {
        self.control_bytes = 0;
        self.invalid_utf8_bytes = 0;
        self.scanned_bytes = 0;
    }
}

fn is_allowed_text_control(byte: u8) -> bool {
    matches!(byte, 0x07 | 0x08 | 0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x1B)
}

// ── Decodificador de texto con estado ────────────────────────────────────────
//
// TCP no respeta límites de UTF-8 ni de ANSI. Convertir cada chunk por separado
// con `from_utf8_lossy` produce U+FFFD en caracteres partidos y deja escapar
// restos literales de secuencias ANSI. Este decodificador conserva únicamente
// los bytes incompletos y el estado del parser entre llamadas.

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum DecoderAnsiState {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    OscEscape,
    ControlString,
    ControlStringEscape,
}

#[derive(Debug, Default)]
pub(crate) struct TextDecoder {
    /// Bytes UTF-8 incompletos al final del chunk anterior.
    pending: Vec<u8>,
    /// Estado del parser ANSI, persistente entre chunks.
    ansi: DecoderAnsiState,
    /// Largo de la secuencia actual. Evita que un ESC sin terminar silencie
    /// toda la salida restante.
    escape_len: u32,
}

impl TextDecoder {
    pub(crate) fn reset(&mut self) {
        self.pending.clear();
        self.ansi = DecoderAnsiState::Ground;
        self.escape_len = 0;
    }

    /// Decodifica `data`, completando secuencias partidas con lo que quedó
    /// pendiente del chunk anterior. Devuelve texto limpio, sin ANSI ni CR/BS.
    pub(crate) fn feed(&mut self, data: &[u8]) -> String {
        if data.is_empty() && self.pending.is_empty() {
            return String::new();
        }

        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(data);

        let mut out = String::with_capacity(buf.len());
        let mut i = 0;

        while i < buf.len() {
            if self.ansi != DecoderAnsiState::Ground {
                self.escape_len = self.escape_len.saturating_add(1);
                if self.escape_len > MAX_ESCAPE_SEQ_BYTES {
                    // Secuencia absurdamente larga o nunca terminada: la
                    // damos por abandonada y reprocesamos este byte como texto.
                    self.ansi = DecoderAnsiState::Ground;
                    self.escape_len = 0;
                    continue;
                }
            } else {
                self.escape_len = 0;
            }

            match self.ansi {
                DecoderAnsiState::Ground => {
                    // Procesamos texto hasta el próximo ESC (ASCII, nunca
                    // aparece dentro de una secuencia UTF-8 multibyte).
                    let rest = &buf[i..];
                    let next_escape = rest.iter().position(|&b| b == 0x1b);
                    let end = next_escape.map_or(buf.len(), |p| i + p);

                    if end > i {
                        let chunk = &buf[i..end];
                        match std::str::from_utf8(chunk) {
                            Ok(texto) => push_decoded_text(&mut out, texto),
                            Err(e) => {
                                // `valid_up_to` siempre cae en un límite de
                                // carácter, así que este prefijo es UTF-8 válido.
                                let valid = &chunk[..e.valid_up_to()];
                                // SAFETY: from_utf8 acaba de validar el prefijo.
                                push_decoded_text(&mut out, unsafe {
                                    std::str::from_utf8_unchecked(valid)
                                });

                                let error_len = e.error_len();
                                if error_len.is_none() && end == buf.len() {
                                    // Secuencia incompleta al final: la
                                    // completamos con el próximo chunk.
                                    self.pending = chunk[e.valid_up_to()..].to_vec();
                                    self.ansi = DecoderAnsiState::Ground;
                                    return out;
                                }

                                out.push('\u{FFFD}');
                                let skip = error_len.unwrap_or(1).max(1);
                                i += e.valid_up_to() + skip;
                                continue;
                            }
                        }
                    }

                    i = end;
                    if i < buf.len() {
                        // El byte actual es ESC; el próximo decide el tipo.
                        self.ansi = DecoderAnsiState::Escape;
                        i += 1;
                    }
                }
                DecoderAnsiState::Escape => {
                    let b = buf[i];
                    i += 1;
                    self.ansi = match b {
                        b'[' => DecoderAnsiState::Csi,
                        b']' => DecoderAnsiState::Osc,
                        // DCS, SOS, PM y APC: payload hasta ST (ESC \).
                        b'P' | b'X' | b'^' | b'_' => DecoderAnsiState::ControlString,
                        0x20..=0x2F => DecoderAnsiState::EscapeIntermediate,
                        0x30..=0x7E => DecoderAnsiState::Ground,
                        _ => DecoderAnsiState::Ground,
                    };
                }
                DecoderAnsiState::EscapeIntermediate => {
                    let b = buf[i];
                    i += 1;
                    self.ansi = match b {
                        0x20..=0x2F => DecoderAnsiState::EscapeIntermediate,
                        _ => DecoderAnsiState::Ground,
                    };
                }
                DecoderAnsiState::Csi => {
                    let b = buf[i];
                    i += 1;
                    // Byte final de CSI.
                    if (0x40..=0x7E).contains(&b) {
                        self.ansi = DecoderAnsiState::Ground;
                    }
                }
                DecoderAnsiState::Osc => {
                    let b = buf[i];
                    i += 1;
                    match b {
                        0x07 => self.ansi = DecoderAnsiState::Ground,
                        0x1b => self.ansi = DecoderAnsiState::OscEscape,
                        _ => {}
                    }
                }
                DecoderAnsiState::OscEscape => {
                    let b = buf[i];
                    i += 1;
                    self.ansi = match b {
                        b'\\' => DecoderAnsiState::Ground,
                        0x1b => DecoderAnsiState::OscEscape,
                        _ => DecoderAnsiState::Osc,
                    };
                }
                DecoderAnsiState::ControlString => {
                    let b = buf[i];
                    i += 1;
                    if b == 0x1b {
                        self.ansi = DecoderAnsiState::ControlStringEscape;
                    }
                }
                DecoderAnsiState::ControlStringEscape => {
                    let b = buf[i];
                    i += 1;
                    self.ansi = match b {
                        b'\\' => DecoderAnsiState::Ground,
                        0x1b => DecoderAnsiState::ControlStringEscape,
                        _ => DecoderAnsiState::ControlString,
                    };
                }
            }
        }

        out
    }
}

fn push_decoded_text(out: &mut String, texto: &str) {
    for c in texto.chars() {
        match c {
            '\n' | '\t' => out.push(c),
            '\r' | '\u{0008}' => {}
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
}

/// Largo del sufijo de `data` que todavía podría completarse como marcador.
fn marker_prefix_suffix_len(data: &[u8]) -> usize {
    let max = CMD_END_MARKER.len().min(data.len());
    (1..=max)
        .rev()
        .find(|&len| data.ends_with(&CMD_END_MARKER[..len]))
        .unwrap_or(0)
}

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
    /// True entre el envío de un comando y la llegada de su marcador de fin.
    pub waiting_output: bool,
    /// Sufijo retenido que puede ser el inicio de `CMD_END_MARKER`.
    pub(crate) marker_buf: Vec<u8>,
    pub terminal_input: String,
    pub cursor_pos: usize,
    pub scroll_offset: u16,
    pub auto_scroll: bool,
    pub ai_response: String,
    pub ai_loading: bool,
    /// Identificador del análisis en curso o del último iniciado. Las
    /// respuestas con un id distinto se descartan.
    pub ai_request_id: u64,
    pub binary_mode: bool,
    /// Estado del clasificador binario; evita falsos positivos cuando UTF-8 o
    /// las secuencias ANSI quedan partidos entre dos reads.
    pub(crate) binary_detector: BinaryDetector,
    /// Decodificador UTF-8/ANSI con estado entre chunks.
    pub(crate) text_decoder: TextDecoder,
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
    /// Construye un agente con estado inicial limpio. El llamador completa los
    /// datos de presentación (nombre, banner de conexión) cuando los tenga.
    pub fn new(id: ConnId, ip: String, tx_out: mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            id,
            ip,
            tx_out,
            nombre: String::new(),
            backup_nombre: None,
            terminal_output: String::new(),
            waiting_output: false,
            marker_buf: Vec::new(),
            terminal_input: String::new(),
            cursor_pos: 0,
            scroll_offset: 0,
            auto_scroll: true,
            ai_response: String::new(),
            ai_loading: false,
            ai_request_id: 0,
            binary_mode: false,
            binary_detector: BinaryDetector::default(),
            text_decoder: TextDecoder::default(),
            history: VecDeque::new(),
            history_index: 0,
            ai_code_blocks: Vec::new(),
            ai_code_selection: NO_CODE_SELECTION,
            ai_clipboard_feedback: None,
            ai_context: String::new(),
            ai_scroll_offset: 0,
            ai_auto_scroll: true,
            pending_archive: String::new(),
        }
    }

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
        if self.nombre.trim().is_empty()
            && let Some(respaldo) = &self.backup_nombre
        {
            self.nombre = respaldo.clone();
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

        // Solo limpiamos si el buffer es exactamente "clear" o "cls". Antes se
        // hacía trim(), así que entradas como " clear " o "\nclear" se
        // interceptaban localmente en vez de enviarse al agente remoto.
        if matches!(self.terminal_input.as_str(), "clear" | "cls") {
            let cmd = std::mem::take(&mut self.terminal_input);
            self.terminal_output.clear();
            self.scroll_offset = 0;
            self.auto_scroll = true;
            self.binary_mode = false;
            self.binary_detector.reset();
            self.text_decoder.reset();
            self.waiting_output = false;
            self.cursor_pos = 0;
            self.guardar_en_historial(cmd);
            return Ok(());
        }

        let mut payload = self.terminal_input.as_bytes().to_vec();
        if payload.last() != Some(&b'\n') {
            payload.push(b'\n');
        }

        // c2_client ignora las líneas vacías: si no queda ningún comando, no
        // habrá marcador y el indicador de espera quedaría encendido para siempre.
        let tiene_comando = self
            .terminal_input
            .lines()
            .any(|linea| !linea.trim_end_matches('\r').is_empty());

        match self.tx_out.try_send(payload) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                return Err("cola de envío llena (agente saturado)".to_string());
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                return Err("conexión cerrada (tx_out)".to_string());
            }
        }

        self.waiting_output = tiene_comando;

        let texto_enviado = self.terminal_input.trim_end_matches('\n').to_string();
        self.push_output(&format!("[>] {}\n", texto_enviado));

        self.guardar_en_historial(texto_enviado);

        self.terminal_input.clear();
        self.cursor_pos = 0;
        self.auto_scroll = true;
        self.binary_mode = false;
        self.binary_detector.reset();
        self.text_decoder.reset();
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

    /// Quita del stream crudo los marcadores de fin de comando. Devuelve los
    /// bytes que deben procesarse normalmente y si se consumió algún marcador.
    ///
    /// Se hace antes del detector binario y del decoder UTF-8/ANSI para que un
    /// comando con salida binaria tampoco pierda su marcador.
    fn strip_command_markers(&mut self, data: &[u8]) -> (Vec<u8>, bool) {
        if data.is_empty() && self.marker_buf.is_empty() {
            return (Vec::new(), false);
        }

        let mut buf = std::mem::take(&mut self.marker_buf);
        buf.extend_from_slice(data);

        let mut limpio = Vec::with_capacity(buf.len());
        let mut inicio = 0usize;
        let mut encontrado = false;

        while let Some(rel) = buf[inicio..]
            .windows(CMD_END_MARKER.len())
            .position(|w| w == CMD_END_MARKER)
        {
            let pos = inicio + rel;
            let preceded_by_nl = pos > 0 && buf[pos - 1] == b'\n';
            if pos > 0 && !preceded_by_nl {
                // No es el marcador del protocolo: lo dejamos pasar.
                let end = pos + CMD_END_MARKER.len();
                limpio.extend_from_slice(&buf[inicio..end]);
                inicio = end;
                continue;
            }

            let mut start = if preceded_by_nl { pos - 1 } else { pos };
            // En Windows el marcador llega con CRLF: se quita también el \r
            // para no dejar un retorno de carro visible en la salida.
            if start > 0 && buf[start - 1] == b'\r' {
                start -= 1;
            }
            let after_prefix = pos + CMD_END_MARKER.len();
            let Some(nl) = buf[after_prefix..].iter().position(|&b| b == b'\n') else {
                if buf.len() - after_prefix >= MAX_CMD_CODE_LEN {
                    // Demasiado largo para ser un exit code: no era marcador.
                    limpio.extend_from_slice(&buf[inicio..after_prefix]);
                    inicio = after_prefix;
                    continue;
                }
                // Marcador partido: retenemos desde su `\n` inicial si está
                // en este chunk, o desde el token si ya se mostró antes.
                limpio.extend_from_slice(&buf[inicio..start]);
                self.marker_buf.extend_from_slice(&buf[start..]);
                return (limpio, encontrado);
            };

            let code = &buf[after_prefix..after_prefix + nl];
            let code = code.strip_suffix(b"\r").unwrap_or(code);
            let digits = if code.first() == Some(&b'-') {
                &code[1..]
            } else {
                code
            };
            let valido = !digits.is_empty() && digits.iter().all(|b| b.is_ascii_digit());

            if valido {
                limpio.extend_from_slice(&buf[inicio..start]);
                encontrado = true;
                self.waiting_output = false;
                if start == pos && limpio.is_empty() {
                    // El `\n` inicial del marcador se mostró en un chunk previo.
                    if self.terminal_output.ends_with('\n') {
                        self.terminal_output.pop();
                    }
                }
                inicio = after_prefix + nl + 1;
            } else {
                // No era el marcador: lo dejamos pasar como datos normales.
                let end = pos + CMD_END_MARKER.len();
                limpio.extend_from_slice(&buf[inicio..end]);
                inicio = end;
            }
        }

        let resto = &buf[inicio..];
        let hold = marker_prefix_suffix_len(resto);
        let split = resto.len() - hold;
        limpio.extend_from_slice(&resto[..split]);
        if hold > 0 {
            self.marker_buf.extend_from_slice(&resto[split..]);
        }

        (limpio, encontrado)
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

        let (data, marcador) = self.strip_command_markers(data);
        if data.is_empty() {
            if marcador && self.binary_mode {
                self.binary_mode = false;
                self.push_output("\n[!] <FIN BINARIO> Volviendo a salida de texto.\n");
            }
            return;
        }

        if self.looks_binary(&data) {
            if !self.binary_mode {
                self.binary_mode = true;
                // Lo que el decoder tuviera a medias pertenecía al stream de
                // texto anterior; no debe completarse con bytes binarios.
                self.text_decoder.reset();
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

        let texto = self.text_decoder.feed(&data);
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

    /// Clasifica el chunk actual como binario usando el estado acumulado.
    ///
    /// A diferencia de la versión anterior, no usa `from_utf8_lossy` por chunk:
    /// un carácter UTF-8 o una secuencia ANSI partida entre dos reads no cuenta
    /// como evidencia. Las secuencias ANSI válidas se ignoran y los bytes de
    /// control no esperados se acumulan en una ventana por agente.
    fn looks_binary(&mut self, data: &[u8]) -> bool {
        self.binary_detector.feed(data)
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
        ARCHIVE_NOTICE, Agente, BinaryDetector, MAX_ESCAPE_SEQ_BYTES, MAX_OUTPUT_BYTES,
        TextDecoder, archive_old_output, archive_split_index,
    };

    /// Construye un Agente mínimo para tests de buffer, sin red real.
    fn test_agente() -> Agente {
        let (tx_out, _rx_out) = tokio::sync::mpsc::channel(1);

        let mut agente = Agente::new(
            crate::conn::ConnId::test(1),
            "127.0.0.1:1".to_string(),
            tx_out,
        );
        agente.nombre = "test".to_string();
        agente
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

    // ── Detección binaria ─────────────────────────────────────────────────

    #[test]
    fn nul_es_binario_inmediato() {
        let mut detector = BinaryDetector::default();
        assert!(detector.feed(b"texto\0normal"));
    }

    #[test]
    fn texto_utf8_multibyte_no_es_binario() {
        let mut detector = BinaryDetector::default();
        assert!(!detector.feed("ñandú, 中文, emoji 😀\n".as_bytes()));
    }

    #[test]
    fn texto_con_ansi_no_es_binario() {
        let mut detector = BinaryDetector::default();
        let chunk = b"\x1b[31mhola\x1b[0m \x1b]0;titulo\x07\n\x1b[?25l";
        assert!(!detector.feed(chunk));
    }

    #[test]
    fn un_control_aislado_no_marca_binario() {
        let mut detector = BinaryDetector::default();
        // Un solo byte de control en un chunk chico no debe alcanzar el umbral.
        assert!(!detector.feed(b"hola\x01mundo"));
    }

    #[test]
    fn ansi_partido_en_cualquier_posicion_no_es_binario() {
        let secuencia = b"\x1b[38;2;255;0;0mhola\x1b[0m\x1b]0;titulo\x07";

        for split in 0..=secuencia.len() {
            let mut detector = BinaryDetector::default();
            assert!(
                !detector.feed(&secuencia[..split]),
                "primera parte del split {split} activó binario"
            );
            assert!(
                !detector.feed(&secuencia[split..]),
                "segunda parte del split {split} activó binario"
            );
        }
    }

    #[test]
    fn utf8_partido_byte_a_byte_no_es_binario() {
        let mut detector = BinaryDetector::default();

        for byte in "中文áéíóú😀".as_bytes() {
            assert!(
                !detector.feed(&[*byte]),
                "el byte {byte:#04x} activó binario"
            );
        }
    }

    #[test]
    fn ansi_partido_no_es_binario() {
        let mut detector = BinaryDetector::default();
        let chunks: [&[u8]; 8] = [
            b"\x1b",
            b"[3",
            b"1mhola",
            b"\x1b]0;t",
            "ítulo ñ".as_bytes(),
            b"\x1b",
            b"\\",
            b"mundo",
        ];

        for chunk in chunks {
            assert!(!detector.feed(chunk), "el chunk {chunk:?} activó binario");
        }
    }

    #[test]
    fn continuacion_utf8_aislada_no_es_binario() {
        let mut detector = BinaryDetector::default();
        // Un read que empieza con un byte de continuación no debe bastar para
        // marcar binario; el byte de inicio pudo haber quedado en el chunk previo.
        assert!(!detector.feed(&[0xB8]));
    }

    #[test]
    fn binario_con_controles_no_es_texto() {
        let mut detector = BinaryDetector::default();
        let mut chunk = Vec::new();

        for _ in 0..32 {
            chunk.extend_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06]);
        }

        assert!(detector.feed(&chunk));
    }

    #[test]
    fn binario_por_controles_en_chunks_chicos_se_detecta() {
        let mut detector = BinaryDetector::default();
        let mut marcado = false;

        // Los controles llegan de a un byte, como podría partir TCP un stream.
        for _ in 0..8 {
            marcado |= detector.feed(&[0x01]);
        }

        assert!(
            marcado,
            "los controles repartidos en chunks no se detectaron"
        );
    }

    #[test]
    fn binario_utf8_invalido_no_es_texto() {
        let mut detector = BinaryDetector::default();
        assert!(detector.feed(&[0xFF; 128]));
    }

    #[test]
    fn texto_latino1_no_se_confunde_con_binario() {
        let mut detector = BinaryDetector::default();
        // Latin-1: varios bytes altos inválidos en UTF-8, pero sin controles.
        let muestra = b"El ni\xf1o comi\xf3 pur\xe9 de pl\xe1tano y caf\xe9. ";

        for _ in 0..8 {
            assert!(!detector.feed(muestra), "Latin-1 marcado como binario");
        }
    }

    #[test]
    fn append_terminal_output_no_activa_binario_con_utf8_partido() {
        let mut agente = test_agente();

        for chunk in "ñandú 中文 😀\n".as_bytes().chunks(1) {
            agente.append_terminal_output(chunk);
            assert!(!agente.binary_mode, "el chunk {chunk:?} activó binario");
        }

        assert!(
            agente.terminal_output.contains("ñandú 中文 😀\n"),
            "el UTF-8 partido no se reconstruyó: {:?}",
            agente.terminal_output
        );
        assert!(!agente.terminal_output.contains('\u{fffd}'));
    }

    #[test]
    fn append_terminal_output_recupera_texto_tras_binario() {
        let mut agente = test_agente();

        agente.append_terminal_output(b"\0");
        assert!(agente.binary_mode);

        agente.append_terminal_output(b"texto normal\n");
        assert!(!agente.binary_mode);
        assert!(agente.terminal_output.contains("FIN BINARIO"));
    }

    #[test]
    fn decoder_reconstruye_utf8_partido_byte_a_byte() {
        let mut decoder = TextDecoder::default();
        let esperado = "ñandú 中文 😀 fin\n";
        let mut salida = String::new();

        for chunk in esperado.as_bytes().chunks(1) {
            salida.push_str(&decoder.feed(chunk));
        }

        assert_eq!(salida, esperado);
    }

    #[test]
    fn decoder_descarta_csi_partida_entre_chunks() {
        let mut decoder = TextDecoder::default();
        let mut salida = String::new();

        for chunk in [b"hola \x1b[3".as_slice(), b"1mrojo", b"\x1b[", b"0m fin\n"] {
            salida.push_str(&decoder.feed(chunk));
        }

        assert_eq!(salida, "hola rojo fin\n");
    }

    #[test]
    fn decoder_descarta_osc_partida_entre_chunks() {
        let mut decoder = TextDecoder::default();
        let mut salida = String::new();

        for chunk in [b"\x1b]0;titulo\x1b".as_slice(), b"\\ok\n"] {
            salida.push_str(&decoder.feed(chunk));
        }

        assert_eq!(salida, "ok\n");
    }

    #[test]
    fn decoder_descarta_dcs_y_escapes_intermedios() {
        let mut decoder = TextDecoder::default();
        let mut salida = String::new();

        for chunk in [
            b"a\x1b".as_slice(),
            b"(B",
            b"b\x1bP1;2",
            b"qpayload\x1b",
            b"\\c\n",
        ] {
            salida.push_str(&decoder.feed(chunk));
        }

        assert_eq!(salida, "abc\n");
    }

    #[test]
    fn decoder_abandona_una_secuencia_ansi_interminable() {
        let mut decoder = TextDecoder::default();
        let mut salida = decoder.feed(b"\x1b]");

        // OSC sin terminador: pasado el límite, el resto se procesa como texto
        // en vez de quedar oculto para siempre.
        let relleno = vec![b'x'; MAX_ESCAPE_SEQ_BYTES as usize + 10];
        salida.push_str(&decoder.feed(&relleno));
        salida.push_str(&decoder.feed(b"texto\n"));

        assert!(salida.contains("texto"), "salida: {salida:?}");
    }

    #[test]
    fn decoder_reemplaza_utf8_invalido_y_sigue_con_texto() {
        let mut decoder = TextDecoder::default();
        let salida = decoder.feed(b"a\xffb\n");
        assert_eq!(salida, "a\u{fffd}b\n");
    }

    #[test]
    fn solo_clear_exacto_limpia_localmente() {
        let mut agente = test_agente();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        agente.tx_out = tx;
        agente.push_output("salida previa\n");

        agente.terminal_input = " clear ".to_string();
        agente.cursor_pos = agente.terminal_input.len();
        agente.send_command().unwrap();

        // No debe limpiar el buffer local y sí debe enviar los bytes exactos.
        assert!(agente.terminal_output.contains("salida previa"));
        assert!(agente.terminal_output.contains("[>]  clear"));
        assert!(agente.waiting_output);
        let enviado = rx.try_recv().unwrap();
        assert_eq!(enviado, b" clear \n");

        agente.terminal_input = "clear".to_string();
        agente.cursor_pos = 5;
        agente.send_command().unwrap();
        assert!(agente.terminal_output.is_empty());
        assert!(!agente.waiting_output);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn salida_larga_mantiene_la_espera_hasta_el_marcador() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        agente.append_terminal_output(b"linea 1\n");
        assert!(agente.waiting_output);
        agente.append_terminal_output(b"linea 2\n");
        assert!(agente.waiting_output);

        agente.append_terminal_output(b"\n__C2_CMD_END__:0\n");

        assert_eq!(agente.terminal_output, "linea 1\nlinea 2\n");
        assert!(!agente.waiting_output);
    }

    #[test]
    fn marcador_completo_se_oculta_y_limpia_la_espera() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        agente.append_terminal_output(b"hola\n\n__C2_CMD_END__:0\n");

        assert_eq!(agente.terminal_output, "hola\n");
        assert!(!agente.waiting_output);
    }

    #[test]
    fn marcador_partido_entre_chunks_se_oculta() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        for chunk in b"salida\n\n__C2_CMD_END__:3\n".chunks(1) {
            agente.append_terminal_output(chunk);
        }

        assert_eq!(agente.terminal_output, "salida\n");
        assert!(!agente.waiting_output);
    }

    #[test]
    fn marcador_con_crlf_se_oculta() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        agente.append_terminal_output(b"hola\r\n\r\n__C2_CMD_END__:0\r\n");
        assert_eq!(agente.terminal_output, "hola\n");
        assert!(!agente.waiting_output);

        agente.append_terminal_output(b"sin salto\r\n__C2_CMD_END__:1\r\n");
        assert_eq!(agente.terminal_output, "hola\nsin salto");
    }

    #[test]
    fn marcador_pegado_al_final_no_deja_restos() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        agente.append_terminal_output(b"sin salto\n__C2_CMD_END__:1\n");

        assert_eq!(agente.terminal_output, "sin salto");
        assert!(!agente.waiting_output);
    }

    #[test]
    fn texto_que_parece_marcador_no_se_pierde() {
        let mut agente = test_agente();

        agente.append_terminal_output(b"hola\n__C2");
        assert_eq!(agente.terminal_output, "hola\n");

        agente.append_terminal_output(b"_nada\nfin");
        assert_eq!(agente.terminal_output, "hola\n__C2_nada\nfin");
    }

    #[test]
    fn marcador_coalescido_con_salida_binaria_limpia_la_espera() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        // El NUL garantiza la clasificación binaria; el marcador viene en el
        // mismo read, que antes se descartaba entero.
        agente.append_terminal_output(b"\0binario\n__C2_CMD_END__:0\n");

        assert!(!agente.waiting_output);
        assert!(agente.binary_mode);
        assert!(!agente.terminal_output.contains("__C2_CMD_END__"));
    }

    #[test]
    fn marcador_partido_tras_salida_binaria_limpia_la_espera() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        agente.append_terminal_output(b"\0binario\n__C2_CMD");
        assert!(agente.binary_mode);

        agente.append_terminal_output(b"_END__:7\n");

        assert!(!agente.waiting_output);
        assert!(
            !agente.binary_mode,
            "el fin del comando cierra el modo binario"
        );
    }

    #[test]
    fn marcador_se_oculta_en_cualquier_punto_de_corte() {
        let casos: &[(&[u8], &str)] = &[
            (
                b"linea uno\nlinea dos\n\n__C2_CMD_END__:42\n",
                "linea uno\nlinea dos\n",
            ),
            (b"sin salto\n__C2_CMD_END__:-1\n", "sin salto"),
        ];

        for &(flujo, esperado) in casos {
            for corte in 0..=flujo.len() {
                let mut agente = test_agente();
                agente.waiting_output = true;

                agente.append_terminal_output(&flujo[..corte]);
                agente.append_terminal_output(&flujo[corte..]);

                assert_eq!(agente.terminal_output, esperado, "corte en {corte}");
                assert!(!agente.waiting_output, "corte en {corte}");
            }
        }
    }

    #[test]
    fn lineas_vacias_no_dejan_la_espera_activa() {
        let mut agente = test_agente();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        agente.tx_out = tx;

        agente.terminal_input = "\n\n".to_string();
        agente.cursor_pos = 2;
        agente.send_command().unwrap();

        assert!(!agente.waiting_output);
        assert!(rx.try_recv().is_ok(), "el payload se envía igual");
    }

    #[test]
    fn marcador_con_codigo_invalido_se_muestra_y_no_limpia_la_espera() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        agente.append_terminal_output(b"eco\n__C2_CMD_END__:abc\n");

        assert!(agente.terminal_output.contains("__C2_CMD_END__:abc"));
        assert!(agente.waiting_output);
    }

    #[test]
    fn marcador_tardio_tras_clear_no_aparece() {
        let mut agente = test_agente();
        agente.waiting_output = true;

        agente.append_terminal_output(b"salida\n");
        agente.terminal_input = "clear".to_string();
        agente.cursor_pos = 5;
        agente.send_command().unwrap();
        assert!(!agente.waiting_output);

        agente.append_terminal_output(b"\n__C2_CMD_END__:0\n");
        assert!(!agente.terminal_output.contains("__C2_CMD_END__"));
    }
}
