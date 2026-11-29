//! Modpacks y paquetes importables (port de installModpack/installModpackFromVersion
//! de modInstaller.js y de src/core/archiveImporter.js).
//!
//! Formatos: .mrpack de Modrinth, .zip de CurseForge (manifest.json) y .hlpack
//! de Hard Launcher. Las instancias exportadas por otros launchers (Prism,
//! MultiMC...) dependen del importador de launchers (paso 5).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::content;
use crate::download::{download_file, run_queue, Progress};
use crate::instances;
use crate::state::{lock, Core};
use crate::ziputil::{self, Entry};

fn join_err(e: tauri::Error) -> String {
    e.to_string()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(join_err)?
}

fn parse_json(text: &str, what: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("{what} está dañado o corrupto: {e}"))
}

fn tagged_download(progress: &Progress, project: String) -> Progress {
    let progress = progress.clone();
    Arc::new(move |p| {
        let mut out = json!({ "stage": "progress", "project": project });
        if let (Some(o), Some(extra)) = (out.as_object_mut(), p.as_object()) {
            o.extend(extra.clone());
        }
        progress(out)
    })
}

/// Cada 25 archivos (y al final) avisa `{stage:'extracting', file:'n/total'}`.
fn extraction_progress(progress: &Progress, project: String) -> Arc<dyn Fn(usize, usize) + Send + Sync> {
    let progress = progress.clone();
    Arc::new(move |done, total| {
        if done % 25 == 0 || done == total {
            progress(json!({ "stage": "extracting", "project": project, "file": format!("{done}/{total}") }));
        }
    })
}

