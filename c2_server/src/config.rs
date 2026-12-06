use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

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

        if let KeyCode::Char(c) = code
            && c.is_ascii_uppercase()
        {
            code = KeyCode::Char(c.to_ascii_lowercase());
            modifiers.remove(KeyModifiers::SHIFT);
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

    app_dir.join("config.json")
}

pub fn load_config() -> Config {
    let path = config_path();

    // Si no existe o está vacío, escribimos los defaults en disco y los devolvemos
    let contenido = match fs::read_to_string(&path) {
        Ok(texto) if !texto.trim().is_empty() => texto,
        Ok(_) => return write_default_config(&path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return write_default_config(&path);
        }
        Err(e) => {
            // No confundir "archivo ausente" con un error real de permisos/IO.
            crate::log::warn(format_args!(
                "[config] no se pudo leer {}: {e}; usando defaults",
                path.display()
            ));
            return Config::default();
        }
    };

    // Si el JSON está roto, devolvemos defaults sin sobrescribir el archivo del
    // usuario, pero avisamos: antes el fallback era completamente silencioso.
    match serde_json::from_str(&contenido) {
        Ok(cfg) => cfg,
        Err(e) => {
            crate::log::warn(format_args!(
                "[config] JSON inválido en {}: {e}; usando defaults",
                path.display()
            ));
            Config::default()
        }
    }
}

fn write_default_config(path: &Path) -> Config {
    let default_cfg = Config::default();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&default_cfg) {
        let _ = fs::write(path, json);
    }
    default_cfg
}

/// Valida los atajos configurados y devuelve advertencias legibles.
///
/// `Keymap::from_config` ignora silenciosamente los atajos que no parsean y
/// deja que el último gane ante duplicados. Esta función existe para que main
/// pueda mostrar esas situaciones en el log y en la barra de estado.
pub fn validate_config(cfg: &Config) -> Vec<String> {
    let mut warnings = Vec::new();

    let directos = [
        ("quit", &cfg.quit),
        ("send", &cfg.send),
        ("newline", &cfg.newline),
    ];
    let prefijados = [
        ("toggle_ai", &cfg.toggle_ai),
        ("analyze", &cfg.analyze),
        ("rename", &cfg.rename),
        ("theme", &cfg.theme),
        ("select_prev", &cfg.select_prev),
        ("select_next", &cfg.select_next),
    ];

    let prefix = match parse_key_combo(&cfg.prefix_key) {
        Some(combo) => Some(combo),
        None => {
            warnings.push(format!(
                "prefix_key: atajo inválido {:?} (se usa ctrl+b)",
                cfg.prefix_key
            ));
            None
        }
    };

    for (nombre, valor) in directos.iter().chain(prefijados.iter()) {
        if parse_key_combo(valor).is_none() {
            warnings.push(format!("{nombre}: atajo inválido {valor:?} (se ignora)"));
        }
    }

    let mut vistos_directos: HashMap<KeyCombo, &str> = HashMap::new();
    for (nombre, valor) in directos {
        let Some(combo) = parse_key_combo(valor) else {
            continue;
        };
        if let Some(anterior) = vistos_directos.insert(combo, nombre) {
            warnings.push(format!(
                "{nombre} y {anterior} comparten el atajo {valor:?}; uno pisará al otro"
            ));
        }
        if prefix == Some(combo) {
            warnings.push(format!(
                "{nombre} usa el mismo atajo que prefix_key ({valor:?}); queda inalcanzable"
            ));
        }
    }

    let mut vistos_prefijados: HashMap<KeyCombo, &str> = HashMap::new();
    for (nombre, valor) in prefijados {
        let Some(combo) = parse_key_combo(valor) else {
            continue;
        };
        if let Some(anterior) = vistos_prefijados.insert(combo, nombre) {
            warnings.push(format!(
                "{nombre} y {anterior} comparten el atajo {valor:?}; uno pisará al otro"
            ));
        }
    }

    warnings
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_config_reporta_invalidos_y_duplicados() {
        let cfg = Config {
            quit: "no-es-una-tecla".to_string(),
            send: "ctrl+x".to_string(),
            newline: "ctrl+x".to_string(),
            ..Config::default()
        };

        let warnings = validate_config(&cfg);

        assert!(
            warnings.iter().any(|w| w.contains("quit")),
            "falta advertencia de atajo inválido: {warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("send") && w.contains("newline")),
            "falta advertencia de duplicado: {warnings:?}"
        );
    }

    #[test]
    fn config_valida_no_genera_advertencias() {
        assert!(validate_config(&Config::default()).is_empty());
    }
}
