use ratatui::layout::Rect;
use std::{cell::Cell, vec};

use crate::agente::Agente;
use crate::conn::ConnId;
use crate::theme::Theme;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Rango visual (después del wrap) de un bloque de código dentro del panel IA.
#[derive(Clone, Debug)]
pub struct VisualCodeBlock {
    pub index: usize,   // índice en agente.ai_code_blocks
    pub start_row: u16, // fila relativa al interior del panel (0 = primera línea visible)
    pub end_row: u16,   // exclusiva
}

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
    /// Rect del botón "Enviar", actualizado en cada frame por ui::draw.
    pub send_button_rect: Cell<Option<Rect>>,
    /// Rect del panel de output de la terminal, actualizado en cada frame por ui::draw.
    /// Permite que el event handler calcule compute_max_scroll sin necesitar acceso al Frame.
    pub output_rect: Cell<Option<Rect>>,
    pub show_ai_panel: bool,
    pub theme: Theme,
    pub theme_index: usize,

    // Labels para el hint del prefix (vienen del config)
    pub key_prefix: String,
    pub key_rename: String,
    pub key_analyze: String,
    pub key_toggle_ai: String,
    pub key_theme: String,
    pub key_select_prev: String,
    pub key_select_next: String,

    pub ai_panel_rect: Cell<Option<Rect>>,
    pub ai_code_layout: Cell<Vec<VisualCodeBlock>>,

    /// Instancia única del portapapeles. Se mantiene viva toda la vida de la app
    /// para que en Linux (X11/Wayland) el clipboard manager alcance a leer el
    /// contenido antes de que se dropee el objeto.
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

        // Intentamos inicializar el clipboard una sola vez.
        // Si falla (sin DISPLAY, sin wl-clipboard, etc.) dejamos None y
        // el click solo avisará en el panel IA.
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
            send_button_rect: Cell::new(None),
            output_rect: Cell::new(None),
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
            ai_panel_rect: Cell::new(None),
            ai_code_layout: Cell::new(Vec::new()),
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
        };
        self.agentes.push(nuevo_agente);
    }

    pub fn remove_agent(&mut self, index: usize) {
        if index < self.agentes.len() {
            self.agentes.remove(index);
            if !self.agentes.is_empty() && self.agente_seleccionado >= self.agentes.len() {
                self.agente_seleccionado = self.agentes.len() - 1;
            } else if self.agentes.is_empty() {
                self.agente_seleccionado = 0;
            }
        }
    }

    pub fn apply_ai_response(&mut self, id: ConnId, text: String) {
        if let Some(agente) = self.agentes.iter_mut().find(|a| a.id == id) {
            agente.ai_code_blocks = Agente::extract_code_blocks(&text);
            agente.ai_code_selection = usize::MAX;
            agente.ai_clipboard_feedback = None;
            agente.ai_response = text;
            agente.ai_loading = false;
        } else {
            eprintln!("[IA] Respuesta tardía ignorada: {id} ya no está conectado");
        }
    }

    pub fn apply_ai_error(&mut self, id: ConnId, err: String) {
        if let Some(agente) = self.agentes.iter_mut().find(|a| a.id == id) {
            agente.ai_code_blocks.clear();
            agente.ai_code_selection = usize::MAX;
            agente.ai_clipboard_feedback = None;
            agente.ai_response = format!("[Error IA] {err}");
            agente.ai_loading = false;
        } else {
            eprintln!("[IA] Error tardío ignorado: {id} ya no está conectado ({err})");
        }
    }

    /// Hit-test: devuelve el índice del bloque bajo (col, row) o None.
    /// `row` y `col` son coordenadas absolutas de la pantalla.
    pub fn hit_test_code_block(&self, col: u16, row: u16) -> Option<usize> {
        let rect = self.ai_panel_rect.get()?;
        // Interior del Block (borde de 1 celda)
        let inner_x = rect.x.saturating_add(1);
        let inner_y = rect.y.saturating_add(1);
        let inner_w = rect.width.saturating_sub(2);
        let inner_h = rect.height.saturating_sub(2);

        if col < inner_x || col >= inner_x + inner_w || row < inner_y || row >= inner_y + inner_h {
            return None;
        }

        let rel_row = row - inner_y;
        let layout = self.ai_code_layout.take();
        let result = layout
            .iter()
            .find(|b| rel_row >= b.start_row && rel_row < b.end_row)
            .map(|b| b.index);
        self.ai_code_layout.set(layout); // restauramos
        result
    }

    /// Copia `text` al portapapeles usando la instancia persistente.
    /// Devuelve Ok(()) o un mensaje de error listo para mostrar en la UI.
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
        if let Some(agente) = self.current_agent() {
            &agente.terminal_output
        } else {
            &self.banner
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