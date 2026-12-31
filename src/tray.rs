use std::io::Cursor;

use anyhow::{Context, Result, anyhow};
use png::{ColorType, Decoder, Transformations};
use tray_icon::menu::{Menu, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

const ICON_PNG_BYTES: &[u8] = include_bytes!("../assets/icon.png");

/// Mantiene vivos los handles del ícono en la bandeja del sistema y de sus ítems dinámicos.
pub struct TrayController {
    tray_icon: TrayIcon,
    status_item: MenuItem,
    toggle_pause_item: MenuItem,
    pub open_app_id: MenuId,
    pub check_now_id: MenuId,
    pub toggle_pause_id: MenuId,
    pub open_config_id: MenuId,
    pub quit_id: MenuId,
}

impl TrayController {
    pub fn build(initial_status: &str) -> Result<Self> {
        let (rgba, width, height) = load_embedded_icon_rgba()?;
        let icon = Icon::from_rgba(rgba, width, height)
            .context("No se pudo convertir el ícono RGBA para la bandeja del sistema")?;
        let menu = Menu::new();

        let open_app_item = MenuItem::new("Abrir GmailNotification", true, None);
        let status_item = MenuItem::new(format!("Estado: {initial_status}"), false, None);
        let sep_top = PredefinedMenuItem::separator();
        let check_now_item = MenuItem::new("Revisar ahora", true, None);
        let toggle_pause_item = MenuItem::new("Pausar monitoreo", true, None);
        let open_config_item = MenuItem::new("Abrir config.toml", true, None);
        let sep_bottom = PredefinedMenuItem::separator();
        let quit_item = MenuItem::new("Salir", true, None);

        menu.append(&open_app_item)
            .context("No se pudo agregar 'Abrir GmailNotification' al menú")?;
        menu.append(&status_item)
            .context("No se pudo agregar el ítem de estado al menú")?;
        menu.append(&sep_top)
            .context("No se pudo agregar separador al menú")?;
        menu.append(&check_now_item)
            .context("No se pudo agregar 'Revisar ahora' al menú")?;
        menu.append(&toggle_pause_item)
            .context("No se pudo agregar 'Pausar monitoreo' al menú")?;
        menu.append(&open_config_item)
            .context("No se pudo agregar 'Abrir config.toml' al menú")?;
        menu.append(&sep_bottom)
            .context("No se pudo agregar separador inferior al menú")?;
        menu.append(&quit_item)
            .context("No se pudo agregar 'Salir' al menú")?;

        let open_app_id = open_app_item.id().clone();
        let check_now_id = check_now_item.id().clone();
        let toggle_pause_id = toggle_pause_item.id().clone();
        let open_config_id = open_config_item.id().clone();
        let quit_id = quit_item.id().clone();

        let tray_icon = TrayIconBuilder::new()
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_tooltip(format!("GmailNotification - {initial_status}"))
            .build()
            .context("No se pudo crear el ícono en la bandeja del sistema")?;

        Ok(Self {
            tray_icon,
            status_item,
            toggle_pause_item,
            open_app_id,
            check_now_id,
            toggle_pause_id,
            open_config_id,
            quit_id,
        })
    }

    pub fn update_status(&self, status: &str, paused: bool) {
        self.status_item.set_text(format!("Estado: {status}"));
        self.toggle_pause_item.set_text(if paused {
            "Reanudar monitoreo"
        } else {
            "Pausar monitoreo"
        });
        if let Err(err) = self
            .tray_icon
            .set_tooltip(Some(format!("GmailNotification - {status}")))
        {
            tracing::warn!("No se pudo actualizar el tooltip de la bandeja: {err}");
        }
    }
}

/// Decodifica el PNG embebido en el binario (`include_bytes!`) a píxeles RGBA de 32 bits.
/// Se reutiliza tanto para la bandeja del sistema como para el ícono de ventana y el logo interno.
pub fn load_embedded_icon_rgba() -> Result<(Vec<u8>, u32, u32)> {
    let mut decoder = Decoder::new(Cursor::new(ICON_PNG_BYTES));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .context("No se pudo leer la cabecera del ícono PNG embebido")?;

    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| anyhow!("El tamaño del ícono PNG embebido excede el límite de memoria"))?;
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .context("No se pudo decodificar el ícono PNG embebido")?;
    let pixels = &buf[..info.buffer_size()];

    let rgba = match info.color_type {
        ColorType::Rgba => pixels.to_vec(),
        ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for rgb in pixels.chunks_exact(3) {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for ga in pixels.chunks_exact(2) {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => {
            return Err(anyhow!(
                "Formato de color PNG no soportado para el ícono: {other:?}"
            ));
        }
    };

    Ok((rgba, info.width, info.height))
}
