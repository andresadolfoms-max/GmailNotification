use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};

use crate::auth::GmailAuth;
use crate::config::{AppConfig, Lote, ModoFiltro, normalize_for_match};

const GMAIL_API_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";
const MAX_SEEN_IDS: usize = 1000;
const MAX_UNREAD_PER_POLL: usize = 25;
const MAX_BODY_CHARS: usize = 16_384;

/// Representa una alerta disparada por el primer lote coincidente para un correo nuevo.
#[derive(Debug, Clone)]
pub struct MatchedAlert {
    pub message_id: String,
    pub lote: Lote,
    pub sender: String,
    pub subject: String,
}

/// Información normalizada de un correo descargado de la API de Gmail.
#[derive(Debug, Clone)]
pub struct EmailSummary {
    pub id: String,
    pub sender: String,
    pub subject: String,
    pub snippet: String,
    pub body_text: String,
}

/// Registro persistente de `message_id` ya evaluados con límite de tamaño para evitar
/// crecimiento infinito de `seen.json`.
#[derive(Debug)]
pub struct SeenStore {
    path: PathBuf,
    order: VecDeque<String>,
    set: HashSet<String>,
    max_entries: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct SeenFile {
    ids: Vec<String>,
}

impl SeenStore {
    pub fn load(path: PathBuf) -> Self {
        Self::load_with_limit(path, MAX_SEEN_IDS)
    }

    pub fn load_with_limit(path: PathBuf, max_entries: usize) -> Self {
        let mut order = VecDeque::new();
        let mut set = HashSet::new();

        if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<SeenFile>(&raw) {
                    Ok(parsed) => {
                        for id in parsed.ids {
                            if set.insert(id.clone()) {
                                order.push_back(id);
                            }
                        }
                        while order.len() > max_entries {
                            if let Some(oldest) = order.pop_front() {
                                set.remove(&oldest);
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            "seen.json está corrupto ({err}); se iniciará un historial vacío."
                        );
                    }
                },
                Err(err) => {
                    tracing::warn!("No se pudo leer seen.json ({err}); se iniciará vacío.");
                }
            }
        }

        Self {
            path,
            order,
            set,
            max_entries,
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn insert(&mut self, id: String) {
        if !self.set.insert(id.clone()) {
            return;
        }
        self.order.push_back(id);
        while self.order.len() > self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    /// Escritura atómica mediante archivo temporal + `rename` para evitar corrupción.
    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("No se pudo crear la carpeta {}", parent.display())
                })?;
            }
        }

        let payload = SeenFile {
            ids: self.order.iter().cloned().collect(),
        };
        let json =
            serde_json::to_string_pretty(&payload).context("No se pudo serializar seen.json")?;
        let tmp_path = temp_path_for(&self.path);
        std::fs::write(&tmp_path, json)
            .with_context(|| format!("No se pudo escribir {}", tmp_path.display()))?;
        std::fs::rename(&tmp_path, &self.path).with_context(|| {
            format!(
                "No se pudo reemplazar {} con {}",
                self.path.display(),
                tmp_path.display()
            )
        })?;
        Ok(())
    }
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut tmp = path.to_path_buf();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("seen.json");
    tmp.set_file_name(format!("{file_name}.tmp"));
    tmp
}

#[derive(Debug, Deserialize)]
struct MessageListResponse {
    #[serde(default)]
    messages: Vec<MessageRef>,
}

#[derive(Debug, Deserialize)]
struct MessageRef {
    id: String,
}

#[derive(Debug, Deserialize)]
struct MessageResponse {
    id: String,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    payload: Option<MessagePart>,
}

#[derive(Debug, Deserialize)]
struct MessagePart {
    #[serde(rename = "mimeType", default)]
    mime_type: String,
    #[serde(default)]
    headers: Vec<MessageHeader>,
    #[serde(default)]
    body: Option<MessageBody>,
    #[serde(default)]
    parts: Vec<MessagePart>,
}

#[derive(Debug, Deserialize)]
struct MessageHeader {
    #[serde(default)]
    name: String,
    #[serde(default)]
    value: String,
}

#[derive(Debug, Deserialize)]
struct MessageBody {
    #[serde(default)]
    data: Option<String>,
}

