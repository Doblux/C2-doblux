use crate::conn::ConnId;
use std::time::Duration;
use tokio::sync::mpsc;

pub enum AiEvent {
    Response { id: ConnId, text: String },
    Error { id: ConnId, err: String },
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

    pub fn request_analysis(
        &self,
        tx: mpsc::Sender<AiEvent>,
        id: ConnId,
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

            let send_fut = client
                .post(&url)
                .header("Authorization", format!("Bearer {api_key}"))
                .header("Content-Type", "application/json")
                .json(&payload)
                .send();

            let response = match tokio::time::timeout(timeout, send_fut).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => {
                    let _ = tx
                        .send(AiEvent::Error {
                            id,
                            err: format!("Error de red: {e}"),
                        })
                        .await;
                    return;
                }
                Err(_) => {
                    let _ = tx
                        .send(AiEvent::Error {
                            id,
                            err: format!("Timeout tras {}s", timeout.as_secs()),
                        })
                        .await;
                    return;
                }
            };

            let status = response.status();
            let body = match response.text().await {
                Ok(t) => t,
                Err(e) => {
                    let _ = tx
                        .send(AiEvent::Error {
                            id,
                            err: format!("Error leyendo respuesta: {e}"),
                        })
                        .await;
                    return;
                }
            };

            if !status.is_success() {
                let msg = extract_api_error(&body)
                    .unwrap_or_else(|| format!("HTTP {}: {}", status.as_u16(), body));
                let _ = tx.send(AiEvent::Error { id, err: msg }).await;
                return;
            }

            match extract_openai_text(&body) {
                Some(text) => {
                    let _ = tx.send(AiEvent::Response { id, text }).await;
                }
                None => {
                    let _ = tx
                        .send(AiEvent::Error {
                            id,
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
