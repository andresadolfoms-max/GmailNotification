#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(non_snake_case)]

mod alerts;
mod auth;
mod config;
mod gmail;
mod tray;
mod ui;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;

use chrono::Local;
use eframe::egui;
use notify::{Event, EventKind, RecursiveMode, Watcher, recommended_watcher};
use tokio::sync::{mpsc, watch};
use tracing_subscriber::fmt::MakeWriter;
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

use crate::alerts::AlertEngine;
use crate::auth::GmailAuth;
use crate::config::{AppConfig, AppPaths};
use crate::gmail::{GmailClient, MatchedAlert, SeenStore};
use crate::tray::{TrayController, load_embedded_icon_rgba};
use crate::ui::{GmailApp, MonitorCommand, UiEvent, format_audio_summary, unix_millis_now};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MB máximo antes de rotar

/// Escritor de logs con rotación sencilla para evitar crecimiento infinito del archivo
/// (indispensable en Windows release donde no existe consola).
struct RotatingLogState {
    path: PathBuf,
    file: Option<File>,
    len: u64,
}

impl RotatingLogState {
    fn open(path: PathBuf) -> Self {
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        Self { path, file, len }
    }

    fn rotate_if_needed(&mut self, incoming: usize) {
        if self.len.saturating_add(incoming as u64) <= MAX_LOG_BYTES {
            return;
        }
        self.file = None;
        let mut backup = self.path.clone();
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("gmail_notification.log");
        backup.set_file_name(format!("{name}.old"));
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(&self.path, &backup);
        self.file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&self.path)
            .ok();
        self.len = 0;
    }
}

#[derive(Clone)]
struct RotatingLogWriter {
    state: Arc<Mutex<RotatingLogState>>,
}

struct RotatingLogGuard {
    state: Arc<Mutex<RotatingLogState>>,
}

impl Write for RotatingLogGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(debug_assertions)]
        {
            let _ = io::stderr().write_all(buf);
        }

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.rotate_if_needed(buf.len());
        if let Some(ref mut file) = guard.file {
            let written = file.write(buf)?;
            guard.len = guard.len.saturating_add(written as u64);
            Ok(written)
        } else {
            Ok(buf.len())
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref mut file) = guard.file {
            let _ = file.flush();
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for RotatingLogWriter {
    type Writer = RotatingLogGuard;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingLogGuard {
            state: Arc::clone(&self.state),
        }
    }
}

fn init_logging(log_path: PathBuf) {
    let writer = RotatingLogWriter {
        state: Arc::new(Mutex::new(RotatingLogState::open(log_path))),
    };
    let _ = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(false)
        .try_init();
}

