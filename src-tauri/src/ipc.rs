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
use crate::{accounts, archive, content, faces, instances, launcher, loaders, msauth, msauth_window, settings, system, versions};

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

/// Diálogo de archivos (bloqueante, en un hilo aparte).
async fn pick_files(
    app: &AppHandle,
    title: &str,
    filters: Vec<(&'static str, Vec<&'static str>)>,
    start_dir: Option<std::path::PathBuf>,
    multiple: bool,
) -> Result<Vec<std::path::PathBuf>, String> {
    let dialog = app.dialog().clone();
    let title = title.to_string();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut builder = dialog.file().set_title(title);
        for (name, exts) in &filters {
            builder = builder.add_filter(*name, exts);
        }
        if let Some(dir) = start_dir {
            builder = builder.set_directory(dir);
        }
        if multiple {
            builder.blocking_pick_files().unwrap_or_default()
        } else {
            builder.blocking_pick_file().into_iter().collect()
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(picked.into_iter().filter_map(|p| p.into_path().ok()).collect())
}

const ARCHIVE_FILTERS: [(&str, &[&str]); 1] = [("Instancias y modpacks (.zip, .mrpack, .hlpack)", &["zip", "mrpack", "hlpack"])];

fn archive_filters() -> Vec<(&'static str, Vec<&'static str>)> {
    ARCHIVE_FILTERS.iter().map(|(n, e)| (*n, e.to_vec())).collect()
}

fn opt_str_arg(args: &[Value], i: usize) -> Option<&str> {
    args.get(i).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn archive_title(path: &std::path::Path) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = name.to_lowercase();
    for ext in [".zip", ".mrpack", ".hlpack"] {
        if lower.ends_with(ext) {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name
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

        // ---------- Modrinth y contenido de instancias ----------
        "modrinth:search" => core(app).modrinth.search(args.first().unwrap_or(&Value::Null)).await,
        "modrinth:project" => core(app).modrinth.get_project(str_arg(args, 0)?, false).await,
        "modrinth:versions" => {
            let p = args.get(1).unwrap_or(&Value::Null);
            let versions = core(app)
                .modrinth
                .get_project_versions(str_arg(args, 0)?, p["mcVersion"].as_str(), p["loader"].as_str(), p["priority"] == true)
                .await?;
            Ok(Value::Array(versions))
        }
        "modrinth:categories" => core(app).modrinth.tag("category").await,
        "modrinth:loaders" => core(app).modrinth.tag("loader").await,
        "modrinth:gameVersions" => core(app).modrinth.tag("game_version").await,
        "modrinth:installMod" => {
            let progress = Core::progress_from(&emitter(app), "modrinth:installProgress");
            let version = args.get(1).cloned().unwrap_or(Value::Null);
            let entry = content::install_project_version(core(app), str_arg(args, 0)?.to_string(), version, progress, Default::default(), None).await?;
            Ok(entry.unwrap_or(Value::Null))
        }
        "modrinth:toggleContent" => Ok(Value::Bool(content::toggle_content(
            &core(app), str_arg(args, 0)?, str_arg(args, 1)?, args.get(2).and_then(Value::as_bool).unwrap_or(false),
        )?)),
        "modrinth:removeContent" => Ok(Value::Bool(content::remove_content(&core(app), str_arg(args, 0)?, str_arg(args, 1)?)?)),
        "modrinth:refreshContentMeta" => content::refresh_content_meta(&core(app), str_arg(args, 0)?).await,
        "modrinth:updateContent" => {
            let progress = Core::progress_from(&emitter(app), "modrinth:installProgress");
            Ok(content::update_content_item(&core(app), str_arg(args, 0)?, str_arg(args, 1)?, progress).await?.unwrap_or(Value::Null))
        }
        "modrinth:changeContentVersion" => {
            let progress = Core::progress_from(&emitter(app), "modrinth:installProgress");
            Ok(content::change_content_version(&core(app), str_arg(args, 0)?, str_arg(args, 1)?, str_arg(args, 2)?, progress).await?.unwrap_or(Value::Null))
        }
        "modrinth:updateAllContent" => {
            let progress = Core::progress_from(&emitter(app), "modrinth:installProgress");
            content::update_all_content(&core(app), str_arg(args, 0)?, progress).await
        }
        "modrinth:toggleContentFreeze" => content::toggle_content_freeze(
            &core(app), str_arg(args, 0)?, str_arg(args, 1)?, args.get(2).and_then(Value::as_bool).unwrap_or(false),
        ),
        "modrinth:installModpack" => {
            let progress = Core::progress_from(&emitter(app), "modrinth:installProgress");
            let list = archive::import_archive(&core(app), std::path::Path::new(str_arg(args, 0)?), opt_str_arg(args, 1), progress).await?;
            Ok(list.into_iter().next().unwrap_or(Value::Null))
        }
        "modrinth:installModpackFromVersion" => {
            let progress = Core::progress_from(&emitter(app), "modrinth:installProgress");
            archive::install_modpack_from_version(&core(app), args.first().unwrap_or(&Value::Null), opt_str_arg(args, 1), progress).await
        }
        "modrinth:pickMrpackFile" => {
            let filters = vec![("Modpacks (.mrpack, .zip)", vec!["mrpack", "zip"])];
            let picked = pick_files(app, "Selecciona un modpack (.mrpack o .zip)", filters, None, false).await?;
            Ok(picked.first().map(|p| Value::String(p.to_string_lossy().into_owned())).unwrap_or(Value::Null))
        }
        "modrinth:startInstallModpack" => {
            let core = core(app);
            let path = std::path::PathBuf::from(str_arg(args, 0)?);
            let name = opt_str_arg(args, 1).map(str::to_owned);
            let title = name.clone().unwrap_or_else(|| archive_title(&path));
            let c = core.clone();
            Ok(core.jobs.start(emitter(app), "archive", &title, move |report| async move {
                archive::import_archive(&c, &path, name.as_deref(), report).await
            }))
        }
        "modrinth:startInstallModpackFromVersion" => {
            let core = core(app);
            let version = args.first().cloned().unwrap_or(Value::Null);
            let name = opt_str_arg(args, 1).map(str::to_owned);
            let title = name.clone().or_else(|| version["name"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)).unwrap_or_else(|| "Modpack".into());
            let c = core.clone();
            Ok(core.jobs.start(emitter(app), "modpack", &title, move |report| async move {
                archive::install_modpack_from_version(&c, &version, name.as_deref(), report).await.map(|i| vec![i])
            }))
        }
        "instances:get" => content::scan_instance_content(&core(app), str_arg(args, 0)?),
        "instances:addLocalFiles" => {
            let core = core(app);
            let id = str_arg(args, 0)?;
            let kind = opt_str_arg(args, 1);
            let instance = instances::require(&core, id)?;
            let dir = std::path::PathBuf::from(instance["dir"].as_str().unwrap_or_default()).join(content::folder_for_type(kind.unwrap_or("mod")));
            std::fs::create_dir_all(&dir).map_err(|e| format!("No se pudo crear {}: {e}", dir.display()))?;
            let filters = vec![("Mods y Resource Packs", vec!["jar", "zip"])];
            let picked = pick_files(app, "Selecciona mods o resource packs para agregar", filters, Some(dir), true).await?;
            let mut added = Vec::new();
            for file in picked {
                added.push(content::add_local_file(&core, id, &file, kind)?);
            }
            Ok(Value::Array(added))
        }
        "instances:checkVersionUpdate" => content::check_version_update_plan(&core(app), str_arg(args, 0)?, args.get(1).unwrap_or(&Value::Null)).await,
        "instances:applyVersionUpdate" => {
            let progress = Core::progress_from(&emitter(app), "instances:versionUpdateProgress");
            content::update_instance_version(&core(app), str_arg(args, 0)?, args.get(1).unwrap_or(&Value::Null), args.get(2).and_then(Value::as_str).unwrap_or(""), progress).await
        }
        "instances:importPackage" => {
            let picked = pick_files(app, "Importar instancia o modpack", archive_filters(), None, false).await?;
            let Some(path) = picked.first() else { return Ok(Value::Null) };
            let progress = Core::progress_from(&emitter(app), "modrinth:installProgress");
            Ok(Value::Array(archive::import_archive(&core(app), path, None, progress).await?))
        }
        "instances:startImportPackage" => {
            let picked = pick_files(app, "Importar instancia o modpack", archive_filters(), None, false).await?;
            let Some(path) = picked.into_iter().next() else { return Ok(Value::Null) };
            let core = core(app);
            let title = archive_title(&path);
            let c = core.clone();
            Ok(core.jobs.start(emitter(app), "archive", &title, move |report| async move {
                archive::import_archive(&c, &path, None, report).await
            }))
        }
        "jobs:list" => Ok(core(app).jobs.list()),
        "jobs:dismiss" => {
            core(app).jobs.dismiss(str_arg(args, 0)?);
            Ok(Value::Bool(true))
        }
        "jobs:clearFinished" => {
            core(app).jobs.clear_finished();
            Ok(Value::Bool(true))
        }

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
