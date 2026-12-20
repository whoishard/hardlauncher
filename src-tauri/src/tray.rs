//! Ícono de bandeja. Vive todo el tiempo que la app está abierta.
//!
//! Windows/macOS: un clic (o clic derecho) abre el popup HTML propio
//! (`public/tray/trayMenu.html`), igual que en Electron. Linux: los íconos de
//! bandeja (appindicator) no avisan dónde se hizo clic, así que usa un menú
//! nativo con las mismas opciones.

use tauri::image::Image;
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Emitter, Manager};
#[cfg(not(target_os = "linux"))]
use tauri::{WebviewUrl, WebviewWindowBuilder, WindowEvent};

use crate::system;

const POPUP_LABEL: &str = "tray-popup";
#[cfg(not(target_os = "linux"))]
const POPUP_W: f64 = 232.0;
#[cfg(not(target_os = "linux"))]
const POPUP_H: f64 = 268.0;

/// Logo según el color de acento (128×128, ver `icons/`).
pub fn accent_icon(accent: &str) -> Option<Image<'static>> {
    let bytes: &[u8] = if accent == "purple" {
        include_bytes!("../icons/logo-mark-purple.png")
    } else {
        include_bytes!("../icons/logo-mark.png")
    };
    Image::from_bytes(bytes).ok()
}

pub fn create(app: &AppHandle, accent: &str) -> tauri::Result<()> {
    let mut builder = TrayIconBuilder::with_id("main").tooltip("Hard Launcher");

    #[cfg(target_os = "linux")]
    {
        use tauri::menu::MenuBuilder;
        let menu = MenuBuilder::new(app)
            .text("open", "Abrir Hard Launcher")
            .separator()
            .text("home", "Inicio")
            .text("instances", "Instancias")
            .text("settings", "Ajustes")
            .separator()
            .text("quit", "Salir")
            .build()?;
        builder = builder
            .menu(&menu)
            .show_menu_on_left_click(true)
            .on_menu_event(|app, event| action(app, event.id().as_ref()));
    }
    #[cfg(not(target_os = "linux"))]
    {
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
        builder = builder.show_menu_on_left_click(false).on_tray_icon_event(|tray, event| {
            // Click o click derecho (al soltar) abren el popup. El doble click no hace
            // falta: ya fueron dos clicks y el segundo lo cerraría.
            if let TrayIconEvent::Click { button, button_state: MouseButtonState::Up, rect, .. } = event {
                if matches!(button, MouseButton::Left | MouseButton::Right) {
                    show_popup(tray.app_handle(), rect);
                }
            }
        });
    }

    if let Some(icon) = accent_icon(accent).or_else(|| app.default_window_icon().cloned()) {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}

/// Cambia el ícono de la bandeja (y el de la ventana) al color de acento.
pub fn apply_accent(app: &AppHandle, accent: &str) {
    let Some(icon) = accent_icon(accent) else { return };
    if let Some(tray) = app.tray_by_id("main") {
        let _: Option<&TrayIcon> = Some(&tray);
        let _ = tray.set_icon(Some(icon.clone()));
    }
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.set_icon(icon);
    }
    #[cfg(windows)]
    set_taskbar_icon(app, accent);
}

/// En Windows `set_icon` solo cambia el ícono chico (barra de título). El de la
/// barra de tareas y el de Alt+Tab es el "grande" (ICON_BIG) y Tauri no lo
/// expone, así que se fija con WM_SETICON. Sin esto quedaba el ícono rojo del
/// ejecutable aunque el tema fuera morado.
#[cfg(windows)]
fn set_taskbar_icon(app: &AppHandle, accent: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn CreateIconFromResourceEx(
            bits: *const u8,
            size: u32,
            is_icon: i32,
            version: u32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> isize;
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;

    let bytes: &[u8] = if accent == "purple" {
        include_bytes!("../icons/logo-mark-purple.png")
    } else {
        include_bytes!("../icons/logo-mark.png")
    };
    let Some(main) = app.get_webview_window("main") else { return };
    let Ok(hwnd) = main.hwnd() else { return };
    let hwnd = hwnd.0 as isize;
    // Windows (Vista+) acepta el PNG directamente como recurso de ícono.
    // SAFETY: `bytes` es 'static y válido; hwnd pertenece a esta ventana.
    unsafe {
        let big = CreateIconFromResourceEx(bytes.as_ptr(), bytes.len() as u32, 1, 0x0003_0000, 48, 48, 0);
        if big != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, big);
        }
        let small = CreateIconFromResourceEx(bytes.as_ptr(), bytes.len() as u32, 1, 0x0003_0000, 16, 16, 0);
        if small != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, small);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn show_popup(app: &AppHandle, rect: tauri::Rect) {
    use tauri::{PhysicalPosition, Position, Size};

    // Si el popup se acaba de cerrar solo porque perdió el foco, este clic es el
    // mismo que lo cerró (clic en el ícono con el popup abierto): no reabrir.
    if recently_closed() {
        return;
    }
    // Un solo popup a la vez.
    if let Some(old) = app.get_webview_window(POPUP_LABEL) {
        let _ = old.destroy();
    }
    let accent = app
        .try_state::<std::sync::Arc<crate::state::Core>>()
        .and_then(|core| crate::settings::get(&core).ok())
        .and_then(|s| s.get("accentColor").and_then(|v| v.as_str().map(str::to_owned)))
        .unwrap_or_else(|| "red".into());
    let Ok(win) = WebviewWindowBuilder::new(app, POPUP_LABEL, WebviewUrl::App("tray/trayMenu.html".into()))
        .initialization_script(format!(
            "window.__ACCENT__ = '{}';",
            if accent == "purple" { "purple" } else { "red" }
        ))
        .title("Hard Launcher")
        .inner_size(POPUP_W, POPUP_H)
        .decorations(false)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .shadow(true)
        .visible(false)
        .focused(true)
        .background_color(tauri::window::Color(0x1e, 0x1f, 0x23, 0xff))
        .build()
    else {
        return;
    };

    // Posición en píxeles físicos, pegada al ícono y dentro del área útil.
    let (px, py) = match rect.position {
        Position::Physical(p) => (p.x as f64, p.y as f64),
        Position::Logical(p) => (p.x, p.y),
    };
    let (pw, ph) = match rect.size {
        Size::Physical(s) => (s.width as f64, s.height as f64),
        Size::Logical(s) => (s.width, s.height),
    };
    let (ax, ay) = (px + pw / 2.0, py + ph / 2.0);
    let size = win.outer_size().map(|s| (s.width as f64, s.height as f64)).unwrap_or((POPUP_W, POPUP_H));
    let (x, y) = place(app, (ax, ay), (px, py + ph), py, size);
    let _ = win.set_position(Position::Physical(PhysicalPosition::new(x as i32, y as i32)));
    let _ = win.show();
    let _ = win.set_focus();

    // Cerrar al perder el foco. Windows le devuelve el foco a la barra de tareas
    // justo después del clic, y eso hacía que el popup apareciera y se ocultara al
    // instante: se ignora el blur de los primeros instantes y, pasado ese margen,
    // se comprueba que el popup realmente tenga el foco.
    let opened = std::time::Instant::now();
    let handle = app.clone();
    win.on_window_event(move |event| {
        if let WindowEvent::Focused(false) = event {
            if opened.elapsed() < GRACE {
                return;
            }
            close_by_blur(&handle);
        }
    });
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(GRACE + std::time::Duration::from_millis(100)).await;
        if let Some(w) = handle.get_webview_window(POPUP_LABEL) {
            if !w.is_focused().unwrap_or(true) {
                close_by_blur(&handle);
            }
        }
    });
}