fn opt(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

pub async fn install_modpack(
    core: &Arc<Core>,
    mrpack: &Path,
    instance_name: Option<&str>,
    progress: Progress,
    icon: Option<&str>,
) -> Result<Value, String> {
    let path = mrpack.to_path_buf();
    let (index, base_prefix) = blocking(move || {
        let entries = ziputil::entries(&path)?;
        let is_index = |e: &Entry, strict: bool| {
            let lower = e.name.to_lowercase();
            if strict {
                lower == "modrinth.index.json"
            } else {
                lower.ends_with("/modrinth.index.json") && lower.matches('/').count() == 1
            }
        };
        let found = entries
            .iter()
            .find(|e| is_index(e, true))
            .or_else(|| entries.iter().find(|e| is_index(e, false)))
            .ok_or("El archivo no contiene un modrinth.index.json válido.")?;
        let prefix = found.name[..found.name.len() - "modrinth.index.json".len()].to_string();
        let index = parse_json(&ziputil::read_text(&path, &found.name)?, "El modrinth.index.json")?;
        Ok((index, prefix))
    })
    .await?;

    let deps = index["dependencies"].as_object().cloned().unwrap_or_default();
    let mc_version = deps.get("minecraft").cloned().ok_or("El modpack no indica la versión de Minecraft.")?;
    let loader = deps.keys().find(|k| *k != "minecraft").cloned().unwrap_or_else(|| "vanilla".into());
    let loader_version = deps.get(&loader).cloned().unwrap_or(Value::Null);

    let instance = instances::create(
        core,
        &json!({
            "name": instance_name.filter(|n| !n.is_empty()).or_else(|| opt(&index["name"])),
            "icon": icon,
            "modpackIcon": icon,
            "mcVersion": mc_version,
            "loader": if loader == "fabric-loader" { "fabric" } else { loader.as_str() },
            "loaderVersion": loader_version,
        }),
    )?;
    let name = instance["name"].as_str().unwrap_or_default().to_string();
    let dir = PathBuf::from(instance["dir"].as_str().unwrap_or_default());
    progress(json!({ "stage": "instance-created", "instance": instance, "project": name }));

    let files = index["files"].as_array().cloned().unwrap_or_default();
    let progress_for = progress.clone();
    let report = progress.clone();
    let name_for = name.clone();
    run_queue(
        files.clone(),
        8,
        |file: Value| {
            let (core, dir, progress, name) = (core.clone(), dir.clone(), progress_for.clone(), name.clone());
            async move {
                let rel = file["path"].as_str().ok_or("Un archivo del modpack no tiene ruta.")?;
                let dest = ziputil::safe_dest(&dir, rel).ok_or_else(|| format!("Ruta no permitida en el modpack: {rel}"))?;
                let url = file["downloads"][0].as_str().ok_or_else(|| format!("{rel} no tiene enlace de descarga."))?;
                let p = tagged_download(&progress, name);
                download_file(&core.http, url, &dest, file["hashes"]["sha1"].as_str(), Some(&p), 3).await
            }
        },
        move |completed, total| report(json!({ "stage": "downloading", "project": name_for, "completed": completed, "total": total })),
    )
    .await?;

    let (path, dest, prefixes) = (
        mrpack.to_path_buf(),
        dir.clone(),
        vec![format!("{base_prefix}overrides/"), format!("{base_prefix}client-overrides/")],
    );
    blocking(move || ziputil::extract_prefixes(&path, &prefixes, &dest, None)).await?;

    progress(json!({ "stage": "resolving", "project": name }));
    let content = content::build_modpack_content(core, &files).await;
    instances::update(core, instance["id"].as_str().unwrap_or_default(), &json!({ "content": content }))
}

pub async fn install_modpack_from_version(
    core: &Arc<Core>,
    version: &Value,
    instance_name: Option<&str>,
    progress: Progress,
) -> Result<Value, String> {
    let files = version["files"].as_array().map(Vec::as_slice).unwrap_or_default();
    let file = files.iter().find(|f| f["primary"] == true).or_else(|| files.first());
    let Some(file) = file.filter(|f| f["filename"].as_str().is_some_and(|n| n.to_lowercase().ends_with(".mrpack"))) else {
        return Err("Esa versión no incluye un archivo .mrpack instalable.".into());
    };
    let filename = file["filename"].as_str().unwrap_or("modpack.mrpack");

    let mut icon: Option<String> = None;
    let mut title = instance_name.filter(|n| !n.is_empty()).map(str::to_owned);
    if let Ok(project) = core.modrinth.get_project(version["project_id"].as_str().unwrap_or_default(), true).await {
        icon = opt(&project["icon_url"]).map(str::to_owned);
        if title.is_none() {
            title = opt(&project["title"]).map(str::to_owned);
        }
    }

    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let safe_name: String = filename.chars().map(|c| if matches!(c, '/' | '\\') { '_' } else { c }).collect();
    let tmp = std::env::temp_dir().join(format!("hardlauncher-modpack-{stamp}-{safe_name}"));
    progress(json!({ "stage": "downloading", "project": title, "file": filename }));
    let p = tagged_download(&progress, title.clone().unwrap_or_default());
    let url = file["url"].as_str().ok_or("El archivo del modpack no tiene URL.")?;
    let result = match download_file(&core.http, url, &tmp, file["hashes"]["sha1"].as_str(), Some(&p), 3).await {
        Ok(()) => install_modpack(core, &tmp, title.as_deref(), progress, icon.as_deref()).await,
        Err(e) => Err(e),
    };
    let _ = tokio::fs::remove_file(&tmp).await;
    result
}

// ---------------------------------------------------------------------------
// Importador de archivos
// ---------------------------------------------------------------------------

enum Kind {
    Mrpack,
    Hlpack { entry: String },
    CurseForge { manifest: Value, prefix: String },
    Instance,
}

/// Marcador a lo sumo a una carpeta de profundidad; gana el menos profundo.
fn find_marker(entries: &[Entry], file_name: &str) -> Option<(String, String)> {
    let mut best: Option<(usize, String, String)> = None;
    for e in entries.iter().filter(|e| !e.is_dir) {
        let parts: Vec<&str> = e.name.split('/').collect();
        if parts.len() > 2 || parts[0] == "__MACOSX" || !parts[parts.len() - 1].eq_ignore_ascii_case(file_name) {
            continue;
        }
        if best.as_ref().map_or(true, |b| parts.len() < b.0) {
            let prefix = if parts.len() == 2 { format!("{}/", parts[0]) } else { String::new() };
            best = Some((parts.len(), prefix, e.name.clone()));
        }
    }
    best.map(|(_, prefix, name)| (prefix, name))
}

fn detect_kind(path: &Path, entries: &[Entry]) -> Option<Kind> {
    if find_marker(entries, "modrinth.index.json").is_some() {
        return Some(Kind::Mrpack);
    }
    if let Some((prefix, entry)) = find_marker(entries, "hardlauncher-instance.json") {
        if prefix.is_empty() {
            return Some(Kind::Hlpack { entry });
        }
    }
    if let Some((prefix, entry)) = find_marker(entries, "manifest.json") {
        if let Ok(manifest) = ziputil::read_text(path, &entry).and_then(|t| parse_json(&t, "manifest.json")) {
            if manifest["minecraft"]["version"].as_str().is_some() && manifest["files"].is_array() {
                return Some(Kind::CurseForge { manifest, prefix });
            }
        }
    }
    ["mmc-pack.json", "minecraftinstance.json", "profile.json"]
        .iter()
        .any(|m| find_marker(entries, m).is_some())
        .then_some(Kind::Instance)
}

fn curseforge_loader(manifest: &Value) -> (String, Value) {
    let loaders = manifest["minecraft"]["modLoaders"].as_array().cloned().unwrap_or_default();
    let Some(entry) = loaders.iter().find(|l| l["primary"] == true).or_else(|| loaders.first()) else {
        return ("vanilla".into(), Value::Null);
    };
    let Some(id) = opt(&entry["id"]) else { return ("vanilla".into(), Value::Null) };
    let (raw, rest) = id.split_once('-').unwrap_or((id, ""));
    let raw = raw.to_lowercase();
    let loader = if ["neoforge", "fabric", "quilt", "forge"].contains(&raw.as_str()) { raw } else { "vanilla".into() };
    (loader, if rest.is_empty() { Value::Null } else { json!(rest) })
}

/// Descarga un archivo de CurseForge a `mods_dir`; el nombre sale de la URL final.
async fn download_curseforge_file(core: &Core, project_id: &Value, file_id: &Value, mods_dir: &Path) -> Result<(), String> {
    let (pid, fid) = (project_id.to_string(), file_id.to_string());
    let url = format!("{}/{pid}/files/{fid}/download", core.endpoints.curseforge_download.trim_end_matches('/'));
    tokio::fs::create_dir_all(mods_dir).await.map_err(|e| format!("No se pudo crear {}: {e}", mods_dir.display()))?;
    let tmp = mods_dir.join(format!(".cf-{pid}-{fid}.part"));
    let mut last = String::new();
    for attempt in 0..=2u32 {
        let result: Result<(String, bool), (String, bool)> = async {
            let mut res = core
                .http
                .get(&url)
                .header("User-Agent", "HardLauncher")
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .map_err(|e| (e.to_string(), false))?;
            let status = res.status().as_u16();
            if !res.status().is_success() {
                let fatal = (400..500).contains(&status) && status != 408 && status != 429;
                return Err((format!("Respondió con el código {status}"), fatal));
            }
            let final_name = res
                .url()
                .path_segments()
                .and_then(|mut s| s.next_back().map(crate::msauth::percent_decode))
                .unwrap_or_default();
            let mut file = tokio::fs::File::create(&tmp).await.map_err(|e| (e.to_string(), false))?;
            while let Some(chunk) = res.chunk().await.map_err(|e| (e.to_string(), false))? {
                file.write_all(&chunk).await.map_err(|e| (e.to_string(), false))?;
            }
            file.flush().await.map_err(|e| (e.to_string(), false))?;
            Ok((final_name, true))
        }
        .await;
        match result {
            Ok((mut name, _)) => {
                let lower = name.to_lowercase();
                if !(lower.ends_with(".jar") || lower.ends_with(".zip")) {
                    name = format!("{pid}-{fid}.jar");
                }
                let name: String = name.chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
                tokio::fs::rename(&tmp, mods_dir.join(name)).await.map_err(|e| e.to_string())?;
                return Ok(());
            }
            Err((msg, fatal)) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                last = msg;
                if fatal {
                    break;
                }
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(750 * 2u64.pow(attempt))).await;
                }
            }
        }
    }
    Err(last)
}

