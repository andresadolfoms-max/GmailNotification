use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use notify_rust::Notification;
use rodio::{Decoder, DeviceSinkBuilder, Player};
use tts::Tts;

use crate::config::{AppPaths, TipoAudio};
use crate::gmail::MatchedAlert;

const APP_NAME: &str = "GmailNotification";
const MAX_AUDIO_PLAYBACK_DURATION: Duration = Duration::from_secs(30);
const MAX_TTS_WAIT_DURATION: Duration = Duration::from_secs(20);

enum AudioCommand {
    PlayFile(PathBuf),
    Speak(String),
    Shutdown,
}

/// Motor de alertas no bloqueante:
/// - Las notificaciones de pantalla se envían sin frenar el bucle de monitoreo.
/// - El audio (`rodio`) y la voz nativa (`tts`) corren en un hilo dedicado en segundo plano
///   (respetando la afinidad COM/SAPI de Windows y evitando solapamientos).
#[derive(Clone)]
pub struct AlertEngine {
    tx: mpsc::Sender<AudioCommand>,
    shutdown: Arc<AtomicBool>,
}

impl AlertEngine {
    pub fn start(shutdown: Arc<AtomicBool>) -> Self {
        let (tx, rx) = mpsc::channel::<AudioCommand>();
        let worker_shutdown = Arc::clone(&shutdown);

        if let Err(err) = thread::Builder::new()
            .name("audio-tts-worker".to_string())
            .spawn(move || run_audio_worker(rx, worker_shutdown))
        {
            tracing::error!("No se pudo iniciar el hilo de audio/TTS: {err}");
        }

        Self { tx, shutdown }
    }

    /// Dispara las acciones configuradas de un lote respetando `horario_silencio`.
    pub fn dispatch(&self, alert: &MatchedAlert, paths: &AppPaths, quiet_hours: bool) {
        if alert.lote.notificacion_pantalla {
            let summary = format!("{} - Nuevo correo", alert.lote.nombre);
            let body = format!("De: {}\nAsunto: {}", alert.sender, alert.subject);
            show_system_toast(&summary, &body);
        }

        if quiet_hours {
            tracing::info!(
                "Horario de silencio activo: se omite audio/TTS para el lote '{}'.",
                alert.lote.nombre
            );
            return;
        }

        self.dispatch_audio_only(&alert.lote, paths);
    }

    /// Reproduce únicamente el audio o la voz TTS de un lote (útil para el botón "Escuchar").
    pub fn dispatch_audio_only(&self, lote: &crate::config::Lote, paths: &AppPaths) {
        match lote.tipo_audio {
            TipoAudio::Ninguno => {}
            TipoAudio::Archivo => match lote.ruta_audio.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    let full_path = paths.resolve_audio_path(raw);
                    if let Err(err) = self.tx.send(AudioCommand::PlayFile(full_path)) {
                        tracing::error!("No se pudo encolar reproducción de audio: {err}");
                    }
                }
                _ => {
                    tracing::warn!(
                        "El lote '{}' tiene tipo_audio='archivo' sin 'ruta_audio' válida.",
                        lote.nombre
                    );
                }
            },
            TipoAudio::Tts => match lote.tts_texto.as_deref() {
                Some(text) if !text.trim().is_empty() => {
                    if let Err(err) = self.tx.send(AudioCommand::Speak(text.trim().to_string())) {
                        tracing::error!("No se pudo encolar mensaje TTS: {err}");
                    }
                }
                _ => {
                    tracing::warn!(
                        "El lote '{}' tiene tipo_audio='tts' sin 'tts_texto' válido.",
                        lote.nombre
                    );
                }
            },
        }
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = self.tx.send(AudioCommand::Shutdown);
    }
}

/// Envía una notificación nativa del sistema operativo sin bloquear al llamador.
pub fn show_system_toast(summary: &str, body: &str) {
    let summary = summary.to_string();
    let body = body.to_string();

    let spawn_result = thread::Builder::new()
        .name("toast-notifier".to_string())
        .spawn(move || {
            if let Err(err) = Notification::new()
                .appname(APP_NAME)
                .summary(&summary)
                .body(&body)
                .show()
            {
                tracing::error!("No se pudo mostrar la notificación en pantalla: {err}");
            }
        });

    if let Err(err) = spawn_result {
        tracing::error!("No se pudo crear el hilo para mostrar la notificación: {err}");
    }
}

fn run_audio_worker(rx: mpsc::Receiver<AudioCommand>, shutdown: Arc<AtomicBool>) {
    // Se inicializa `Tts` dentro de su propio hilo para respetar la afinidad COM/SAPI en Windows.
    let mut tts_engine: Option<Tts> = None;

    while let Ok(cmd) = rx.recv() {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match cmd {
            AudioCommand::PlayFile(path) => {
                if let Err(err) = play_audio_file(&path, &shutdown) {
                    tracing::error!(
                        "Error al reproducir audio '{}': {err}",
                        path.display()
                    );
                }
            }
            AudioCommand::Speak(text) => {
                speak_text(&mut tts_engine, &text, &shutdown);
            }
            AudioCommand::Shutdown => break,
        }
    }

    if let Some(ref mut engine) = tts_engine {
        let _ = engine.stop();
    }
}

fn play_audio_file(path: &PathBuf, shutdown: &AtomicBool) -> anyhow::Result<()> {
    if !path.exists() {
        anyhow::bail!("el archivo no existe");
    }

    let file = File::open(path)?;
    let source = Decoder::try_from(file)?;
    let mut handle = DeviceSinkBuilder::open_default_sink()?;
    handle.log_on_drop(false);
    let player = Player::connect_new(handle.mixer());
    player.append(source);

    let deadline = Instant::now() + MAX_AUDIO_PLAYBACK_DURATION;
    while !player.empty() && !shutdown.load(Ordering::Relaxed) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }

    drop(player);
    drop(handle);
    Ok(())
}

fn speak_text(tts_engine: &mut Option<Tts>, text: &str, shutdown: &AtomicBool) {
    if tts_engine.is_none() {
        match Tts::default() {
            Ok(engine) => *tts_engine = Some(engine),
            Err(err) => {
                tracing::error!("No se pudo inicializar el motor TTS del sistema: {err}");
                return;
            }
        }
    }

    let Some(engine) = tts_engine.as_mut() else {
        return;
    };

    if let Err(err) = engine.speak(text.to_string(), false) {
        tracing::error!("Error al reproducir TTS ('{text}'): {err}");
        // Reinicializa en el próximo intento por si el backend del sistema se desconectó.
        *tts_engine = None;
        return;
    }

    // Espera de forma cooperativa para evitar que dos mensajes TTS consecutivos se pisen,
    // sin ignorar la señal de apagado.
    let deadline = Instant::now() + MAX_TTS_WAIT_DURATION;
    thread::sleep(Duration::from_millis(120));
    while !shutdown.load(Ordering::Relaxed) && Instant::now() < deadline {
        match engine.is_speaking() {
            Ok(true) => thread::sleep(Duration::from_millis(100)),
            Ok(false) | Err(_) => break,
        }
    }
}
