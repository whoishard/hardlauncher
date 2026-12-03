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
use tauri_plugin_opener::OpenerExt;

use crate::state::{Core, Emit};
use crate::{accounts, archive, content, faces, files, launchers, worlds, instances, launcher, loaders, msauth, msauth_window, settings, system, versions};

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

/// Corre trabajo de disco en un hilo aparte para no frenar el resto de la app.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

fn dir_args(args: &[Value]) -> Vec<std::path::PathBuf> {
    args.first()
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(std::path::PathBuf::from).collect())
        .unwrap_or_default()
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

/// Abre un archivo o carpeta con el programa del sistema. Como `shell.openPath`
/// de Electron, devuelve "" si salió bien o el texto del error.
fn open_path(app: &AppHandle, path: &std::path::Path) -> Result<Value, String> {
    Ok(match app.opener().open_path(path.to_string_lossy(), None::<&str>) {
        Ok(()) => Value::String(String::new()),
        Err(e) => Value::String(e.to_string()),
    })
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
            let updated = settings::update(&core(app), &partial)?;
            crate::desktop::after_settings_update(app, &partial);
            to_value(updated)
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

        // ---------- Mundos ----------
        "instances:listWorlds" => {
            let (core, id) = (core(app), str_arg(args, 0)?.to_string());
            blocking(move || worlds::list_worlds(&core, &id)).await
        }
        "instances:importWorld" => {
            let (core, id, src) = (core(app), str_arg(args, 0)?.to_string(), str_arg(args, 1)?.to_string());
            blocking(move || worlds::import_world(&core, &id, &src)).await
        }
        "instances:duplicateWorld" => {
            let (core, id, w) = (core(app), str_arg(args, 0)?.to_string(), str_arg(args, 1)?.to_string());
            blocking(move || worlds::duplicate_world(&core, &id, &w)).await
        }
        "instances:renameWorld" => {
            let (core, id, w) = (core(app), str_arg(args, 0)?.to_string(), str_arg(args, 1)?.to_string());
            let name = args.get(2).and_then(Value::as_str).unwrap_or("").to_string();
            blocking(move || worlds::rename_world(&core, &id, &w, &name)).await
        }
        "instances:updateWorldSettings" => {
            let (core, id, w) = (core(app), str_arg(args, 0)?.to_string(), str_arg(args, 1)?.to_string());
            let changes = args.get(2).cloned().unwrap_or(Value::Null);
            blocking(move || worlds::update_world_settings(&core, &id, &w, &changes)).await
        }
        "instances:deleteWorld" => {
            let (core, id, w) = (core(app), str_arg(args, 0)?.to_string(), str_arg(args, 1)?.to_string());
            blocking(move || worlds::delete_world(&core, &id, &w).map(Value::Bool)).await
        }
        "instances:openWorldFolder" => {
            let path = worlds::world_path(&core(app), str_arg(args, 0)?, str_arg(args, 1)?)?;
            open_path(app, &path)
        }
        "instances:exportWorldForServer" => {
            let (core, id, w) = (core(app), str_arg(args, 0)?.to_string(), str_arg(args, 1)?.to_string());
            worlds::world_path(&core, &id, &w)?; // valida antes de abrir el diálogo
            let world_name = opt_str_arg(args, 2).unwrap_or("mundo").replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_");
            let dialog = app.dialog().clone();
            let picked = tauri::async_runtime::spawn_blocking(move || {
                dialog
                    .file()
                    .set_title("Exportar mundo para servidor")
                    .set_file_name(format!("{world_name}-server.zip"))
                    .add_filter("Archivo ZIP", &["zip"])
                    .blocking_save_file()
            })
            .await
            .map_err(|e| e.to_string())?;
            let Some(dest) = picked.and_then(|p| p.into_path().ok()) else { return Ok(Value::Null) };
            blocking(move || worlds::export_for_server(&core, &id, &w, &dest)).await
        }

        // ---------- Importar desde otros launchers ----------
        "instances:detectLaunchers" => tauri::async_runtime::spawn_blocking(launchers::detect_installed).await.map_err(|e| e.to_string()),
        "instances:pickLauncherFolder" => {
            let dialog = app.dialog().clone();
            let picked = tauri::async_runtime::spawn_blocking(move || {
                dialog.file().set_title("Selecciona la carpeta del launcher a importar").blocking_pick_folder()
            })
            .await
            .map_err(|e| e.to_string())?;
            Ok(picked.and_then(|p| p.into_path().ok()).map(|p| Value::String(p.to_string_lossy().into_owned())).unwrap_or(Value::Null))
        }
        "instances:scanLauncherFolder" => {
            let root = std::path::PathBuf::from(str_arg(args, 0)?);
            let found = tauri::async_runtime::spawn_blocking(move || launchers::scan_launcher_path(&root)).await.map_err(|e| e.to_string())??;
            Ok(Value::Array(found))
        }
        "instances:importSelected" => {
            let progress = Core::progress_from(&emitter(app), "instances:importProgress");
            Ok(Value::Array(launchers::import_selected(&core(app), dir_args(args), progress, false).await?))
        }
        "instances:startImportSelected" => {
            let core = core(app);
            let dirs = dir_args(args);
            let title = opt_str_arg(args, 1).map(str::to_owned).unwrap_or_else(|| {
                format!("{} instancia{}", dirs.len(), if dirs.len() == 1 { "" } else { "s" })
            });
            let c = core.clone();
            Ok(core.jobs.start(emitter(app), "launchers", &title, move |report| async move {
                launchers::import_selected(&c, dirs, report, false).await
            }))
        }

        // ---------- Archivos, capturas y utilidades de instancias ----------
        "instances:duplicate" => files::duplicate_instance(&core(app), str_arg(args, 0)?),
        "instances:getSize" => Ok(json!(files::instance_size(&core(app), str_arg(args, 0)?).await?)),
        "instances:openFolder" => {
            let instance = instances::require(&core(app), str_arg(args, 0)?)?;
            open_path(app, &files::instance_dir(&instance))
        }
        "instances:listFiles" => files::list_files(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or("")),
        "instances:createFolder" => files::create_folder(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""), args.get(2).and_then(Value::as_str).unwrap_or("")),
        "instances:renamePath" => files::rename_path(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""), args.get(2).and_then(Value::as_str).unwrap_or("")),
        "instances:deletePaths" => {
            let rels = args.get(1).and_then(Value::as_array).cloned().unwrap_or_default();
            Ok(Value::Bool(files::delete_paths(&core(app), str_arg(args, 0)?, &rels)?))
        }
        "instances:revealPath" => {
            let path = files::existing_path(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""))?;
            app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string())?;
            Ok(Value::Bool(true))
        }
        "instances:openPath" => {
            let path = files::existing_path(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""))?;
            open_path(app, &path)
        }
        "instances:readTextFile" => Ok(Value::String(files::read_text(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""))?)),
        "instances:writeTextFile" => Ok(Value::Bool(files::write_text(
            &core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""), args.get(2).and_then(Value::as_str).unwrap_or(""),
        )?)),
        "instances:importFiles" => {
            let target = files::import_target(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""))?;
            let picked = pick_files(app, "Selecciona archivos para agregar", vec![], Some(target), true).await?;
            if picked.is_empty() {
                return Ok(json!([]));
            }
            Ok(json!(files::import_files(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""), &picked, false)?))
        }
        "instances:importFilesFromPaths" => {
            let paths: Vec<std::path::PathBuf> = args
                .get(2)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(std::path::PathBuf::from).collect())
                .unwrap_or_default();
            Ok(json!(files::import_files(&core(app), str_arg(args, 0)?, opt_str_arg(args, 1).unwrap_or(""), &paths, true)?))
        }
        "instances:listScreenshots" => files::list_screenshots(&core(app), str_arg(args, 0)?),
        "instances:deleteScreenshot" => Ok(Value::Bool(files::delete_screenshot(&core(app), str_arg(args, 0)?, str_arg(args, 1)?)?)),
        "instances:showScreenshotInFolder" => {
            let path = files::screenshot_path(&core(app), str_arg(args, 0)?, str_arg(args, 1)?)?;
            if !path.exists() {
                return Err("La captura ya no existe.".into());
            }
            app.opener().reveal_item_in_dir(path).map_err(|e| e.to_string())?;
            Ok(Value::Bool(true))
        }
        "instances:readImageAsDataUrl" => Ok(Value::String(files::read_image_data_url(&core(app), str_arg(args, 0)?, str_arg(args, 1)?)?)),
        "storage:info" => files::storage_info(&core(app)).await,
        "storage:openFolder" => {
            let folder = std::path::PathBuf::from(str_arg(args, 0)?);
            std::fs::create_dir_all(&folder).map_err(|e| format!("No se pudo crear {}: {e}", folder.display()))?;
            open_path(app, &folder)
        }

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
        // ---------- Popup de la bandeja ----------
        "trayMenu:action" => {
            crate::tray::action(app, str_arg(args, 0)?);
            Ok(Value::Null)
        }
        "trayMenu:dismiss" => {
            crate::tray::dismiss(app);
            Ok(Value::Null)
        }

        // ---------- Servidores recomendados, presencia, actualizaciones, modo seguro ----------
        "recommendedServers:list" => Ok(crate::servers::list()),
        "recommendedServers:ping" => {
            let host = str_arg(args, 0)?;
            let port = args.get(1).and_then(Value::as_u64).map(|p| p as u16).unwrap_or(crate::serverping::DEFAULT_PORT);
            Ok(crate::serverping::ping_server(host, port, crate::serverping::DEFAULT_TIMEOUT).await)
        }
        "recommendedServers:addToAllInstances" => {
            let server = crate::servers::find(str_arg(args, 0)?).ok_or("Servidor no encontrado.")?;
            let c = core(app);
            blocking(move || crate::servers::add_to_all_instances(&c, &server)).await
        }
        "onlinePlayers:get" => Ok(json!(core(app).presence.count())),
        "onlinePlayers:getPing" => Ok(core(app).presence.ping().map_or(Value::Null, |p| json!(p))),
        "updater:check" => {
            if cfg!(debug_assertions) {
                emitter(app)("updater:event", json!({ "status": "not-available" }));
            } else {
                crate::updater::check(app, &core(app), &emitter(app)).await;
            }
            Ok(Value::Null)
        }
        "updater:install" => {
            if !cfg!(debug_assertions) {
                crate::updater::install(app, &emitter(app)).await?;
            }
            Ok(Value::Null)
        }
        "app:getSafeMode" => Ok(json!(crate::session::safe_mode(&core(app).dirs.config))),
        "app:setSafeMode" => {
            let v = args.first().and_then(Value::as_bool).unwrap_or(false);
            Ok(json!(crate::session::set_safe_mode(&core(app).dirs.config, v)))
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

    // Rich Presence: arranca con la instancia (y el server, si ya se sabe).
    let discord = app.state::<Arc<crate::discord::Discord>>().inner().clone();
    discord.playing(
        instance["name"].as_str().unwrap_or_default(),
        instance["mcVersion"].as_str().unwrap_or_default(),
        Some(&account),
    );
    if let Some(d) = direct.as_ref().filter(|d| d["host"].as_str().is_some_and(|h| !h.is_empty())) {
        let port = d["port"].as_u64().filter(|p| *p != 0).unwrap_or(25565) as u16;
        discord.server(d["host"].as_str().unwrap_or_default(), port, d["name"].as_str());
    }
    // Las líneas del log delatan cuándo el jugador entra o sale de un server.
    let base_emit = emitter(app);
    let log_discord = discord.clone();
    let emit: Emit = Arc::new(move |event, payload| {
        if event == "game:log" {
            if let Some(line) = payload.as_str() {
                match crate::discord::parse_log_line(line) {
                    Some(crate::discord::LogEvent::Connect(host, port)) => {
                        let known = crate::servers::list()
                            .as_array()
                            .and_then(|l| l.iter().find(|s| s["host"] == host.as_str()).cloned());
                        log_discord.server(&host, port, known.as_ref().and_then(|s| s["name"].as_str()));
                    }
                    Some(crate::discord::LogEvent::Disconnect) => log_discord.clear_server(),
                    None => {}
                }
            }
        }
        base_emit(event, payload);
    });

    let exit_app = app.clone();
    let hooks = launcher::Hooks {
        emit,
        on_exit: Arc::new(move |_code| {
            discord.idle();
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