async fn import_curseforge(core: &Arc<Core>, path: &Path, manifest: Value, prefix: String, name: Option<&str>, progress: Progress) -> Result<Value, String> {
    let (loader, loader_version) = curseforge_loader(&manifest);
    let instance = instances::create(
        core,
        &json!({
            "name": name.filter(|n| !n.is_empty()).or_else(|| opt(&manifest["name"])).unwrap_or("Modpack importado"),
            "mcVersion": manifest["minecraft"]["version"],
            "loader": loader,
            "loaderVersion": loader_version,
        }),
    )?;
    let inst_name = instance["name"].as_str().unwrap_or_default().to_string();
    let dir = PathBuf::from(instance["dir"].as_str().unwrap_or_default());
    progress(json!({ "stage": "instance-created", "instance": instance, "project": inst_name }));

    let overrides = opt(&manifest["overrides"]).unwrap_or("overrides").trim_matches('/').to_string();
    {
        let (path, dest, tick) = (path.to_path_buf(), dir.clone(), extraction_progress(&progress, inst_name.clone()));
        let prefixes = vec![format!("{prefix}{overrides}/")];
        blocking(move || ziputil::extract_prefixes(&path, &prefixes, &dest, Some(tick.as_ref()))).await?;
    }

    let files: Vec<Value> = manifest["files"]
        .as_array()
        .map(|a| a.iter().filter(|f| f["required"] != false && f["projectID"].as_u64().unwrap_or(0) > 0 && f["fileID"].as_u64().unwrap_or(0) > 0).cloned().collect())
        .unwrap_or_default();
    let failed: Arc<Mutex<Vec<String>>> = Arc::default();
    let report = progress.clone();
    let inst_for = inst_name.clone();
    run_queue(
        files.clone(),
        6,
        |f: Value| {
            let (core, mods, progress, failed) = (core.clone(), dir.join("mods"), progress.clone(), failed.clone());
            async move {
                if let Err(e) = download_curseforge_file(&core, &f["projectID"], &f["fileID"], &mods).await {
                    let id = format!("{}/{}", f["projectID"], f["fileID"]);
                    progress(json!({ "stage": "warning", "message": format!("No se pudo descargar el archivo {id}: {e}") }));
                    lock(&failed).push(id);
                }
                Ok(())
            }
        },
        move |completed, total| report(json!({ "stage": "downloading", "project": inst_for, "completed": completed, "total": total })),
    )
    .await?;

    progress(json!({ "stage": "resolving", "project": inst_name }));
    let mut updated = content::scan_instance_content(core, instance["id"].as_str().unwrap_or_default())?;
    if updated.is_null() {
        updated = instance;
    }
    let failed = lock(&failed).len();
    if failed > 0 {
        updated["importWarnings"] = json!([format!("{failed} de {} archivos no se pudieron descargar.", files.len())]);
    }
    Ok(updated)
}

