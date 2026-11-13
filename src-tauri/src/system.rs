//! Canales `system:*` y `app:quit`.

use std::sync::atomic::Ordering;

use sysinfo::System;
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::AppState;

/// Salida real del launcher, sin pasar por el "minimizar a la bandeja".
pub fn quit(app: &AppHandle) {
    app.state::<AppState>().quitting.store(true, Ordering::SeqCst);
    app.exit(0);
}

/// `os.totalmem() / (1024 * 1024)` de Electron.
/// En sysinfo 0.40 `System::new()` devuelve `Result`, así que el error sube al
/// renderer en vez de inventar un número (el slider de RAM depende de este valor).
pub fn total_memory_mb() -> Result<u64, String> {
    let mut sys = System::new().map_err(|e| format!("No se pudo leer la RAM del sistema: {e}"))?;
    sys.refresh_memory();
    Ok(sys.total_memory() / (1024 * 1024))
}

pub fn version(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Igual que el handler de Electron: solo http(s), y devuelve `false` (no un
/// error) si la URL no es válida o el sistema no pudo abrirla.
pub fn open_external(app: &AppHandle, url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    match app.opener().open_url(url, None::<&str>) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("[system:openExternal] No se pudo abrir el enlace {url}: {err}");
            false
        }
    }
}
