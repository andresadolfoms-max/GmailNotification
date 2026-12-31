use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{Local, NaiveTime};
use serde::{Deserialize, Serialize};

pub const DEFAULT_CHECK_INTERVAL_SECONDS: u64 = 30;
pub const MIN_CHECK_INTERVAL_SECONDS: u64 = 5;
pub const DEFAULT_CONFIG_TEMPLATE: &str = include_str!("../config.example.toml");

/// Rutas de trabajo resueltas de forma portable (CWD si existen allí; si no, junto al ejecutable).
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub base_dir: PathBuf,
    pub config_path: PathBuf,
    pub credentials_path: PathBuf,
    pub token_path: PathBuf,
    pub seen_path: PathBuf,
    pub log_path: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));

        // Prioriza el directorio actual si el usuario ya colocó config o credenciales allí
        // (útil con `cargo run`). De lo contrario usa la carpeta del binario (útil al iniciar
        // el `.exe` portable por doble clic o desde el inicio de Windows).
        let base_dir = if cwd.join("config.toml").exists() || cwd.join("credentials.json").exists() {
            cwd
        } else {
            exe_dir.unwrap_or(cwd)
        };

        Self {
            config_path: base_dir.join("config.toml"),
            credentials_path: base_dir.join("credentials.json"),
            token_path: base_dir.join("token.json"),
            seen_path: base_dir.join("seen.json"),
            log_path: base_dir.join("gmail_notification.log"),
            base_dir,
        }
    }

    /// Resuelve rutas relativas de audio respecto al directorio base de la aplicación.
    pub fn resolve_audio_path(&self, raw: &str) -> PathBuf {
        let path = PathBuf::from(raw.trim());
        if path.is_absolute() {
            path
        } else {
            self.base_dir.join(path)
        }
    }

    /// Crea `config.toml` a partir de `config.example.toml` si todavía no existe.
    pub fn ensure_config_exists(&self) -> Result<bool> {
        if self.config_path.exists() {
            return Ok(false);
        }
        if let Some(parent) = self.config_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("No se pudo crear la carpeta {}", parent.display())
                })?;
            }
        }
        std::fs::write(&self.config_path, DEFAULT_CONFIG_TEMPLATE).with_context(|| {
            format!(
                "No se pudo crear el archivo inicial {}",
                self.config_path.display()
            )
        })?;
        Ok(true)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_check_interval")]
    pub check_interval_seconds: u64,

    #[serde(default = "default_true")]
    pub minimizar_a_bandeja: bool,

    #[serde(default)]
    pub horario_silencio: Option<HorarioSilencio>,

    #[serde(default)]
    pub lotes: Vec<Lote>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            check_interval_seconds: DEFAULT_CHECK_INTERVAL_SECONDS,
            minimizar_a_bandeja: true,
            horario_silencio: None,
            lotes: Vec::new(),
        }
    }
}

