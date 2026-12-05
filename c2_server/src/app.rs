// src/app.rs

use crate::agente::Agente;
use crate::conn::ConnId;
use crate::theme::Theme;
use ratatui::layout::Rect;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

// ─── LayoutRects ─────────────────────────────────────────────────────────────
//
// Contiene los Rects calculados durante el último frame de render y los rangos
// visuales de los bloques de código del panel IA.
//
// Se separa de App para evitar el anti-patrón Cell<T> que mezclaba estado de
// render con estado de dominio. ui::draw retorna este struct y main.rs lo
// pasa a los event handlers.

/// Rango visual (después del wrap) de un bloque de código dentro del panel IA.
#[derive(Clone, Debug)]
pub struct VisualCodeBlock {
    pub index: usize,   // índice en agente.ai_code_blocks
    pub start_row: u16, // fila relativa al interior del panel (0 = primera línea visible)
    pub end_row: u16,   // exclusiva
}

/// Estado de layout calculado por ui::draw en cada frame.
/// No forma parte del estado de dominio de la app.
#[derive(Default, Clone)]
pub struct LayoutRects {
    pub send_button_rect: Option<Rect>,
    pub output_rect: Option<Rect>,
    pub ai_panel_rect: Option<Rect>,
    pub ai_code_layout: Vec<VisualCodeBlock>,
}

impl LayoutRects {
    /// Hit-test: devuelve el índice del bloque de código bajo (col, row).
    /// `col` y `row` son coordenadas absolutas de pantalla.
    pub fn hit_test_code_block(&self, col: u16, row: u16) -> Option<usize> {
        let rect = self.ai_panel_rect?;

        // Interior del Block (borde de 1 celda por lado)
        let inner_x = rect.x.saturating_add(1);
        let inner_y = rect.y.saturating_add(1);
        let inner_w = rect.width.saturating_sub(2);
        let inner_h = rect.height.saturating_sub(2);

        // Verificamos que el cursor esté dentro del panel
        let fuera_del_panel = col < inner_x
            || col >= inner_x + inner_w
            || row < inner_y
            || row >= inner_y + inner_h;

        if fuera_del_panel {
            return None;
        }

        let relative_row = row - inner_y;

        self.ai_code_layout
            .iter()
            .find(|bloque| relative_row >= bloque.start_row && relative_row < bloque.end_row)
            .map(|bloque| bloque.index)
    }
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

    // Labels para el hint de teclas (provienen del config)
    pub key_prefix: String,
    pub key_rename: String,
    pub key_analyze: String,
    pub key_toggle_ai: String,
    pub key_theme: String,
    pub key_select_prev: String,
    pub key_select_next: String,

    /// Instancia única del portapapeles. Se mantiene viva toda la vida de la app
    /// para que en Linux (X11/Wayland) el clipboard manager alcance a leer el
    /// contenido antes de que el objeto se dropee.
    pub clipboard: Option<arboard::Clipboard>,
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

        let clipboard = match arboard::Clipboard::new() {
            Ok(cb) => Some(cb),
            Err(e) => {
                eprintln!("[clipboard] No se pudo inicializar: {e}");
                None
            }
        };

        Self {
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
        }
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
            binary_mode: false,
            history: VecDeque::new(),
            history_index: 0,
            ai_code_blocks: Vec::new(),
            ai_code_selection: usize::MAX,
            ai_clipboard_feedback: None,
            ai_context: String::new(),  // sin contexto previo al conectar
        };
        self.agentes.push(nuevo_agente);
    }

    pub fn remove_agent(&mut self, index: usize) {
        if index < self.agentes.len() {
            self.agentes.remove(index);
            if self.agentes.is_empty() {
                self.agente_seleccionado = 0;
            } else if self.agente_seleccionado >= self.agentes.len() {
                self.agente_seleccionado = self.agentes.len() - 1;
            }
        }
    }

    pub fn apply_ai_response(&mut self, id: ConnId, text: String) {
        match self.agentes.iter_mut().find(|a| a.id == id) {
            Some(agente) => {
                // Guardamos el contexto acumulado que la IA devolvió en esta respuesta.
                // En la próxima consulta se reinyecta para que la IA arranque con
                // todo lo que ya encontró.
                if let Some(ctx) = extract_section(&text, "<<<CONTEXT_UPDATE>>>", "<<<END_CONTEXT>>>") {
                    agente.ai_context = truncate_to_bytes(ctx, 8_000);
                }

                // Mostramos al usuario solo la sección VECTORS.
                // Si el modelo no respetó el formato (edge case), mostramos todo.
                let display = extract_section(&text, "<<<VECTORS>>>", "<<<END_VECTORS>>>")
                    .unwrap_or_else(|| text.clone());

                agente.ai_code_blocks = Agente::extract_code_blocks(&display);
                agente.ai_code_selection = usize::MAX;
                agente.ai_clipboard_feedback = None;
                agente.ai_response = display;
                agente.ai_loading = false;
            }
            None => {
                eprintln!("[IA] Respuesta tardía ignorada: {id} ya no está conectado");
            }
        }
    }

    pub fn apply_ai_error(&mut self, id: ConnId, err: String) {
        match self.agentes.iter_mut().find(|a| a.id == id) {
            Some(agente) => {
                agente.ai_code_blocks.clear();
                agente.ai_code_selection = usize::MAX;
                agente.ai_clipboard_feedback = None;
                agente.ai_response = format!("[Error IA] {err}");
                agente.ai_loading = false;
                // Nota: NO borramos ai_context en caso de error para no perder
                // el contexto acumulado en análisis anteriores.
            }
            None => {
                eprintln!("[IA] Error tardío ignorado: {id} ya no está conectado ({err})");
            }
        }
    }

    /// Copia `text` al portapapeles usando la instancia persistente.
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

/// Extrae el texto entre `start_tag` y `end_tag` (excluyendo los delimitadores).
/// Devuelve `None` si no encuentra alguno de los tags o si el contenido está vacío.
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

/// Trunca `s` a `max_bytes` sin cortar un codepoint UTF-8.
/// Garantía: el resultado siempre es UTF-8 válido.
fn truncate_to_bytes(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    // Retrocedemos desde max_bytes hasta encontrar un límite de char válido.
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}
