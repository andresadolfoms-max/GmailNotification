use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use eframe::egui::{
    self, Align, Button, Color32, CornerRadius, Frame, Layout, Margin, Panel, RichText,
    ScrollArea, Stroke, TextEdit, TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use tokio::sync::{mpsc as tokio_mpsc, watch};

use crate::alerts;
use crate::config::{
    AppConfig, AppPaths, HorarioSilencio, Lote, MIN_CHECK_INTERVAL_SECONDS, ModoFiltro, TipoAudio,
    parse_hh_mm,
};
use crate::tray::{TrayController, load_embedded_icon_rgba};

const MAX_ACTIVITY_ITEMS: usize = 50;
const GOOGLE_CLOUD_URL: &str = "https://console.cloud.google.com/";
const GITHUB_URL: &str = "https://github.com/andresadolfoms-max/GmailNotification";

// Paleta visual oscura moderna inspirada en `assets/icon.png`
const BG_WINDOW: Color32 = Color32::from_rgb(16, 19, 31);
const BG_SIDEBAR: Color32 = Color32::from_rgb(20, 24, 39);
const BG_CARD: Color32 = Color32::from_rgb(26, 31, 49);
const BG_CARD_ALT: Color32 = Color32::from_rgb(31, 37, 58);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(44, 52, 78);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 241, 248);
const TEXT_MUTED: Color32 = Color32::from_rgb(154, 165, 191);
const ACCENT_INDIGO: Color32 = Color32::from_rgb(91, 110, 245);
const ACCENT_CORAL: Color32 = Color32::from_rgb(234, 67, 53);
const ACCENT_GREEN: Color32 = Color32::from_rgb(16, 185, 129);
const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11);
const ACCENT_SLATE: Color32 = Color32::from_rgb(100, 116, 139);

/// Comandos enviados desde la interfaz (o la bandeja) hacia el bucle de monitoreo en Tokio.
#[derive(Debug)]
pub enum MonitorCommand {
    CheckNow,
    TogglePause,
    ConfigUpdated,
    ResetAuth,
    TestLote(Lote),
    PreviewAudio(Lote),
    Shutdown,
}

/// Eventos recibidos por la interfaz gráfica desde el monitor y el menú de bandeja.
#[derive(Debug)]
pub enum UiEvent {
    StatusUpdate {
        text: String,
        paused: bool,
        quiet_hours: bool,
        has_credentials: bool,
        has_token: bool,
        seen_count: usize,
        last_check: Option<String>,
    },
    AlertTriggered {
        timestamp: String,
        lote_nombre: String,
        sender: String,
        subject: String,
        audio_summary: String,
        is_test: bool,
    },
    ConfigReloaded(AppConfig),
    ShowWindow,
    TrayQuit,
}

#[derive(Debug, Clone)]
struct ActivityEntry {
    timestamp: String,
    lote_nombre: String,
    sender: String,
    subject: String,
    audio_summary: String,
    is_test: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Lotes,
    Settings,
}

#[derive(Debug, Clone)]
struct BannerMessage {
    text: String,
    color: Color32,
    expires_at: Instant,
}

/// Estado editable de un lote en la interfaz (listas como texto separado por comas o saltos).
#[derive(Debug, Clone)]
struct LoteDraft {
    nombre: String,
    modo_filtro: ModoFiltro,
    cualquier_correo_remitente: bool,
    remitentes_text: String,
    palabras_text: String,
    notificacion_pantalla: bool,
    tipo_audio: TipoAudio,
    ruta_audio: String,
    tts_texto: String,
    expanded: bool,
}

impl LoteDraft {
    fn from_lote(lote: &Lote, expanded: bool) -> Self {
        let modo_filtro = match lote.modo_filtro {
            Some(m) => m,
            None => {
                if !lote.remitentes.is_empty() && lote.palabras_clave.is_empty() {
                    ModoFiltro::SoloRemitentes
                } else {
                    ModoFiltro::Cualquiera
                }
            }
        };
        let cualquier_correo_remitente = match lote.modo_filtro {
            Some(_) => lote.cualquier_correo_remitente,
            None => !lote.remitentes.is_empty() && lote.palabras_clave.is_empty(),
        };
        Self {
            nombre: lote.nombre.clone(),
            modo_filtro,
            cualquier_correo_remitente,
            remitentes_text: lote.remitentes.join(", "),
            palabras_text: lote.palabras_clave.join(", "),
            notificacion_pantalla: lote.notificacion_pantalla,
            tipo_audio: lote.tipo_audio,
            ruta_audio: lote.ruta_audio.clone().unwrap_or_default(),
            tts_texto: lote.tts_texto.clone().unwrap_or_default(),
            expanded,
        }
    }

    fn to_lote(&self) -> Lote {
        let name = if self.nombre.trim().is_empty() {
            "Lote sin nombre".to_string()
        } else {
            self.nombre.trim().to_string()
        };
        Lote {
            nombre: name,
            modo_filtro: Some(self.modo_filtro),
            cualquier_correo_remitente: self.modo_filtro == ModoFiltro::SoloRemitentes
                && self.cualquier_correo_remitente,
            remitentes: split_list(&self.remitentes_text),
            palabras_clave: split_list(&self.palabras_text),
            notificacion_pantalla: self.notificacion_pantalla,
            tipo_audio: self.tipo_audio,
            ruta_audio: non_empty_opt(&self.ruta_audio),
            tts_texto: non_empty_opt(&self.tts_texto),
        }
    }

    fn summary_text(&self) -> String {
        let trigger = match self.modo_filtro {
            ModoFiltro::SoloRemitentes => {
                let senders = split_list(&self.remitentes_text);
                let who = if senders.is_empty() {
                    "(sin remitentes)".to_string()
                } else {
                    senders.join(", ")
                };
                if self.cualquier_correo_remitente {
                    format!("Cualquier correo de {who}")
                } else {
                    let kws = split_list(&self.palabras_text);
                    let what = if kws.is_empty() {
                        "(sin palabras clave)".to_string()
                    } else {
                        kws.join(", ")
                    };
                    format!("Solo de {who} si contiene: {what}")
                }
            }
            ModoFiltro::Cualquiera => {
                let kws = split_list(&self.palabras_text);
                let what = if kws.is_empty() {
                    "(sin palabras clave)".to_string()
                } else {
                    kws.join(", ")
                };
                format!("Cualquier correo que contenga: {what}")
            }
        };

        let mut actions = Vec::new();
        if self.notificacion_pantalla {
            actions.push("Panel en pantalla");
        }
        match self.tipo_audio {
            TipoAudio::Ninguno => {}
            TipoAudio::Archivo => actions.push("Archivo de audio"),
            TipoAudio::Tts => actions.push("Mensaje robótico (TTS)"),
        }
        let action_str = if actions.is_empty() {
            "Sin aviso configurado".to_string()
        } else {
            actions.join(" + ")
        };

        format!("Regla: {trigger}  →  {action_str}")
    }
}

