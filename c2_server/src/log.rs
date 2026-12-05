// src/logging.rs
//
// Logger mínimo a archivo para errores que ocurren fuera del hilo de dibujo.
//
// La TUI usa raw mode + alternate screen: un `eprintln!` en cualquier tarea de
// fondo puede corromper el frame. En vez de silenciar esos errores, los
// mandamos a un archivo. No agrega dependencias y es suficiente para el
// volumen actual (errores de conexión, archivado, IA).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static LOG: OnceLock<Mutex<File>> = OnceLock::new();

/// Abre (o crea) el archivo de log en modo append.
///
/// Debe llamarse antes de entrar en raw mode: si falla, `main` puede usar
/// `eprintln!` sin romper la TUI.
pub fn init(path: &str) -> std::io::Result<()> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;

    // Si ya estaba inicializado (por ejemplo en tests), no hacemos nada.
    let _ = LOG.set(Mutex::new(file));
    Ok(())
}

pub fn error(args: std::fmt::Arguments<'_>) {
    write("ERROR", args);
}

pub fn warn(args: std::fmt::Arguments<'_>) {
    write("WARN", args);
}

pub fn info(args: std::fmt::Arguments<'_>) {
    write("INFO", args);
}

fn write(level: &str, args: std::fmt::Arguments<'_>) {
    let Some(log) = LOG.get() else {
        return;
    };

    let Ok(mut file) = log.lock() else {
        return;
    };

    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let _ = writeln!(file, "[{secs}] [{level}] {args}");
}
