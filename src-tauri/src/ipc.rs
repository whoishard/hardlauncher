//! Despachador de canales IPC.
//!
//! El renderer llama a `window.hardLauncher.<area>.<fn>(...)`; el puente
//! (src/renderer/tauriBridge.js) convierte eso en `invoke('ipc', { channel, args })`
//! con exactamente los mismos nombres de canal que usaba Electron
//! (`'instances:list'`, `'game:launch'`, ...). Para migrar un canal basta con
//! agregar su brazo al `match` de `dispatch`.
//!
//! Para ver qué falta: `node scripts/ipc-coverage.mjs`.

use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::state::{Core, Emit};
use crate::{accounts, faces, instances, launcher, loaders, msauth, msauth_window, settings, system, versions};

#[tauri::command]
pub async fn ipc(app: AppHandle, channel: String, args: Vec<Value>) -> Result<Value, String> {
    dispatch(&app, &channel, &args).await
}

fn core(app: &AppHandle) -> Arc<Core> {
    app.state::<Arc<Core>>().inner().clone()
}

/// Emisor de eventos hacia el renderer (mismo nombre que usaba `webContents.send`).
pub fn emitter(app: &AppHandle) -> Emit {
    let app = app.clone();
    Arc::new(move |event, payload| {
        let _ = app.emit(event, payload);
    })
}

fn str_arg(args: &[Value], i: usize) -> Result<&str, String> {
    args.get(i).and_then(Value::as_str).ok_or_else(|| format!("Falta el argumento {} (texto).", i + 1))
}

fn to_value<T: serde::Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