async fn import_hlpack(core: &Arc<Core>, path: &Path, entry: String, progress: Progress) -> Result<Value, String> {
    let manifest = {
        let path = path.to_path_buf();
        let text = blocking(move || ziputil::read_text(&path, &entry)).await?;
        parse_json(&text, "El manifiesto del paquete").map_err(|_| "El manifiesto del paquete está dañado o corrupto.".to_string())?
    };
    if opt(&manifest["mcVersion"]).is_none() {
        return Err("El paquete no indica ninguna versión de Minecraft.".into());
    }
    let instance = instances::create(
        core,
        &json!({
            "name": opt(&manifest["name"]).unwrap_or("Instancia importada"),
            "icon": manifest["icon"],
            "mcVersion": manifest["mcVersion"],
            "versionType": manifest["versionType"],
            "loader": manifest["loader"],
            "loaderVersion": manifest["loaderVersion"],
        }),
    )?;
    let (path, dest) = (path.to_path_buf(), PathBuf::from(instance["dir"].as_str().unwrap_or_default()));
    let tick = extraction_progress(&progress, instance["name"].as_str().unwrap_or_default().to_string());
    blocking(move || ziputil::extract_prefixes(&path, &["overrides/".to_string()], &dest, Some(tick.as_ref()))).await?;
    Ok(instance)
}