/// Cliente ligero para la API REST de Gmail.
#[derive(Clone)]
pub struct GmailClient {
    http: Client,
    auth: GmailAuth,
}

impl GmailClient {
    pub fn new(auth: GmailAuth) -> Result<Self> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .user_agent("GmailNotification/0.1")
            .build()
            .context("No se pudo construir el cliente HTTP")?;
        Ok(Self { http, auth })
    }

    pub fn auth(&self) -> &GmailAuth {
        &self.auth
    }

    /// Consulta correos `is:unread`, descarta los ya vistos en `seen`, evalúa los `[[lotes]]`
    /// en orden y devuelve únicamente las alertas nuevas a disparar.
    pub async fn fetch_new_alerts(
        &self,
        config: &AppConfig,
        seen: &mut SeenStore,
    ) -> Result<Vec<MatchedAlert>> {
        let unread_ids = self.list_unread_ids().await?;
        let new_ids: Vec<String> = unread_ids
            .into_iter()
            .filter(|id| !seen.contains(id))
            .collect();

        if new_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut alerts = Vec::new();
        let mut dirty = false;

        for id in new_ids {
            match self.fetch_message_summary(&id).await {
                Ok(email) => {
                    if let Some(lote) = find_matching_lote(&email, &config.lotes) {
                        alerts.push(MatchedAlert {
                            message_id: email.id.clone(),
                            lote: lote.clone(),
                            sender: email.sender,
                            subject: email.subject,
                        });
                    }
                    // Se marca como evaluado incluso si no coincidió con ningún lote para no
                    // volver a descargarlo ni consumir cuota en cada ciclo.
                    seen.insert(id);
                    dirty = true;
                }
                Err(err) => {
                    tracing::warn!(
                        "No se pudo obtener el correo {id}: {err}. Se reintentará en el próximo ciclo."
                    );
                }
            }
        }

        if dirty {
            if let Err(err) = seen.save() {
                tracing::error!("No se pudo guardar seen.json: {err}");
            }
        }

        Ok(alerts)
    }

    async fn list_unread_ids(&self) -> Result<Vec<String>> {
        let url = format!(
            "{GMAIL_API_BASE}?q=is%3Aunread&maxResults={MAX_UNREAD_PER_POLL}"
        );
        let resp: MessageListResponse = self.get_json_with_retry(&url).await?;
        Ok(resp.messages.into_iter().map(|m| m.id).collect())
    }

    async fn fetch_message_summary(&self, message_id: &str) -> Result<EmailSummary> {
        let url = format!("{GMAIL_API_BASE}/{message_id}?format=full");
        let msg: MessageResponse = self.get_json_with_retry(&url).await?;

        let mut sender = String::new();
        let mut subject = String::new();
        let mut body_text = String::new();

        if let Some(ref payload) = msg.payload {
            for header in &payload.headers {
                if header.name.eq_ignore_ascii_case("from") {
                    sender = header.value.clone();
                } else if header.name.eq_ignore_ascii_case("subject") {
                    subject = header.value.clone();
                }
            }

            extract_text_from_part(payload, "text/plain", &mut body_text);
            if body_text.trim().is_empty() {
                let mut html_text = String::new();
                extract_text_from_part(payload, "text/html", &mut html_text);
                if !html_text.trim().is_empty() {
                    body_text = strip_html_tags(&html_text);
                }
            }
        }

        if subject.trim().is_empty() {
            subject = "(Sin asunto)".to_string();
        }
        if sender.trim().is_empty() {
            sender = "(Remitente desconocido)".to_string();
        }

        truncate_chars(&mut body_text, MAX_BODY_CHARS);

        Ok(EmailSummary {
            id: msg.id,
            sender,
            subject,
            snippet: msg.snippet,
            body_text,
        })
    }

    /// Ejecuta una petición GET JSON autenticada con un único reintento si Google responde 401.
    async fn get_json_with_retry<T: for<'de> Deserialize<'de>>(&self, url: &str) -> Result<T> {
        let token = self.auth.access_token().await?;
        let response = self
            .http
            .get(url)
            .bearer_auth(&token)
            .send()
            .await
            .context("Error de red al consultar la API de Gmail")?;

        if response.status() == StatusCode::UNAUTHORIZED {
            tracing::info!("Token rechazado con 401; renovando e intentando una vez más...");
            let refreshed = self.auth.force_refresh_token().await?;
            let retry_resp = self
                .http
                .get(url)
                .bearer_auth(&refreshed)
                .send()
                .await
                .context("Error de red tras renovar el token")?;
            return parse_gmail_response(retry_resp).await;
        }

        parse_gmail_response(response).await
    }
}