fn default_check_interval() -> u64 {
    DEFAULT_CHECK_INTERVAL_SECONDS
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HorarioSilencio {
    pub inicio: String,
    pub fin: String,
}

impl HorarioSilencio {
    pub fn parse_range(&self) -> Option<(NaiveTime, NaiveTime)> {
        let start = parse_hh_mm(&self.inicio)?;
        let end = parse_hh_mm(&self.fin)?;
        Some((start, end))
    }

    /// Evalúa si la hora `now` cae dentro del rango de silencio `[inicio, fin)`.
    /// Soporta rangos nocturnos que cruzan la medianoche (ej. `23:00` -> `07:30`).
    pub fn is_active_at(&self, now: NaiveTime) -> bool {
        let Some((start, end)) = self.parse_range() else {
            return false;
        };
        if start == end {
            return false;
        }
        if start < end {
            now >= start && now < end
        } else {
            now >= start || now < end
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModoFiltro {
    /// Solo evalúa correos de los `remitentes` / `@dominios` configurados.
    /// Si `cualquier_correo_remitente` es `true`, dispara cualquiera de esos correos;
    /// si es `false`, exige además que contenga al menos una palabra clave.
    SoloRemitentes,
    /// Evalúa correos de cualquier remitente buscando `palabras_clave`.
    #[default]
    Cualquiera,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TipoAudio {
    #[default]
    Ninguno,
    Archivo,
    Tts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lote {
    pub nombre: String,

    /// Define si el lote filtra solo por remitentes específicos o acepta cualquiera por palabra clave.
    /// Es `Option` para mantener compatibilidad con archivos `config.toml` antiguos.
    #[serde(default)]
    pub modo_filtro: Option<ModoFiltro>,

    /// Solo aplica cuando `modo_filtro == SoloRemitentes`:
    /// si es `true`, dispara con cualquier correo de esos remitentes / `@dominios`.
    #[serde(default)]
    pub cualquier_correo_remitente: bool,

    #[serde(default)]
    pub remitentes: Vec<String>,

    #[serde(default)]
    pub palabras_clave: Vec<String>,

    #[serde(default)]
    pub notificacion_pantalla: bool,

    #[serde(default)]
    pub tipo_audio: TipoAudio,

    #[serde(default)]
    pub ruta_audio: Option<String>,

    #[serde(default)]
    pub tts_texto: Option<String>,
}

impl Lote {
    /// Determina el modo de filtro efectivo considerando compatibilidad con configs previas.
    pub fn effective_filter_mode(&self) -> Option<ModoFiltro> {
        self.modo_filtro
    }
}

impl AppConfig {
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("No se pudo leer {}", path.display()))?;
        let config: Self = toml::from_str(&raw)
            .with_context(|| format!("Error de sintaxis en {}", path.display()))?;
        config.log_warnings();
        Ok(config)
    }

    /// Guarda la configuración de forma atómica en `config.toml` con un encabezado claro.
    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("No se pudo crear la carpeta {}", parent.display())
                })?;
            }
        }
        let body = toml::to_string_pretty(self)
            .context("No se pudo serializar la configuración a TOML")?;
        let content = format!(
            "# Configuración de GmailNotification (editada desde la interfaz o manualmente).\n\
             # Los cambios se recargan automáticamente en caliente.\n\n{body}"
        );
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let tmp_path = path.with_file_name(format!("{file_name}.tmp"));
        std::fs::write(&tmp_path, content)
            .with_context(|| format!("No se pudo escribir {}", tmp_path.display()))?;
        std::fs::rename(&tmp_path, path).with_context(|| {
            format!(
                "No se pudo reemplazar {} con {}",
                path.display(),
                tmp_path.display()
            )
        })?;
        Ok(())
    }

    pub fn effective_interval_seconds(&self) -> u64 {
        self.check_interval_seconds.max(MIN_CHECK_INTERVAL_SECONDS)
    }

    pub fn is_quiet_hours_now(&self) -> bool {
        let now = Local::now().time();
        self.horario_silencio
            .as_ref()
            .is_some_and(|h| h.is_active_at(now))
    }

    /// Emite advertencias no fatales para configuraciones incompletas.
    fn log_warnings(&self) {
        if self.check_interval_seconds < MIN_CHECK_INTERVAL_SECONDS {
            tracing::warn!(
                "check_interval_seconds={} es muy bajo; se usará el mínimo de {}s.",
                self.check_interval_seconds,
                MIN_CHECK_INTERVAL_SECONDS
            );
        }

        if let Some(ref hs) = self.horario_silencio {
            if hs.parse_range().is_none() {
                tracing::warn!(
                    "horario_silencio inválido (inicio='{}', fin='{}'). Usa formato 24h HH:MM.",
                    hs.inicio,
                    hs.fin
                );
            }
        }

        for lote in &self.lotes {
            match lote.modo_filtro {
                Some(ModoFiltro::SoloRemitentes) => {
                    if lote.remitentes.iter().all(|s| s.trim().is_empty()) {
                        tracing::warn!(
                            "El lote '{}' usa modo 'solo_remitentes' pero no define 'remitentes'; nunca se activará.",
                            lote.nombre
                        );
                    }
                    if !lote.cualquier_correo_remitente
                        && lote.palabras_clave.iter().all(|s| s.trim().is_empty())
                    {
                        tracing::warn!(
                            "El lote '{}' exige palabras clave en 'solo_remitentes' pero la lista está vacía; nunca se activará.",
                            lote.nombre
                        );
                    }
                }
                Some(ModoFiltro::Cualquiera) => {
                    if lote.palabras_clave.iter().all(|s| s.trim().is_empty()) {
                        tracing::warn!(
                            "El lote '{}' usa modo 'cualquiera' pero no define 'palabras_clave'; nunca se activará.",
                            lote.nombre
                        );
                    }
                }
                None => {
                    if lote.remitentes.is_empty() && lote.palabras_clave.is_empty() {
                        tracing::warn!(
                            "El lote '{}' no tiene 'remitentes' ni 'palabras_clave'; nunca se activará.",
                            lote.nombre
                        );
                    }
                }
            }
            match lote.tipo_audio {
                TipoAudio::Archivo => {
                    let missing = lote
                        .ruta_audio
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty);
                    if missing {
                        tracing::warn!(
                            "El lote '{}' tiene tipo_audio='archivo' pero no define 'ruta_audio'.",
                            lote.nombre
                        );
                    }
                }
                TipoAudio::Tts => {
                    let missing = lote
                        .tts_texto
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty);
                    if missing {
                        tracing::warn!(
                            "El lote '{}' tiene tipo_audio='tts' pero no define 'tts_texto'.",
                            lote.nombre
                        );
                    }
                }
                TipoAudio::Ninguno => {}
            }
        }
    }
}

