// src/app.rs

use crate::agente::{Agente, BinaryDetector};
use crate::conn::ConnId;
use crate::theme::Theme;
use ratatui::layout::Rect;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

// ─── LayoutRects ─────────────────────────────────────────────────────────────

/// Rango visual (después del wrap) de un bloque de código dentro del panel IA.
#[derive(Clone, Debug)]
pub struct VisualCodeBlock {
    pub index: usize,
    pub start_row: u16,
    pub end_row: u16,
}

/// Estado de layout calculado por ui::draw en cada frame.
/// No forma parte del estado de dominio de la app.
#[derive(Default, Clone)]
pub struct LayoutRects {
    pub send_button_rect: Option<Rect>,
    pub output_rect: Option<Rect>,
    pub ai_panel_rect: Option<Rect>,
    pub ai_code_layout: Vec<VisualCodeBlock>,
    /// Offset de feedback que se usó al calcular ai_code_layout en este frame.
    /// Es 2 cuando hay ai_clipboard_feedback visible, 0 si no.
    /// `hit_test_code_block` lo usa para compensar las filas fijas.
    pub ai_feedback_offset: u16,
    /// Scroll que realmente se aplicó al panel IA en este frame. Puede ser el
    /// máximo (auto-scroll) o el offset manual clampeado. No usar el offset
    /// crudo del agente para el hit-test: el render puede haberlo recortado.
    pub ai_rendered_scroll: u16,
    /// Máximo scroll real del panel IA en este frame.
    pub ai_max_scroll: u16,
    /// Lo mismo para el panel de terminal.
    pub terminal_rendered_scroll: u16,
    pub terminal_max_scroll: u16,
}

impl LayoutRects {
    /// Hit-test: devuelve el índice del bloque de código bajo (col, row).
    ///
    /// El sistema de coordenadas de ai_code_layout usa filas visuales
    /// **absolutas dentro del contenido** (0 = primera línea del markdown,
    /// independientemente del scroll y del feedback de clipboard).
    ///
    /// Para convertir la fila de pantalla a fila de contenido usamos el scroll
    /// que **realmente aplicó el render** (`ai_rendered_scroll`), no el offset
    /// crudo del agente: con auto-scroll o con un offset fuera de rango, el
    /// Paragraph clampea y el hit-test debe usar el mismo valor.
    pub fn hit_test_code_block(&self, col: u16, row: u16) -> Option<usize> {
        let rect = self.ai_panel_rect?;

        let inner_x = rect.x.saturating_add(1);
        let inner_y = rect.y.saturating_add(1);
        let inner_w = rect.width.saturating_sub(2);
        let inner_h = rect.height.saturating_sub(2);

        let fuera_del_panel =
            col < inner_x || col >= inner_x + inner_w || row < inner_y || row >= inner_y + inner_h;

        if fuera_del_panel {
            return None;
        }

        // Fila relativa a la esquina superior del interior del panel.
        let screen_row = row - inner_y;

        // Primero sumamos el scroll (el Paragraph desplaza el cuerpo completo,
        // incluido el feedback) y recién después descontamos las filas de
        // feedback. Al revés se rompe cuando el scroll supera el offset: el
        // feedback ya está fuera de pantalla y no hay que seguir restándolo.
        let paragraph_row = screen_row.saturating_add(self.ai_rendered_scroll);

        // Si la fila visible cae dentro del bloque de feedback (siempre al
        // principio del cuerpo), no hay bloque de código ahí.
        if paragraph_row < self.ai_feedback_offset {
            return None;
        }

        // Fila dentro del contenido markdown.
        let content_row = paragraph_row - self.ai_feedback_offset;

        self.ai_code_layout
            .iter()
            .find(|bloque| content_row >= bloque.start_row && content_row < bloque.end_row)
            .map(|bloque| bloque.index)
    }
}

// ─── Estado visible ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Info,
    Warning,
    Error,
}

