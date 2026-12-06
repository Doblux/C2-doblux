use crate::conn::ConnId;
use std::time::Duration;
use tokio::sync::mpsc;

pub enum AiEvent {
    Response {
        id: ConnId,
        request_id: u64,
        text: String,
    },
    Error {
        id: ConnId,
        request_id: u64,
        err: String,
    },
}

pub struct AiAgent {
    pub client: reqwest::Client,
    pub api_key: String,
    pub base_url: String, // ej: https://api.openai.com/v1  o  https://openrouter.ai/api/v1
    pub model: String,
    pub system_prompt: String,
    pub max_context_lines: usize,
    pub request_timeout: Duration,
}

impl AiAgent {
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            api_key: api_key.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model: model.into(),
            system_prompt: String::from(
                "Rol: analista de escalada de privilegios en pentest autorizado.
No aclares contexto legal ni des teoría: solo resultados accionables.

════════ INSTRUCCIONES DE FORMATO ════════
Cada respuesta DEBE tener exactamente estas dos secciones, con los
delimitadores exactos (sin espacios extra):

<<<CONTEXT_UPDATE>>>
<resumen acumulado de lo encontrado en la máquina hasta ahora>
<<<END_CONTEXT>>>

<<<VECTORS>>>
<vectores de escalada>
<<<END_VECTORS>>>

Reglas del CONTEXT_UPDATE:
- Incluí TODO lo encontrado hasta ahora (no solo esta consulta).
- Formato: SO, usuario actual, hallazgos clave (SUID, capabilities,
  sudo -l, crons, servicios, CVEs, credenciales, grupos peligrosos).
- Máximo 40 líneas. Reemplaza el contexto anterior por completo.
- Si no hay nada nuevo, copiá el contexto que recibiste sin cambios.

Reglas de VECTORS:
1. Cero preámbulos, cero disclaimers.
2. Por cada vector: nombre, requisito, comando exacto, riesgo (bajo/medio/alto).
3. GTFOBins, LOLBAS, winPEAS, PowerUp como vocabulario.
4. Si no hay señal: 'sin vectores claros' + comando concreto para obtener señal.
5. Español, breve. Comandos en bloque de código.
6. Detectá el SO por el contenido.

Windows: SeImpersonate/SeAssignPrimaryToken (PrintSpoofer, GodPotato),
rutas de servicio sin comillas, permisos escritura en dirs de servicio,
AlwaysInstallElevated, tokens de sesión, credenciales en registro/unattend, ACL débiles.

Linux: SUID/SGID, capabilities, sudo -l, cron jobs y timers escribibles,
PATH escribible en scripts root, unidades systemd débiles, grupos
peligrosos (docker, lxd, disk), archivos de config escribibles.",
            ),
            max_context_lines: 50,
            request_timeout: Duration::from_secs(30),
        }
    }

    /// Crea el agente desde variables de entorno o valores por defecto.
    /// Variables soportadas:
    ///   AI_API_KEY   (obligatoria)
    ///   AI_BASE_URL  (default: https://api.openai.com/v1)
    ///   AI_MODEL     (default: gpt-4o-mini)
    pub fn from_env() -> Result<Self, String> {
        let api_key = std::env::var("AI_API_KEY")
            .or_else(|_| std::env::var("OPENAI_API_KEY"))
            .map_err(|_| "Falta definir AI_API_KEY (o OPENAI_API_KEY)".to_string())?
            .trim()
            .to_string();

        if api_key.is_empty() {
            return Err("AI_API_KEY está vacía".into());
        }

        let base_url = std::env::var("AI_BASE_URL")
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());

        let model = std::env::var("AI_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string());

        Ok(Self::new(api_key, base_url, model))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_analysis(
        &self,
        tx: mpsc::Sender<AiEvent>,
        id: ConnId,
        request_id: u64,
        ip: String,
        nombre: String,
        terminal_output: &str,
        ai_context: &str,
    ) {
        let client = self.client.clone();
        let api_key = self.api_key.clone();
        let base_url = self.base_url.clone();
        let model = self.model.clone();
        let system_prompt = self.system_prompt.clone();
        let max_lines = self.max_context_lines;
        let timeout = self.request_timeout;

        let recent = extract_recent_lines(terminal_output, max_lines);

        // Capturamos ai_context para moverlo al spawn
        let ai_context = ai_context.to_string();

        tokio::spawn(async move {
            let url = format!("{}/chat/completions", base_url);

            // Construimos el mensaje de usuario combinando contexto acumulado
            // (hallazgos de análisis anteriores) con la salida nueva de terminal.
            let user_content = if ai_context.is_empty() {
                format!(
                    "Agente: {nombre} ({ip})\n\
                     [Primera consulta — sin contexto previo]\n\n\
                     Salida de terminal:\n```\n{recent}\n```"
                )
            } else {
                format!(
                    "Agente: {nombre} ({ip})\n\n\
                     === CONTEXTO ACUMULADO (análisis previos) ===\n\
                     {ai_context}\n\
                     === FIN CONTEXTO ===\n\n\
                     Salida nueva de terminal:\n```\n{recent}\n```"
                )
            };

            let payload = serde_json::json!({
                "model": model,
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user",   "content": user_content }
                ],
                "temperature": 0.3,
            });

            // El timeout cubre conexión, headers y lectura completa del body.
            // Antes solo cubría `.send()`, así que un body colgado dejaba
            // `ai_loading` en true para siempre.
            let request = client
                .post(&url)
                .header("Authorization", format!("Bearer {api_key}"))
                .header("Content-Type", "application/json")
                .json(&payload);

            let (status, body) = match tokio::time::timeout(timeout, async {
                let response = request.send().await?;
                let status = response.status();
                let body = response.text().await?;
                Ok::<_, reqwest::Error>((status, body))
            })
            .await
            {
                Ok(Ok(result)) => result,
                Ok(Err(e)) => {
                    let _ = tx
                        .send(AiEvent::Error {
                            id,
                            request_id,
                            err: format!("Error de red o lectura: {e}"),
                        })
                        .await;
                    return;
                }
                Err(_) => {
                    let _ = tx
                        .send(AiEvent::Error {
                            id,
                            request_id,
                            err: format!("Timeout tras {}s", timeout.as_secs()),
                        })
                        .await;
                    return;
                }
            };

            if !status.is_success() {
                let msg = extract_api_error(&body)
                    .unwrap_or_else(|| format!("HTTP {}: {}", status.as_u16(), body));
                let _ = tx
                    .send(AiEvent::Error {
                        id,
                        request_id,
                        err: msg,
                    })
                    .await;
                return;
            }

            match extract_openai_text(&body) {
                Some(text) => {
                    let _ = tx
                        .send(AiEvent::Response {
                            id,
                            request_id,
                            text,
                        })
                        .await;
                }
                None => {
                    let _ = tx
                        .send(AiEvent::Error {
                            id,
                            request_id,
                            err: "La respuesta no contenía texto útil".into(),
                        })
                        .await;
                }
            }
        });
    }
}