/// .zip con una instancia de Prism/MultiMC/CurseForge/Modrinth: se extrae a una
/// carpeta temporal, se escanea y se mueve a instancias nuevas.
async fn import_instance_archive(core: &Arc<Core>, path: &Path, progress: Progress) -> Result<Vec<Value>, String> {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("hardlauncher-import-{stamp}"));
    let result = async {
        {
            let (zip, dest) = (path.to_path_buf(), tmp.clone());
            let tick = extraction_progress(&progress, "Importando instancia".to_string());
            blocking(move || ziputil::extract_prefixes(&zip, &[String::new()], &dest, Some(tick.as_ref()))).await?;
        }
        let root = tmp.clone();
        let found = blocking(move || crate::launchers::scan_launcher_path(&root)).await?;
        if found.is_empty() {
            return Err("El .zip parece una instancia, pero no pude leer su versión de Minecraft ni su loader.".to_string());
        }
        let dirs: Vec<PathBuf> = found.iter().filter_map(|f| f["dir"].as_str().map(PathBuf::from)).collect();
        let imported = crate::launchers::import_selected(core, dirs, progress, true).await?;
        if imported.is_empty() {
            return Err("No se pudo importar ninguna instancia de ese archivo.".to_string());
        }
        Ok(imported)
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&tmp).await;
    result
}