fn main() -> eframe::Result {
    // Requerido por rustls 0.23 cuando yup-oauth2 y reqwest comparten el backend `ring`.
    // Mantenemos `ring` explícitamente para evitar exigir CMake/NASM al compilar en Windows.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let paths = AppPaths::resolve();
    init_logging(paths.log_path.clone());
    tracing::info!(
        "Iniciando GmailNotification (GUI + System Tray) en {}",
        paths.base_dir.display()
    );

    match paths.ensure_config_exists() {
        Ok(true) => tracing::info!("Se creó config.toml desde la plantilla de ejemplo."),
        Ok(false) => {}
        Err(err) => tracing::error!("No se pudo inicializar config.toml: {err:#}"),
    }

    let initial_config = match AppConfig::load_from_path(&paths.config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::error!("Error al cargar config.toml inicial: {err:#}");
            AppConfig::default()
        }
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("GmailNotification")
        .with_inner_size([980.0, 670.0])
        .with_min_inner_size([780.0, 520.0]);

    if let Ok((rgba, width, height)) = load_embedded_icon_rgba() {
        viewport = viewport.with_icon(egui::IconData {
            rgba,
            width,
            height,
        });
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "GmailNotification",
        options,
        Box::new(move |cc| {
            let shutdown_flag = Arc::new(AtomicBool::new(false));
            let last_ui_save_ms = Arc::new(AtomicU64::new(0));
            let alert_engine = AlertEngine::start(Arc::clone(&shutdown_flag));

            let (ui_tx, ui_rx) = std_mpsc::channel::<UiEvent>();
            let (cmd_tx, cmd_rx) = mpsc::channel::<MonitorCommand>(32);
            let (cfg_tx, cfg_rx) = watch::channel(initial_config.clone());

            // Bandeja del sistema opcional (si algún entorno Linux sin tray falla, la GUI sigue funcionando).
            let tray_controller = match TrayController::build("Iniciando...") {
                Ok(controller) => {
                    let open_app_id = controller.open_app_id.clone();
                    let check_now_id = controller.check_now_id.clone();
                    let toggle_pause_id = controller.toggle_pause_id.clone();
                    let open_config_id = controller.open_config_id.clone();
                    let quit_id = controller.quit_id.clone();

                    let tray_tx = ui_tx.clone();
                    let tray_ctx = cc.egui_ctx.clone();
                    TrayIconEvent::set_event_handler(Some(move |event| {
                        let should_open = matches!(
                            event,
                            TrayIconEvent::Click {
                                button: MouseButton::Left,
                                button_state: MouseButtonState::Up,
                                ..
                            } | TrayIconEvent::DoubleClick {
                                button: MouseButton::Left,
                                ..
                            }
                        );
                        if should_open {
                            let _ = tray_tx.send(UiEvent::ShowWindow);
                            tray_ctx.request_repaint();
                        }
                    }));

                    let menu_tx = ui_tx.clone();
                    let menu_ctx = cc.egui_ctx.clone();
                    let menu_cmd_tx = cmd_tx.clone();
                    let menu_config_path = paths.config_path.clone();
                    let menu_shutdown = Arc::clone(&shutdown_flag);
                    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
                        // Las acciones de monitoreo corren directo sin depender de que la ventana esté visible.
                        if event.id == open_app_id {
                            let _ = menu_tx.send(UiEvent::ShowWindow);
                            menu_ctx.request_repaint();
                        } else if event.id == check_now_id {
                            let _ = menu_cmd_tx.try_send(MonitorCommand::CheckNow);
                        } else if event.id == toggle_pause_id {
                            let _ = menu_cmd_tx.try_send(MonitorCommand::TogglePause);
                        } else if event.id == open_config_id {
                            if let Err(err) = open::that_detached(&menu_config_path) {
                                tracing::error!("No se pudo abrir config.toml desde la bandeja: {err}");
                            }
                        } else if event.id == quit_id {
                            menu_shutdown.store(true, Ordering::Relaxed);
                            let _ = menu_cmd_tx.try_send(MonitorCommand::Shutdown);
                            let _ = menu_tx.send(UiEvent::TrayQuit);
                            menu_ctx.request_repaint();
                        }
                    })));

                    Some(controller)
                }
                Err(err) => {
                    tracing::warn!(
                        "No se pudo crear el ícono de la bandeja (la ventana GUI seguirá funcionando): {err:#}"
                    );
                    None
                }
            };

            // Observador de cambios externos en `config.toml` (hot-reload).
            let _watcher_thread = spawn_config_watcher(
                paths.config_path.clone(),
                cfg_tx.clone(),
                cmd_tx.clone(),
                ui_tx.clone(),
                cc.egui_ctx.clone(),
                Arc::clone(&shutdown_flag),
                Arc::clone(&last_ui_save_ms),
            );

            // Runtime Tokio en hilo dedicado para monitoreo de Gmail y pruebas de lotes.
            let worker_paths = paths.clone();
            let worker_alerts = alert_engine.clone();
            let worker_shutdown = Arc::clone(&shutdown_flag);
            let worker_ui_tx = ui_tx.clone();
            let worker_ctx = cc.egui_ctx.clone();

            if let Err(err) = thread::Builder::new()
                .name("gmail-monitor-rt".to_string())
                .spawn(move || {
                    let runtime = match tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                    {
                        Ok(rt) => rt,
                        Err(err) => {
                            tracing::error!("No se pudo crear el runtime de Tokio: {err}");
                            emit_status(
                                &worker_ui_tx,
                                &worker_ctx,
                                "Error interno",
                                false,
                                false,
                                worker_paths.credentials_path.exists(),
                                worker_paths.token_path.exists(),
                                0,
                                None,
                            );
                            return;
                        }
                    };
                    runtime.block_on(monitor_loop(
                        worker_paths,
                        cfg_rx,
                        cmd_rx,
                        worker_alerts,
                        worker_ui_tx,
                        worker_ctx,
                        worker_shutdown,
                    ));
                })
            {
                tracing::error!("No se pudo iniciar el hilo de monitoreo: {err}");
            }

            Ok(Box::new(GmailApp::new(
                cc,
                paths,
                initial_config,
                tray_controller,
                ui_rx,
                cmd_tx,
                cfg_tx,
                shutdown_flag,
                last_ui_save_ms,
            )))
        }),
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_status(
    ui_tx: &std_mpsc::Sender<UiEvent>,
    ctx: &egui::Context,
    text: &str,
    paused: bool,
    quiet_hours: bool,
    has_credentials: bool,
    has_token: bool,
    seen_count: usize,
    last_check: Option<String>,
) {
    let _ = ui_tx.send(UiEvent::StatusUpdate {
        text: text.to_string(),
        paused,
        quiet_hours,
        has_credentials,
        has_token,
        seen_count,
        last_check,
    });
    ctx.request_repaint();
}