/// Parsea una hora en formato `HH:MM` (24 horas), tolerando hora de un dígito (ej. `"7:30"`).
pub fn parse_hh_mm(raw: &str) -> Option<NaiveTime> {
    let trimmed = raw.trim();
    let (h_str, m_str) = trimmed.split_once(':')?;
    if h_str.is_empty() || h_str.len() > 2 || m_str.len() != 2 {
        return None;
    }
    let hour: u32 = h_str.parse().ok()?;
    let minute: u32 = m_str.parse().ok()?;
    NaiveTime::from_hms_opt(hour, minute, 0)
}

/// Normaliza texto para comparaciones case-insensitive y sin acentos en vocales españolas.
/// Conserva la `ñ` para no mezclar palabras distintas.
pub fn normalize_for_match(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.to_lowercase().chars() {
        match ch {
            'á' | 'à' | 'ä' | 'â' => out.push('a'),
            'é' | 'è' | 'ë' | 'ê' => out.push('e'),
            'í' | 'ì' | 'ï' | 'î' => out.push('i'),
            'ó' | 'ò' | 'ö' | 'ô' => out.push('o'),
            'ú' | 'ù' | 'ü' | 'û' => out.push('u'),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_parses_cleanly() {
        let cfg: AppConfig =
            toml::from_str(DEFAULT_CONFIG_TEMPLATE).expect("config.example.toml debe ser válido");
        assert_eq!(cfg.check_interval_seconds, 30);
        assert_eq!(cfg.lotes.len(), 3);
        assert_eq!(cfg.lotes[0].modo_filtro, Some(ModoFiltro::SoloRemitentes));
        assert!(cfg.lotes[0].cualquier_correo_remitente);
        assert_eq!(cfg.lotes[0].tipo_audio, TipoAudio::Tts);
        assert_eq!(cfg.lotes[1].modo_filtro, Some(ModoFiltro::SoloRemitentes));
        assert!(!cfg.lotes[1].cualquier_correo_remitente);
        assert_eq!(cfg.lotes[1].tipo_audio, TipoAudio::Archivo);
        assert_eq!(cfg.lotes[2].modo_filtro, Some(ModoFiltro::Cualquiera));
        assert_eq!(cfg.lotes[2].tipo_audio, TipoAudio::Ninguno);
        assert!(cfg.lotes[2].notificacion_pantalla);
    }

    #[test]
    fn quiet_hours_overnight_and_daytime() {
        let overnight = HorarioSilencio {
            inicio: "23:00".to_string(),
            fin: "07:30".to_string(),
        };
        assert!(overnight.is_active_at(NaiveTime::from_hms_opt(23, 0, 0).expect("hora")));
        assert!(overnight.is_active_at(NaiveTime::from_hms_opt(2, 15, 0).expect("hora")));
        assert!(!overnight.is_active_at(NaiveTime::from_hms_opt(7, 30, 0).expect("hora")));
        assert!(!overnight.is_active_at(NaiveTime::from_hms_opt(14, 0, 0).expect("hora")));

        let daytime = HorarioSilencio {
            inicio: "13:00".to_string(),
            fin: "15:00".to_string(),
        };
        assert!(!daytime.is_active_at(NaiveTime::from_hms_opt(12, 59, 0).expect("hora")));
        assert!(daytime.is_active_at(NaiveTime::from_hms_opt(13, 30, 0).expect("hora")));
        assert!(!daytime.is_active_at(NaiveTime::from_hms_opt(15, 0, 0).expect("hora")));
    }

    #[test]
    fn normalize_folds_accents_but_keeps_ene() {
        assert_eq!(normalize_for_match("Inscripción"), "inscripcion");
        assert_eq!(normalize_for_match("REUNIÓN Año"), "reunion año");
    }

    #[test]
    fn parse_hh_mm_validates_bounds() {
        assert!(parse_hh_mm("07:30").is_some());
        assert!(parse_hh_mm("7:30").is_some());
        assert!(parse_hh_mm("24:00").is_none());
        assert!(parse_hh_mm("12:60").is_none());
        assert!(parse_hh_mm("12:5").is_none());
    }
}
