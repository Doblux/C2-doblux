use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::HashMap;


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub prefix_key: String,
    pub quit: String,
    pub send: String,
    pub newline: String,
    pub toggle_ai: String,
    pub analyze: String,
    pub rename: String,
    pub theme: String,
    pub select_prev: String,
    pub select_next: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            prefix_key: "ctrl+b".to_string(),
            quit: "esc".to_string(),
            send: "alt+enter".to_string(),
            newline: "enter".to_string(),
            toggle_ai: "a".to_string(),
            analyze: "i".to_string(),
            rename: "r".to_string(),
            theme: "t".to_string(),
            select_next: "down".to_string(),
            select_prev: "up".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Quit,
    Send,
    Newline,
    ToggleAi,
    Analyze,
    Rename,
    Theme,
    SelectPrev,
    SelectNext,
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyCombo {
    pub fn from_event(event: KeyEvent) -> Self {
        let mut code = event.code;
        let mut modifiers = event.modifiers;

        if let KeyCode::Char(c) = code {
            if c.is_ascii_uppercase() {
                code = KeyCode::Char(c.to_ascii_lowercase());
                modifiers.remove(KeyModifiers::SHIFT);
            }
        }

        Self { code, modifiers }
    }
}

pub struct Keymap {
    pub prefix: KeyCombo,
    pub direct_actions: HashMap<KeyCombo, Action>,
    pub prefixed_actions: HashMap<KeyCombo, Action>,
    pub awaiting_prefix: bool,
}

impl Keymap {
    pub fn from_config(cfg: &Config) -> Self {
        let default_cfg = Config::default();

        let prefix = parse_key_combo(&cfg.prefix_key)
            .unwrap_or_else(|| parse_key_combo(&default_cfg.prefix_key).unwrap());

        let mut direct_actions = HashMap::new();
        let mut prefixed_actions = HashMap::new();

        // Atajos directos
        if let Some(combo) = parse_key_combo(&cfg.quit) {
            direct_actions.insert(combo, Action::Quit);
        }
        if let Some(combo) = parse_key_combo(&cfg.send) {
            direct_actions.insert(combo, Action::Send);
        }
        if let Some(combo) = parse_key_combo(&cfg.newline) {
            direct_actions.insert(combo, Action::Newline);
        }

        // Atajos detrás del prefix_key (ctrl+b + tecla)
        if let Some(combo) = parse_key_combo(&cfg.toggle_ai) {
            prefixed_actions.insert(combo, Action::ToggleAi);
        }
        if let Some(combo) = parse_key_combo(&cfg.analyze) {
            prefixed_actions.insert(combo, Action::Analyze);
        }
        if let Some(combo) = parse_key_combo(&cfg.rename) {
            prefixed_actions.insert(combo, Action::Rename);
        }
        if let Some(combo) = parse_key_combo(&cfg.theme) {
            prefixed_actions.insert(combo, Action::Theme);
        }

        if let Some(combo) = parse_key_combo(&cfg.select_prev) {
            prefixed_actions.insert(combo, Action::SelectPrev);
        }
        if let Some(combo) = parse_key_combo(&cfg.select_next) {
            prefixed_actions.insert(combo, Action::SelectNext);
        }

        Self {
            prefix,
            direct_actions,
            prefixed_actions,
            awaiting_prefix: false,
        }
    }

    pub fn handle_key_event(&mut self, event: KeyEvent) -> Option<Action> {
        let incoming = KeyCombo::from_event(event);

        // Si ya estábamos esperando la segunda tecla tras ctrl+b
        if self.awaiting_prefix {
            self.awaiting_prefix = false;
            return self.prefixed_actions.get(&incoming).copied();
        }

        // Si llega el prefix_key, activamos el estado de espera
        if incoming == self.prefix {
            self.awaiting_prefix = true;
            return None;
        }

        // Si es un atajo directo
        if let Some(action) = self.direct_actions.get(&incoming) {
            return Some(*action);
        }

        None
    }
}

pub fn config_path() -> PathBuf {
    let xdg_result = std::env::var("XDG_CONFIG_HOME");

    let base_dir = match xdg_result {
        Ok(xdg_path) if !xdg_path.trim().is_empty() => PathBuf::from(xdg_path),
        _ => {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".config")
        }
    };

    let app_dir = base_dir.join("c2-doblux");
    let full_path = app_dir.join("config.json");
    full_path
}

pub fn load_config() -> Config {
    let path = config_path();

    // Si no existe o está vacío, escribimos los defaults en disco y los devolvemos
    let contenido = match fs::read_to_string(&path) {
        Ok(texto) if !texto.trim().is_empty() => texto,
        _ => {
            let default_cfg = Config::default();
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(&default_cfg) {
                let _ = fs::write(&path, json);
            }
            return default_cfg;
        }
    };

    // Si el JSON está roto, devolvemos defaults sin sobrescribir el archivo del usuario
    serde_json::from_str(&contenido).unwrap_or_default()
}

pub fn parse_key_combo(input: &str) -> Option<KeyCombo> {
    let cleaned = input.trim().to_lowercase();
    if cleaned.is_empty() {
        return None;
    }

    let mut modifiers = KeyModifiers::NONE;
    let mut key_part: Option<&str> = None;

    for part in cleaned.split('+') {
        let token = part.trim();
        match token {
            "ctrl" | "control" => {
                modifiers.insert(KeyModifiers::CONTROL);
            }
            "alt" => {
                modifiers.insert(KeyModifiers::ALT);
            }
            "shift" => {
                modifiers.insert(KeyModifiers::SHIFT);
            }
            other => {
                key_part = Some(other);
            }
        }
    }

    let key_str = key_part?;
    let code = match key_str {
        "esc" | "escape" => KeyCode::Esc,
        "enter" | "return" => KeyCode::Enter,
        "tab" => KeyCode::Tab,
        "backspace" => KeyCode::Backspace,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        s if s.chars().count() == 1 => {
            let ch = s.chars().next()?;
            KeyCode::Char(ch)
        }
        _ => return None,
    };

    Some(KeyCombo { code, modifiers })
}