async fn monitor_loop(
    paths: AppPaths,
    mut cfg_rx: watch::Receiver<AppConfig>,
    mut cmd_rx: mpsc::Receiver<MonitorCommand>,
    alert_engine: AlertEngine,
    ui_tx: std_mpsc::Sender<UiEvent>,
    ui_ctx: egui::Context,
    shutdown_flag: Arc<AtomicBool>,
) {
    let auth = GmailAuth::new(paths.credentials_path.clone(), paths.token_path.clone());
    let client = match GmailClient::new(auth) {
        Ok(c) => c,
        Err(err) => {
            tracing::error!("No se pudo inicializar el cliente de Gmail: {err:#}");
            emit_status(
                &ui_tx,
                &ui_ctx,
                "Error HTTP (ver log)",
                false,
                false,
                paths.credentials_path.exists(),
                paths.token_path.exists(),
                0,
                None,
            );
            return;
        }
    };

    let mut seen = SeenStore::load(paths.seen_path.clone());
    let mut paused = false;
    let mut check_immediately = true;
    let mut last_check: Option<String> = None;

    loop {
        if shutdown_flag.load(Ordering::Relaxed) {
            break;
        }

        let current_config = cfg_rx.borrow().clone();

        if !paused && check_immediately {
            check_immediately = false;
            run_single_check(
                &client,
                &current_config,
                &mut seen,
                &alert_engine,
                &paths,
                &ui_tx,
                &ui_ctx,
                &mut last_check,
            )
            .await;
        } else if paused {
            emit_status(
                &ui_tx,
                &ui_ctx,
                "Pausado",
                true,
                current_config.is_quiet_hours_now(),
                client.auth().has_credentials_file(),
                client.auth().has_token_file(),
                seen.len(),
                last_check.clone(),
            );
        }

        let wait_secs = current_config.effective_interval_seconds();
        let sleep = tokio::time::sleep(Duration::from_secs(wait_secs));
        tokio::pin!(sleep);

        tokio::select! {
            _ = &mut sleep => {
                if !paused {
                    check_immediately = true;
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    Some(MonitorCommand::CheckNow) => {
                        let cfg = cfg_rx.borrow().clone();
                        run_single_check(
                            &client,
                            &cfg,
                            &mut seen,
                            &alert_engine,
                            &paths,
                            &ui_tx,
                            &ui_ctx,
                            &mut last_check,
                        )
                        .await;
                    }
                    Some(MonitorCommand::TogglePause) => {
                        paused = !paused;
                        let cfg = cfg_rx.borrow().clone();
                        if paused {
                            tracing::info!("Monitoreo pausado por el usuario.");
                            emit_status(
                                &ui_tx,
                                &ui_ctx,
                                "Pausado",
                                true,
                                cfg.is_quiet_hours_now(),
                                client.auth().has_credentials_file(),
                                client.auth().has_token_file(),
                                seen.len(),
                                last_check.clone(),
                            );
                        } else {
                            tracing::info!("Monitoreo reanudado por el usuario.");
                            check_immediately = true;
                        }
                    }
                    Some(MonitorCommand::ConfigUpdated) => {
                        let cfg = cfg_rx.borrow_and_update().clone();
                        tracing::info!("config.toml recargado.");
                        if !paused {
                            let label = if client.auth().has_credentials_file() {
                                active_status_label(&cfg)
                            } else {
                                "Sin credentials.json"
                            };
                            emit_status(
                                &ui_tx,
                                &ui_ctx,
                                label,
                                false,
                                cfg.is_quiet_hours_now(),
                                client.auth().has_credentials_file(),
                                client.auth().has_token_file(),
                                seen.len(),
                                last_check.clone(),
                            );
                        }
                    }
                    Some(MonitorCommand::ResetAuth) => {
                        client.auth().reset().await;
                        tracing::info!("Estado OAuth reiniciado.");
                    }
                    Some(MonitorCommand::TestLote(lote)) => {
                        let simulated = MatchedAlert {
                            message_id: "demo".to_string(),
                            subject: format!("Correo de prueba para '{}'", lote.nombre),
                            sender: "demo@ejemplo.local".to_string(),
                            lote,
                        };
                        tracing::info!("Ejecutando alerta de prueba para lote '{}'.", simulated.lote.nombre);
                        // Las pruebas ignoran horario de silencio para que puedas oír tu audio/TTS siempre.
                        alert_engine.dispatch(&simulated, &paths, false);
                    }
                    Some(MonitorCommand::PreviewAudio(lote)) => {
                        tracing::info!("Previsualizando audio/TTS para lote '{}'.", lote.nombre);
                        alert_engine.dispatch_audio_only(&lote, &paths);
                    }
                    Some(MonitorCommand::Shutdown) | None => {
                        break;
                    }
                }
            }
            changed = cfg_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let cfg = cfg_rx.borrow().clone();
                if !paused {
                    let label = if client.auth().has_credentials_file() {
                        active_status_label(&cfg)
                    } else {
                        "Sin credentials.json"
                    };
                    emit_status(
                        &ui_tx,
                        &ui_ctx,
                        label,
                        false,
                        cfg.is_quiet_hours_now(),
                        client.auth().has_credentials_file(),
                        client.auth().has_token_file(),
                        seen.len(),
                        last_check.clone(),
                    );
                }
            }
        }
    }

    alert_engine.shutdown();
    tracing::info!("Bucle de monitoreo finalizado.");
}