#[derive(Debug, Clone)]
struct ConfigDraft {
    check_interval_seconds: u64,
    minimizar_a_bandeja: bool,
    quiet_enabled: bool,
    quiet_start: String,
    quiet_end: String,
    lotes: Vec<LoteDraft>,
}

impl ConfigDraft {
    fn from_config(cfg: &AppConfig) -> Self {
        let (quiet_enabled, quiet_start, quiet_end) = match &cfg.horario_silencio {
            Some(h) => (true, h.inicio.clone(), h.fin.clone()),
            None => (false, "23:00".to_string(), "07:30".to_string()),
        };
        Self {
            check_interval_seconds: cfg.effective_interval_seconds(),
            minimizar_a_bandeja: cfg.minimizar_a_bandeja,
            quiet_enabled,
            quiet_start,
            quiet_end,
            lotes: cfg
                .lotes
                .iter()
                .map(|l| LoteDraft::from_lote(l, true))
                .collect(),
        }
    }

    fn to_config(&self) -> AppConfig {
        let horario_silencio = if self.quiet_enabled {
            Some(HorarioSilencio {
                inicio: self.quiet_start.trim().to_string(),
                fin: self.quiet_end.trim().to_string(),
            })
        } else {
            None
        };
        AppConfig {
            check_interval_seconds: self.check_interval_seconds.max(MIN_CHECK_INTERVAL_SECONDS),
            minimizar_a_bandeja: self.minimizar_a_bandeja,
            horario_silencio,
            lotes: self.lotes.iter().map(LoteDraft::to_lote).collect(),
        }
    }
}

pub struct GmailApp {
    paths: AppPaths,
    active_tab: Tab,
    draft: ConfigDraft,
    saved_config: AppConfig,
    dirty: bool,
    status_text: String,
    paused: bool,
    quiet_hours: bool,
    has_credentials: bool,
    has_token: bool,
    seen_count: usize,
    last_check: Option<String>,
    activity: VecDeque<ActivityEntry>,
    log_tail: String,
    banner: Option<BannerMessage>,
    logo_texture: Option<TextureHandle>,
    tray_controller: Option<TrayController>,
    ui_rx: Receiver<UiEvent>,
    cmd_tx: tokio_mpsc::Sender<MonitorCommand>,
    cfg_tx: watch::Sender<AppConfig>,
    shutdown_flag: Arc<AtomicBool>,
    last_ui_save_ms: Arc<AtomicU64>,
    quitting: bool,
}