#[cfg(not(target_os = "linux"))]
const GRACE: std::time::Duration = std::time::Duration::from_millis(600);

#[cfg(not(target_os = "linux"))]
static LAST_BLUR_CLOSE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

#[cfg(not(target_os = "linux"))]
fn close_by_blur(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(POPUP_LABEL) {
        *LAST_BLUR_CLOSE.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        let _ = w.destroy();
    }
}

#[cfg(not(target_os = "linux"))]
fn recently_closed() -> bool {
    LAST_BLUR_CLOSE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(350))
}

/// Centra el popup sobre el ícono y lo mantiene dentro del área útil del monitor:
/// debajo del ícono si está en la mitad de arriba de la pantalla, encima si no.
#[cfg(not(target_os = "linux"))]
fn place(app: &AppHandle, anchor: (f64, f64), tray_bottom: (f64, f64), tray_top: f64, size: (f64, f64)) -> (f64, f64) {
    let work = app.monitor_from_point(anchor.0, anchor.1).ok().flatten().map(|m| {
        let w = m.work_area();
        (w.position.x as f64, w.position.y as f64, w.size.width as f64, w.size.height as f64)
    });
    let (wx, wy, ww, wh) = work.unwrap_or((0.0, 0.0, f64::MAX / 4.0, f64::MAX / 4.0));
    place_in((wx, wy, ww, wh), anchor, tray_bottom.1, tray_top, size)
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn place_in(work: (f64, f64, f64, f64), anchor: (f64, f64), tray_bottom: f64, tray_top: f64, size: (f64, f64)) -> (f64, f64) {
    let (wx, wy, ww, wh) = work;
    let gap = 10.0;
    let margin = 8.0;
    let x = (anchor.0 - size.0 / 2.0).clamp(wx + margin, (wx + ww - size.0 - margin).max(wx + margin));
    let on_top_half = anchor.1 < wy + wh / 2.0;
    let y = if on_top_half { tray_bottom + gap } else { tray_top - size.1 - gap };
    let y = y.clamp(wy + margin, (wy + wh - size.1 - margin).max(wy + margin));
    (x, y)
}

/// Acciones del menú/popup (mismas rutas/eventos que 'trayMenu:action' de Electron).
pub fn action(app: &AppHandle, id: &str) {
    if let Some(w) = app.get_webview_window(POPUP_LABEL) {
        let _ = w.destroy();
    }
    match id {
        "quit" => {
            if let Some(tray) = app.tray_by_id("main") {
                let _ = tray.set_visible(false);
            }
            system::quit(app)
        }
        "open" => show_main(app),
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

pub fn dismiss(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(POPUP_LABEL) {
        let _ = w.destroy();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_placement() {
        let work = (0.0, 0.0, 1920.0, 1040.0);
        // Bandeja abajo a la derecha (Windows): el popup queda arriba del ícono.
        let (x, y) = place_in(work, (1900.0, 1060.0), 1080.0, 1040.0, (220.0, 196.0));
        assert_eq!(x, 1692.0);
        assert_eq!(y, 1040.0 - 196.0 - 10.0);
        // Barra arriba (macOS): queda debajo.
        let (_, y) = place_in(work, (900.0, 12.0), 24.0, 0.0, (220.0, 196.0));
        assert_eq!(y, 34.0);
        // Nunca se sale por la izquierda.
        let (x, _) = place_in(work, (5.0, 12.0), 24.0, 0.0, (220.0, 196.0));
        assert_eq!(x, 8.0);
    }
}
