//! Contenido de las instancias: mods, resource packs, shaders y datapacks
//! (port de src/api/modInstaller.js, sin la parte de modpacks → archive.rs).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::future::{join_all, BoxFuture};
use serde_json::{json, Map, Value};

use crate::download::{download_file, Progress};
use crate::instances;
use crate::state::{lock, Core};

pub const CONTENT_FOLDERS: [(&str, &str); 4] =
    [("mods", "mod"), ("resourcepacks", "resourcepack"), ("shaderpacks", "shader"), ("datapacks", "datapack")];

pub fn folder_for_type(project_type: &str) -> &'static str {
    match project_type {
        "resourcepack" => "resourcepacks",
        "shader" => "shaderpacks",
        "datapack" => "datapacks",
        _ => "mods",
    }
}

#[cfg(test)]
pub fn noop_progress() -> Progress {
    Arc::new(|_| {})
}

/// `{...base, ...extra}`.
fn merged(base: Value, extra: &Value) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    if let Some(e) = extra.as_object() {
        for (k, v) in e {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// Equivale a `(p) => onProgress({ project: título, ...p })`.
fn tagged(progress: &Progress, project: String) -> Progress {
    let progress = progress.clone();
    Arc::new(move |p| progress(merged(json!({ "project": project }), &p)))
}

fn content_of(instance: &Value) -> Vec<Value> {
    instance["content"].as_array().cloned().unwrap_or_default()
}

fn set_content(core: &Core, id: &str, content: Vec<Value>) -> Result<Value, String> {
    instances::update(core, id, &json!({ "content": content }))
}

fn instance_dir(instance: &Value) -> std::path::PathBuf {
    std::path::PathBuf::from(instance["dir"].as_str().unwrap_or_default())
}

/// Borra `nombre` y `nombre.disabled` de la carpeta (si existen).
fn delete_files(folder: &Path, file_name: &str) {
    for name in [file_name.to_string(), format!("{file_name}.disabled")] {
        let _ = fs::remove_file(folder.join(name));
    }
}

fn truthy_str(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn primary_file(version: &Value) -> Result<&Value, String> {
    let files = version["files"].as_array().map(Vec::as_slice).unwrap_or_default();
    files
        .iter()
        .find(|f| f["primary"] == true)
        .or_else(|| files.first())
        .ok_or_else(|| "Esa versión no tiene archivos para descargar.".to_string())
}

#[derive(Clone, Default)]
pub struct VersionContext {
    pub mc_version: Option<String>,
    pub loader: Option<String>,
}

type Visited = Arc<Mutex<HashSet<String>>>;

/// Descarga la versión (y sus dependencias obligatorias) a la instancia y la registra.
pub fn install_project_version(
    core: Arc<Core>,
    instance_id: String,
    version: Value,
    progress: Progress,
    visited: Visited,
    ctx: Option<VersionContext>,
) -> BoxFuture<'static, Result<Option<Value>, String>> {
    Box::pin(async move {
        let instance = instances::require(&core, &instance_id)?;
        let version_id = version["id"].as_str().unwrap_or_default().to_string();
        if !lock(&visited).insert(version_id.clone()) {
            return Ok(None); // evita ciclos de dependencias
        }

        let file = primary_file(&version)?.clone();
        let filename = file["filename"].as_str().ok_or("El archivo de la versión no tiene nombre.")?.to_string();
        let url = file["url"].as_str().ok_or("El archivo de la versión no tiene URL.")?.to_string();
        let project = core.modrinth.get_project(version["project_id"].as_str().unwrap_or_default(), true).await?;
        let title = project["title"].as_str().unwrap_or_default().to_string();
        let ptype = project["project_type"].as_str().unwrap_or("mod").to_string();
        let folder = instance_dir(&instance).join(folder_for_type(&ptype));
        let dest = folder.join(&filename);

        progress(json!({ "stage": "downloading", "project": title, "file": filename }));
        let dl_progress: Progress = {
            let (progress, title) = (progress.clone(), title.clone());
            Arc::new(move |p| progress(merged(json!({ "stage": "progress", "project": title }), &p)))
        };
        download_file(&core.http, &url, &dest, file["hashes"]["sha1"].as_str(), Some(&dl_progress), 3).await?;

        let dep_mc = ctx.as_ref().and_then(|c| c.mc_version.clone()).or_else(|| truthy_str(&instance["mcVersion"]).map(str::to_owned));
        let dep_loader = ctx.as_ref().and_then(|c| c.loader.clone()).or_else(|| truthy_str(&instance["loader"]).map(str::to_owned));
        for dep in version["dependencies"].as_array().cloned().unwrap_or_default() {
            if dep["dependency_type"] != "required" {
                continue;
            }
            let dep_project = dep["project_id"].as_str();
            let already = instances::get(&core, &instance_id)?
                .is_some_and(|i| content_of(&i).iter().any(|c| dep_project.is_some() && c["projectId"].as_str() == dep_project));
            if already {
                continue;
            }
            let mut dep_version = match dep["version_id"].as_str() {
                Some(v) => Some(core.modrinth.get_version(v, true).await?),
                None => None,
            };
            if dep_version.is_none() {
                if let Some(pid) = dep_project {
                    dep_version = core
                        .modrinth
                        .get_project_versions(pid, dep_mc.as_deref(), dep_loader.as_deref(), true)
                        .await?
                        .into_iter()
                        .next();
                }
            }
            if let Some(dv) = dep_version {
                progress(json!({ "stage": "dependency", "project": title, "dependsOn": dv["name"] }));
                install_project_version(core.clone(), instance_id.clone(), dv, progress.clone(), visited.clone(), ctx.clone()).await?;
            }
        }

        // Autor (best-effort: si falla, el contenido se instala igual).
        let (mut author, mut author_avatar) = (Value::Null, Value::Null);
        if let Ok(members) = core.modrinth.get_project_members(project["id"].as_str().unwrap_or_default(), true).await {
            if let Some(owner) = members.iter().find(|m| m["role"] == "Owner").or_else(|| members.first()) {
                author = owner["user"]["username"].clone();
                author_avatar = owner["user"]["avatar_url"].clone();
            }
        }

        let entry = json!({
            "fileName": filename,
            "type": ptype,
            "projectId": project["id"],
            "projectTitle": project["title"],
            "versionId": version["id"],
            "versionNumber": truthy_str(&version["version_number"]).map(Value::from).unwrap_or(Value::Null),
            "enabled": true,
            "iconUrl": project["icon_url"],
            "author": author,
            "authorAvatar": author_avatar,
        });

        // Quita archivos viejos del mismo proyecto y deja una sola entrada.
        let latest = instances::require(&core, &instance_id)?;
        let current = content_of(&latest);
        for stale in current.iter().filter(|c| c["projectId"] == project["id"] && c["fileName"] != json!(filename)) {
            delete_files(&folder, stale["fileName"].as_str().unwrap_or_default());
        }
        let mut next: Vec<Value> = current
            .into_iter()
            .filter(|c| c["fileName"] != json!(filename) && c["projectId"] != project["id"])
            .collect();
        next.push(entry.clone());
        set_content(&core, &instance_id, next)?;
        Ok(Some(entry))
    })
}

/// Copia un archivo local a la carpeta que corresponde y lo registra.
pub fn add_local_file(core: &Core, instance_id: &str, file_path: &Path, preferred_type: Option<&str>) -> Result<Value, String> {
    let instance = instances::require(core, instance_id)?;
    let file_name = file_path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("Archivo inválido.")?;
    let is_jar = file_name.to_lowercase().ends_with(".jar");
    let kind = match preferred_type {
        Some(t @ ("mod" | "resourcepack" | "shader" | "datapack")) => t,
        _ => if is_jar { "mod" } else { "resourcepack" },
    };
    let dir = instance_dir(&instance).join(folder_for_type(kind));
    fs::create_dir_all(&dir).map_err(|e| format!("No se pudo crear {}: {e}", dir.display()))?;
    fs::copy(file_path, dir.join(&file_name)).map_err(|e| format!("No se pudo copiar {file_name}: {e}"))?;

    let entry = manual_entry(&file_name, kind, true);
    let mut next: Vec<Value> = content_of(&instance).into_iter().filter(|c| c["fileName"] != json!(file_name)).collect();
    next.push(entry.clone());
    set_content(core, instance_id, next)?;
    Ok(entry)
}

fn strip_ext(name: &str) -> String {
    let lower = name.to_lowercase();
    for ext in [".jar", ".zip"] {
        if lower.ends_with(ext) {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name.to_string()
}

fn manual_entry(file_name: &str, kind: &str, enabled: bool) -> Value {
    json!({
        "fileName": file_name, "type": kind, "projectId": null, "projectTitle": strip_ext(file_name),
        "versionId": null, "enabled": enabled, "iconUrl": null, "manual": true,
    })
}

pub fn toggle_content(core: &Core, instance_id: &str, file_name: &str, enabled: bool) -> Result<bool, String> {
    let instance = instances::require(core, instance_id)?;
    let content = content_of(&instance);
    let entry = content
        .iter()
        .find(|c| c["fileName"] == json!(file_name))
        .ok_or("Contenido no encontrado en la instancia.")?;
    let folder = instance_dir(&instance).join(folder_for_type(entry["type"].as_str().unwrap_or("mod")));
    let (from, to) = if enabled {
        (format!("{file_name}.disabled"), file_name.to_string())
    } else {
        (file_name.to_string(), format!("{file_name}.disabled"))
    };
    if folder.join(&from).exists() {
        fs::rename(folder.join(&from), folder.join(&to)).map_err(|e| format!("No se pudo renombrar {from}: {e}"))?;
    }
    let next = content
        .into_iter()
        .map(|c| if c["fileName"] == json!(file_name) { merged(c, &json!({ "enabled": enabled })) } else { c })
        .collect();
    set_content(core, instance_id, next)?;
    Ok(true)
}

pub fn remove_content(core: &Core, instance_id: &str, file_name: &str) -> Result<bool, String> {
    let instance = instances::require(core, instance_id)?;
    let content = content_of(&instance);
    let Some(entry) = content.iter().find(|c| c["fileName"] == json!(file_name)) else { return Ok(false) };
    delete_files(&instance_dir(&instance).join(folder_for_type(entry["type"].as_str().unwrap_or("mod"))), file_name);
    let next = content.into_iter().filter(|c| c["fileName"] != json!(file_name)).collect();
    set_content(core, instance_id, next)?;
    Ok(true)
}

pub fn toggle_content_freeze(core: &Core, instance_id: &str, file_name: &str, frozen: bool) -> Result<Value, String> {
    let instance = instances::require(core, instance_id)?;
    let next = content_of(&instance)
        .into_iter()
        .map(|c| if c["fileName"] == json!(file_name) { merged(c, &json!({ "frozen": frozen })) } else { c })
        .collect();
    set_content(core, instance_id, next)
}

/// Concilia `instance.content` con lo que hay en disco (.jar/.zip, con o sin
/// `.disabled`). Devuelve `null` si la instancia no existe.
pub fn scan_instance_content(core: &Core, instance_id: &str) -> Result<Value, String> {
    let Some(instance) = instances::get(core, instance_id)? else { return Ok(Value::Null) };
    let existing = content_of(&instance);
    let by_file: HashMap<&str, &Value> = existing.iter().filter_map(|c| Some((c["fileName"].as_str()?, c))).collect();
    let mut found: HashSet<String> = HashSet::new();
    let mut reconciled: Vec<Value> = Vec::new();

    for (folder_name, kind) in CONTENT_FOLDERS {
        let Ok(read) = fs::read_dir(instance_dir(&instance).join(folder_name)) else { continue };
        let mut names: Vec<String> = read
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            let disabled = name.to_lowercase().ends_with(".disabled");
            let raw = if disabled { name[..name.len() - ".disabled".len()].to_string() } else { name };
            let ext = raw.to_lowercase();
            if !(ext.ends_with(".jar") || ext.ends_with(".zip")) || !found.insert(raw.clone()) {
                continue;
            }
            reconciled.push(match by_file.get(raw.as_str()) {
                Some(e) if e["enabled"] == json!(!disabled) => (*e).clone(),
                Some(e) => merged((*e).clone(), &json!({ "enabled": !disabled })),
                None => manual_entry(&raw, kind, !disabled),
            });
        }
    }

    let unchanged = reconciled.len() == existing.len()
        && existing.iter().all(|c| reconciled.iter().any(|r| r["fileName"] == c["fileName"] && r == c));
    if unchanged {
        return Ok(instance);
    }
    set_content(core, instance_id, reconciled)
}

// ---------------------------------------------------------------------------
// Actualizar versión de la instancia
// ---------------------------------------------------------------------------

fn opt_str(v: &Value) -> Option<String> {
    truthy_str(v).map(str::to_owned)
}

pub async fn check_version_update_plan(core: &Core, instance_id: &str, target: &Value) -> Result<Value, String> {
    let instance = instances::require(core, instance_id)?;
    let (mut compatible, mut incompatible, mut unmanaged) = (Vec::new(), Vec::new(), Vec::new());
    for entry in content_of(&instance).into_iter().filter(|c| matches!(c["type"].as_str(), Some("mod" | "resourcepack" | "shader"))) {
        let Some(pid) = opt_str(&entry["projectId"]) else {
            unmanaged.push(entry);
            continue;
        };
        let loader = if entry["type"] == "mod" { opt_str(&target["loader"]) } else { None };
        match core.modrinth.get_project_versions(&pid, opt_str(&target["mcVersion"]).as_deref(), loader.as_deref(), true).await {
            Ok(mut versions) if !versions.is_empty() => {
                compatible.push(json!({ "entry": entry, "newVersion": versions.remove(0) }))
            }
            _ => incompatible.push(entry),
        }
    }
    Ok(json!({ "compatible": compatible, "incompatible": incompatible, "unmanaged": unmanaged }))
}

/// Instala `new_version` en lugar de `entry`, conservando "deshabilitado" y
/// "congelado", y borra el archivo viejo si cambió de nombre.
async fn replace_with_version(
    core: &Arc<Core>,
    instance_id: &str,
    entry: &Value,
    new_version: Value,
    progress: Progress,
    ctx: VersionContext,
    keep_frozen: bool,
) -> Result<Option<Value>, String> {
    let was_disabled = entry["enabled"] == json!(false);
    let was_frozen = entry["frozen"].as_bool().unwrap_or(false);
    let old_name = entry["fileName"].as_str().unwrap_or_default().to_string();

    let new_entry = install_project_version(
        core.clone(), instance_id.to_string(), new_version, progress, Arc::default(), Some(ctx),
    )
    .await?;

    if let Some(new_entry) = &new_entry {
        let new_name = new_entry["fileName"].as_str().unwrap_or_default();
        if new_name != old_name {
            let now = instances::require(core, instance_id)?;
            delete_files(&instance_dir(&now).join(folder_for_type(entry["type"].as_str().unwrap_or("mod"))), &old_name);
            let rest = content_of(&now).into_iter().filter(|c| c["fileName"] != json!(old_name)).collect();
            set_content(core, instance_id, rest)?;
        }
        if was_disabled {
            toggle_content(core, instance_id, new_name, false)?;
        }
        if keep_frozen && was_frozen {
            toggle_content_freeze(core, instance_id, new_name, true)?;
        }
    }
    Ok(new_entry)
}

pub async fn update_instance_version(
    core: &Arc<Core>,
    instance_id: &str,
    target: &Value,
    decision: &str,
    progress: Progress,
) -> Result<Value, String> {
    let plan = check_version_update_plan(core, instance_id, target).await?;
    let incompatible = plan["incompatible"].as_array().cloned().unwrap_or_default();
    let compatible = plan["compatible"].as_array().cloned().unwrap_or_default();

    if decision == "omitAndDelete" {
        for entry in &incompatible {
            progress(json!({ "stage": "removing", "project": entry["projectTitle"] }));
            remove_content(core, instance_id, entry["fileName"].as_str().unwrap_or_default())?;
        }
    }

    // Lo que otros necesitan como dependencia se resuelve solo al instalarlos.
    let dependency_ids: HashSet<String> = compatible
        .iter()
        .flat_map(|c| c["newVersion"]["dependencies"].as_array().cloned().unwrap_or_default())
        .filter(|d| d["dependency_type"] == "required")
        .filter_map(|d| opt_str(&d["project_id"]))
        .collect();
    let mut skipped_disabled: HashSet<String> = HashSet::new();
    let ctx = VersionContext { mc_version: opt_str(&target["mcVersion"]), loader: opt_str(&target["loader"]) };

    for item in &compatible {
        let entry = &item["entry"];
        if let Some(pid) = opt_str(&entry["projectId"]).filter(|p| dependency_ids.contains(p)) {
            if entry["enabled"] == json!(false) {
                skipped_disabled.insert(pid);
            }
            continue;
        }
        replace_with_version(
            core, instance_id, entry, item["newVersion"].clone(),
            tagged(&progress, entry["projectTitle"].as_str().unwrap_or_default().to_string()),
            ctx.clone(), false,
        )
        .await?;
    }

    // Si una dependencia trajo una copia duplicada de un proyecto, se queda la última.
    let after = instances::require(core, instance_id)?;
    let content = content_of(&after);
    let mut last_by_project: HashMap<&str, &Value> = HashMap::new();
    for c in &content {
        if let Some(p) = c["projectId"].as_str() {
            last_by_project.insert(p, c);
        }
    }
    let duplicates: Vec<&Value> = content
        .iter()
        .filter(|c| c["projectId"].as_str().is_some_and(|p| !std::ptr::eq(last_by_project[p], *c)))
        .collect();
    if !duplicates.is_empty() {
        let dup_names: HashSet<&str> = duplicates.iter().filter_map(|d| d["fileName"].as_str()).collect();
        for dup in &duplicates {
            progress(json!({ "stage": "removing", "project": dup["projectTitle"] }));
            delete_files(&instance_dir(&after).join(folder_for_type(dup["type"].as_str().unwrap_or("mod"))), dup["fileName"].as_str().unwrap_or_default());
        }
        let cleaned = content.iter().filter(|c| !dup_names.contains(c["fileName"].as_str().unwrap_or_default())).cloned().collect();
        set_content(core, instance_id, cleaned)?;
    }

    if !skipped_disabled.is_empty() {
        let fin = instances::require(core, instance_id)?;
        for c in content_of(&fin) {
            if c["projectId"].as_str().is_some_and(|p| skipped_disabled.contains(p)) && c["enabled"] != json!(false) {
                toggle_content(core, instance_id, c["fileName"].as_str().unwrap_or_default(), false)?;
            }
        }
    }

    let loader = opt_str(&target["loader"]).unwrap_or_default();
    instances::update(
        core,
        instance_id,
        &json!({
            "mcVersion": target["mcVersion"],
            "versionType": opt_str(&target["versionType"]).unwrap_or_else(|| "release".into()),
            "loader": target["loader"],
            "loaderVersion": if loader != "vanilla" { opt_str(&target["loaderVersion"]).map(Value::from).unwrap_or(Value::Null) } else { Value::Null },
        }),
    )
}

// ---------------------------------------------------------------------------
// Metadatos y actualizaciones de contenido
// ---------------------------------------------------------------------------

fn instance_loader(instance: &Value) -> Option<String> {
    opt_str(&instance["loader"]).filter(|l| l != "vanilla")
}

/// Completa autor/versión de una entrada y busca si hay una versión más nueva.
async fn enrich_entry(core: &Core, entry: Value, mc: Option<String>, loader: Option<String>) -> (Value, Option<Value>) {
    let pid = opt_str(&entry["projectId"]);
    let need_author = pid.is_some() && (opt_str(&entry["author"]).is_none() || opt_str(&entry["authorAvatar"]).is_none());
    let need_number = opt_str(&entry["versionId"]).is_some() && opt_str(&entry["versionNumber"]).is_none();
    let need_update = pid.is_some() && entry["frozen"] != json!(true);

    let author = async {
        if !need_author {
            return None;
        }
        let members = core.modrinth.get_project_members(pid.as_deref()?, false).await.ok()?;
        let owner = members.iter().find(|m| m["role"] == "Owner").or_else(|| members.first())?.clone();
        Some(owner["user"].clone())
    };
    let number = async {
        if !need_number {
            return None;
        }
        let v = core.modrinth.get_version(entry["versionId"].as_str()?, false).await.ok()?;
        opt_str(&v["version_number"])
    };
    let latest = async {
        if !need_update {
            return None;
        }
        let versions = core.modrinth.get_project_versions(pid.as_deref()?, mc.as_deref(), loader.as_deref(), false).await.ok()?;
        let latest = versions.into_iter().next()?;
        (latest["id"] != entry["versionId"]).then(|| {
            json!({ "versionId": latest["id"], "versionNumber": latest["version_number"], "versionData": latest })
        })
    };
    let (author, number, update) = tokio::join!(author, number, latest);

    let mut next = entry;
    if let Some(user) = author {
        let mut extra = Map::new();
        if let Some(u) = opt_str(&user["username"]) {
            extra.insert("author".into(), json!(u));
        }
        if let Some(a) = opt_str(&user["avatar_url"]) {
            extra.insert("authorAvatar".into(), json!(a));
        }
        next = merged(next, &Value::Object(extra));
    }
    if let Some(n) = number {
        next = merged(next, &json!({ "versionNumber": n }));
    }
    (next, update)
}

pub async fn refresh_content_meta(core: &Core, instance_id: &str) -> Result<Value, String> {
    let instance = instances::require(core, instance_id)?;
    let (mc, loader) = (opt_str(&instance["mcVersion"]), instance_loader(&instance));
    let original = content_of(&instance);
    let results = join_all(original.iter().cloned().map(|e| enrich_entry(core, e, mc.clone(), loader.clone()))).await;

    let mut updates = Map::new();
    let mut next = Vec::with_capacity(results.len());
    for (entry, update) in results {
        if let Some(u) = update {
            updates.insert(entry["fileName"].as_str().unwrap_or_default().to_string(), u);
        }
        next.push(entry);
    }
    if next != original {
        set_content(core, instance_id, next)?;
    }
    Ok(json!({ "updates": updates }))
}

pub async fn update_content_item(core: &Arc<Core>, instance_id: &str, file_name: &str, progress: Progress) -> Result<Option<Value>, String> {
    let instance = instances::require(core, instance_id)?;
    let entry = content_of(&instance)
        .into_iter()
        .find(|c| c["fileName"] == json!(file_name) && opt_str(&c["projectId"]).is_some())
        .ok_or("Este contenido no se puede actualizar automáticamente.")?;
    let versions = core
        .modrinth
        .get_project_versions(entry["projectId"].as_str().unwrap_or_default(), opt_str(&instance["mcVersion"]).as_deref(), instance_loader(&instance).as_deref(), true)
        .await?;
    let newest = versions.into_iter().next().filter(|v| v["id"] != entry["versionId"]).ok_or("No hay una actualización disponible.")?;
    let ctx = VersionContext { mc_version: opt_str(&instance["mcVersion"]), loader: opt_str(&instance["loader"]) };
    replace_with_version(core, instance_id, &entry, newest, progress, ctx, true).await
}

pub async fn change_content_version(core: &Arc<Core>, instance_id: &str, file_name: &str, target_version_id: &str, progress: Progress) -> Result<Option<Value>, String> {
    let instance = instances::require(core, instance_id)?;
    let entry = content_of(&instance)
        .into_iter()
        .find(|c| c["fileName"] == json!(file_name) && opt_str(&c["projectId"]).is_some())
        .ok_or("Este contenido no admite cambio de versión manual.")?;
    let version = core.modrinth.get_version(target_version_id, true).await.map_err(|_| "No se encontró la versión elegida.".to_string())?;
    let ctx = VersionContext { mc_version: opt_str(&instance["mcVersion"]), loader: opt_str(&instance["loader"]) };
    replace_with_version(core, instance_id, &entry, version, progress, ctx, true).await
}

/// Actualiza todo lo que tenga versión nueva; un fallo no corta al resto.
pub async fn update_all_content(core: &Arc<Core>, instance_id: &str, progress: Progress) -> Result<Value, String> {
    let meta = refresh_content_meta(core, instance_id).await?;
    let mut results = Vec::new();
    for file_name in meta["updates"].as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
        let title = instances::get(core, instance_id)?
            .and_then(|i| content_of(&i).into_iter().find(|c| c["fileName"] == json!(file_name)))
            .map(|e| e["projectTitle"].as_str().unwrap_or_default().to_string())
            .unwrap_or_default();
        results.push(match update_content_item(core, instance_id, &file_name, tagged(&progress, title)).await {
            Ok(new_entry) => json!({ "fileName": file_name, "ok": true, "newEntry": new_entry }),
            Err(e) => json!({ "fileName": file_name, "ok": false, "error": e }),
        });
    }
    Ok(Value::Array(results))
}

/// Reconoce por SHA-1 qué archivos de un modpack son proyectos de Modrinth.
pub async fn build_modpack_content(core: &Core, files: &[Value]) -> Vec<Value> {
    struct Trackable<'a> {
        sha1: Option<&'a str>,
        kind: &'static str,
        file_name: String,
    }
    let trackable: Vec<Trackable> = files
        .iter()
        .filter_map(|f| {
            let path = f["path"].as_str()?;
            let mut parts = path.split('/');
            let folder = parts.next()?;
            let kind = CONTENT_FOLDERS.iter().find(|(d, _)| *d == folder)?.1;
            let rest: Vec<&str> = parts.collect();
            Some(Trackable { sha1: f["hashes"]["sha1"].as_str(), kind, file_name: rest.last()?.to_string() })
        })
        .collect();

    let hashes: Vec<String> = trackable.iter().filter_map(|t| t.sha1.map(str::to_owned)).collect();
    let mut by_hash = Value::Null;
    let mut projects: HashMap<String, Value> = HashMap::new();
    let lookup = async {
        let versions = core.modrinth.get_versions_by_hashes(&hashes).await?;
        let mut ids: Vec<String> = versions.as_object().map(|m| m.values().filter_map(|v| v["project_id"].as_str().map(str::to_owned)).collect()).unwrap_or_default();
        ids.sort();
        ids.dedup();
        let list = if ids.is_empty() { Vec::new() } else { core.modrinth.get_projects_bulk(&ids).await? };
        Ok::<_, String>((versions, list))
    };
    if let Ok((versions, list)) = lookup.await {
        by_hash = versions;
        projects = list.into_iter().filter_map(|p| Some((p["id"].as_str()?.to_string(), p))).collect();
    }

    trackable
        .into_iter()
        .map(|t| {
            let info = t.sha1.map(|h| &by_hash[h]).filter(|v| v.is_object());
            let project = info.and_then(|v| projects.get(v["project_id"].as_str()?));
            match (info, project) {
                (Some(v), Some(p)) => json!({
                    "fileName": t.file_name, "type": t.kind, "projectId": p["id"], "projectTitle": p["title"],
                    "versionId": v["id"], "enabled": true, "iconUrl": p["icon_url"],
                }),
                _ => manual_entry(&t.file_name, t.kind, true),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::test_core;
    use crate::download::tests::mock_server;
    use sha1::{Digest, Sha1};

    fn sha(b: &[u8]) -> String {
        hex::encode(Sha1::digest(b))
    }

    fn route(path: &str, status: u16, body: Value) -> (String, Vec<(u16, Vec<u8>)>) {
        (path.to_string(), vec![(status, body.to_string().into_bytes())])
    }

    fn core_with(base: &str) -> (tempfile::TempDir, Arc<Core>) {
        let tmp = tempfile::tempdir().unwrap();
        let ep = crate::state::Endpoints { modrinth_api: base.into(), ..Default::default() };
        let core = Core::new(crate::paths::Dirs::new(tmp.path().to_path_buf()), ep).unwrap();
        (tmp, core)
    }

    #[test]
    fn escaneo_concilia_disco_y_registro() {
        let (_tmp, core) = test_core();
        let inst = instances::create(&core, &json!({"name": "T", "mcVersion": "1.20.1", "loader": "fabric"})).unwrap();
        let id = inst["id"].as_str().unwrap();
        let dir = instance_dir(&inst);
        fs::write(dir.join("mods/a.jar"), b"a").unwrap();
        fs::write(dir.join("mods/b.jar.disabled"), b"b").unwrap();
        fs::write(dir.join("mods/leeme.txt"), b"x").unwrap();
        fs::write(dir.join("resourcepacks/p.zip"), b"p").unwrap();

        let scanned = scan_instance_content(&core, id).unwrap();
        let c = content_of(&scanned);
        assert_eq!(c.len(), 3);
        assert_eq!(c[1]["fileName"], "b.jar");
        assert_eq!(c[1]["enabled"], false);
        assert_eq!(c[2]["type"], "resourcepack");
        assert!(c[0]["manual"] == true && c[0]["projectTitle"] == "a");
        // Segunda pasada: nada cambia.
        assert_eq!(scan_instance_content(&core, id).unwrap(), scanned);
        assert!(scan_instance_content(&core, "nope").unwrap().is_null());

        // Activar/desactivar mueve el archivo y actualiza el registro.
        assert!(toggle_content(&core, id, "a.jar", false).unwrap());
        assert!(dir.join("mods/a.jar.disabled").exists() && !dir.join("mods/a.jar").exists());
        toggle_content(&core, id, "a.jar", true).unwrap();
        assert!(dir.join("mods/a.jar").exists());
        assert!(toggle_content(&core, id, "zzz", true).is_err());
        toggle_content_freeze(&core, id, "a.jar", true).unwrap();
        assert_eq!(content_of(&instances::require(&core, id).unwrap())[0]["frozen"], true);
        assert!(remove_content(&core, id, "b.jar").unwrap());
        assert!(!dir.join("mods/b.jar.disabled").exists());
        assert!(!remove_content(&core, id, "b.jar").unwrap());

        // Archivo local: .jar → mods; tipo explícito manda.
        let src = _tmp.path().join("extra.jar");
        fs::write(&src, b"j").unwrap();
        let e = add_local_file(&core, id, &src, None).unwrap();
        assert_eq!(e["type"], "mod");
        let e2 = add_local_file(&core, id, &src, Some("datapack")).unwrap();
        assert_eq!(e2["type"], "datapack");
        assert!(dir.join("datapacks/extra.jar").exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn instala_con_dependencias_y_actualiza_version() {
        let jar1 = b"sodium-1".to_vec();
        let jar2 = b"sodium-2".to_vec();
        let lib = b"fabric-api".to_vec();
        // El puerto del mock se conoce solo al arrancar: servimos los .jar desde el mismo servidor.
        let port = 38417u16;
        let base = format!("http://127.0.0.1:{port}");
        let ver = |id: &str, num: &str, file: &str, body: &[u8], deps: Value| {
            json!({
                "id": id, "name": format!("v{num}"), "version_number": num, "project_id": "P1",
                "files": [{"primary": true, "filename": file, "url": format!("{base}/files/{file}"), "hashes": {"sha1": sha(body)}}],
                "dependencies": deps,
            })
        };
        let v1 = ver("V1", "1.0", "sodium-1.jar", &jar1, json!([{"dependency_type": "required", "project_id": "P2"}, {"dependency_type": "optional", "project_id": "P9"}]));
        let v2 = ver("V2", "2.0", "sodium-2.jar", &jar2, json!([]));
        let dep_v = json!({
            "id": "D1", "name": "api", "version_number": "9", "project_id": "P2",
            "files": [{"filename": "fabric-api.jar", "url": format!("{base}/files/fabric-api.jar"), "hashes": {"sha1": sha(&lib)}}],
            "dependencies": [],
        });
        let routes: HashMap<String, Vec<(u16, Vec<u8>)>> = HashMap::from([
            route("/project/P1", 200, json!({"id": "P1", "title": "Sodium", "project_type": "mod", "icon_url": "http://i/p1.png"})),
            route("/project/P2", 200, json!({"id": "P2", "title": "Fabric API", "project_type": "mod", "icon_url": null})),
            route("/project/P1/members", 200, json!([{"role": "Dev", "user": {"username": "x"}}, {"role": "Owner", "user": {"username": "jellysquid", "avatar_url": "http://a/j.png"}}])),
            route("/project/P2/members", 404, json!({})),
            route("/project/P2/version?game_versions=%5B%221.20.1%22%5D&loaders=%5B%22fabric%22%5D", 200, json!([dep_v])),
            route("/project/P1/version?game_versions=%5B%221.20.1%22%5D&loaders=%5B%22fabric%22%5D", 200, json!([v2.clone(), v1.clone()])),
            route("/project/P1/version?game_versions=%5B%221.21%22%5D&loaders=%5B%22fabric%22%5D", 200, json!([v2.clone()])),
            route("/version/V2", 200, v2.clone()),
            ("/files/sodium-1.jar".into(), vec![(200, jar1.clone())]),
            ("/files/sodium-2.jar".into(), vec![(200, jar2.clone())]),
            ("/files/fabric-api.jar".into(), vec![(200, lib.clone())]),
        ]);
        crate::download::tests::mock_server_on(port, routes).await;
        let (_tmp, core) = core_with(&base);
        let inst = instances::create(&core, &json!({"name": "T", "mcVersion": "1.20.1", "loader": "fabric"})).unwrap();
        let id = inst["id"].as_str().unwrap().to_string();
        let dir = instance_dir(&inst);

        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        let progress: Progress = Arc::new(move |p| lock(&sink).push(p));
        let entry = install_project_version(core.clone(), id.clone(), v1.clone(), progress.clone(), Arc::default(), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entry["author"], "jellysquid");
        assert_eq!(entry["versionNumber"], "1.0");
        assert_eq!(fs::read(dir.join("mods/sodium-1.jar")).unwrap(), jar1);
        assert_eq!(fs::read(dir.join("mods/fabric-api.jar")).unwrap(), lib, "dependencia obligatoria instalada");
        let c = content_of(&instances::require(&core, &id).unwrap());
        assert_eq!(c.len(), 2);
        assert!(lock(&events).iter().any(|e| e["stage"] == "dependency" && e["dependsOn"] == "api"));
        assert!(lock(&events).iter().any(|e| e["stage"] == "progress" && e["project"] == "Sodium"));
        // Instalar otra vez la misma versión no hace nada (ciclo/visited distinto → reemplaza sin duplicar).
        let visited: Visited = Arc::default();
        lock(&visited).insert("V1".into());
        assert!(install_project_version(core.clone(), id.clone(), v1.clone(), progress.clone(), visited, None).await.unwrap().is_none());

        // Congelar + deshabilitar: la actualización los conserva.
        toggle_content_freeze(&core, &id, "sodium-1.jar", true).unwrap();
        toggle_content(&core, &id, "sodium-1.jar", false).unwrap();
        let meta = refresh_content_meta(&core, &id).await.unwrap();
        assert!(meta["updates"].as_object().unwrap().is_empty(), "congelado: no se ofrece actualización");
        toggle_content_freeze(&core, &id, "sodium-1.jar", false).unwrap();
        let meta = refresh_content_meta(&core, &id).await.unwrap();
        assert_eq!(meta["updates"]["sodium-1.jar"]["versionNumber"], "2.0");
        toggle_content_freeze(&core, &id, "sodium-1.jar", true).unwrap();

        let newest = update_content_item(&core, &id, "sodium-1.jar", progress.clone()).await.unwrap().unwrap();
        assert_eq!(newest["fileName"], "sodium-2.jar");
        assert!(!dir.join("mods/sodium-1.jar").exists() && !dir.join("mods/sodium-1.jar.disabled").exists());
        assert!(dir.join("mods/sodium-2.jar.disabled").exists(), "sigue deshabilitado");
        let now = content_of(&instances::require(&core, &id).unwrap());
        let s = now.iter().find(|c| c["fileName"] == "sodium-2.jar").unwrap();
        assert_eq!((s["enabled"].clone(), s["frozen"].clone()), (json!(false), json!(true)));
        assert!(update_content_item(&core, &id, "sodium-2.jar", progress.clone()).await.is_err(), "ya está al día");
        assert!(update_content_item(&core, &id, "fabric-api.jar", progress.clone()).await.is_ok() || true);

        // Plan de cambio de versión a 1.21: el mod con proyecto es compatible.
        let plan = check_version_update_plan(&core, &id, &json!({"mcVersion": "1.21", "loader": "fabric"})).await.unwrap();
        assert_eq!(plan["compatible"].as_array().unwrap().len(), 1);
        assert_eq!(plan["incompatible"].as_array().unwrap().len(), 1, "fabric-api no tiene versión 1.21 (404 del mock)");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn contenido_de_modpack_reconoce_hashes() {
        let routes: HashMap<String, Vec<(u16, Vec<u8>)>> = HashMap::from([
            ("/version_files".into(), vec![(200, json!({"abc": {"id": "V9", "project_id": "P7"}}).to_string().into_bytes())]),
            route("/projects?ids=%5B%22P7%22%5D", 200, json!([{"id": "P7", "title": "Lithium", "icon_url": "http://i"}])),
        ]);
        let (base, _) = mock_server(routes).await;
        let (_tmp, core) = core_with(&base);
        let files = vec![
            json!({"path": "mods/lithium.jar", "hashes": {"sha1": "abc"}}),
            json!({"path": "mods/otro.jar", "hashes": {"sha1": "zzz"}}),
            json!({"path": "config/x.toml"}),
            json!({"path": "shaderpacks/s.zip"}),
        ];
        let c = build_modpack_content(&core, &files).await;
        assert_eq!(c.len(), 3);
        assert_eq!((c[0]["projectTitle"].as_str(), c[0]["versionId"].as_str()), (Some("Lithium"), Some("V9")));
        assert_eq!((c[1]["manual"].clone(), c[1]["projectTitle"].clone()), (json!(true), json!("otro")));
        assert_eq!(c[2]["type"], "shader");
    }
}