#[allow(clippy::too_many_arguments)]
async fn run_single_check(
    client: &GmailClient,
    config: &AppConfig,
    seen: &mut SeenStore,
    alert_engine: &AlertEngine,
    paths: &AppPaths,
    ui_tx: &std_mpsc::Sender<UiEvent>,
    ui_ctx: &egui::Context,
    last_check: &mut Option<String>,
) {
    let quiet_hours = config.is_quiet_hours_now();
    let has_creds = client.auth().has_credentials_file();
    let has_token = client.auth().has_token_file();

    if !has_creds {
        emit_status(
            ui_tx,
            ui_ctx,
            "Sin credentials.json",
            false,
            quiet_hours,
            false,
            has_token,
            seen.len(),
            last_check.clone(),
        );
        return;
    }

    emit_status(
        ui_tx,
        ui_ctx,
        "Revisando...",
        false,
        quiet_hours,
        true,
        has_token,
        seen.len(),
        last_check.clone(),
    );

    match client.fetch_new_alerts(config, seen).await {
        Ok(matched_alerts) => {
            *last_check = Some(Local::now().format("%H:%M:%S").to_string());
            if !matched_alerts.is_empty() {
                tracing::info!(
                    "Se encontraron {} correo(s) nuevo(s) coincidentes.",
                    matched_alerts.len()
                );
            }
            for alert in &matched_alerts {
                tracing::info!(
                    "Lote '{}' activado por '{}' (id={})",
                    alert.lote.nombre,
                    alert.subject,
                    alert.message_id
                );
                alert_engine.dispatch(alert, paths, quiet_hours);
                let _ = ui_tx.send(UiEvent::AlertTriggered {
                    timestamp: Local::now().format("%H:%M:%S").to_string(),
                    lote_nombre: alert.lote.nombre.clone(),
                    sender: alert.sender.clone(),
                    subject: alert.subject.clone(),
                    audio_summary: format_audio_summary(&alert.lote),
                    is_test: false,
                });
            }
            emit_status(
                ui_tx,
                ui_ctx,
                active_status_label(config),
                false,
                quiet_hours,
                true,
                client.auth().has_token_file(),
                seen.len(),
                last_check.clone(),
            );
        }
        Err(err) => {
            tracing::error!("Error al consultar correos de Gmail: {err:#}");
            emit_status(
                ui_tx,
                ui_ctx,
                "Error de conexión (reintentando)",
                false,
                quiet_hours,
                true,
                client.auth().has_token_file(),
                seen.len(),
                last_check.clone(),
            );
        }
    }
}

