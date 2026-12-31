<div align="center">

<img src="assets/icon.png" alt="GmailNotification Icon" width="84" height="84" />

# GmailNotification

**Notificador ligero y open-source de Gmail con aplicación de escritorio moderna y bandeja del sistema, escrito en Rust.**

Abre una ventana gráfica oscura limpia (`eframe` / `egui`) para gestionar tus lotes, probar notificaciones/audios/TTS **incluso sin conectar todavía la API**, importar `credentials.json` y ver los registros; al cerrar la ventana se minimiza silenciosamente a la bandeja del sistema (*System Tray*).

[![Rust](https://img.shields.io/badge/Rust-2024%20Edition-orange?logo=rust)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/Platform-Windows%20%7C%20Linux%20%7C%20macOS-blue)](#compilar-desde-el-código-fuente)
[![License](https://img.shields.io/badge/License-PolyForm%20Noncommercial%201.0.0-red)](LICENSE)

</div>

---

## Características

- **Interfaz gráfica de escritorio (`eframe` + `glow`) + bandeja del sistema:** al abrir el ejecutable aparece un panel moderno en modo oscuro con 3 secciones (**Panel general**, **Lotes y reglas**, **Ajustes y API**). Al cerrar la ventana se minimiza a la bandeja del sistema (configurable con `minimizar_a_bandeja = true`).
- **Modo local y pruebas en vivo sin API:** aunque todavía no tengas `credentials.json`, puedes crear/ordenar lotes, elegir archivos `.wav`/`.mp3`/`.ogg`/`.flac` con el selector nativo y pulsar **Probar** para disparar al instante el toast, el audio o la voz TTS.
- **100 % portable:** el ícono (`assets/icon.png`) se embebe directamente en el ejecutable mediante `include_bytes!` y se reutiliza en la ventana, el panel lateral y la bandeja.
- **Alertas por lotes (`[[lotes]]`):** define reglas independientes desde la UI o en `config.toml`, evaluadas de arriba hacia abajo; se dispara el primer lote que coincida por **remitente** o **palabra clave** (case-insensitive y tolerante a acentos en asunto, snippet y cuerpo).
- **3 modos de audio por lote:**
  - `"ninguno"` (solo toast visual o silencioso).
  - `"archivo"` (reproduce `.wav`, `.mp3`, `.ogg` o `.flac` con `rodio`).
  - `"tts"` (síntesis de voz nativa del sistema operativo con `tts` / SAPI).
- **Horario de silencio opcional:** rango horario (incluso nocturno, ej. `"23:00"` → `"07:30"`) donde se desactivan el audio y el TTS, manteniendo las notificaciones visuales si están habilitadas.
- **Hot-reload bidireccional:** guardar desde la interfaz actualiza `config.toml` y el monitor al instante; editar `config.toml` por fuera también recarga la configuración en caliente sin reiniciar la app.
- **Sin repeticiones ni crecimiento infinito:** guarda los `message_id` ya evaluados en `seen.json` (máximo últimos 1000 IDs) con escritura atómica.
- **Autenticación OAuth 2.0 oficial:** scope mínimo de **solo lectura** (`gmail.readonly`), importación de `credentials.json` desde la interfaz, renovación automática y almacenamiento local en `token.json`.
- **Resiliente a cortes de red:** sin `unwrap()` peligrosos en tiempo de ejecución; timeouts HTTP explícitos y visor integrado de `gmail_notification.log` (rotación automática a 2 MB).
- **Menú de bandeja práctico:**
  - **Abrir GmailNotification** (o clic izquierdo en el ícono de la bandeja).
  - Estado en tiempo real (`Activo`, `Activo (En silencio)`, `Pausado`, `Revisando...`, `Sin credentials.json`, etc.).
  - **Revisar ahora** (fuerza una consulta inmediata).
  - **Pausar / Reanudar monitoreo**.
  - **Abrir config.toml** (con el editor predeterminado del sistema).
  - **Salir**.

---

## Estructura del proyecto

```text
GmailNotification/
├── assets/
│   └── icon.png              # Ícono embebido en el binario
├── sonidos/
│   └── .gitkeep              # Coloca aquí tus archivos .wav / .mp3 / .ogg / .flac
├── src/
│   ├── main.rs               # Arranque, log rotativo, eframe, bucle Tokio y hot-reload
│   ├── ui.rs                 # Interfaz gráfica de escritorio (Panel, Lotes y Ajustes/API)
│   ├── config.rs             # Lectura/guardado atómico de config.toml y horario de silencio
│   ├── auth.rs               # OAuth 2.0 local (yup-oauth2) + apertura automática del navegador
│   ├── gmail.rs              # Cliente REST de Gmail, decodificación de cuerpo y seen.json
│   ├── alerts.rs             # Notificaciones nativas, rodio y TTS en hilos no bloqueantes
│   └── tray.rs               # Ícono embebido (compartido con ventana) y menú contextual
├── config.example.toml       # Plantilla documentada con los 3 modos de ejemplo
├── Cargo.toml                # Dependencias y perfil release optimizado
├── LICENSE                   # PolyForm Noncommercial License 1.0.0
├── .gitignore                # Excluye target, credenciales, tokens, config.toml y audios privados
└── README.md
```

---

## Configuración paso a paso en Google Cloud Console (`credentials.json`)

Para que la aplicación consulte tu Gmail de forma oficial y segura, crea tus propias credenciales OAuth 2.0 de escritorio (son gratuitas):

1. Ve a [Google Cloud Console](https://console.cloud.google.com/) e inicia sesión con tu cuenta de Google.
2. Haz clic en el selector de proyectos (arriba a la izquierda) → **Nuevo proyecto** → nómbralo por ejemplo `GmailNotification` → **Crear**.
3. Con ese proyecto seleccionado, abre el menú lateral → **APIs y servicios** → **Biblioteca**.
4. Busca **Gmail API**, selecciónala y pulsa **Habilitar**.
5. Ve a **APIs y servicios** → **Pantalla de consentimiento de OAuth** (o *Google Auth Platform*):
   - Elige tipo de usuario **Externo** (*External*).
   - Completa el nombre de la app (`GmailNotification`), correo de asistencia y correo de desarrollador.
   - En **Permisos / Scopes**, agrega `https://www.googleapis.com/auth/gmail.readonly` (solo lectura).
   - En **Usuarios de prueba** (*Test users*), agrega **tu propia dirección de Gmail** (si la app queda en modo *Testing*, solo los correos listados podrán iniciar sesión).
6. Ve a **APIs y servicios** → **Credenciales** → **Crear credenciales** → **ID de cliente de OAuth**:
   - Tipo de aplicación: **App de escritorio** (*Desktop app*).
   - Nombre: `GmailNotification Desktop`.
   - Pulsa **Crear** y luego **Descargar JSON**.
7. Renombra el archivo descargado a **`credentials.json`** y colócalo:
   - En la raíz del repositorio (si ejecutas con `cargo run`), **o**
   - En la misma carpeta donde pongas `GmailNotification.exe`.

> **Seguridad:** `credentials.json`, `token.json`, `seen.json` y `config.toml` están en `.gitignore`. **Nunca** subas tus credenciales ni tu token a un repositorio público.

La primera vez que ejecutes la app, se abrirá tu navegador automáticamente para autorizar el acceso de solo lectura. El token quedará guardado en `token.json` y se renovará solo en segundo plano.

---

## Configurar los lotes en `config.toml`

Al iniciarse por primera vez, si no existe `config.toml`, la app lo crea automáticamente copiando [`config.example.toml`](config.example.toml). También puedes copiarlo manualmente:

```powershell
Copy-Item config.example.toml config.toml
```

Ejemplo con los 3 modos:

```toml
check_interval_seconds = 30

[horario_silencio]
inicio = "23:00"
fin = "07:30"

# 1) Cualquier correo de estos remitentes / @dominios + voz robótica TTS
[[lotes]]
nombre = "Trabajo"
modo_filtro = "solo_remitentes"
cualquier_correo_remitente = true
remitentes = ["@miempresa.com", "avisos@equipo-ejemplo.com"]
palabras_clave = []
notificacion_pantalla = false
tipo_audio = "tts"
tts_texto = "Tienes un correo importante de trabajo"

# 2) Solo de ciertos remitentes Y con palabras clave + audio personalizado
[[lotes]]
nombre = "Bancos"
modo_filtro = "solo_remitentes"
cualquier_correo_remitente = false
remitentes = ["alertas@banco-ejemplo.com"]
palabras_clave = ["transferencia", "consumo", "vencimiento"]
notificacion_pantalla = false
tipo_audio = "archivo"
ruta_audio = "sonidos/alerta_banco.wav"

# 3) Cualquier remitente que contenga palabras clave + solo notificación visual
[[lotes]]
nombre = "GitHub y CI"
modo_filtro = "cualquiera"
cualquier_correo_remitente = false
remitentes = []
palabras_clave = ["pull request", "review requested", "ci failed"]
notificacion_pantalla = true
tipo_audio = "ninguno"
```

### Notas sobre las reglas
- Los `[[lotes]]` se evalúan **en orden de arriba hacia abajo**; solo se ejecuta el primero que coincida.
- Cada lote permite elegir explícitamente entre:
  - **Solo de estos correos** (`modo_filtro = "solo_remitentes"`): solo aplica a los remitentes/`@dominios` listados, ya sea para **cualquier correo de ellos** (`cualquier_correo_remitente = true`) o **solo si además incluye alguna palabra clave** (`cualquier_correo_remitente = false`).
  - **Cualquiera que contenga...** (`modo_filtro = "cualquiera"`): evalúa correos de cualquier remitente buscando `palabras_clave`.
- Las búsquedas son *case-insensitive* y normalizan tildes en vocales (`"inscripcion"` coincide con `"Inscripción"`), conservando la `ñ`.
- `remitentes` compara subcadenas contra la cabecera `From`.
- `palabras_clave` busca en el **asunto**, **snippet** y **cuerpo de texto** del correo.
- Las rutas relativas de `ruta_audio` se resuelven desde la carpeta donde vive `config.toml`.
- Los cambios guardados en `config.toml` se aplican automáticamente sin reiniciar la app.

---

## Compilar desde el código fuente

### Requisitos
- [Rust (rustup + Cargo)](https://rustup.rs/) con Edition 2024.
- En **Windows**: *Visual Studio Build Tools* con la carga **Desarrollo para el escritorio con C++** (toolchain MSVC). Gracias a que `reqwest` (`rustls-no-provider`) y `yup-oauth2` comparten `rustls` + `ring`, **no** necesitas NASM ni CMake.
- En **Linux**: librerías de desarrollo de GTK/AppIndicator y audio (`libgtk-3-dev`, `libayatana-appindicator3-dev`, `libasound2-dev`, `libspeechd-dev`, según tu distro).

### Comandos

```powershell
git clone https://github.com/andresadolfoms-max/GmailNotification.git
cd GmailNotification

# Ejecutar en modo desarrollo (muestra logs en consola)
cargo run

# Ejecutar pruebas unitarias
cargo test

# Compilar binario final optimizado y sin ventana de consola en Windows
cargo build --release
```

El ejecutable final queda en:
- Windows: `target/release/GmailNotification.exe`
- Linux / macOS: `target/release/GmailNotification`

Para que arranque con Windows automáticamente, crea un acceso directo de `GmailNotification.exe` en la carpeta `shell:startup` (`Win + R` → `shell:startup`).

### Diagnóstico (Logs)
Como el binario *release* en Windows no abre consola, todos los eventos y errores (red, OAuth, audio faltante, sintaxis de `config.toml`) se guardan en `gmail_notification.log` (con rotación automática a `gmail_notification.log.old` al superar 2 MB).

---

## Licencia

Este proyecto se distribuye bajo la **[PolyForm Noncommercial License 1.0.0](LICENSE)**:

- ✅ **Permitido:** usar, estudiar, modificar y compartir/distribuir el código o binarios para fines **no comerciales** (uso personal, educativo, investigación, proyectos sin fines de lucro, etc.), conservando la licencia y el aviso de copyright.
- ❌ **No permitido:** **vender** el software ni utilizarlo con fines **comerciales** o lucrativos.

Copyright © 2026 [andresadolfoms-max](https://github.com/andresadolfoms-max/GmailNotification).

---

## Quick Summary (English)

**GmailNotification** is a lightweight, silent, cross-platform Rust system-tray daemon (no console window in Windows release builds) that monitors unread Gmail messages via the official Gmail API (`gmail.readonly` OAuth 2.0) and triggers rule-based **batch alerts** (`[[lotes]]`) defined in a hot-reloadable `config.toml`: native desktop toasts (`notify-rust`), custom audio files (`rodio`: `.wav`, `.mp3`, `.ogg`, `.flac`), or native OS text-to-speech (`tts`).

- **Setup:** Enable the Gmail API in Google Cloud Console, create a *Desktop app* OAuth client, save the JSON as `credentials.json` next to the executable (or repo root), edit `config.toml` (auto-created from `config.example.toml` on first launch), and run `cargo build --release`.
- **License:** [PolyForm Noncommercial License 1.0.0](LICENSE) — free to use, modify, and share for noncommercial purposes; commercial use and selling are prohibited.
