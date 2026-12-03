use std::{cell::Cell, vec};
use ratatui::layout::Rect;

use crate::agente::Agente;
use crate::theme::Theme;
use crate::conn::ConnId;
use std::time::{Duration, Instant};
use std::collections::VecDeque;
use std::net::SocketAddr;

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
    "#, puerto);

        let themes = Theme::all();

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
            agente.ai_response = text;
            agente.ai_loading = false;
        } else {
            eprintln!("[IA] Respuesta tardía ignorada: {id} ya no está conectado");
        }
    }

    pub fn apply_ai_error(&mut self, id: ConnId, err: String) {
        if let Some(agente) = self.agentes.iter_mut().find(|a| a.id == id) {
            agente.ai_response = format!("[Error IA] {err}");
            agente.ai_loading = false;
        } else {
            eprintln!("[IA] Error tardío ignorado: {id} ya no está conectado ({err})");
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