/// Mensaje breve que se muestra en la barra inferior de la TUI.
/// No reemplaza al log: sirve para que el operador vea lo importante
/// (bind, desconexión, IA no configurada, clipboard) sin romper el frame.
#[derive(Debug, Clone)]
pub struct StatusMessage {
    pub kind: StatusKind,
    pub text: String,
    pub expires_at: Option<Instant>,
}

/// Datos capturados al iniciar un análisis. El `request_id` permite descartar
/// respuestas viejas si el usuario lanza otro análisis más adelante.
#[derive(Debug, Clone)]
pub struct AiAnalysisRequest {
    pub id: ConnId,
    pub request_id: u64,
    pub ip: String,
    pub nombre: String,
    pub terminal_output: String,
    pub ai_context: String,
}

// ─── App ─────────────────────────────────────────────────────────────────────

pub struct App {
    pub agentes: Vec<Agente>,
    pub agente_seleccionado: usize,
    pub should_quit: bool,
    pub banner: String,
    pub ctrl_b_prefix: bool,
    pub renaming: bool,
    pub cursor_visible: bool,
    pub last_blink: Instant,
    pub blink_interval: Duration,
    pub show_ai_panel: bool,
    pub theme: Theme,
    pub theme_index: usize,

    pub key_prefix: String,
    pub key_rename: String,
    pub key_analyze: String,
    pub key_toggle_ai: String,
    pub key_theme: String,
    pub key_select_prev: String,
    pub key_select_next: String,

    pub clipboard: Option<arboard::Clipboard>,

    /// Último mensaje de estado visible; expira automáticamente.
    pub status: Option<StatusMessage>,
}

impl App {
    pub fn new(puerto: u16) -> Self {
        let banner = format!(
            r#"
██████╗ ██████╗     ██████╗  ██████╗ ██████╗ ██╗     ██╗   ██╗██╗  ██╗
██╔════╝╚════██╗    ██╔══██╗██╔═══██╗██╔══██╗██║     ██║   ██║╚██╗██╔╝
██║      █████╔╝    ██║  ██║██║   ██║██████╔╝██║     ██║   ██║ ╚███╔╝ 
██║     ██╔═══╝     ██║  ██║██║   ██║██╔══██╗██║     ██║   ██║ ██╔██╗ 
╚██████╗███████╗    ██████╔╝╚██████╔╝██████╔╝███████╗╚██████╔╝██╔╝ ██╗
 ╚═════╝╚══════╝    ╚═════╝  ╚═════╝ ╚═════╝ ╚══════╝ ╚═════╝ ╚═╝  ╚═╝

    [*] ESTADO: ESCUCHANDO EN EL PUERTO {}
    [*] MÓDULO: C2 DOBLUX v0.1
    [*] ESPERANDO CONEXIONES DE AGENTES...
    "#,
            puerto
        );

        let themes = Theme::all();

        let (clipboard, clipboard_error) = match arboard::Clipboard::new() {
            Ok(cb) => (Some(cb), None),
            Err(e) => (None, Some(e.to_string())),
        };

        let mut app = Self {
            agentes: vec![],
            agente_seleccionado: 0,
            should_quit: false,
            ctrl_b_prefix: false,
            renaming: false,
            banner,
            cursor_visible: true,
            last_blink: Instant::now(),
            blink_interval: Duration::from_millis(530),
            show_ai_panel: false,
            theme: themes[0].clone(),
            theme_index: 0,
            key_prefix: "ctrl+b".to_string(),
            key_rename: "r".to_string(),
            key_analyze: "i".to_string(),
            key_toggle_ai: "a".to_string(),
            key_theme: "t".to_string(),
            key_select_prev: "up".to_string(),
            key_select_next: "down".to_string(),
            clipboard,
            status: None,
        };

        if let Some(e) = clipboard_error {
            crate::log::warn(format_args!("[clipboard] no se pudo inicializar: {e}"));
            app.set_status(StatusKind::Warning, format!("Clipboard no disponible: {e}"));
        }

        app
    }