async fn parse_gmail_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
) -> Result<T> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let preview: String = body.chars().take(300).collect();
        return Err(anyhow!("Gmail API devolvió HTTP {status}: {preview}"));
    }
    response
        .json::<T>()
        .await
        .context("No se pudo parsear la respuesta JSON de la API de Gmail")
}

/// Evalúa los `[[lotes]]` en orden estricto de arriba hacia abajo y retorna el primero que coincida.
pub fn find_matching_lote<'a>(email: &EmailSummary, lotes: &'a [Lote]) -> Option<&'a Lote> {
    let sender_norm = normalize_for_match(&email.sender);
    let searchable_text = normalize_for_match(&format!(
        "{}\n{}\n{}",
        email.subject, email.snippet, email.body_text
    ));

    lotes.iter().find(|lote| {
        let sender_match = || {
            lote.remitentes.iter().any(|pattern| {
                let clean = normalize_for_match(pattern.trim());
                !clean.is_empty() && sender_norm.contains(&clean)
            })
        };
        let keyword_match = || {
            lote.palabras_clave.iter().any(|keyword| {
                let clean = normalize_for_match(keyword.trim());
                !clean.is_empty() && searchable_text.contains(&clean)
            })
        };

        match lote.effective_filter_mode() {
            Some(ModoFiltro::SoloRemitentes) => {
                if !sender_match() {
                    return false;
                }
                if lote.cualquier_correo_remitente {
                    true
                } else {
                    keyword_match()
                }
            }
            Some(ModoFiltro::Cualquiera) => keyword_match(),
            // Compatibilidad con configuraciones previas sin `modo_filtro`.
            None => sender_match() || keyword_match(),
        }
    })
}

fn extract_text_from_part(part: &MessagePart, target_mime: &str, out: &mut String) {
    if out.len() >= MAX_BODY_CHARS {
        return;
    }

    if part.mime_type.eq_ignore_ascii_case(target_mime) {
        if let Some(ref body) = part.body {
            if let Some(ref encoded) = body.data {
                if let Some(decoded) = decode_gmail_base64(encoded) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&decoded);
                }
            }
        }
    }

    for child in &part.parts {
        extract_text_from_part(child, target_mime, out);
        if out.len() >= MAX_BODY_CHARS {
            break;
        }
    }
}

