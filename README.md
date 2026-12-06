# C2-Doblux

Servidor **Command and Control (C2)** ligero basado en terminal (TUI) escrito en Rust. Permite gestionar múltiples sesiones TCP inversas de forma simultánea con una interfaz interactiva, historial de comandos, filtrado automático de streams binarios, atajos personalizables y análisis de vectores de escalada de privilegios asistido por IA.

> **Aviso legal:** Esta herramienta está diseñada exclusivamente para auditorías de seguridad autorizadas, laboratorios de práctica (CTFs, Hack The Box, TryHackMe) e investigación educativa. El uso no autorizado contra sistemas de terceros es ilegal.

---

## Características principales

* **Gestión multi-agente vía TCP:** Listener asíncrono sobre `tokio` que acepta múltiples conexiones simultáneas en `0.0.0.0:<puerto>` sin bloquear la interfaz.
* **Interfaz TUI completa (`ratatui` + `crossterm`):**
  * Panel lateral de agentes conectados con selección dinámica y renombrado en vivo mediante modal popup.
  * Terminal interactiva con auto-scroll inteligente, navegación con rueda del ratón, `PageUp`/`PageDown` y `Alt+Home`/`Alt+End`.
  * Editor de entrada multilínea con soporte completo de cursor (movimiento por carácter, palabra y línea, historial circular de hasta 100 comandos y botón clickable `Enviar`).
* **Protección contra salida binaria y secuencias ANSI:**
  * Detecta automáticamente streams binarios (`looks_binary`) y omite su volcado para evitar corromper la TUI.
  * Sanitiza secuencias de escape ANSI/OSC, retornos de carro (`\r`) y retrocesos (`\b`).
* **Asistente de Escalada de Privilegios con IA:**
  * Envía las últimas 50 líneas de salida del agente seleccionado a cualquier endpoint compatible con la API de OpenAI (`/v1/chat/completions`, OpenRouter, modelos locales, etc.).
  * Renderizado nativo de **Markdown** en el panel lateral derecho (encabezados, listas, tablas, bloques de código, citas y estilos).
* **Keybindings personalizables:** Configuración persistente en `$XDG_CONFIG_HOME/c2-doblux/config.json` (o `~/.config/c2-doblux/config.json`) con sistema de tecla prefijo estilo `tmux` (`Ctrl+B` por defecto).
* **Temas integrados:** 5 esquemas de color intercambiables en caliente (`Dark`, `Dracula`, `Nord`, `Gruvbox` y `Light`).

---

## Requisitos e Instalación

### Prerrequisitos
* **Rust** (edición 2024 o superior, `cargo`)
* Una terminal con soporte Unicode y mouse capture

### Compilación

```bash
git clone https://github.com/Doblux/C2-doblux.git
cd C2-doblux
cargo build --release
```

### Variables de entorno

* `C2_IDLE_TIMEOUT_SECS`: segundos sin actividad (lectura o escritura) antes de cerrar una conexión. `0`, `off` o `none` lo deshabilitan; por defecto 1800 (30 minutos).
* `AI_API_KEY` (o `OPENAI_API_KEY`), `AI_BASE_URL`, `AI_MODEL`: configuración del asistente de IA.