    pub fn add_agent(
        &mut self,
        id: ConnId,
        addr: SocketAddr,
        tx_out: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) {
        let nuevo_agente = Agente {
            id,
            ip: addr.to_string(),
            nombre: format!("Agente-{}", addr),
            backup_nombre: None,
            tx_out,
            terminal_input: String::new(),
            cursor_pos: 0,
            terminal_output: String::from("[*] Conexión establecida con éxito.\n"),
            scroll_offset: 0,
            auto_scroll: true,
            ai_response: String::new(),
            ai_loading: false,
            ai_request_id: 0,
            binary_mode: false,
            binary_detector: BinaryDetector::default(),
            text_decoder: crate::agente::TextDecoder::default(),
            history: VecDeque::new(),
            history_index: 0,
            ai_code_blocks: Vec::new(),
            ai_code_selection: usize::MAX,
            ai_clipboard_feedback: None,
            ai_context: String::new(),
            ai_scroll_offset: 0,
            ai_auto_scroll: true,
            pending_archive: String::new(),
        };
        self.agentes.push(nuevo_agente);
    }

    pub fn remove_agent(&mut self, index: usize) {
        if index >= self.agentes.len() {
            return;
        }

        let new_len = self.agentes.len() - 1;
        self.agente_seleccionado = selection_after_remove(self.agente_seleccionado, index, new_len);

        self.agentes.remove(index);
    }

    pub fn set_status(&mut self, kind: StatusKind, text: impl Into<String>) {
        self.status = Some(StatusMessage {
            kind,
            text: text.into(),
            expires_at: Some(Instant::now() + Duration::from_secs(8)),
        });
    }

    pub fn update_status(&mut self) {
        let expired = self
            .status
            .as_ref()
            .and_then(|status| status.expires_at)
            .is_some_and(|expires_at| Instant::now() >= expires_at);

        if expired {
            self.status = None;
        }
    }

    /// Inicia un análisis si hay agente y no hay otro en curso. Devuelve los
    /// datos necesarios para lanzar la petición, con un `request_id` nuevo.
    pub fn begin_ai_analysis(&mut self) -> Option<AiAnalysisRequest> {
        let agente = self.current_agent_mut()?;
        if agente.ai_loading {
            return None;
        }

        agente.ai_request_id = agente.ai_request_id.wrapping_add(1);
        agente.ai_loading = true;
        agente.ai_response = String::from("Analizando...");
        agente.clear_clipboard_feedback();

        Some(AiAnalysisRequest {
            id: agente.id,
            request_id: agente.ai_request_id,
            ip: agente.ip.clone(),
            nombre: agente.nombre.clone(),
            terminal_output: agente.terminal_output.clone(),
            ai_context: agente.ai_context.clone(),
        })
    }

    pub fn apply_ai_response(&mut self, id: ConnId, request_id: u64, text: String) {
        match self.agentes.iter_mut().find(|a| a.id == id) {
            Some(agente) if agente.ai_request_id == request_id => {
                if let Some(ctx) =
                    extract_section(&text, "<<<CONTEXT_UPDATE>>>", "<<<END_CONTEXT>>>")
                {
                    agente.ai_context = truncate_to_bytes(ctx, 8_000);
                }

                let display = extract_section(&text, "<<<VECTORS>>>", "<<<END_VECTORS>>>")
                    .unwrap_or_else(|| text.clone());

                agente.ai_code_blocks = Agente::extract_code_blocks(&display);
                agente.ai_code_selection = usize::MAX;
                agente.ai_clipboard_feedback = None;
                agente.ai_response = display;
                agente.ai_loading = false;
                // La respuesta nueva se muestra desde el final (auto-scroll),
                // donde quedan los vectores; el usuario puede subir con la rueda.
                agente.ai_scroll_offset = 0;
                agente.ai_auto_scroll = true;
            }
            Some(agente) => {
                crate::log::warn(format_args!(
                    "[IA] respuesta obsoleta para {id}: request {request_id}, actual {}",
                    agente.ai_request_id
                ));
            }
            None => {
                crate::log::warn(format_args!(
                    "[IA] respuesta tardía para {id}: el agente ya no está conectado"
                ));
                self.set_status(
                    StatusKind::Warning,
                    format!("Respuesta IA tardía para {id}: el agente ya no está conectado"),
                );
            }
        }
    }

