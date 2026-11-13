//! Despachador de canales IPC.
//!
//! El renderer llama a `window.hardLauncher.<area>.<fn>(...)`; el puente
//! (src/renderer/tauriBridge.js) convierte eso en `invoke('ipc', { channel, args })`
//! con exactamente los mismos nombres de canal que usaba Electron
//! (`'instances:list'`, `'game:launch'`, ...). Para migrar un canal basta con
//! agregar su brazo al `match` de `dispatch`.
//!
//! Para ver qué falta: `node scripts/ipc-coverage.mjs`.

use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewWindow};

use crate::system;

#[tauri::command]
pub async fn ipc(app: AppHandle, channel: String, args: Vec<Value>) -> Result<Value, String> {
    dispatch(&app, &channel, &args)
}

fn dispatch(app: &AppHandle, channel: &str, args: &[Value]) -> Result<Value, String> {
    match channel {
        // ---------- Ventana ----------
        "window:minimize" => {
            main_window(app)?.minimize().map_err(err)?;
            Ok(Value::Null)
        }
        "window:toggleMaximize" => {
            let main = main_window(app)?;
            if main.is_maximized().map_err(err)? {
                main.unmaximize().map_err(err)?;
            } else {
                main.maximize().map_err(err)?;
            }
            Ok(Value::Null)
        }
        // Cierra con la cruz propia → termina en la bandeja (ver windows.rs).
        "window:close" => {
            main_window(app)?.close().map_err(err)?;
            Ok(Value::Null)
        }
        "window:isMaximized" => Ok(Value::Bool(main_window(app)?.is_maximized().map_err(err)?)),

        // ---------- App / sistema ----------
        "app:quit" => {
            system::quit(app);
            Ok(Value::Null)
        }
        "system:getVersion" => Ok(Value::String(system::version(app))),
        "system:getTotalMemoryMB" => Ok(Value::from(system::total_memory_mb()?)),
        "system:openExternal" => {
            let url = args.first().and_then(Value::as_str).unwrap_or_default();
            Ok(Value::Bool(system::open_external(app, url)))
        }

        // ---------- Todo lo demás: todavía en Electron ----------
        _ => Err(format!("Canal IPC aún no migrado a Rust: {channel}")),
    }
}

fn main_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window("main")
        .ok_or_else(|| "La ventana principal no existe".to_string())
}

fn err(e: tauri::Error) -> String {
    e.to_string()
}