impl GmailApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        paths: AppPaths,
        initial_config: AppConfig,
        tray_controller: Option<TrayController>,
        ui_rx: Receiver<UiEvent>,
        cmd_tx: tokio_mpsc::Sender<MonitorCommand>,
        cfg_tx: watch::Sender<AppConfig>,
        shutdown_flag: Arc<AtomicBool>,
        last_ui_save_ms: Arc<AtomicU64>,
    ) -> Self {
        apply_custom_theme(&cc.egui_ctx);

        let logo_texture = load_embedded_icon_rgba().ok().map(|(rgba, w, h)| {
            let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            cc.egui_ctx
                .load_texture("app_logo", image, TextureOptions::LINEAR)
        });

        let has_credentials = paths.credentials_path.exists();
        let has_token = paths.token_path.exists();
        let quiet_hours = initial_config.is_quiet_hours_now();
        let log_tail = read_log_tail(&paths.log_path, 80);

        Self {
            paths,
            active_tab: Tab::Dashboard,
            draft: ConfigDraft::from_config(&initial_config),
            saved_config: initial_config,
            dirty: false,
            status_text: if has_credentials {
                "Iniciando...".to_string()
            } else {
                "Sin credentials.json".to_string()
            },
            paused: false,
            quiet_hours,
            has_credentials,
            has_token,
            seen_count: 0,
            last_check: None,
            activity: VecDeque::new(),
            log_tail,
            banner: None,
            logo_texture,
            tray_controller,
            ui_rx,
            cmd_tx,
            cfg_tx,
            shutdown_flag,
            last_ui_save_ms,
            quitting: false,
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.ui_rx.try_recv() {
            match event {
                UiEvent::StatusUpdate {
                    text,
                    paused,
                    quiet_hours,
                    has_credentials,
                    has_token,
                    seen_count,
                    last_check,
                } => {
                    self.status_text = text.clone();
                    self.paused = paused;
                    self.quiet_hours = quiet_hours;
                    self.has_credentials = has_credentials;
                    self.has_token = has_token;
                    self.seen_count = seen_count;
                    if last_check.is_some() {
                        self.last_check = last_check;
                    }
                    if let Some(ref tray) = self.tray_controller {
                        tray.update_status(&text, paused);
                    }
                }
                UiEvent::AlertTriggered {
                    timestamp,
                    lote_nombre,
                    sender,
                    subject,
                    audio_summary,
                    is_test,
                } => {
                    self.activity.push_front(ActivityEntry {
                        timestamp,
                        lote_nombre,
                        sender,
                        subject,
                        audio_summary,
                        is_test,
                    });
                    while self.activity.len() > MAX_ACTIVITY_ITEMS {
                        self.activity.pop_back();
                    }
                }
                UiEvent::ConfigReloaded(new_cfg) => {
                    self.saved_config = new_cfg.clone();
                    if !self.dirty {
                        self.draft = ConfigDraft::from_config(&new_cfg);
                    }
                    self.quiet_hours = new_cfg.is_quiet_hours_now();
                    self.set_banner("config.toml recargado desde disco.", ACCENT_GREEN);
                }
                UiEvent::ShowWindow => {
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                UiEvent::TrayQuit => {
                    self.request_quit(ctx);
                }
            }
        }
    }

    fn set_banner(&mut self, text: impl Into<String>, color: Color32) {
        self.banner = Some(BannerMessage {
            text: text.into(),
            color,
            expires_at: Instant::now() + Duration::from_secs(4),
        });
    }

    fn save_config(&mut self) {
        if self.draft.quiet_enabled
            && (parse_hh_mm(&self.draft.quiet_start).is_none()
                || parse_hh_mm(&self.draft.quiet_end).is_none())
        {
            self.set_banner(
                "Horario de silencio inválido. Usa formato 24h HH:MM (ej. 23:00 y 07:30).",
                ACCENT_CORAL,
            );
            return;
        }

        let cfg = self.draft.to_config();
        // Marca el timestamp de guardado interno para evitar un toast duplicado del watcher.
        self.last_ui_save_ms
            .store(unix_millis_now(), Ordering::Relaxed);

        match cfg.save_to_path(&self.paths.config_path) {
            Ok(()) => {
                self.saved_config = cfg.clone();
                self.quiet_hours = cfg.is_quiet_hours_now();
                self.dirty = false;
                let _ = self.cfg_tx.send(cfg);
                let _ = self.cmd_tx.try_send(MonitorCommand::ConfigUpdated);
                self.set_banner("Cambios guardados en config.toml.", ACCENT_GREEN);
                tracing::info!("config.toml guardado desde la interfaz gráfica.");
            }
            Err(err) => {
                tracing::error!("No se pudo guardar config.toml desde la UI: {err:#}");
                self.set_banner(format!("Error al guardar: {err}"), ACCENT_CORAL);
            }
        }
    }

    fn trigger_test_lote(&mut self, lote: Lote) {
        if let Some(warning) = self.missing_audio_warning(&lote) {
            self.set_banner(warning, ACCENT_AMBER);
        } else {
            self.set_banner(
                format!("Prueba enviada para el lote '{}'.", lote.nombre),
                ACCENT_INDIGO,
            );
        }

        let audio_summary = format_audio_summary(&lote);
        self.activity.push_front(ActivityEntry {
            timestamp: Local::now().format("%H:%M:%S").to_string(),
            lote_nombre: lote.nombre.clone(),
            sender: "demo@ejemplo.local".to_string(),
            subject: format!("Prueba visual y de audio del lote '{}'", lote.nombre),
            audio_summary,
            is_test: true,
        });
        while self.activity.len() > MAX_ACTIVITY_ITEMS {
            self.activity.pop_back();
        }
        let _ = self.cmd_tx.try_send(MonitorCommand::TestLote(lote));
    }

    fn preview_audio_only(&mut self, lote: Lote) {
        if let Some(warning) = self.missing_audio_warning(&lote) {
            self.set_banner(warning, ACCENT_AMBER);
            return;
        }
        let label = match lote.tipo_audio {
            TipoAudio::Archivo => "Reproduciendo audio...",
            TipoAudio::Tts => "Reproduciendo voz robótica (TTS)...",
            TipoAudio::Ninguno => "Este lote no tiene sonido configurado.",
        };
        self.set_banner(label, ACCENT_INDIGO);
        let _ = self.cmd_tx.try_send(MonitorCommand::PreviewAudio(lote));
    }

    fn missing_audio_warning(&self, lote: &Lote) -> Option<String> {
        match lote.tipo_audio {
            TipoAudio::Archivo => match lote.ruta_audio.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    let full = self.paths.resolve_audio_path(raw);
                    if !full.exists() {
                        Some(format!(
                            "No se encontró el archivo de audio '{}'. Usa 'Examinar...' para elegir uno.",
                            full.display()
                        ))
                    } else {
                        None
                    }
                }
                _ => Some("Falta elegir un archivo de audio (.wav, .mp3, .ogg o .flac).".to_string()),
            },
            TipoAudio::Tts => match lote.tts_texto.as_deref() {
                Some(txt) if !txt.trim().is_empty() => None,
                _ => Some("Escribe el mensaje que debe leer la voz robótica (TTS).".to_string()),
            },
            TipoAudio::Ninguno => None,
        }
    }

    fn trigger_quick_demo_toast(&mut self) {
        let demo = if let Some(first) = self.draft.lotes.first() {
            first.to_lote()
        } else {
            Lote {
                nombre: "Demo".to_string(),
                modo_filtro: Some(ModoFiltro::Cualquiera),
                cualquier_correo_remitente: false,
                remitentes: Vec::new(),
                palabras_clave: Vec::new(),
                notificacion_pantalla: true,
                tipo_audio: TipoAudio::Ninguno,
                ruta_audio: None,
                tts_texto: None,
            }
        };
        self.trigger_test_lote(demo);
    }

    fn send_to_background(&mut self, ctx: &egui::Context) {
        tracing::info!("Panel ocultado; GmailNotification continúa en segundo plano.");
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        alerts::show_system_toast(
            "GmailNotification sigue en segundo plano",
            "El panel se cerró, pero el monitoreo y las notificaciones siguen activos. Haz clic en el ícono de la bandeja para volver a abrirlo.",
        );
    }

    fn import_credentials_dialog(&mut self) {
        let Some(selected) = rfd::FileDialog::new()
            .set_title("Selecciona credentials.json de Google Cloud")
            .add_filter("JSON", &["json"])
            .pick_file()
        else {
            return;
        };

        if let Some(parent) = self.paths.credentials_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }

        match std::fs::copy(&selected, &self.paths.credentials_path) {
            Ok(_) => {
                self.has_credentials = true;
                let _ = self.cmd_tx.try_send(MonitorCommand::ResetAuth);
                let _ = self.cmd_tx.try_send(MonitorCommand::CheckNow);
                self.set_banner(
                    "credentials.json importado. Iniciando verificación...",
                    ACCENT_GREEN,
                );
                tracing::info!("credentials.json importado desde {}", selected.display());
            }
            Err(err) => {
                self.set_banner(
                    format!("No se pudo copiar credentials.json: {err}"),
                    ACCENT_CORAL,
                );
            }
        }
    }

    fn remove_token(&mut self) {
        match std::fs::remove_file(&self.paths.token_path) {
            Ok(()) => {
                self.has_token = false;
                let _ = self.cmd_tx.try_send(MonitorCommand::ResetAuth);
                self.set_banner(
                    "token.json eliminado. Se pedirá iniciar sesión al revisar.",
                    ACCENT_AMBER,
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.has_token = false;
                self.set_banner("No había ningún token.json guardado.", TEXT_MUTED);
            }
            Err(err) => {
                self.set_banner(format!("No se pudo borrar token.json: {err}"), ACCENT_CORAL);
            }
        }
    }

    fn open_config_external(&mut self) {
        if let Err(err) = self.paths.ensure_config_exists() {
            tracing::error!("No se pudo asegurar config.toml: {err:#}");
        }
        if let Err(err) = open::that_detached(&self.paths.config_path) {
            self.set_banner(format!("No se pudo abrir config.toml: {err}"), ACCENT_CORAL);
        }
    }

    fn open_data_folder(&mut self) {
        if let Err(err) = open::that_detached(&self.paths.base_dir) {
            self.set_banner(format!("No se pudo abrir la carpeta: {err}"), ACCENT_CORAL);
        }
    }

    fn request_quit(&mut self, ctx: &egui::Context) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        tracing::info!("Cerrando GmailNotification por completo.");
        self.shutdown_flag.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.try_send(MonitorCommand::Shutdown);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn status_color(&self) -> Color32 {
        if self.paused {
            ACCENT_SLATE
        } else if !self.has_credentials {
            ACCENT_AMBER
        } else if self.status_text.starts_with("Error") {
            ACCENT_CORAL
        } else if self.quiet_hours {
            ACCENT_AMBER
        } else {
            ACCENT_GREEN
        }
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        Panel::left("sidebar")
            .exact_size(220.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .inner_margin(Margin::symmetric(16, 20))
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE)),
            )
            .show(ui, |ui| {
                // Cabecera de marca
                ui.horizontal(|ui| {
                    if let Some(ref tex) = self.logo_texture {
                        ui.image((tex.id(), Vec2::splat(36.0)));
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new("GmailNotification")
                                .size(15.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new("v0.1.0 · Desktop")
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    });
                });

                ui.add_space(16.0);

                // Pastilla de estado en vivo
                let sc = self.status_color();
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(sc.r(), sc.g(), sc.b(), 28))
                    .stroke(Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(sc.r(), sc.g(), sc.b(), 100),
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (dot_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot_rect.center(), 4.0, sc);
                            ui.label(RichText::new(&self.status_text).size(12.0).color(sc).strong());
                        });
                    });

                ui.add_space(20.0);

                // Navegación
                ui.label(
                    RichText::new("NAVEGACIÓN")
                        .size(10.5)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);

                nav_button(ui, &mut self.active_tab, Tab::Dashboard, "Panel general", None);
                ui.add_space(4.0);
                let lotes_badge = format!("{}", self.draft.lotes.len());
                nav_button(
                    ui,
                    &mut self.active_tab,
                    Tab::Lotes,
                    "Lotes y reglas",
                    Some(&lotes_badge),
                );
                ui.add_space(4.0);
                let settings_badge = if !self.has_credentials {
                    Some("!")
                } else {
                    None
                };
                nav_button(
                    ui,
                    &mut self.active_tab,
                    Tab::Settings,
                    "Ajustes y API",
                    settings_badge,
                );

                // Zona inferior fija
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;

                    if ui
                        .add_sized(
                            [ui.available_width(), 32.0],
                            Button::new(RichText::new("Salir por completo").color(ACCENT_CORAL))
                                .fill(Color32::from_rgba_unmultiplied(234, 67, 53, 22))
                                .stroke(Stroke::new(
                                    1.0,
                                    Color32::from_rgba_unmultiplied(234, 67, 53, 85),
                                ))
                                .corner_radius(CornerRadius::same(8)),
                        )
                        .clicked()
                    {
                        self.request_quit(ctx);
                    }

                    if self.tray_controller.is_some()
                        && ui
                            .add_sized(
                                [ui.available_width(), 34.0],
                                Button::new(
                                    RichText::new("Mantener en segundo plano")
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(Color32::from_rgba_unmultiplied(16, 185, 129, 36))
                                .stroke(Stroke::new(
                                    1.0,
                                    Color32::from_rgba_unmultiplied(16, 185, 129, 130),
                                ))
                                .corner_radius(CornerRadius::same(8)),
                            )
                            .clicked()
                    {
                        self.send_to_background(ctx);
                    }

                    ui.separator();
                    if self.dirty {
                        ui.label(
                            RichText::new("Tienes cambios sin guardar")
                                .size(11.5)
                                .color(ACCENT_AMBER),
                        );
                    } else {
                        ui.label(
                            RichText::new("Configuración sincronizada")
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    }
                });
            });
    }

    fn render_dashboard(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Cabecera principal
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Panel general")
                        .size(24.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                let subtitle = match &self.last_check {
                    Some(ts) => format!("Última revisión: {ts}"),
                    None => "Controla tus alertas, lotes y conexión desde un solo lugar.".to_string(),
                };
                ui.label(RichText::new(subtitle).size(13.0).color(TEXT_MUTED));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.tray_controller.is_some()
                    && ui
                        .add(
                            Button::new(
                                RichText::new("Mantener en segundo plano")
                                    .color(ACCENT_GREEN)
                                    .strong(),
                            )
                            .fill(Color32::from_rgba_unmultiplied(16, 185, 129, 26))
                            .stroke(Stroke::new(
                                1.0,
                                Color32::from_rgba_unmultiplied(16, 185, 129, 120),
                            ))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(0.0, 34.0)),
                        )
                        .clicked()
                {
                    self.send_to_background(ctx);
                }

                if ui
                    .add(
                        Button::new(RichText::new("Probar alerta").color(Color32::WHITE).strong())
                            .fill(ACCENT_INDIGO)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(108.0, 34.0)),
                    )
                    .clicked()
                {
                    self.trigger_quick_demo_toast();
                }

                let pause_label = if self.paused {
                    "Reanudar"
                } else {
                    "Pausar"
                };
                if ui
                    .add(
                        Button::new(RichText::new(pause_label).color(TEXT_PRIMARY))
                            .fill(BG_CARD_ALT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(82.0, 34.0)),
                    )
                    .clicked()
                {
                    let _ = self.cmd_tx.try_send(MonitorCommand::TogglePause);
                }

                if ui
                    .add(
                        Button::new(RichText::new("Revisar ahora").color(TEXT_PRIMARY))
                            .fill(BG_CARD_ALT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(102.0, 34.0)),
                    )
                    .clicked()
                {
                    let _ = self.cmd_tx.try_send(MonitorCommand::CheckNow);
                    self.set_banner("Solicitando revisión manual...", ACCENT_INDIGO);
                }
            });
        });

        ui.add_space(16.0);

        // Banner amistoso cuando todavía no hay API/credentials.json
        if !self.has_credentials {
            card_frame(
                Color32::from_rgb(38, 31, 24),
                Color32::from_rgba_unmultiplied(245, 158, 11, 110),
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Modo local listo (falta credentials.json)")
                                .size(14.5)
                                .strong()
                                .color(ACCENT_AMBER),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(
                                "Todavía puedes diseñar tus lotes, importar tus audios y probar notificaciones o voz TTS sin conectar Gmail. Cuando Google Cloud funcione, importa tu credentials.json aquí.",
                            )
                            .size(12.5)
                            .color(TEXT_PRIMARY),
                        );
                    });
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            Button::new(
                                RichText::new("Importar credentials.json")
                                    .color(Color32::BLACK)
                                    .strong(),
                            )
                            .fill(ACCENT_AMBER)
                            .corner_radius(CornerRadius::same(7))
                            .min_size(Vec2::new(0.0, 30.0)),
                        )
                        .clicked()
                    {
                        self.import_credentials_dialog();
                    }
                    if ui
                        .add(
                            Button::new(RichText::new("Ir a Lotes").color(TEXT_PRIMARY))
                                .fill(BG_CARD_ALT)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(7))
                                .min_size(Vec2::new(0.0, 30.0)),
                        )
                        .clicked()
                    {
                        self.active_tab = Tab::Lotes;
                    }
                    if ui
                        .add(
                            Button::new(RichText::new("Abrir carpeta de datos").color(TEXT_MUTED))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(7))
                                .min_size(Vec2::new(0.0, 30.0)),
                        )
                        .clicked()
                    {
                        self.open_data_folder();
                    }
                });
            });
            ui.add_space(14.0);
        }

        // Tarjetas de resumen (3 columnas)
        let card_gap = 12.0;
        let col_w = ((ui.available_width() - card_gap * 2.0) / 3.0).max(150.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = card_gap;
            stat_card(
                ui,
                col_w,
                "LOTES ACTIVOS",
                &format!("{}", self.saved_config.lotes.len()),
                &format!("{} con audio / TTS", count_audio_lotes(&self.saved_config.lotes)),
                ACCENT_INDIGO,
            );
            stat_card(
                ui,
                col_w,
                "INTERVALO",
                &format!("{} s", self.saved_config.effective_interval_seconds()),
                if self.quiet_hours {
                    "Horario de silencio activo"
                } else {
                    "Audio habilitado"
                },
                if self.quiet_hours {
                    ACCENT_AMBER
                } else {
                    ACCENT_GREEN
                },
            );
            stat_card(
                ui,
                col_w,
                "CORREOS VISTOS",
                &format!("{}", self.seen_count),
                &format!("{} alerta(s) en esta sesión", self.activity.len()),
                ACCENT_CORAL,
            );
        });

        ui.add_space(18.0);

        // Actividad reciente
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Actividad reciente")
                    .size(16.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !self.activity.is_empty() && ui.small_button("Limpiar lista").clicked() {
                    self.activity.clear();
                }
            });
        });
        ui.add_space(8.0);

        if self.activity.is_empty() {
            card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(20.0);
                    ui.label(
                        RichText::new("Todavía no hay alertas en esta sesión.")
                            .size(14.0)
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Pulsa \"Probar alerta\" arriba o prueba cualquier lote desde la pestaña \"Lotes y reglas\".",
                        )
                        .size(12.0)
                        .color(TEXT_MUTED),
                    );
                    ui.add_space(20.0);
                });
            });
        } else {
            for entry in &self.activity {
                let badge_col = if entry.is_test {
                    ACCENT_INDIGO
                } else {
                    ACCENT_GREEN
                };
                card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let tag = if entry.is_test {
                            format!("PRUEBA · {}", entry.lote_nombre)
                        } else {
                            entry.lote_nombre.clone()
                        };
                        pill(ui, &tag, badge_col);
                        ui.label(RichText::new(&entry.audio_summary).size(11.5).color(TEXT_MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(&entry.timestamp).size(11.5).color(TEXT_MUTED));
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&entry.subject)
                            .size(13.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(format!("De: {}", entry.sender))
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                });
                ui.add_space(8.0);
            }
        }
    }

    fn render_lotes(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Lotes y reglas")
                        .size(24.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(
                        "Se evalúan de arriba hacia abajo: el primer lote que coincida dispara la alerta.",
                    )
                    .size(13.0)
                    .color(TEXT_MUTED),
                );
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let save_fill = if self.dirty {
                    ACCENT_GREEN
                } else {
                    BG_CARD_ALT
                };
                let save_text = if self.dirty {
                    Color32::BLACK
                } else {
                    TEXT_MUTED
                };
                if ui
                    .add(
                        Button::new(RichText::new("Guardar cambios").color(save_text).strong())
                            .fill(save_fill)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(130.0, 34.0)),
                    )
                    .clicked()
                {
                    self.save_config();
                }

                if ui
                    .add(
                        Button::new(RichText::new("+ Nuevo lote").color(Color32::WHITE).strong())
                            .fill(ACCENT_INDIGO)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(112.0, 34.0)),
                    )
                    .clicked()
                {
                    self.draft.lotes.push(LoteDraft {
                        nombre: format!("Nuevo lote {}", self.draft.lotes.len() + 1),
                        modo_filtro: ModoFiltro::Cualquiera,
                        cualquier_correo_remitente: false,
                        remitentes_text: String::new(),
                        palabras_text: String::new(),
                        notificacion_pantalla: true,
                        tipo_audio: TipoAudio::Ninguno,
                        ruta_audio: String::new(),
                        tts_texto: String::new(),
                        expanded: true,
                    });
                    self.dirty = true;
                }
            });
        });

        ui.add_space(14.0);

        if self.draft.lotes.is_empty() {
            card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(22.0);
                    ui.label(
                        RichText::new("Aún no tienes lotes configurados.")
                            .size(14.0)
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new("Haz clic en \"+ Nuevo lote\" para crear tu primera regla.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(22.0);
                });
            });
            return;
        }

        let mut move_up: Option<usize> = None;
        let mut move_down: Option<usize> = None;
        let mut remove_idx: Option<usize> = None;
        let mut test_lote: Option<Lote> = None;
        let mut preview_audio: Option<Lote> = None;
        let mut pick_audio_idx: Option<usize> = None;
        let total = self.draft.lotes.len();
        let base_paths = self.paths.clone();

        for (idx, lote) in self.draft.lotes.iter_mut().enumerate() {
            card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
                ui.set_width(ui.available_width());

                // Encabezado del lote
                ui.horizontal(|ui| {
                    pill(ui, &format!("#{}", idx + 1), ACCENT_INDIGO);
                    ui.label(
                        RichText::new(if lote.nombre.trim().is_empty() {
                            "Lote sin nombre"
                        } else {
                            &lote.nombre
                        })
                        .size(15.5)
                        .strong()
                        .color(TEXT_PRIMARY),
                    );

                    match lote.tipo_audio {
                        TipoAudio::Ninguno => pill(ui, "Sin sonido", ACCENT_SLATE),
                        TipoAudio::Archivo => pill(ui, "Archivo audio", ACCENT_GREEN),
                        TipoAudio::Tts => pill(ui, "Voz TTS", ACCENT_AMBER),
                    }
                    if lote.notificacion_pantalla {
                        pill(ui, "Toast", ACCENT_CORAL);
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(RichText::new("Eliminar").size(12.0).color(ACCENT_CORAL))
                                    .fill(Color32::from_rgba_unmultiplied(234, 67, 53, 20))
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            remove_idx = Some(idx);
                        }
                        if ui
                            .add_enabled(
                                idx + 1 < total,
                                Button::new(RichText::new("Bajar").size(12.0))
                                    .fill(BG_CARD_ALT)
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            move_down = Some(idx);
                        }
                        if ui
                            .add_enabled(
                                idx > 0,
                                Button::new(RichText::new("Subir").size(12.0))
                                    .fill(BG_CARD_ALT)
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            move_up = Some(idx);
                        }
                        let toggle_lbl = if lote.expanded { "Contraer" } else { "Editar" };
                        if ui
                            .add(
                                Button::new(RichText::new(toggle_lbl).size(12.0))
                                    .fill(BG_CARD_ALT)
                                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            lote.expanded = !lote.expanded;
                        }
                        if ui
                            .add(
                                Button::new(
                                    RichText::new("Probar notificación")
                                        .size(12.0)
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(ACCENT_INDIGO)
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            test_lote = Some(lote.to_lote());
                        }
                    });
                });

                // Resumen en una línea siempre visible
                ui.add_space(4.0);
                ui.label(
                    RichText::new(lote.summary_text())
                        .size(12.0)
                        .color(TEXT_MUTED),
                );

                if !lote.expanded {
                    return;
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(10.0);

                // Nombre
                ui.label(RichText::new("Nombre del lote").size(12.0).color(TEXT_MUTED));
                if ui
                    .add(TextEdit::singleline(&mut lote.nombre).desired_width(f32::INFINITY))
                    .changed()
                {
                    self.dirty = true;
                }

                ui.add_space(12.0);

                // Sección 1: Qué correos disparan este lote
                Frame::new()
                    .fill(BG_WINDOW)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("1. ¿Qué correos disparan este lote?")
                                .size(13.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(8.0);

                        ui.horizontal(|ui| {
                            if choice_button(
                                ui,
                                "Solo de estos correos",
                                lote.modo_filtro == ModoFiltro::SoloRemitentes,
                                ACCENT_INDIGO,
                            ) {
                                lote.modo_filtro = ModoFiltro::SoloRemitentes;
                                self.dirty = true;
                            }
                            if choice_button(
                                ui,
                                "Cualquiera que contenga...",
                                lote.modo_filtro == ModoFiltro::Cualquiera,
                                ACCENT_INDIGO,
                            ) {
                                lote.modo_filtro = ModoFiltro::Cualquiera;
                                self.dirty = true;
                            }
                        });

                        ui.add_space(10.0);

                        match lote.modo_filtro {
                            ModoFiltro::SoloRemitentes => {
                                ui.label(
                                    RichText::new("Remitentes o @dominios permitidos (separados por coma)")
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                                if ui
                                    .add(
                                        TextEdit::singleline(&mut lote.remitentes_text)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("@miempresa.com, avisos@servicio.com"),
                                    )
                                    .changed()
                                {
                                    self.dirty = true;
                                }

                                ui.add_space(8.0);
                                if ui
                                    .radio_value(
                                        &mut lote.cualquier_correo_remitente,
                                        true,
                                        "Cualquier correo que llegue de esos remitentes / @dominios",
                                    )
                                    .changed()
                                {
                                    self.dirty = true;
                                }
                                if ui
                                    .radio_value(
                                        &mut lote.cualquier_correo_remitente,
                                        false,
                                        "Solo si además contiene alguna de estas palabras clave",
                                    )
                                    .changed()
                                {
                                    self.dirty = true;
                                }

                                if !lote.cualquier_correo_remitente {
                                    ui.add_space(6.0);
                                    if ui
                                        .add(
                                            TextEdit::singleline(&mut lote.palabras_text)
                                                .desired_width(f32::INFINITY)
                                                .hint_text("urgente, factura, vencimiento"),
                                        )
                                        .changed()
                                    {
                                        self.dirty = true;
                                    }
                                    if split_list(&lote.palabras_text).is_empty() {
                                        ui.add_space(3.0);
                                        ui.label(
                                            RichText::new(
                                                "Escribe al menos una palabra clave o elige \"Cualquier correo de esos remitentes\".",
                                            )
                                            .size(11.5)
                                            .color(ACCENT_AMBER),
                                        );
                                    }
                                }
                            }
                            ModoFiltro::Cualquiera => {
                                ui.label(
                                    RichText::new(
                                        "Palabras clave en asunto, snippet o cuerpo (separadas por coma)",
                                    )
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                                );
                                if ui
                                    .add(
                                        TextEdit::singleline(&mut lote.palabras_text)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("pull request, factura, urgente"),
                                    )
                                    .changed()
                                {
                                    self.dirty = true;
                                }
                                if split_list(&lote.palabras_text).is_empty() {
                                    ui.add_space(3.0);
                                    ui.label(
                                        RichText::new("Escribe al menos una palabra clave.")
                                            .size(11.5)
                                            .color(ACCENT_AMBER),
                                    );
                                }
                            }
                        }
                    });

                ui.add_space(10.0);

                // Sección 2: Qué tipo de notificación ejecutar
                Frame::new()
                    .fill(BG_WINDOW)
                    .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("2. ¿Cómo te aviso?")
                                .size(13.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(8.0);

                        // Toggle grande de Toast visual
                        ui.horizontal(|ui| {
                            let toast_label = if lote.notificacion_pantalla {
                                "Panel en pantalla (Toast): ACTIVADO"
                            } else {
                                "Panel en pantalla (Toast): DESACTIVADO"
                            };
                            let toast_col = if lote.notificacion_pantalla {
                                ACCENT_CORAL
                            } else {
                                ACCENT_SLATE
                            };
                            if choice_button(
                                ui,
                                toast_label,
                                lote.notificacion_pantalla,
                                toast_col,
                            ) {
                                lote.notificacion_pantalla = !lote.notificacion_pantalla;
                                self.dirty = true;
                            }
                        });

                        ui.add_space(10.0);
                        ui.label(
                            RichText::new("Sonido / Voz:")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if choice_button(
                                ui,
                                "Sin sonido",
                                lote.tipo_audio == TipoAudio::Ninguno,
                                ACCENT_SLATE,
                            ) {
                                lote.tipo_audio = TipoAudio::Ninguno;
                                self.dirty = true;
                            }
                            if choice_button(
                                ui,
                                "Archivo de audio (.wav/.mp3/.ogg/.flac)",
                                lote.tipo_audio == TipoAudio::Archivo,
                                ACCENT_GREEN,
                            ) {
                                lote.tipo_audio = TipoAudio::Archivo;
                                self.dirty = true;
                            }
                            if choice_button(
                                ui,
                                "Mensaje robótico (TTS)",
                                lote.tipo_audio == TipoAudio::Tts,
                                ACCENT_AMBER,
                            ) {
                                lote.tipo_audio = TipoAudio::Tts;
                                self.dirty = true;
                            }
                        });

                        match lote.tipo_audio {
                            TipoAudio::Archivo => {
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            TextEdit::singleline(&mut lote.ruta_audio)
                                                .desired_width((ui.available_width() - 196.0).max(160.0))
                                                .hint_text("sonidos/alerta.wav"),
                                        )
                                        .changed()
                                    {
                                        self.dirty = true;
                                    }
                                    if ui
                                        .add(
                                            Button::new("Examinar...")
                                                .fill(BG_CARD_ALT)
                                                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                                                .corner_radius(CornerRadius::same(6)),
                                        )
                                        .clicked()
                                    {
                                        pick_audio_idx = Some(idx);
                                    }
                                    if ui
                                        .add(
                                            Button::new(
                                                RichText::new("Escuchar")
                                                    .color(Color32::WHITE)
                                                    .strong(),
                                            )
                                            .fill(ACCENT_GREEN)
                                            .corner_radius(CornerRadius::same(6)),
                                        )
                                        .clicked()
                                    {
                                        preview_audio = Some(lote.to_lote());
                                    }
                                });

                                ui.add_space(4.0);
                                if lote.ruta_audio.trim().is_empty() {
                                    ui.label(
                                        RichText::new("Pulsa \"Examinar...\" para elegir tu archivo de sonido.")
                                            .size(11.5)
                                            .color(ACCENT_AMBER),
                                    );
                                } else {
                                    let resolved = base_paths.resolve_audio_path(&lote.ruta_audio);
                                    if resolved.exists() {
                                        ui.label(
                                            RichText::new(format!("Archivo encontrado: {}", resolved.display()))
                                                .size(11.5)
                                                .color(ACCENT_GREEN),
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new(format!(
                                                "No existe todavía: {} — usa \"Examinar...\" para elegir un archivo real.",
                                                resolved.display()
                                            ))
                                            .size(11.5)
                                            .color(ACCENT_AMBER),
                                        );
                                    }
                                }
                            }
                            TipoAudio::Tts => {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("¿Qué mensaje quieres que diga la voz robótica?")
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            TextEdit::singleline(&mut lote.tts_texto)
                                                .desired_width((ui.available_width() - 96.0).max(160.0))
                                                .hint_text("Tienes un correo importante"),
                                        )
                                        .changed()
                                    {
                                        self.dirty = true;
                                    }
                                    if ui
                                        .add(
                                            Button::new(
                                                RichText::new("Escuchar")
                                                    .color(Color32::BLACK)
                                                    .strong(),
                                            )
                                            .fill(ACCENT_AMBER)
                                            .corner_radius(CornerRadius::same(6)),
                                        )
                                        .clicked()
                                    {
                                        preview_audio = Some(lote.to_lote());
                                    }
                                });
                            }
                            TipoAudio::Ninguno => {}
                        }
                    });
            });
            ui.add_space(12.0);
        }

        if let Some(i) = move_up {
            self.draft.lotes.swap(i - 1, i);
            self.dirty = true;
        }
        if let Some(i) = move_down {
            self.draft.lotes.swap(i, i + 1);
            self.dirty = true;
        }
        if let Some(i) = remove_idx {
            self.draft.lotes.remove(i);
            self.dirty = true;
        }
        if let Some(i) = pick_audio_idx {
            if let Some(file) = rfd::FileDialog::new()
                .set_title("Selecciona un sonido de alerta")
                .add_filter("Audio", &["wav", "mp3", "ogg", "flac"])
                .pick_file()
            {
                let chosen = make_relative_if_inside(&self.paths.base_dir, &file);
                if let Some(lote) = self.draft.lotes.get_mut(i) {
                    lote.ruta_audio = chosen;
                    self.dirty = true;
                }
            }
        }
        if let Some(lote) = preview_audio {
            self.preview_audio_only(lote);
        }
        if let Some(lote) = test_lote {
            self.trigger_test_lote(lote);
        }
    }

    fn render_settings(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Ajustes y API")
                        .size(24.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("Configura el monitoreo, horario de silencio, credenciales y logs.")
                        .size(13.0)
                        .color(TEXT_MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let save_fill = if self.dirty {
                    ACCENT_GREEN
                } else {
                    BG_CARD_ALT
                };
                let save_text = if self.dirty {
                    Color32::BLACK
                } else {
                    TEXT_MUTED
                };
                if ui
                    .add(
                        Button::new(RichText::new("Guardar cambios").color(save_text).strong())
                            .fill(save_fill)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(130.0, 34.0)),
                    )
                    .clicked()
                {
                    self.save_config();
                }
            });
        });

        ui.add_space(14.0);

        // Bloque: Monitoreo y silencio
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Monitoreo")
                    .size(15.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Intervalo de consulta (segundos):");
                if ui
                    .add(
                        egui::DragValue::new(&mut self.draft.check_interval_seconds)
                            .range(MIN_CHECK_INTERVAL_SECONDS..=600)
                            .suffix(" s"),
                    )
                    .changed()
                {
                    self.dirty = true;
                }
            });
            ui.add_space(6.0);
            if ui
                .checkbox(
                    &mut self.draft.minimizar_a_bandeja,
                    "Minimizar a la bandeja del sistema al cerrar la ventana",
                )
                .changed()
            {
                self.dirty = true;
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut self.draft.quiet_enabled, "Activar horario de silencio")
                    .changed()
                {
                    self.dirty = true;
                }
                if self.draft.quiet_enabled {
                    let valid = parse_hh_mm(&self.draft.quiet_start).is_some()
                        && parse_hh_mm(&self.draft.quiet_end).is_some();
                    if valid {
                        pill(ui, "Formato válido", ACCENT_GREEN);
                    } else {
                        pill(ui, "Usa HH:MM", ACCENT_CORAL);
                    }
                }
            });

            if self.draft.quiet_enabled {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Inicio:");
                    if ui
                        .add(TextEdit::singleline(&mut self.draft.quiet_start).desired_width(80.0))
                        .changed()
                    {
                        self.dirty = true;
                    }
                    ui.add_space(12.0);
                    ui.label("Fin:");
                    if ui
                        .add(TextEdit::singleline(&mut self.draft.quiet_end).desired_width(80.0))
                        .changed()
                    {
                        self.dirty = true;
                    }
                    ui.label(
                        RichText::new("(silencia audio/TTS; mantiene toasts)")
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                });
            }
        });

        ui.add_space(12.0);

        // Bloque: Conexión Gmail API
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Conexión con Gmail API (OAuth 2.0)")
                    .size(15.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("credentials.json:");
                if self.has_credentials {
                    pill(ui, "Detectado", ACCENT_GREEN);
                } else {
                    pill(ui, "No encontrado", ACCENT_AMBER);
                }
                ui.add_space(16.0);
                ui.label("token.json:");
                if self.has_token {
                    pill(ui, "Sesión guardada", ACCENT_GREEN);
                } else {
                    pill(ui, "Pendiente", ACCENT_SLATE);
                }
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Carpeta de datos: {}", self.paths.base_dir.display()))
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        Button::new(
                            RichText::new("Importar credentials.json...")
                                .color(Color32::WHITE)
                                .strong(),
                        )
                        .fill(ACCENT_INDIGO)
                        .corner_radius(CornerRadius::same(7)),
                    )
                    .clicked()
                {
                    self.import_credentials_dialog();
                }
                if ui
                    .add(
                        Button::new("Abrir carpeta de datos")
                            .fill(BG_CARD_ALT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(7)),
                    )
                    .clicked()
                {
                    self.open_data_folder();
                }
                if ui
                    .add(
                        Button::new("Abrir config.toml")
                            .fill(BG_CARD_ALT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(7)),
                    )
                    .clicked()
                {
                    self.open_config_external();
                }
                if ui
                    .add(
                        Button::new("Google Cloud Console")
                            .fill(BG_CARD_ALT)
                            .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(7)),
                    )
                    .clicked()
                {
                    let _ = open::that_detached(GOOGLE_CLOUD_URL);
                }
                if self.has_token
                    && ui
                        .add(
                            Button::new(RichText::new("Borrar token.json").color(ACCENT_CORAL))
                                .fill(Color32::from_rgba_unmultiplied(234, 67, 53, 20))
                                .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                {
                    self.remove_token();
                }
            });
        });

        ui.add_space(12.0);

        // Bloque: Logs recientes
        card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Registros recientes (gmail_notification.log)")
                        .size(15.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Abrir archivo").clicked() {
                        let _ = open::that_detached(&self.paths.log_path);
                    }
                    if ui.small_button("Actualizar").clicked() {
                        self.log_tail = read_log_tail(&self.paths.log_path, 80);
                    }
                });
            });
            ui.add_space(6.0);
            Frame::new()
                .fill(BG_WINDOW)
                .stroke(Stroke::new(1.0, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("log_scroll")
                        .max_height(170.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&self.log_tail)
                                        .monospace()
                                        .size(11.0)
                                        .color(TEXT_MUTED),
                                )
                                .selectable(true),
                            );
                        });
                });
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Licencia: PolyForm Noncommercial 1.0.0 · ")
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            ui.hyperlink_to(
                RichText::new("andresadolfoms-max/GmailNotification").size(11.5),
                GITHUB_URL,
            );
        });
    }
}

