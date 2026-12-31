use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use tokio::sync::Mutex;
use yup_oauth2::authenticator::Authenticator;
use yup_oauth2::authenticator_delegate::InstalledFlowDelegate;
use yup_oauth2::{
    DefaultHyperClientBuilder, HyperClientBuilder, InstalledFlowAuthenticator,
    InstalledFlowReturnMethod,
};

use crate::alerts;

pub const GMAIL_READONLY_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";

type OAuthAuthenticator =
    Authenticator<<DefaultHyperClientBuilder as HyperClientBuilder>::Connector>;

/// Delegado personalizado para apps GUI sin consola (`windows_subsystem = "windows"`):
/// abre automáticamente el navegador predeterminado y avisa mediante notificación nativa.
struct BrowserFlowDelegate;

impl InstalledFlowDelegate for BrowserFlowDelegate {
    fn present_user_url<'a>(
        &'a self,
        url: &'a str,
        need_code: bool,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>> {
        Box::pin(async move {
            tracing::info!("Autorización OAuth2 requerida. Abriendo URL en el navegador: {url}");

            match open::that_detached(url) {
                Ok(()) => {
                    alerts::show_system_toast(
                        "GmailNotification - Autorización requerida",
                        "Se abrió tu navegador para iniciar sesión en Google (solo lectura).",
                    );
                }
                Err(err) => {
                    tracing::error!("No se pudo abrir el navegador automáticamente: {err}");
                    alerts::show_system_toast(
                        "GmailNotification - Error al abrir navegador",
                        "No se pudo abrir el navegador. Revisa gmail_notification.log para copiar el enlace de inicio de sesión.",
                    );
                }
            }

            if need_code {
                Err(
                    "Se esperaba un flujo con código manual, pero se configuró redirección HTTP local."
                        .to_string(),
                )
            } else {
                Ok(String::new())
            }
        })
    }
}

/// Gestiona el ciclo de vida de OAuth2: lectura de `credentials.json`, caché en `token.json`
/// y renovación automática transparente.
#[derive(Clone)]
pub struct GmailAuth {
    credentials_path: PathBuf,
    token_path: PathBuf,
    authenticator: Arc<Mutex<Option<OAuthAuthenticator>>>,
}

impl GmailAuth {
    pub fn new(credentials_path: PathBuf, token_path: PathBuf) -> Self {
        Self {
            credentials_path,
            token_path,
            authenticator: Arc::new(Mutex::new(None)),
        }
    }

    pub fn has_credentials_file(&self) -> bool {
        self.credentials_path.exists()
    }

    pub fn has_token_file(&self) -> bool {
        self.token_path.exists()
    }

    /// Limpia el autenticador en caché (útil tras importar `credentials.json` o borrar `token.json`).
    pub async fn reset(&self) {
        let mut guard = self.authenticator.lock().await;
        *guard = None;
    }

    async fn get_or_init_authenticator(&self) -> Result<OAuthAuthenticator> {
        let mut guard = self.authenticator.lock().await;
        if let Some(ref auth) = *guard {
            return Ok(auth.clone());
        }

        if !self.credentials_path.exists() {
            return Err(anyhow!(
                "No se encontró credentials.json en {}",
                self.credentials_path.display()
            ));
        }

        let secret = yup_oauth2::read_application_secret(&self.credentials_path)
            .await
            .with_context(|| {
                format!(
                    "No se pudo leer o parsear {}. Verifica que sea un JSON válido de cliente de escritorio (Desktop app) de Google Cloud.",
                    self.credentials_path.display()
                )
            })?;

        let auth = InstalledFlowAuthenticator::builder(
            secret,
            InstalledFlowReturnMethod::HTTPRedirect,
        )
        .flow_delegate(Box::new(BrowserFlowDelegate))
        .persist_tokens_to_disk(&self.token_path)
        .build()
        .await
        .context("No se pudo inicializar el autenticador OAuth2")?;

        *guard = Some(auth.clone());
        Ok(auth)
    }

    /// Devuelve un access token válido (usando `token.json` o refrescándolo si expiró).
    pub async fn access_token(&self) -> Result<String> {
        let auth = self.get_or_init_authenticator().await?;
        let scopes = &[GMAIL_READONLY_SCOPE];
        let token = auth.token(scopes).await.with_context(|| {
            format!(
                "No se pudo obtener el token OAuth2. Si el acceso fue revocado, borra {} y reinicia.",
                self.token_path.display()
            )
        })?;
        token
            .token()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("Google no devolvió un access token válido"))
    }

    /// Fuerza la renovación del token (útil si Gmail responde HTTP 401 por expiración).
    pub async fn force_refresh_token(&self) -> Result<String> {
        let auth = self.get_or_init_authenticator().await?;
        let scopes = &[GMAIL_READONLY_SCOPE];
        let token = auth
            .force_refreshed_token(scopes)
            .await
            .context("No se pudo renovar el token OAuth2")?;
        token
            .token()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("Google no devolvió un access token tras renovar"))
    }
}