    pub fn apply_ai_error(&mut self, id: ConnId, request_id: u64, err: String) {
        match self.agentes.iter_mut().find(|a| a.id == id) {
            Some(agente) if agente.ai_request_id == request_id => {
                agente.ai_code_blocks.clear();
                agente.ai_code_selection = usize::MAX;
                agente.ai_clipboard_feedback = None;
                agente.ai_response = format!("[Error IA] {err}");
                agente.ai_loading = false;
                // Mantenemos ai_context para no perder lo acumulado.
                // Mostramos el error desde el principio.
                agente.ai_scroll_offset = 0;
                agente.ai_auto_scroll = true;
            }
            Some(agente) => {
                crate::log::warn(format_args!(
                    "[IA] error obsoleto para {id}: request {request_id}, actual {}",
                    agente.ai_request_id
                ));
            }
            None => {
                crate::log::error(format_args!(
                    "[IA] error tardío para {id}: el agente ya no está conectado ({err})"
                ));
                self.set_status(
                    StatusKind::Error,
                    format!("Error IA tardío para {id}: el agente ya no está conectado"),
                );
            }
        }
    }

    pub fn copy_to_clipboard(&mut self, text: &str) -> Result<(), String> {
        match self.clipboard.as_mut() {
            Some(cb) => cb
                .set_text(text.to_string())
                .map_err(|e| format!("No se pudo copiar: {e}")),
            None => Err("Clipboard no disponible (falló la inicialización)".to_string()),
        }
    }

    pub fn current_agent_mut(&mut self) -> Option<&mut Agente> {
        self.agentes.get_mut(self.agente_seleccionado)
    }

    pub fn current_agent(&self) -> Option<&Agente> {
        self.agentes.get(self.agente_seleccionado)
    }

    pub fn current_terminal_output(&self) -> &str {
        match self.current_agent() {
            Some(agente) => &agente.terminal_output,
            None => &self.banner,
        }
    }

    pub fn quit(&mut self) {
        self.should_quit = true;
    }

    pub fn update_cursor_blink(&mut self) {
        if self.last_blink.elapsed() >= self.blink_interval {
            self.cursor_visible = !self.cursor_visible;
            self.last_blink = Instant::now();
        }
    }

    pub fn force_cursor_visible(&mut self) {
        self.cursor_visible = true;
        self.last_blink = Instant::now();
    }

    pub fn next_theme(&mut self) {
        let themes = Theme::all();
        self.theme_index = (self.theme_index + 1) % themes.len();
        self.theme = themes[self.theme_index].clone();
    }
}

// ─── Helpers privados ─────────────────────────────────────────────────────────

fn extract_section(text: &str, start_tag: &str, end_tag: &str) -> Option<String> {
    let start = text.find(start_tag)? + start_tag.len();
    let end = text[start..].find(end_tag)? + start;
    let content = text[start..end].trim().to_string();
    if content.is_empty() {
        None
    } else {
        Some(content)
    }
}

