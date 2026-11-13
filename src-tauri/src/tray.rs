//! Ícono de bandeja. Vive todo el tiempo que la app está abierta.
//!
//! PENDIENTE (paso 6): hoy usa un menú nativo en vez del popup HTML propio de
//! Electron (electron/trayMenu.html), y el ícono no cambia con el color de
//! acento.

use tauri::menu::MenuBuilder;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

use crate::system;

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let menu = MenuBuilder::new(app)
        .text("open", "Abrir Hard Launcher")
        .separator()
        .text("home", "Inicio")
        .text("instances", "Instancias")
        .text("settings", "Ajustes")
        .separator()
        .text("quit", "Salir")
        .build()?;

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("Hard Launcher")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| handle_menu(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

fn handle_menu(app: &AppHandle, id: &str) {
    match id {
        "quit" => system::quit(app),
        "open" => show_main(app),
        // Mismas rutas/eventos que 'trayMenu:action' en electron/main.js.
        "home" => {
            show_main(app);
            let _ = app.emit("nav:goto", "/");
        }
        "instances" => {
            show_main(app);
            let _ = app.emit("nav:goto", "/instances");
        }
        "settings" => {
            show_main(app);
            let _ = app.emit("nav:openSettings", ());
        }
        _ => {}
    }
}

/// Equivalente a `showMainWindowFromTray()` de Electron.
pub fn show_main(app: &AppHandle) {
    if let Some(main) = app.get_webview_window("main") {
        if main.is_minimized().unwrap_or(false) {
            let _ = main.unminimize();
        }
        let _ = main.show();
        let _ = main.set_focus();
    }
}