impl eframe::App for GmailApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);

        // Si el usuario pulsa la X de la ventana, oculta a la bandeja en lugar de cerrar.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            if self.draft.minimizar_a_bandeja && self.tray_controller.is_some() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                self.quitting = true;
                self.shutdown_flag.store(true, Ordering::Relaxed);
                let _ = self.cmd_tx.try_send(MonitorCommand::Shutdown);
            }
        }

        if let Some(ref banner) = self.banner {
            if Instant::now() >= banner.expires_at {
                self.banner = None;
            } else {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.render_sidebar(ui, &ctx);

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG_WINDOW)
                    .inner_margin(Margin::symmetric(24, 22)),
            )
            .show(ui, |ui| {
                // Banner flotante de feedback en la parte superior del área principal
                if let Some(banner) = self.banner.clone() {
                    Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(
                            banner.color.r(),
                            banner.color.g(),
                            banner.color.b(),
                            30,
                        ))
                        .stroke(Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(
                                banner.color.r(),
                                banner.color.g(),
                                banner.color.b(),
                                120,
                            ),
                        ))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(banner.text)
                                    .size(12.5)
                                    .strong()
                                    .color(banner.color),
                            );
                        });
                    ui.add_space(12.0);
                }

                ScrollArea::vertical()
                    .id_salt("main_scroll")
                    .show(ui, |ui| {
                        match self.active_tab {
                            Tab::Dashboard => self.render_dashboard(ui, &ctx),
                            Tab::Lotes => self.render_lotes(ui),
                            Tab::Settings => self.render_settings(ui),
                        }
                    });
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_flag.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.try_send(MonitorCommand::Shutdown);
    }
}

