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

## Requisitos

* **Rust** estable con Cargo (edición 2024).
* Una terminal interactiva con soporte Unicode y mouse para el servidor.
* Un shell disponible en la máquina del cliente:
  * Windows: `pwsh.exe`, `powershell.exe` o `cmd.exe`.
  * macOS: `/bin/zsh`, `/bin/bash` o `/bin/sh`.
  * Linux/Unix: `sh`.

## Compilación

Desde la raíz del workspace:

```bash
cargo build            # debug
cargo build --release  # release
```

Binarios generados:

```text
target/debug/c2_server
target/debug/c2_client
target/release/c2_server
target/release/c2_client
```

## Dirección del servidor en el cliente (tiempo de compilación)

`c2_client` **no** recibe la dirección por argumento ni por variable de entorno al ejecutarse. `c2_client/build.rs` la embebe en `OUT_DIR/c2_addr.rs` y el binario usa esa constante (`DEFAULT_SERVER_ADDR`).

Precedencia:

1. `C2_SERVER_ADDR` si está definida y no está vacía.
2. `C2_SERVER_IP` + `C2_SERVER_PORT`.
3. Defaults: `127.0.0.1` y `4444`.

Ejemplos:

```bash
# Mismo equipo, puerto 8989
C2_SERVER_PORT=8989 cargo run -p c2_client

# Servidor en otra máquina
C2_SERVER_IP=192.168.1.50 C2_SERVER_PORT=8989 cargo run -p c2_client

# Dirección completa; tiene prioridad sobre IP/PORT
C2_SERVER_ADDR=192.168.1.50:8989 cargo run -p c2_client

# IPv6 (sin corchetes en C2_SERVER_IP; con corchetes en C2_SERVER_ADDR)
C2_SERVER_IP=2001:db8::1 C2_SERVER_PORT=8989 cargo run -p c2_client
C2_SERVER_ADDR='[2001:db8::1]:8989' cargo run -p c2_client

# Hostname
C2_SERVER_IP=agent.example.com C2_SERVER_PORT=8989 cargo run -p c2_client
```

Notas:

* `C2_SERVER_IP` no debe incluir puerto; para `ip:puerto` usá `C2_SERVER_ADDR`.
* Si `C2_SERVER_ADDR` no trae puerto, se usa `C2_SERVER_PORT` (o `4444`).
* Para IPv6 con puerto en `C2_SERVER_ADDR` son obligatorios los corchetes: `[::1]:8989`.
* El puerto debe estar entre `1` y `65535`. Un valor inválido hace fallar el build con un mensaje claro.
* `C2_SERVER_ADDR`, `C2_SERVER_IP` y `C2_SERVER_PORT` son de **build-time**. Cambiarlas al ejecutar un binario ya compilado no tiene efecto; hay que recompilar.
* Cargo recompila automáticamente al cambiar estas variables porque `build.rs` emite `cargo:rerun-if-env-changed`.

Para ver el valor embebido:

```bash
find target -path '*/c2_client-*/out/c2_addr.rs' -print -exec cat {} \;
```

## Ejecución

### 1. Servidor

```bash
cargo run -p c2_server -- 8989
```

* El puerto es opcional; por defecto usa `4444`.
* Escucha en `0.0.0.0:<puerto>`; no acepta una IP como argumento.
* Requiere una terminal interactiva (TUI).

Con IA opcional:

```bash
AI_API_KEY=sk-... AI_MODEL=gpt-4o-mini \
  cargo run -p c2_server -- 8989
```

Si no hay `AI_API_KEY` (o `OPENAI_API_KEY`), el servidor arranca igual y la IA queda deshabilitada.

### 2. Cliente

En el mismo equipo:

```bash
C2_SERVER_PORT=8989 cargo run -p c2_client
```

Contra un servidor remoto:

```bash
C2_SERVER_IP=192.168.1.50 C2_SERVER_PORT=8989 \
  cargo run -p c2_client
```

Para generar un binario release y ejecutarlo directamente:

```bash
C2_SERVER_IP=192.168.1.50 C2_SERVER_PORT=8989 \
  cargo build --release -p c2_client

./target/release/c2_client
```

El cliente imprime `Conectado a <dirección>` al establecer la conexión. A partir de ahí el servidor puede seleccionarlo en la TUI y enviarle comandos.

### Sesión de shell

El cliente mantiene **un único shell por conexión**. Los comandos se escriben en el mismo `stdin`, así que `cd`, `export`, variables y funciones persisten entre envíos. Cada comando termina con el marcador `__C2_CMD_END__:<código>`, que el servidor oculta y usa para apagar el indicador de espera.

Si el shell termina (por ejemplo, con `exit` o por un fallo), el cliente avisa en la salida, emite un marcador `-1` para destrabar al servidor y arranca un shell nuevo. El estado anterior se pierde y el mensaje queda visible.