fn active_status_label(config: &AppConfig) -> &'static str {
    if config.is_quiet_hours_now() {
        "Activo (En silencio)"
    } else {
        "Activo"
    }
}

/// Observa el directorio padre de `config.toml` para soportar guardado atómico de editores
/// modernos (VS Code, Notepad++, Vim) sin perder eventos en Windows/Linux.
fn spawn_config_watcher(
    config_path: PathBuf,
    cfg_tx: watch::Sender<AppConfig>,
    cmd_tx: mpsc::Sender<MonitorCommand>,
    ui_tx: std_mpsc::Sender<UiEvent>,
    ui_ctx: egui::Context,
    shutdown: Arc<AtomicBool>,
    last_ui_save_ms: Arc<AtomicU64>,
) -> Option<thread::JoinHandle<()>> {
    let watch_dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let target_name = config_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml")
        .to_lowercase();

    thread::Builder::new()
        .name("config-watcher".to_string())
        .spawn(move || {
            let (ev_tx, ev_rx) = std_mpsc::channel::<notify::Result<Event>>();
            let mut watcher = match recommended_watcher(move |res: notify::Result<Event>| {
                let _ = ev_tx.send(res);
            }) {
                Ok(w) => w,
                Err(err) => {
                    tracing::error!(
                        "No se pudo iniciar el observador de config.toml (hot-reload desactivado): {err}"
                    );
                    return;
                }
            };

            if let Err(err) = watcher.watch(&watch_dir, RecursiveMode::NonRecursive) {
                tracing::error!(
                    "No se pudo observar '{}' para hot-reload: {err}",
                    watch_dir.display()
                );
                return;
            }

            tracing::info!("Observando cambios en {}", config_path.display());

            while !shutdown.load(Ordering::Relaxed) {
                match ev_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(Ok(event)) => {
                        let relevant_kind = matches!(
                            event.kind,
                            EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                        );
                        let touches_config = event.paths.iter().any(|p| {
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|name| name.eq_ignore_ascii_case(&target_name))
                        });
                        if !relevant_kind || !touches_config {
                            continue;
                        }

                        thread::sleep(Duration::from_millis(300));
                        while ev_rx.try_recv().is_ok() {}

                        // Si acaba de guardar la propia interfaz (< 1.5s), omite la notificación redundante.
                        let saved_ms = last_ui_save_ms.load(Ordering::Relaxed);
                        if saved_ms > 0 && unix_millis_now().saturating_sub(saved_ms) < 1500 {
                            continue;
                        }

                        if !config_path.exists() {
                            continue;
                        }

                        match AppConfig::load_from_path(&config_path) {
                            Ok(new_cfg) => {
                                let _ = cfg_tx.send(new_cfg.clone());
                                let _ = cmd_tx.try_send(MonitorCommand::ConfigUpdated);
                                let _ = ui_tx.send(UiEvent::ConfigReloaded(new_cfg));
                                ui_ctx.request_repaint();
                                alerts::show_system_toast(
                                    "GmailNotification",
                                    "config.toml recargado correctamente.",
                                );
                            }
                            Err(err) => {
                                tracing::error!(
                                    "Error al recargar config.toml (se mantiene la config anterior): {err:#}"
                                );
                                alerts::show_system_toast(
                                    "GmailNotification - Error en config.toml",
                                    "No se pudo recargar config.toml. Se mantiene la configuración anterior.",
                                );
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        tracing::warn!("Error del observador de archivos: {err}");
                    }
                    Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok()
}