/// Importa un .mrpack / .zip / .hlpack. Devuelve las instancias creadas.
pub async fn import_archive(core: &Arc<Core>, path: &Path, name: Option<&str>, progress: Progress) -> Result<Vec<Value>, String> {
    if !path.is_file() {
        return Err("El archivo ya no existe.".into());
    }
    let (entries, kind) = {
        let p = path.to_path_buf();
        blocking(move || {
            let entries = ziputil::entries(&p)?;
            let kind = detect_kind(&p, &entries);
            Ok((entries.len(), kind))
        })
        .await?
    };
    let _ = entries;
    match kind {
        None => Err("No reconocí el contenido de este archivo. Formatos compatibles: modpack de Modrinth (.mrpack o .zip), \
modpack de CurseForge (.zip con manifest.json), instancias exportadas de Prism/MultiMC/PolyMC/CurseForge/Modrinth \
y paquetes .hlpack de Hard Launcher."
            .into()),
        Some(Kind::Mrpack) => Ok(vec![install_modpack(core, path, name, progress, None).await?]),
        Some(Kind::Hlpack { entry }) => Ok(vec![import_hlpack(core, path, entry, progress).await?]),
        Some(Kind::CurseForge { manifest, prefix }) => Ok(vec![import_curseforge(core, path, manifest, prefix, name, progress).await?]),
        Some(Kind::Instance) => import_instance_archive(core, path, progress).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::{mock_server, mock_server_on};
    use crate::ziputil::tests::make_zip;
    use sha1::{Digest, Sha1};
    use std::collections::HashMap;

    fn core_with(base: &str, cf: &str) -> (tempfile::TempDir, Arc<Core>) {
        let tmp = tempfile::tempdir().unwrap();
        let ep = crate::state::Endpoints { modrinth_api: base.into(), curseforge_download: cf.into(), ..Default::default() };
        let core = Core::new(crate::paths::Dirs::new(tmp.path().join("data")), ep).unwrap();
        (tmp, core)
    }

    fn sink() -> (Progress, Arc<Mutex<Vec<Value>>>) {
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let s = events.clone();
        (Arc::new(move |p| lock(&s).push(p)), events)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mrpack_completo() {
        let mod_bytes = b"lithium-bytes".to_vec();
        let sha = hex::encode(Sha1::digest(&mod_bytes));
        let port = 38431u16;
        let base = format!("http://127.0.0.1:{port}");
        let routes: HashMap<String, Vec<(u16, Vec<u8>)>> = HashMap::from([
            ("/files/lithium.jar".to_string(), vec![(200, mod_bytes.clone())]),
            ("/version_files".to_string(), vec![(200, json!({ sha.clone(): {"id": "V1", "project_id": "P1"} }).to_string().into_bytes())]),
            ("/projects?ids=%5B%22P1%22%5D".to_string(), vec![(200, json!([{"id": "P1", "title": "Lithium", "icon_url": null}]).to_string().into_bytes())]),
        ]);
        mock_server_on(port, routes).await;
        let (tmp, core) = core_with(&base, &base);
        let index = json!({
            "name": "Mi Pack", "dependencies": {"minecraft": "1.20.1", "fabric-loader": "0.15.0"},
            "files": [{"path": "mods/lithium.jar", "hashes": {"sha1": sha}, "downloads": [format!("{base}/files/lithium.jar")]}],
        });
        let pack = tmp.path().join("p.mrpack");
        make_zip(&pack, &[("modrinth.index.json", &index.to_string()), ("overrides/config/x.toml", "x=1"), ("client-overrides/options.txt", "o")]);

        let (progress, events) = sink();
        let imported = import_archive(&core, &pack, Some("Custom"), progress).await.unwrap();
        let inst = &imported[0];
        assert_eq!((inst["name"].as_str(), inst["loader"].as_str(), inst["loaderVersion"].as_str()), (Some("Custom"), Some("fabric"), Some("0.15.0")));
        let dir = PathBuf::from(inst["dir"].as_str().unwrap());
        assert_eq!(std::fs::read(dir.join("mods/lithium.jar")).unwrap(), mod_bytes);
        assert_eq!(std::fs::read_to_string(dir.join("config/x.toml")).unwrap(), "x=1");
        assert_eq!(std::fs::read_to_string(dir.join("options.txt")).unwrap(), "o");
        assert_eq!(inst["content"][0]["projectTitle"], "Lithium");
        let stages: Vec<String> = lock(&events).iter().filter_map(|e| e["stage"].as_str().map(str::to_owned)).collect();
        assert_eq!(stages.first().map(String::as_str), Some("instance-created"));
        assert_eq!(stages.last().map(String::as_str), Some("resolving"));
        assert!(stages.contains(&"downloading".to_string()));
        assert_eq!(instances::list(&core).unwrap().len(), 1);

        // Ruta que intenta salirse de la instancia: se rechaza.
        let evil = json!({"dependencies": {"minecraft": "1.20.1"}, "files": [{"path": "../fuera.jar", "hashes": {}, "downloads": [format!("{base}/files/lithium.jar")]}]});
        let bad = tmp.path().join("bad.mrpack");
        make_zip(&bad, &[("modrinth.index.json", &evil.to_string())]);
        let err = import_archive(&core, &bad, None, noop()).await.unwrap_err();
        assert!(err.contains("Ruta no permitida"), "{err}");
    }

    fn noop() -> Progress {
        crate::content::noop_progress()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hlpack_curseforge_y_errores() {
        let routes: HashMap<String, Vec<(u16, Vec<u8>)>> = HashMap::from([
            ("/10/files/20/download".to_string(), vec![(200, b"jar".to_vec())]),
            ("/11/files/21/download".to_string(), vec![(404, b"no".to_vec())]),
        ]);
        let (base, _) = mock_server(routes).await;
        let (tmp, core) = core_with(&base, &base);

        let hl = tmp.path().join("a.hlpack");
        make_zip(&hl, &[("hardlauncher-instance.json", &json!({"name": "HL", "mcVersion": "1.19.4", "loader": "quilt", "loaderVersion": "0.20"}).to_string()), ("overrides/servers.txt", "s")]);
        let r = import_archive(&core, &hl, None, noop()).await.unwrap();
        assert_eq!((r[0]["name"].as_str(), r[0]["loader"].as_str()), (Some("HL"), Some("quilt")));
        assert_eq!(std::fs::read_to_string(PathBuf::from(r[0]["dir"].as_str().unwrap()).join("servers.txt")).unwrap(), "s");

        let cf = tmp.path().join("cf.zip");
        let manifest = json!({
            "name": "CF", "minecraft": {"version": "1.20.1", "modLoaders": [{"id": "forge-47.1.0", "primary": true}]},
            "files": [{"projectID": 10, "fileID": 20, "required": true}, {"projectID": 11, "fileID": 21, "required": true}, {"projectID": 12, "fileID": 22, "required": false}],
            "overrides": "overrides",
        });
        make_zip(&cf, &[("manifest.json", &manifest.to_string()), ("overrides/config/c.cfg", "c")]);
        let (progress, events) = sink();
        let r = import_archive(&core, &cf, None, progress).await.unwrap();
        let inst = &r[0];
        assert_eq!((inst["loader"].as_str(), inst["loaderVersion"].as_str()), (Some("forge"), Some("47.1.0")));
        assert_eq!(inst["importWarnings"][0], "1 de 2 archivos no se pudieron descargar.");
        let dir = PathBuf::from(inst["dir"].as_str().unwrap());
        assert!(dir.join("mods/10-20.jar").exists(), "sin nombre en la URL → <proyecto>-<archivo>.jar");
        assert!(dir.join("config/c.cfg").exists());
        assert_eq!(inst["content"].as_array().unwrap().len(), 1);
        assert!(lock(&events).iter().any(|e| e["stage"] == "warning"));

        let junk = tmp.path().join("junk.zip");
        make_zip(&junk, &[("hola.txt", "x")]);
        assert!(import_archive(&core, &junk, None, noop()).await.unwrap_err().contains("No reconocí"));
        let prism = tmp.path().join("prism.zip");
        make_zip(&prism, &[("mmc-pack.json", "{}")]);
        assert!(import_archive(&core, &prism, None, noop()).await.unwrap_err().contains("no pude leer su versión"));
        let ok = tmp.path().join("ok.zip");
        make_zip(&ok, &[
            ("Mi Prism/mmc-pack.json", &json!({"components": [{"uid": "net.minecraft", "version": "1.20.1"}]}).to_string()),
            ("Mi Prism/.minecraft/mods/m.jar", "m"),
            ("Mi Prism/.minecraft/saves/W/level.dat", "L"),
        ]);
        let r = import_archive(&core, &ok, None, noop()).await.unwrap();
        assert_eq!(r[0]["name"], "Mi Prism");
        let d = PathBuf::from(r[0]["dir"].as_str().unwrap());
        assert!(d.join("mods/m.jar").exists() && d.join("saves/W/level.dat").exists());
        assert!(import_archive(&core, &tmp.path().join("nada.zip"), None, noop()).await.unwrap_err().contains("ya no existe"));
        std::fs::write(tmp.path().join("no.zip"), b"x").unwrap();
        assert!(import_archive(&core, &tmp.path().join("no.zip"), None, noop()).await.unwrap_err().contains("no es un .zip"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn modpack_desde_version_rechaza_sin_mrpack() {
        let (_tmp, core) = core_with("http://127.0.0.1:1", "http://127.0.0.1:1");
        let v = json!({"project_id": "P", "files": [{"primary": true, "filename": "x.jar", "url": "u"}]});
        assert!(install_modpack_from_version(&core, &v, None, noop()).await.unwrap_err().contains("no incluye un archivo .mrpack"));
    }
}
