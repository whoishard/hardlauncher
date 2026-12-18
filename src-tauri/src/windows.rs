//! Ventana principal (sin marco, barra de título propia en React).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tauri::webview::PageLoadEvent;
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use crate::AppState;

// Mismos tiempos que electron/main.js.
/// Si la página nunca llega a avisar que terminó de cargar, se revela igual.
const REVEAL_FALLBACK_MS: u64 = 12_000;

/// Mismo `backgroundColor` que usaba Electron: es lo primero que se pinta.
const BG: Color = Color(0x16, 0x18, 0x1c, 0xff);

pub fn create_main(app: &AppHandle) -> tauri::Result<()> {
    let for_page_load = app.clone();

    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Hard Launcher")
        .inner_size(1280.0, 800.0)
        .min_inner_size(1000.0, 640.0)
        .center()
        .decorations(false) // barra de título propia (TitleBar.jsx)
        .visible(false) // se muestra en reveal_main apenas carga la página
        .background_color(BG)
        .on_page_load(move |webview, payload| {
            // Equivalente a 'ready-to-show' de Electron.
            if webview.label() == "main" && matches!(payload.event(), PageLoadEvent::Finished) {
                reveal_main(&for_page_load);
            }
        })
        .build()?;

    // Red de seguridad: si 'Finished' nunca llega, se revela igual a los 12 s.
    let for_fallback = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(REVEAL_FALLBACK_MS));
        reveal_main(&for_fallback);
    });

    let for_events = app.clone();
    let last_maximized = Arc::new(AtomicBool::new(false));
    window.on_window_event(move |event| match event {
        // Cerrar con la cruz propia NO sale del launcher: lo manda a la bandeja.
        WindowEvent::CloseRequested { api, .. } => {
            let quitting = for_events
                .state::<AppState>()
                .quitting
                .load(Ordering::SeqCst);
            if !quitting {
                api.prevent_close();
                if let Some(main) = for_events.get_webview_window("main") {
                    let _ = main.hide();
                }
            }
        }
        // Electron avisaba con 'maximize'/'unmaximize'; acá se detecta el cambio.
        WindowEvent::Resized(_) => {
            if let Some(main) = for_events.get_webview_window("main") {
                let now = main.is_maximized().unwrap_or(false);
                if now != last_maximized.swap(now, Ordering::SeqCst) {
                    let _ = for_events.emit("window:maximizedChanged", now);
                }
            }
        }
        WindowEvent::Focused(true) => {
            let _ = for_events.emit("window:focus", ());
        }
        // Archivos soltados desde el sistema (ver dragdrop.rs).
        WindowEvent::DragDrop(drag) => {
            let scale = for_events
                .get_webview_window("main")
                .and_then(|w| w.scale_factor().ok())
                .unwrap_or(1.0);
            crate::dragdrop::on_event(&for_events, scale, drag);
        }
        _ => {}
    });

    Ok(())
}

/// Muestra la ventana principal en cuanto la página terminó de cargar (sin
/// pantalla de carga). Solo actúa la primera vez.
fn reveal_main(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.main_revealed.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.show();
        let _ = main.set_focus();
    }
}