async fn dispatch(app: &AppHandle, channel: &str, args: &[Value]) -> Result<Value, String> {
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

        // ---------- Ajustes ----------
        "settings:get" => to_value(settings::get(&core(app))?),
        "settings:update" => {
            let partial = args.first().cloned().unwrap_or(Value::Null);
            to_value(settings::update(&core(app), &partial)?)
        }
        "settings:pickJavaExecutable" => {
            let dialog = app.dialog().clone();
            let picked = tauri::async_runtime::spawn_blocking(move || {
                dialog
                    .file()
                    .set_title("Selecciona el ejecutable de Java (java o javaw)")
                    .blocking_pick_file()
            })
            .await
            .map_err(|e| e.to_string())?;
            Ok(picked
                .and_then(|p| p.into_path().ok())
                .map(|p| Value::String(p.to_string_lossy().into_owned()))
                .unwrap_or(Value::Null))
        }

        // ---------- Instancias ----------
        "instances:list" => Ok(Value::Array(instances::list(&core(app))?)),
        "instances:create" => instances::create(&core(app), args.first().unwrap_or(&Value::Null)),
        "instances:update" => instances::update(&core(app), str_arg(args, 0)?, args.get(1).unwrap_or(&Value::Null)),
        "instances:delete" => Ok(Value::Bool(instances::delete(&core(app), str_arg(args, 0)?)?)),
        "instances:reorder" => {
            let ids = args.first().and_then(Value::as_array).cloned().unwrap_or_default();
            Ok(Value::Array(instances::reorder(&core(app), &ids)?))
        }
        "instances:repair" => {
            let core = core(app);
            let instance = instances::require(&core, str_arg(args, 0)?)?;
            launcher::repair_instance(&core, instance, emitter(app)).await?;
            Ok(Value::Bool(true))
        }

        // ---------- Versiones y loaders ----------
        "versions:list" => versions::get_version_manifest(&core(app)).await,
        "loaders:list" => loaders::list_loader_versions(&core(app), str_arg(args, 0)?, str_arg(args, 1)?).await,

        // ---------- Cuentas ----------
        "auth:listAccounts" => Ok(Value::Array(accounts::list(&core(app))?)),
        "auth:getActive" => Ok(accounts::active(&core(app))?.unwrap_or(Value::Null)),
        "auth:setActive" => Ok(accounts::set_active(&core(app), str_arg(args, 0)?)?.unwrap_or(Value::Null)),
        "auth:removeAccount" => Ok(Value::Bool(accounts::remove(&core(app), str_arg(args, 0)?)?)),
        "auth:createOffline" => {
            let skin = args.get(1).and_then(Value::as_str);
            accounts::create_offline(&core(app), str_arg(args, 0)?, skin)
        }
        "auth:updateSkin" => {
            accounts::update_skin(&core(app), str_arg(args, 0)?, args.get(1).and_then(Value::as_str))
        }
        "auth:loginMicrosoft" => {
            let core = core(app);
            let code = msauth_window::get_code(app, &core).await?;
            let account = msauth::login_with_code(&core, &code).await?;
            accounts::save(&core, &account)?;
            let _ = app.emit("auth:accountsChanged", Value::Null);
            Ok(account)
        }
        "auth:pickSkinFile" => {
            let dialog = app.dialog().clone();
            let picked = tauri::async_runtime::spawn_blocking(move || {
                dialog
                    .file()
                    .set_title("Selecciona tu skin de Minecraft (PNG)")
                    .add_filter("Skin de Minecraft", &["png"])
                    .blocking_pick_file()
            })
            .await
            .map_err(|e| e.to_string())?;
            let Some(path) = picked.and_then(|p| p.into_path().ok()) else { return Ok(Value::Null) };
            let bytes = tokio::fs::read(&path).await.map_err(|e| format!("No se pudo leer la skin: {e}"))?;
            Ok(Value::String(format!(
                "data:image/png;base64,{}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes)
            )))
        }
        "auth:getFace" => {
            let remote = args.get(1).and_then(Value::as_str).unwrap_or_default();
            faces::get_face(&core(app), args.first().and_then(Value::as_str).unwrap_or_default(), remote, &emitter(app))
        }

        // ---------- Juego ----------
        "game:launch" => game_launch(app, args).await,
        "game:stop" => Ok(Value::Bool(launcher::stop_instance(&core(app), str_arg(args, 0)?).await)),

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

async fn game_launch(app: &AppHandle, args: &[Value]) -> Result<Value, String> {
    let core = core(app);
    let instance_id = str_arg(args, 0)?;
    let instance = instances::require(&core, instance_id)?;
    let mut account = accounts::active(&core)?
        .ok_or_else(|| "No hay ninguna cuenta activa seleccionada.".to_string())?;
    instances::update(&core, instance_id, &json!({ "lastPlayed": now_ms() }))?;

    // Se renueva ANTES de lanzar si falta poco para que venza: un token vencido
    // hace que el juego abra pero no pueda entrar a servidores.
    if msauth::needs_refresh(&account) {
        account = msauth::refresh(&core, &account).await?;
        accounts::save(&core, &account)?;
        let _ = app.emit("auth:accountsChanged", Value::Null);
    }

    let direct = args.get(1).filter(|v| v.is_object()).cloned();
    let quick = args.get(2).and_then(Value::as_str).map(str::to_owned);
    let settings = settings::get(&core)?;
    let keep_open = settings.get("keepLauncherOpenWhilePlaying").and_then(Value::as_bool).unwrap_or(true);

    let exit_app = app.clone();
    let hooks = launcher::Hooks {
        emit: emitter(app),
        on_exit: Arc::new(move |_code| {
            let Some(main) = exit_app.get_webview_window("main") else { return };
            if !keep_open && (!main.is_visible().unwrap_or(true) || main.is_minimized().unwrap_or(false)) {
                let _ = main.unminimize();
                let _ = main.show();
            }
            if main.is_visible().unwrap_or(false) {
                let _ = main.set_focus();
            }
        }),
    };
    let result = launcher::launch(&core, instance, account, hooks, direct, quick).await?;
    if !keep_open {
        if let Some(main) = app.get_webview_window("main") {
            let _ = main.hide();
        }
    }
    Ok(result)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