fn truncate_to_bytes(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// Calcula la selección después de eliminar `removed` de una lista que
/// pasará a tener `new_len` elementos.
///
/// Si se elimina un agente anterior al seleccionado, el índice baja uno para
/// seguir apuntando al mismo agente lógico. Luego se clampea al último válido.
fn selection_after_remove(selected: usize, removed: usize, new_len: usize) -> usize {
    if new_len == 0 {
        return 0;
    }

    let selected = if removed < selected {
        selected - 1
    } else {
        selected
    };

    selected.min(new_len - 1)
}

#[cfg(test)]
mod tests {
    use super::{App, LayoutRects, StatusKind, VisualCodeBlock, selection_after_remove};
    use crate::conn::ConnId;
    use ratatui::layout::Rect;
    use std::time::{Duration, Instant};

    #[test]
    fn hit_test_usa_el_scroll_que_aplico_el_render() {
        let mut layout = LayoutRects {
            ai_panel_rect: Some(Rect::new(0, 0, 20, 10)),
            ai_code_layout: vec![VisualCodeBlock {
                index: 0,
                start_row: 5,
                end_row: 7,
            }],
            ai_rendered_scroll: 5,
            ..LayoutRects::default()
        };

        // inner_y = 1: screen_row 0 -> content_row 5; 1 -> 6; 2 -> 7.
        assert_eq!(layout.hit_test_code_block(2, 1), Some(0));
        assert_eq!(layout.hit_test_code_block(2, 2), Some(0));
        assert_eq!(layout.hit_test_code_block(2, 3), None);

        // Con feedback de 2 filas, el contenido empieza en screen_row 2.
        layout.ai_feedback_offset = 2;
        assert_eq!(layout.hit_test_code_block(2, 3), Some(0));
        assert_eq!(layout.hit_test_code_block(2, 2), None);

        // Con scroll 5 el feedback ya quedó fuera de pantalla: la primera fila
        // visible es la fila 3 del markdown, no la 5 (bug anterior).
        assert_eq!(layout.hit_test_code_block(2, 1), None);

        // Un scroll menor que el feedback todavía muestra feedback arriba.
        layout.ai_rendered_scroll = 1;
        assert_eq!(layout.hit_test_code_block(2, 1), None);
    }

    #[test]
    fn analysis_bloquea_duplicados_y_descarta_respuestas_viejas() {
        let mut app = App::new(0);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        app.add_agent(ConnId::test(1), "127.0.0.1:1".parse().unwrap(), tx);

        let first = app.begin_ai_analysis().expect("debe iniciar el primero");
        assert_eq!(first.request_id, 1);
        assert!(app.begin_ai_analysis().is_none(), "no debe duplicar");

        app.apply_ai_response(first.id, 0, "respuesta vieja".into());
        assert!(app.agentes[0].ai_loading);
        assert_eq!(app.agentes[0].ai_response, "Analizando...");

        app.apply_ai_response(first.id, first.request_id, "respuesta nueva".into());
        assert!(!app.agentes[0].ai_loading);
        assert_eq!(app.agentes[0].ai_response, "respuesta nueva");

        let second = app.begin_ai_analysis().expect("debe permitir reintentar");
        assert_eq!(second.request_id, 2);

        app.apply_ai_error(second.id, first.request_id, "error viejo".into());
        assert!(app.agentes[0].ai_loading);
        assert_eq!(app.agentes[0].ai_response, "Analizando...");

        app.apply_ai_error(second.id, second.request_id, "error nuevo".into());
        assert!(!app.agentes[0].ai_loading);
        assert_eq!(app.agentes[0].ai_response, "[Error IA] error nuevo");
    }

    #[test]
    fn seleccion_se_ajusta_al_eliminar_anterior() {
        // [A, B, C] con B seleccionado (1); se elimina A (0) → queda [B, C]
        // y la selección debe seguir en B (0).
        assert_eq!(selection_after_remove(1, 0, 2), 0);
        // [A, B, C] con C seleccionado (2); se elimina A (0) → queda [B, C]
        // y la selección debe seguir en C (1).
        assert_eq!(selection_after_remove(2, 0, 2), 1);
    }

    #[test]
    fn seleccion_se_clampea_al_eliminar_ultimo() {
        assert_eq!(selection_after_remove(2, 2, 2), 1);
        assert_eq!(selection_after_remove(0, 0, 0), 0);
        assert_eq!(selection_after_remove(1, 1, 1), 0);
    }

    #[test]
    fn status_expira() {
        let mut app = App::new(0);
        app.set_status(StatusKind::Info, "test");

        app.status.as_mut().unwrap().expires_at =
            Some(Instant::now().checked_sub(Duration::from_secs(1)).unwrap());

        app.update_status();

        assert!(app.status.is_none());
    }
}