fn apply_custom_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_WINDOW;
    visuals.panel_fill = BG_WINDOW;
    visuals.extreme_bg_color = BG_WINDOW;
    visuals.faint_bg_color = BG_CARD_ALT;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.bg_fill = BG_CARD_ALT;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(41, 49, 76);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_INDIGO);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
    visuals.widgets.active.bg_fill = ACCENT_INDIGO;
    visuals.widgets.active.corner_radius = CornerRadius::same(7);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(91, 110, 245, 110);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_INDIGO);
    ctx.set_visuals(visuals);
}

fn card_frame(fill: Color32, border: Color32) -> Frame {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(16, 14))
}

fn nav_button(
    ui: &mut egui::Ui,
    active: &mut Tab,
    target: Tab,
    label: &str,
    badge: Option<&str>,
) {
    let is_active = *active == target;
    let fill = if is_active {
        Color32::from_rgba_unmultiplied(91, 110, 245, 42)
    } else {
        Color32::TRANSPARENT
    };
    let border = if is_active {
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(91, 110, 245, 130))
    } else {
        Stroke::NONE
    };
    let text_col = if is_active {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    };

    let resp = Frame::new()
        .fill(fill)
        .stroke(border)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).size(13.5).strong().color(text_col));
                if let Some(b) = badge {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let col = if b == "!" { ACCENT_AMBER } else { TEXT_MUTED };
                        ui.label(RichText::new(b).size(11.5).strong().color(col));
                    });
                }
            });
        })
        .response;

    if ui
        .interact(resp.rect, ui.scope_id().with(label), egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        *active = target;
    }
}