fn decode_gmail_base64(encoded: &str) -> Option<String> {
    let cleaned: String = encoded
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .collect();
    let bytes = URL_SAFE_NO_PAD.decode(cleaned.as_bytes()).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut inside_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => {
                inside_tag = true;
                out.push(' ');
            }
            '>' => inside_tag = false,
            _ if !inside_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn truncate_chars(text: &mut String, max_chars: usize) {
    if let Some((idx, _)) = text.char_indices().nth(max_chars) {
        text.truncate(idx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TipoAudio;

    fn sample_lote(nombre: &str, remitentes: &[&str], palabras: &[&str]) -> Lote {
        Lote {
            nombre: nombre.to_string(),
            modo_filtro: None,
            cualquier_correo_remitente: false,
            remitentes: remitentes.iter().map(|s| (*s).to_string()).collect(),
            palabras_clave: palabras.iter().map(|s| (*s).to_string()).collect(),
            notificacion_pantalla: true,
            tipo_audio: TipoAudio::Ninguno,
            ruta_audio: None,
            tts_texto: None,
        }
    }

    #[test]
    fn first_matching_lote_wins_and_ignores_empty_patterns() {
        let email = EmailSummary {
            id: "1".to_string(),
            sender: "Equipo <avisos@ejemplo.com>".to_string(),
            subject: "Inscripción a reunión".to_string(),
            snippet: String::new(),
            body_text: "Recordatorio importante".to_string(),
        };
        let lotes = vec![
            sample_lote("Vacio", &[""], &["   "]),
            sample_lote("Reuniones", &[], &["inscripcion"]),
            sample_lote("Dominio", &["@ejemplo.com"], &[]),
        ];
        let matched = find_matching_lote(&email, &lotes).expect("debe coincidir");
        assert_eq!(matched.nombre, "Reuniones");
    }

    #[test]
    fn solo_remitentes_with_and_without_keywords() {
        let from_work = EmailSummary {
            id: "10".to_string(),
            sender: "Jefatura <jefe@miempresa.com>".to_string(),
            subject: "Resumen semanal".to_string(),
            snippet: String::new(),
            body_text: "Sin novedades por hoy".to_string(),
        };
        let from_other = EmailSummary {
            id: "11".to_string(),
            sender: "Spam <promo@otro.com>".to_string(),
            subject: "Oferta urgente".to_string(),
            snippet: String::new(),
            body_text: "Urgente hoy".to_string(),
        };

        let mut require_kw = sample_lote("TrabajoUrgente", &["@miempresa.com"], &["urgente"]);
        require_kw.modo_filtro = Some(ModoFiltro::SoloRemitentes);
        require_kw.cualquier_correo_remitente = false;
        assert!(find_matching_lote(&from_work, &[require_kw.clone()]).is_none());
        assert!(find_matching_lote(&from_other, &[require_kw.clone()]).is_none());

        let mut work_urgent = from_work.clone();
        work_urgent.subject = "Cambio URGENTE".to_string();
        assert!(find_matching_lote(&work_urgent, &[require_kw]).is_some());

        let mut any_from_sender = sample_lote("TodoTrabajo", &["@miempresa.com"], &[]);
        any_from_sender.modo_filtro = Some(ModoFiltro::SoloRemitentes);
        any_from_sender.cualquier_correo_remitente = true;
        assert!(find_matching_lote(&from_work, &[any_from_sender.clone()]).is_some());
        assert!(find_matching_lote(&from_other, &[any_from_sender]).is_none());
    }

    #[test]
    fn cualquiera_mode_ignores_sender_and_checks_keywords() {
        let email = EmailSummary {
            id: "12".to_string(),
            sender: "Alguien <x@cualquier-dominio.net>".to_string(),
            subject: "Factura de luz".to_string(),
            snippet: String::new(),
            body_text: String::new(),
        };
        let mut lote = sample_lote("Facturas", &["@no-importa.com"], &["factura"]);
        lote.modo_filtro = Some(ModoFiltro::Cualquiera);
        assert!(find_matching_lote(&email, &[lote]).is_some());
    }

    #[test]
    fn matches_sender_or_body_case_insensitive() {
        let email = EmailSummary {
            id: "2".to_string(),
            sender: "GitHub <noreply@github.com>".to_string(),
            subject: "Repo update".to_string(),
            snippet: String::new(),
            body_text: "Tu PULL REQUEST fue aprobado".to_string(),
        };
        let lotes = vec![sample_lote("GitHub", &[], &["pull request"])];
        assert!(find_matching_lote(&email, &lotes).is_some());

        let lotes_sender = vec![sample_lote("GH", &["NOREPLY@GITHUB.COM"], &[])];
        assert!(find_matching_lote(&email, &lotes_sender).is_some());
    }

    #[test]
    fn base64_decoder_handles_padding_and_url_safe_chars() {
        let encoded = "SG9sYSBtdW5kbyE=";
        assert_eq!(decode_gmail_base64(encoded).as_deref(), Some("Hola mundo!"));
        let unpadded = "SG9sYSBtdW5kbyE";
        assert_eq!(decode_gmail_base64(unpadded).as_deref(), Some("Hola mundo!"));
    }

    #[test]
    fn seen_store_caps_history_size() {
        let tmp = std::env::temp_dir().join(format!(
            "gmail_notification_test_seen_{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp);

        let mut store = SeenStore::load_with_limit(tmp.clone(), 3);
        store.insert("a".to_string());
        store.insert("b".to_string());
        store.insert("c".to_string());
        store.insert("d".to_string());
        assert!(!store.contains("a"));
        assert!(store.contains("b"));
        assert!(store.contains("c"));
        assert!(store.contains("d"));
        store.save().expect("save");

        let reloaded = SeenStore::load_with_limit(tmp.clone(), 3);
        assert!(!reloaded.contains("a"));
        assert!(reloaded.contains("d"));

        let _ = std::fs::remove_file(&tmp);
    }
}