fn extract_recent_lines(text: &str, max_lines: usize) -> String {
    if max_lines == 0 {
        return String::new();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn extract_openai_text(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get("choices")?
        .as_array()?
        .first()?
        .get("message")?
        .get("content")?
        .as_str()
        .map(|s| s.trim().to_string())
}

fn extract_api_error(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    // Formato OpenAI clásico
    if let Some(msg) = v.pointer("/error/message").and_then(|m| m.as_str()) {
        return Some(msg.to_string());
    }
    // Algunos proveedores ponen el error en "message" raíz
    v.get("message")
        .and_then(|m| m.as_str())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn extrae_texto_y_error_del_formato_openai() {
        let body = r#"{"choices":[{"message":{"content":"  hola  "}}]}"#;
        assert_eq!(extract_openai_text(body).as_deref(), Some("hola"));

        let err = r#"{"error":{"message":"API caída"}}"#;
        assert_eq!(extract_api_error(err).as_deref(), Some("API caída"));
    }

    #[tokio::test]
    async fn timeout_cubre_lectura_del_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            // Manda headers y un body incompleto, después se cuelga. Así el
            // timeout tiene que cubrir `response.text()`, no solo `.send()`.
            let _ = socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\n\
                      Content-Type: application/json\r\n\
                      Content-Length: 1000\r\n\
                      \r\n\
                      {\"choices\":[",
                )
                .await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let mut agent = AiAgent::new("key", format!("http://{addr}"), "model");
        agent.request_timeout = Duration::from_millis(100);

        let (tx, mut rx) = mpsc::channel(4);
        agent.request_analysis(
            tx,
            ConnId::test(1),
            42,
            "127.0.0.1".into(),
            "agente".into(),
            "salida",
            "",
        );

        let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("la petición debe resolver por timeout")
            .expect("debe llegar un evento");

        match event {
            AiEvent::Error {
                id,
                request_id,
                err,
            } => {
                assert_eq!(id, ConnId::test(1));
                assert_eq!(request_id, 42);
                assert!(err.contains("Timeout"), "error inesperado: {err}");
            }
            AiEvent::Response { .. } => panic!("no debía haber respuesta"),
        }

        server.abort();
    }
}
