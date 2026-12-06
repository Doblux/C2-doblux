use std::env;
use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;

const DEFAULT_IP: &str = "127.0.0.1";
const DEFAULT_PORT: &str = "4444";

fn main() {
    // Cargo vuelve a ejecutar este script cuando cambia cualquiera de las
    // variables, y reconstruye el crate porque `c2_addr.rs` cambia.
    for var in ["C2_SERVER_ADDR", "C2_SERVER_IP", "C2_SERVER_PORT"] {
        println!("cargo:rerun-if-env-changed={var}");
    }

    let addr_env = env::var("C2_SERVER_ADDR").ok();
    let ip_env = env::var("C2_SERVER_IP").ok();
    let port_env = env::var("C2_SERVER_PORT").ok();

    let addr = resolve_addr(addr_env.as_deref(), ip_env.as_deref(), port_env.as_deref())
        .unwrap_or_else(|e| panic!("dirección del servidor inválida: {e}"));

    let generated = format!(
        "// Generado por build.rs desde C2_SERVER_ADDR/C2_SERVER_IP/C2_SERVER_PORT.\n\
         pub const DEFAULT_SERVER_ADDR: &str = {addr:?};\n"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR no definido por Cargo"))
        .join("c2_addr.rs");

    fs::write(&out, generated).expect("no se pudo escribir c2_addr.rs");
}

/// Resuelve la dirección final.
///
/// Precedencia:
/// 1. `C2_SERVER_ADDR` no vacía (compatibilidad con el comportamiento anterior).
/// 2. `C2_SERVER_IP` + `C2_SERVER_PORT`, con defaults `127.0.0.1:4444`.
///
/// `C2_SERVER_ADDR` puede ser `host:puerto`, `[ipv6]:puerto`, una IPv4/IPv6
/// sola o un hostname. Si no trae puerto se usa `C2_SERVER_PORT`.
fn resolve_addr(
    addr: Option<&str>,
    ip: Option<&str>,
    port: Option<&str>,
) -> Result<String, String> {
    if let Some(addr) = non_empty(addr) {
        return normalize_addr(addr, port);
    }

    let ip = non_empty(ip).unwrap_or(DEFAULT_IP);
    let port = fallback_port(port)?;
    normalize_host(ip, port)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn fallback_port(port: Option<&str>) -> Result<u16, String> {
    parse_port(non_empty(port).unwrap_or(DEFAULT_PORT))
}

fn parse_port(raw: &str) -> Result<u16, String> {
    let raw = raw.trim();
    let port: u16 = raw
        .parse()
        .map_err(|_| format!("puerto inválido: {raw:?} (se esperaba 1..=65535)"))?;

    if port == 0 {
        return Err("el puerto 0 no es válido para un cliente".to_string());
    }

    Ok(port)
}

/// Normaliza `C2_SERVER_ADDR`. No resuelve DNS: solo valida la forma.
fn normalize_addr(raw: &str, port: Option<&str>) -> Result<String, String> {
    let raw = raw.trim();

    // IPv6 entre corchetes, con o sin puerto: [::1] o [::1]:4444.
    if let Some(rest) = raw.strip_prefix('[') {
        let Some((host, rest)) = rest.split_once(']') else {
            return Err(format!("IPv6 sin cerrar en C2_SERVER_ADDR: {raw:?}"));
        };
        let ip: Ipv6Addr = host
            .parse()
            .map_err(|_| format!("IPv6 inválida en C2_SERVER_ADDR: {host:?}"))?;

        if rest.is_empty() {
            return Ok(format!("[{ip}]:{}", fallback_port(port)?));
        }

        let Some(port) = rest.strip_prefix(':') else {
            return Err(format!("C2_SERVER_ADDR inválida: {raw:?}"));
        };
        return Ok(format!("[{ip}]:{}", parse_port(port)?));
    }

    // IPv4:puerto o [IPv6]:puerto.
    if let Ok(addr) = raw.parse::<SocketAddr>() {
        return Ok(addr.to_string());
    }

    // IPv6 sin corchetes: se agrega el puerto y se encierra entre corchetes.
    if let Ok(ip) = raw.parse::<Ipv6Addr>() {
        return Ok(format!("[{ip}]:{}", fallback_port(port)?));
    }

    // IPv4 sin puerto.
    if let Ok(ip) = raw.parse::<Ipv4Addr>() {
        return Ok(format!("{ip}:{}", fallback_port(port)?));
    }

    // hostname:puerto.
    if let Some((host, port)) = raw.rsplit_once(':') {
        if host.contains(':') {
            return Err(format!(
                "IPv6 con puerto en C2_SERVER_ADDR debe usar corchetes: [{host}]:{port}"
            ));
        }
        validate_host(host)?;
        return Ok(format!("{host}:{}", parse_port(port)?));
    }

    // hostname sin puerto.
    validate_host(raw)?;
    Ok(format!("{raw}:{}", fallback_port(port)?))
}

/// Normaliza `C2_SERVER_IP`; a diferencia de `C2_SERVER_ADDR`, no acepta puerto.
fn normalize_host(raw: &str, port: u16) -> Result<String, String> {
    let raw = raw.trim();

    if let Some(host) = raw.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        let ip: Ipv6Addr = host
            .parse()
            .map_err(|_| format!("IPv6 inválida en C2_SERVER_IP: {host:?}"))?;
        return Ok(format!("[{ip}]:{port}"));
    }

    if let Ok(ip) = raw.parse::<Ipv6Addr>() {
        return Ok(format!("[{ip}]:{port}"));
    }

    if let Ok(ip) = raw.parse::<Ipv4Addr>() {
        return Ok(format!("{ip}:{port}"));
    }

    if raw.contains(':') {
        return Err(format!(
            "C2_SERVER_IP no debe incluir puerto: {raw:?}; usá C2_SERVER_ADDR para ip:puerto"
        ));
    }

    validate_host(raw)?;
    Ok(format!("{raw}:{port}"))
}

fn validate_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("host vacío".to_string());
    }

    if host.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '/' | '[' | ']' | '@' | '#' | '?')
    }) {
        return Err(format!("host inválido: {host:?}"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_sin_variables() {
        assert_eq!(resolve_addr(None, None, None).unwrap(), "127.0.0.1:4444");
    }

    #[test]
    fn ip_y_puerto_personalizados() {
        assert_eq!(
            resolve_addr(None, Some("10.0.0.5"), Some("8989")).unwrap(),
            "10.0.0.5:8989"
        );
    }

    #[test]
    fn addr_tiene_prioridad() {
        assert_eq!(
            resolve_addr(Some("example.com:9000"), Some("10.0.0.5"), Some("8989")).unwrap(),
            "example.com:9000"
        );
    }

    #[test]
    fn addr_vacia_usa_ip_y_puerto() {
        assert_eq!(
            resolve_addr(Some("   "), Some("10.0.0.5"), Some("8989")).unwrap(),
            "10.0.0.5:8989"
        );
    }

    #[test]
    fn espacios_en_variables_se_limpian() {
        assert_eq!(
            resolve_addr(None, Some("  ::1  "), Some(" 8989 ")).unwrap(),
            "[::1]:8989"
        );
    }

    #[test]
    fn ipv6_sin_corchetes_se_encierra() {
        assert_eq!(
            resolve_addr(None, Some("2001:db8::1"), Some("8989")).unwrap(),
            "[2001:db8::1]:8989"
        );
        assert_eq!(
            resolve_addr(Some("2001:db8::1"), None, Some("8989")).unwrap(),
            "[2001:db8::1]:8989"
        );
    }

    #[test]
    fn ipv6_con_corchetes_se_acepta() {
        assert_eq!(
            resolve_addr(None, Some("[::1]"), Some("8989")).unwrap(),
            "[::1]:8989"
        );
        assert_eq!(
            resolve_addr(Some("[::1]:8989"), None, None).unwrap(),
            "[::1]:8989"
        );
        assert_eq!(
            resolve_addr(Some("[::1]"), None, Some("8989")).unwrap(),
            "[::1]:8989"
        );
    }

    #[test]
    fn hostnames_sin_puerto_usan_el_puerto_configurado() {
        assert_eq!(
            resolve_addr(Some("example.com"), None, Some("8989")).unwrap(),
            "example.com:8989"
        );
        assert_eq!(
            resolve_addr(None, Some("localhost"), Some("8989")).unwrap(),
            "localhost:8989"
        );
    }

    #[test]
    fn addr_con_puerto_ignora_un_c2_server_port_invalido() {
        assert_eq!(
            resolve_addr(Some("example.com:9000"), None, Some("no-es-puerto")).unwrap(),
            "example.com:9000"
        );
    }

    #[test]
    fn valores_invalidos_fallan() {
        assert!(resolve_addr(None, Some("127.0.0.1"), Some("0")).is_err());
        assert!(resolve_addr(None, Some("127.0.0.1"), Some("70000")).is_err());
        assert!(resolve_addr(None, Some("127.0.0.1"), Some("abc")).is_err());
        assert!(resolve_addr(None, Some("127.0.0.1:4444"), None).is_err());
        assert!(resolve_addr(Some("example.com:abc"), None, None).is_err());
        assert!(resolve_addr(Some("host:0"), None, None).is_err());
        assert!(resolve_addr(Some("bad host:4444"), None, None).is_err());
    }
}