fn stat_card(
    ui: &mut egui::Ui,
    width: f32,
    title: &str,
    value: &str,
    subtitle: &str,
    accent: Color32,
) {
    card_frame(BG_CARD, BORDER_SUBTLE).show(ui, |ui| {
        ui.set_width((width - 34.0).max(110.0));
        ui.label(RichText::new(title).size(10.5).strong().color(TEXT_MUTED));
        ui.add_space(4.0);
        ui.label(RichText::new(value).size(26.0).strong().color(accent));
        ui.add_space(2.0);
        ui.label(RichText::new(subtitle).size(11.5).color(TEXT_MUTED));
    });
}

fn choice_button(ui: &mut egui::Ui, label: &str, selected: bool, accent: Color32) -> bool {
    let fill = if selected {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 44)
    } else {
        BG_CARD_ALT
    };
    let stroke = if selected {
        Stroke::new(1.5, accent)
    } else {
        Stroke::new(1.0, BORDER_SUBTLE)
    };
    let text_col = if selected {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    };
    let text = RichText::new(label).size(12.5).color(text_col);
    let text = if selected { text.strong() } else { text };

    ui.add(
        Button::new(text)
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(0.0, 32.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

fn pill(ui: &mut egui::Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            color.r(),
            color.g(),
            color.b(),
            30,
        ))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 110),
        ))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(color));
        });
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn non_empty_opt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn make_relative_if_inside(base_dir: &Path, selected: &Path) -> String {
    if let Ok(rel) = selected.strip_prefix(base_dir) {
        rel.to_string_lossy().replace('\\', "/")
    } else {
        selected.to_string_lossy().into_owned()
    }
}

fn count_audio_lotes(lotes: &[Lote]) -> usize {
    lotes
        .iter()
        .filter(|l| l.tipo_audio != TipoAudio::Ninguno)
        .count()
}

pub fn format_audio_summary(lote: &Lote) -> String {
    let toast = if lote.notificacion_pantalla {
        "Toast"
    } else {
        "Sin toast"
    };
    let audio = match lote.tipo_audio {
        TipoAudio::Ninguno => "Sin audio",
        TipoAudio::Archivo => "Archivo de audio",
        TipoAudio::Tts => "Voz TTS",
    };
    format!("{toast} · {audio}")
}

fn read_log_tail(path: &Path, max_lines: usize) -> String {
    match std::fs::read_to_string(path) {
        Ok(content) => {
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.len().saturating_sub(max_lines);
            let slice = &lines[start..];
            if slice.is_empty() {
                "El archivo de registro está vacío.".to_string()
            } else {
                slice.join("\n")
            }
        }
        Err(_) => "Aún no se generó gmail_notification.log.".to_string(),
    }
}

pub fn unix_millis_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