Al cerrar la conexión o recibir `Ctrl+C`/`SIGTERM`, el cliente mata el grupo de procesos del shell (en Windows usa `taskkill /T`) para no dejar procesos huérfanos.

## Cross-compilation a Windows

El cliente puede compilarse para Windows desde Linux usando el target GNU y MinGW-w64.

### Requisitos

```bash
rustup target add x86_64-pc-windows-gnu
```

Instalá GCC y binutils de MinGW-w64:

```bash
# Debian/Ubuntu
sudo apt install gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64

# Arch Linux
sudo pacman -S mingw-w64-gcc mingw-w64-binutils

# Fedora
sudo dnf install mingw64-gcc mingw64-binutils
```

### Compilación

```bash
C2_SERVER_IP=192.168.1.50 C2_SERVER_PORT=8989 \
  cargo build --release -p c2_client --target x86_64-pc-windows-gnu
```

Salida:

```text
target/x86_64-pc-windows-gnu/release/c2_client.exe
```

La dirección configurada también queda embebida en el `.exe`. Para verificarla:

```bash
find target/x86_64-pc-windows-gnu \
  -path '*/c2_client-*/out/c2_addr.rs' -print -exec cat {} \;
```

Si el linker no se encuentra automáticamente:

```bash
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
C2_SERVER_IP=192.168.1.50 C2_SERVER_PORT=8989 \
  cargo build --release -p c2_client --target x86_64-pc-windows-gnu
```

Para una verificación rápida sin enlazar:

```bash
C2_SERVER_IP=192.168.1.50 C2_SERVER_PORT=8989 \
  cargo check -p c2_client --target x86_64-pc-windows-gnu
```

El servidor se ejecuta en el host; el cross-compile aplica solo al cliente.

## Variables de entorno

| Variable | Lado | Cuándo se usa | Default | Descripción |
|---|---|---|---|---|
| `C2_SERVER_IP` | Cliente | Build | `127.0.0.1` | IP o hostname del servidor. No incluye puerto. |
| `C2_SERVER_PORT` | Cliente | Build | `4444` | Puerto del servidor (`1..=65535`). |
| `C2_SERVER_ADDR` | Cliente | Build | vacío | Dirección completa; si no está vacía, tiene prioridad sobre IP/PORT. |
| `C2_IDLE_TIMEOUT_SECS` | Servidor | Runtime | `1800` | Segundos sin tráfico antes de cerrar una conexión. `0`, `off` o `none` lo deshabilitan. |
| `AI_API_KEY` / `OPENAI_API_KEY` | Servidor | Runtime | sin definir | Clave para el asistente de IA. Sin clave, la IA queda deshabilitada. |
| `AI_BASE_URL` | Servidor | Runtime | `https://api.openai.com/v1` | Endpoint compatible con la API de OpenAI. |
| `AI_MODEL` | Servidor | Runtime | `gpt-4o-mini` | Modelo a usar. |
| `XDG_CONFIG_HOME` | Servidor | Runtime | `~/.config` | Base para `c2-doblux/config.json`. |

### Inactividad

Por defecto, el servidor cierra una conexión tras **30 minutos sin tráfico en ninguna dirección**. Eso incluye comandos largos que no imprimen nada durante ese período. Si necesitás evitar ese corte:

```bash
C2_IDLE_TIMEOUT_SECS=0 cargo run -p c2_server -- 8989
```

Desactivar el timeout también elimina la detección de conexiones muertas; la conexión puede quedar como “activa” hasta que falle una lectura/escritura o el TCP del sistema la detecte.

## Configuración de la TUI

El servidor crea y lee:

```text
$XDG_CONFIG_HOME/c2-doblux/config.json
# o, si XDG_CONFIG_HOME no está definida:
~/.config/c2-doblux/config.json
```

Ahí se configuran los atajos (prefijo `Ctrl+B` por defecto) y el tema. Si el archivo no existe, se generan los valores por defecto.

## Solución de problemas

* **`Connection refused`:** verificá que el puerto del servidor coincida con el que quedó embebido en el cliente. El servidor escucha en `0.0.0.0`; el cliente debe apuntar a una IP alcanzable.
  ```bash
  lsof -i:8989
  # o
  ss -ltnp | grep 8989
  ```
* **Cambiaste las variables y el cliente sigue usando la dirección anterior:** el binario ya estaba compilado. Volvé a compilar con las variables delante de `cargo build`/`cargo run`; si hace falta, `cargo clean -p c2_client`.
* **El cliente no reconecta:** si la conexión se corta, hay que volver a ejecutarlo. No hay reconexión automática.
* **Comando que lee `stdin`:** el cliente no asigna una PTY. En Unix el `stdin` de cada comando se redirige a `/dev/null`, así que los comandos que esperan input reciben EOF y no consumen el comando siguiente. En Windows (PowerShell/cmd) esa redirección no está implementada: un comando que lea `stdin` puede consumir el comando siguiente y demorar el marcador. La salida también puede quedar bufferizada por el proceso hijo.
