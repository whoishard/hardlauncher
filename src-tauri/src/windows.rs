//! Ventanas: splash + ventana principal (sin marco, barra de título propia en React).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tauri::webview::PageLoadEvent;
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use crate::AppState;

// Mismos tiempos que electron/main.js.
const SPLASH_MIN_MS: u64 = 1700;
const SPLASH_DONE_MS: u64 = 280;
const SPLASH_EXIT_MS: u64 = 600;
/// Si la página nunca llega a avisar que terminó de cargar, se revela igual.
const REVEAL_FALLBACK_MS: u64 = 12_000;

/// Mismo `backgroundColor` que usaba Electron: es lo primero que se pinta.
const BG: Color = Color(0x16, 0x18, 0x1c, 0xff);

/// Splash a pantalla del mismo tamaño que la ventana principal, así la salida
/// animada se ve como el launcher "emergiendo" de la pantalla de carga.
/// Script que pinta el splash con el color de acento elegido (el HTML es rojo por
/// defecto): la clase `accent-purple` cambia grilla, resplandor y barra, y el logo
/// se cambia por el morado.
fn accent_script(accent: &str) -> String {
    if accent != "purple" {
        return String::new();
    }
    "window.addEventListener('DOMContentLoaded', function () {
       var logo = document.getElementById('logo-inline');
       if (logo) logo.src = './assets/logo-mark-purple.png';
       document.body.classList.add('accent-purple');
     });"
        .to_string()
}

pub fn create_splash(app: &AppHandle, accent: &str) -> tauri::Result<()> {
    WebviewWindowBuilder::new(app, "splash", WebviewUrl::App("splash/splash.html".into()))
        .initialization_script(accent_script(accent))
        .title("Hard Launcher")
        .inner_size(1280.0, 800.0)
        .center()
        .decorations(false)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .shadow(true)
        .background_color(BG)
        .build()?;
    Ok(())
}

pub fn create_main(app: &AppHandle) -> tauri::Result<()> {
    let for_page_load = app.clone();

    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("Hard Launcher")
        .inner_size(1280.0, 800.0)
        .min_inner_size(1000.0, 640.0)
        .center()
        .decorations(false) // barra de título propia (TitleBar.jsx)
        .visible(false) // se muestra en reveal_main, detrás del splash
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

/// Muestra la ventana principal (respetando el tiempo mínimo del splash) y
/// cierra el splash con su animación de salida. Solo actúa la primera vez.
fn reveal_main(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.main_revealed.swap(true, Ordering::SeqCst) {
        return;
    }
    let wait = Duration::from_millis(SPLASH_MIN_MS).saturating_sub(state.started_at.elapsed());

    let app = app.clone();
    thread::spawn(move || {
        thread::sleep(wait);
        if let Some(main) = app.get_webview_window("main") {
            // Se muestra ANTES de cerrar el splash: el splash sigue tapando un
            // instante mientras el launcher ya está listo debajo.
            let _ = main.show();
            let _ = main.set_focus();
        }
        close_splash(&app);
    });
}

fn close_splash(app: &AppHandle) {
    let Some(splash) = app.get_webview_window("splash") else {
        return;
    };
    let _ = splash.set_ignore_cursor_events(true);
    let _ = splash.eval("document.getElementById('frame').classList.add('done');");
    thread::sleep(Duration::from_millis(SPLASH_DONE_MS));
    let _ = splash.eval("document.getElementById('frame').classList.add('exit');");
    thread::sleep(Duration::from_millis(SPLASH_EXIT_MS));
    let _ = splash.set_always_on_top(false);
    let _ = splash.destroy();
}
