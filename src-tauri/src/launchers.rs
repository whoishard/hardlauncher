//! Importar instancias de otros launchers (port de src/core/launcherImporter.js):
//! Prism, MultiMC, PolyMC, CurseForge y Modrinth App (perfiles con `profile.json`).
//!
//! Los perfiles de Modrinth App guardados solo en `app.db` (SQLite) se leen con
//! `modrinthdb.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::download::Progress;
use crate::instances;
use crate::modrinthdb::{self, DbProfiles};
use crate::state::Core;

const DATA_FOLDERS: [&str; 6] = ["mods", "config", "resourcepacks", "shaderpacks", "saves", "screenshots"];
const LOADERS: [&str; 4] = ["fabric", "quilt", "forge", "neoforge"];

#[derive(Debug, Clone, PartialEq)]
pub struct Detected {
    pub name: String,
    pub mc_version: String,
    pub loader: String,
    pub loader_version: Option<String>,
    pub game_dir: PathBuf,
    pub format: &'static str,
}

fn mmc_loader(uid: &str) -> Option<&'static str> {
    match uid {
        "net.fabricmc.fabric-loader" => Some("fabric"),
        "org.quiltmc.quilt-loader" => Some("quilt"),
        "net.minecraftforge" => Some("forge"),
        "net.neoforged" => Some("neoforge"),
        _ => None,
    }
}

fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(&text)).ok()
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn base_name(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn known_loader(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if LOADERS.contains(&lower.as_str()) { lower } else { "vanilla".into() }
}

/// Reconoce una carpeta de instancia (el equivalente a `detectInstance` sin app.db).
pub fn detect_instance(dir: &Path) -> Option<Detected> {
    let mmc = dir.join("mmc-pack.json");
    if mmc.exists() {
        let pack = read_json(&mmc)?;
        let components = pack["components"].as_array().cloned().unwrap_or_default();
        let mc = components.iter().find(|c| c["uid"] == "net.minecraft")?;
        let mc_version = text(&mc["version"])?.to_string();
        let loader_component = components.iter().find(|c| c["uid"].as_str().and_then(mmc_loader).is_some());

        let mut name = base_name(dir);
        if let Ok(cfg) = fs::read_to_string(dir.join("instance.cfg")) {
            if let Some(n) = cfg.lines().find_map(|l| l.strip_prefix("name=")).map(str::trim).filter(|n| !n.is_empty()) {
                name = n.to_string();
            }
        }
        let game_dir = [".minecraft", "minecraft"].iter().map(|d| dir.join(d)).find(|p| p.exists()).unwrap_or_else(|| dir.to_path_buf());
        return Some(Detected {
            name,
            mc_version,
            loader: loader_component.and_then(|c| c["uid"].as_str().and_then(mmc_loader)).unwrap_or("vanilla").to_string(),
            loader_version: loader_component.and_then(|c| text(&c["version"])).map(str::to_owned),
            game_dir,
            format: "Prism Launcher / MultiMC",
        });
    }

    let cf = dir.join("minecraftinstance.json");
    if cf.exists() {
        let data = read_json(&cf)?;
        let mc_version = text(&data["baseModLoader"]["minecraftVersion"]).or_else(|| text(&data["gameVersion"]))?.to_string();
        let loader_name = data["baseModLoader"]["name"].as_str().unwrap_or("").to_lowercase();
        let loader = ["fabric", "quilt", "neoforge", "forge"].iter().find(|l| loader_name.contains(**l)).copied().unwrap_or("vanilla");
        let raw_version = text(&data["baseModLoader"]["forgeVersion"]).or_else(|| text(&data["baseModLoader"]["name"])).unwrap_or("");
        // `.replace(/^.*-/, '')`: se queda con lo que va después del último guion.
        let version = raw_version.rsplit('-').next().unwrap_or("");
        return Some(Detected {
            name: text(&data["name"]).map(str::to_owned).unwrap_or_else(|| base_name(dir)),
            mc_version,
            loader: loader.into(),
            loader_version: (!version.is_empty()).then(|| version.to_string()),
            game_dir: dir.to_path_buf(),
            format: "CurseForge",
        });
    }

    let mr = dir.join("profile.json");
    if mr.exists() {
        let data = read_json(&mr)?;
        let meta = if data["metadata"].is_object() { &data["metadata"] } else { &data };
        let mc_version = text(&meta["game_version"]).or_else(|| text(&data["game_version"]))?.to_string();
        let loader_raw = text(&meta["loader"]).or_else(|| text(&data["loader"])).unwrap_or("vanilla");
        let lv = if meta["loader_version"].is_null() || meta["loader_version"] == json!(false) { &data["loader_version"] } else { &meta["loader_version"] };
        let loader_version = match lv {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            Value::Object(_) => text(&lv["id"]).or_else(|| text(&lv["version"])).map(str::to_owned),
            _ => None,
        };
        return Some(Detected {
            name: text(&meta["name"]).or_else(|| text(&data["name"])).map(str::to_owned).unwrap_or_else(|| base_name(dir)),
            mc_version,
            loader: known_loader(loader_raw),
            loader_version,
            game_dir: dir.to_path_buf(),
            format: "Modrinth App",
        });
    }
    None
}

/// Como `detect_instance`, pero si no es un formato conocido mira los perfiles
/// del `app.db` de Modrinth App (por nombre de carpeta).
fn detect_with_db(dir: &Path, db: Option<&DbProfiles>) -> Option<Detected> {
    detect_instance(dir).or_else(|| {
        let p = db?.get(&base_name(dir))?;
        Some(Detected {
            name: p.name.clone(),
            mc_version: p.mc_version.clone(),
            loader: p.loader.clone(),
            loader_version: p.loader_version.clone(),
            game_dir: dir.to_path_buf(),
            format: "Modrinth App",
        })
    })
}

fn subfolder_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn scanned(dir: &Path, d: &Detected) -> Value {
    json!({
        "dir": dir.to_string_lossy(), "name": d.name, "mcVersion": d.mc_version,
        "loader": d.loader, "loaderVersion": d.loader_version, "format": d.format,
    })
}

/// Busca instancias en `root` (que puede ser una instancia o una carpeta con varias).
pub fn scan_launcher_path(root: &Path) -> Result<Vec<Value>, String> {
    scan_with_debug(root).map(|(found, _)| found)
}

/// Lo mismo, más los mensajes de diagnóstico (por qué no se encontró algo).
pub fn scan_with_debug(root: &Path) -> Result<(Vec<Value>, Vec<String>), String> {
    if !root.exists() {
        return Err("Esa ruta no existe.".into());
    }
    if !root.is_dir() {
        return Err("La ruta debe ser una carpeta.".into());
    }
    let names = subfolder_names(root);
    let db = modrinthdb::load(root, &names);
    let mut debug: Vec<String> = db.as_ref().map(|d| d.diagnostics.clone()).unwrap_or_default();

    if let Some(d) = detect_with_db(root, db.as_ref()) {
        return Ok((vec![scanned(root, &d)], debug));
    }
    let found: Vec<Value> = names
        .iter()
        .filter_map(|n| {
            let sub = root.join(n);
            detect_with_db(&sub, db.as_ref()).map(|d| scanned(&sub, &d))
        })
        .collect();

    if let Some(db) = db.as_ref().filter(|d| found.is_empty() && d.profile_count > 0) {
        debug.push(format!(
            "app.db tiene {} perfil(es) (claves: {}) (columna usada como clave: \"{}\", elegida por {}) pero ninguna coincide con las carpetas reales de \"{}\" ({}).",
            db.profile_count,
            db.raw_keys.join(", "),
            db.key_column,
            db.key_source,
            root.display(),
            if names.is_empty() { "(vacía)".to_string() } else { names.join(", ") },
        ));
        if !db.raw_rows.is_empty() {
            debug.push(format!(
                "Contenido crudo de la tabla de perfiles (para diagnosticar qué columna guarda de verdad el nombre de carpeta): {}",
                Value::Array(db.raw_rows.clone())
            ));
        }
        if let Some(schema) = db.schema_text.as_ref().filter(|_| db.key_source != "disco") {
            debug.push(format!("Esquema completo de app.db (todas las tablas): {schema}"));
        }
    }
    Ok((found, debug))
}

struct Definition {
    id: &'static str,
    name: &'static str,
    icon: &'static str,
    candidates: Vec<PathBuf>,
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn definitions() -> Vec<Definition> {
    let home = env_path(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).or_else(|| env_path("HOME")).unwrap_or_default();
    let app_data = env_path("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"));
    let mac = home.join("Library").join("Application Support");
    let share = home.join(".local").join("share");
    let pick = |win: Vec<PathBuf>, mac_p: Vec<PathBuf>, linux: Vec<PathBuf>| {
        if cfg!(windows) { win } else if cfg!(target_os = "macos") { mac_p } else { linux }
    };
    vec![
        Definition { id: "prism", name: "Prism Launcher", icon: "layers", candidates: pick(
            vec![app_data.join("PrismLauncher/instances")],
            vec![mac.join("PrismLauncher/instances")],
            vec![share.join("PrismLauncher/instances"), home.join(".var/app/org.prismlauncher.PrismLauncher/data/PrismLauncher/instances")],
        ) },
        Definition { id: "multimc", name: "MultiMC", icon: "layers", candidates: pick(
            vec![app_data.join("MultiMC/instances")], vec![mac.join("multimc/instances")], vec![share.join("multimc/instances")],
        ) },
        Definition { id: "polymc", name: "PolyMC", icon: "layers", candidates: pick(
            vec![app_data.join("PolyMC/instances")], vec![mac.join("PolyMC/instances")], vec![share.join("polymc/instances")],
        ) },
        Definition { id: "curseforge", name: "CurseForge", icon: "flame", candidates: pick(
            vec![home.join("curseforge/minecraft/Instances")], vec![home.join("Documents/curseforge/minecraft/Instances")], vec![],
        ) },
        Definition { id: "modrinth", name: "Modrinth App", icon: "compass", candidates: pick(
            vec![app_data.join("ModrinthApp/profiles"), app_data.join("com.modrinth.theseus/profiles")],
            vec![mac.join("ModrinthApp/profiles"), mac.join("com.modrinth.theseus/profiles")],
            vec![share.join("ModrinthApp/profiles"), home.join(".config/com.modrinth.theseus/profiles"), home.join(".var/app/com.modrinth.ModrinthApp/data/ModrinthApp/profiles")],
        ) },
    ]
}

/// Launchers instalados en este equipo y las instancias que se pueden importar.
pub fn detect_installed() -> Value {
    detect_in(definitions())
}

fn detect_in(defs: Vec<Definition>) -> Value {
    let mut results = Vec::new();
    for def in defs {
        let Some(path) = def.candidates.iter().find(|p| p.is_dir()) else { continue };
        let (instances, debug) = match scan_with_debug(path) {
            Ok(found) => found,
            Err(e) => (Vec::new(), vec![format!("Error escaneando {}: {e}", path.display())]),
        };
        results.push(json!({
            "id": def.id, "name": def.name, "icon": def.icon, "path": path.to_string_lossy(),
            "debug": debug, "instances": instances,
        }));
    }
    Value::Array(results)
}

fn files_recursive(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else { continue };
        for e in read.filter_map(Result::ok) {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => out.push(e.path()),
                _ => {}
            }
        }
    }
    out
}

/// Copia (o mueve, si se puede) mods, config, saves... con 4 hilos.
fn copy_game_data(source: &Path, dest: &Path, progress: &Progress, label: &str, mv: bool) {
    let mut jobs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for folder in DATA_FOLDERS {
        let (src, dst) = (source.join(folder), dest.join(folder));
        if !src.exists() {
            continue;
        }
        if mv && !dst.exists() && fs::rename(&src, &dst).is_ok() {
            continue;
        }
        for file in files_recursive(&src) {
            let rel = file.strip_prefix(&src).unwrap_or(&file).to_path_buf();
            jobs.push((file, dst.join(rel)));
        }
    }
    if jobs.is_empty() {
        return;
    }
    let (next, done, failed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let total = jobs.len();
    std::thread::scope(|scope| {
        for _ in 0..4.min(total) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some((from, to)) = jobs.get(i) else { break };
                let result = to.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::copy(from, to).map(|_| ()));
                if let Err(e) = result {
                    if failed.fetch_add(1, Ordering::SeqCst) < 5 {
                        progress(json!({ "stage": "warning", "message": format!("No se pudo copiar {}: {e}", base_name(from)) }));
                    }
                }
                let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                if n % 25 == 0 || n == total {
                    progress(json!({ "stage": "extracting", "project": label, "file": format!("{n}/{total}") }));
                }
            });
        }
    });
    let failed = failed.load(Ordering::SeqCst);
    if failed > 5 {
        progress(json!({ "stage": "warning", "message": format!("Otros {} archivos no se pudieron copiar.", failed - 5) }));
    }
}

pub async fn import_selected(core: &Arc<Core>, dirs: Vec<PathBuf>, progress: Progress, mv: bool) -> Result<Vec<Value>, String> {
    let mut imported = Vec::new();
    let mut db_cache: std::collections::HashMap<PathBuf, Option<DbProfiles>> = std::collections::HashMap::new();
    for dir in dirs {
        let parent = dir.parent().map(Path::to_path_buf).unwrap_or_default();
        let db = db_cache.entry(parent.clone()).or_insert_with(|| modrinthdb::load(&parent, &subfolder_names(&parent)));
        let Some(d) = detect_with_db(&dir, db.as_ref()) else { continue };
        progress(json!({ "stage": "importing", "name": d.name, "format": d.format }));
        let instance = instances::create(
            core,
            &json!({ "name": d.name, "mcVersion": d.mc_version, "loader": d.loader, "loaderVersion": d.loader_version }),
        )?;
        let dest = PathBuf::from(instance["dir"].as_str().unwrap_or_default());
        let (p, name) = (progress.clone(), d.name.clone());
        tauri::async_runtime::spawn_blocking(move || copy_game_data(&d.game_dir, &dest, &p, &name, mv))
            .await
            .map_err(|e| e.to_string())?;
        imported.push(instance);
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn put(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn reconoce_cada_formato() {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path();
        put(&r.join("prism/mmc-pack.json"), &json!({"components": [
            {"uid": "net.minecraft", "version": "1.20.1"}, {"uid": "net.fabricmc.fabric-loader", "version": "0.15.7"}]}).to_string());
        put(&r.join("prism/instance.cfg"), "InstanceType=OneSix\nname= Mi Prism \n");
        fs::create_dir_all(r.join("prism/.minecraft")).unwrap();
        put(&r.join("cf/minecraftinstance.json"), &json!({"name": "CF Pack", "baseModLoader": {"name": "forge-47.2.0", "minecraftVersion": "1.20.1", "forgeVersion": "47.2.0"}}).to_string());
        put(&r.join("cf2/minecraftinstance.json"), &json!({"gameVersion": "1.12.2", "baseModLoader": {"name": "neoforge-21.1.5", "minecraftVersion": "1.21.1"}}).to_string());
        put(&r.join("mr/profile.json"), &json!({"metadata": {"name": "MR", "game_version": "1.19.4", "loader": "Quilt", "loader_version": {"id": "0.20.0"}}}).to_string());
        put(&r.join("roto/mmc-pack.json"), "{ no es json");
        put(&r.join("sin-nada/leeme.txt"), "x");

        let p = detect_instance(&r.join("prism")).unwrap();
        assert_eq!((p.name.as_str(), p.mc_version.as_str(), p.loader.as_str(), p.loader_version.as_deref()), ("Mi Prism", "1.20.1", "fabric", Some("0.15.7")));
        assert_eq!(p.game_dir, r.join("prism/.minecraft"));
        let c = detect_instance(&r.join("cf")).unwrap();
        assert_eq!((c.loader.as_str(), c.loader_version.as_deref(), c.format), ("forge", Some("47.2.0"), "CurseForge"));
        let c2 = detect_instance(&r.join("cf2")).unwrap();
        assert_eq!((c2.mc_version.as_str(), c2.loader.as_str(), c2.loader_version.as_deref()), ("1.21.1", "neoforge", Some("21.1.5")));
        let m = detect_instance(&r.join("mr")).unwrap();
        assert_eq!((m.name.as_str(), m.loader.as_str(), m.loader_version.as_deref()), ("MR", "quilt", Some("0.20.0")));
        assert!(detect_instance(&r.join("roto")).is_none());
        assert!(detect_instance(&r.join("sin-nada")).is_none());

        let found = scan_launcher_path(r).unwrap();
        let names: Vec<&str> = found.iter().map(|f| f["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["CF Pack", "cf2", "MR", "Mi Prism"]);
        assert_eq!(scan_launcher_path(&r.join("prism")).unwrap().len(), 1, "una instancia directa");
        assert!(scan_launcher_path(&r.join("nope")).is_err());
        assert!(scan_launcher_path(&r.join("prism/instance.cfg")).is_err());

        let listed = detect_in(vec![Definition { id: "prism", name: "Prism", icon: "layers", candidates: vec![r.join("x"), r.to_path_buf()] }]);
        assert_eq!(listed[0]["instances"].as_array().unwrap().len(), 4);
        assert_eq!(listed[0]["path"], r.to_string_lossy().as_ref());

        put(&r.join("vacio/app.db"), "sqlite");
        fs::create_dir_all(r.join("vacio/profiles")).unwrap();
        let d = detect_in(vec![Definition { id: "modrinth", name: "M", icon: "compass", candidates: vec![r.join("vacio/profiles")] }]);
        assert!(d[0]["debug"][0].as_str().unwrap().contains("app.db"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn modrinth_app_db() {
        let (tmp, core) = crate::accounts::tests::test_core();
        let root = tmp.path().join("ModrinthApp");
        put(&root.join("profiles/Pack Uno/mods/m.jar"), "m");
        fs::create_dir_all(root.join("profiles/Sin Base")).unwrap();
        rusqlite::Connection::open(root.join("app.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE instances (id TEXT, path TEXT, name TEXT, install_stage TEXT);
                 CREATE TABLE instance_content_sets (instance_id TEXT, game_version TEXT, loader TEXT, loader_version TEXT, modified INTEGER);
                 INSERT INTO instances VALUES ('7','Pack Uno','Mi Pack Uno','installed');
                 INSERT INTO instance_content_sets VALUES ('7','1.20.1','fabric','0.15.7',1);",
            )
            .unwrap();

        let (found, debug) = scan_with_debug(&root.join("profiles")).unwrap();
        assert!(debug.is_empty(), "{debug:?}");
        assert_eq!(found.len(), 1);
        assert_eq!((found[0]["name"].as_str(), found[0]["mcVersion"].as_str(), found[0]["loader"].as_str()), (Some("Mi Pack Uno"), Some("1.20.1"), Some("fabric")));
        assert_eq!(found[0]["format"], "Modrinth App");

        let progress: Progress = Arc::new(|_| {});
        let out = import_selected(&core, vec![root.join("profiles/Pack Uno")], progress, false).await.unwrap();
        assert_eq!(out.len(), 1);
        let dir = PathBuf::from(out[0]["dir"].as_str().unwrap());
        assert_eq!(fs::read_to_string(dir.join("mods/m.jar")).unwrap(), "m");
        assert_eq!(out[0]["loader"], "fabric");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn importa_y_copia_datos() {
        let (tmp, core) = {
            let (t, c) = crate::accounts::tests::test_core();
            (t, c)
        };
        let src = tmp.path().join("origen/Pack");
        put(&src.join("mmc-pack.json"), &json!({"components": [{"uid": "net.minecraft", "version": "1.20.1"}]}).to_string());
        put(&src.join(".minecraft/mods/a.jar"), "a");
        put(&src.join(".minecraft/config/c/d.toml"), "d");
        put(&src.join(".minecraft/saves/Mundo/level.dat"), "L");
        put(&src.join(".minecraft/logs/latest.log"), "no se copia");

        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        let progress: Progress = Arc::new(move |p| sink.lock().unwrap().push(p));
        let out = import_selected(&core, vec![src.clone(), tmp.path().join("no-existe")], progress.clone(), false).await.unwrap();
        assert_eq!(out.len(), 1);
        let dir = PathBuf::from(out[0]["dir"].as_str().unwrap());
        assert_eq!(out[0]["name"], "Pack");
        assert_eq!(fs::read_to_string(dir.join("mods/a.jar")).unwrap(), "a");
        assert_eq!(fs::read_to_string(dir.join("config/c/d.toml")).unwrap(), "d");
        assert!(dir.join("saves/Mundo/level.dat").exists());
        assert!(!dir.join("logs").exists());
        assert!(src.join(".minecraft/mods/a.jar").exists(), "copiar no borra el origen");
        {
            let ev = events.lock().unwrap();
            assert!(ev.iter().any(|e| e["stage"] == "importing" && e["format"] == "Prism Launcher / MultiMC"));
            assert!(ev.iter().any(|e| e["stage"] == "extracting" && e["file"] == "3/3"));
        }

        // Mover: lo que no choca con carpetas ya creadas se renombra.
        let out2 = import_selected(&core, vec![src.clone()], progress, true).await.unwrap();
        let dir2 = PathBuf::from(out2[0]["dir"].as_str().unwrap());
        assert!(dir2.join("saves/Mundo/level.dat").exists());
        assert!(!src.join(".minecraft/saves").exists(), "saves se movió");
        assert!(dir2.join("mods/a.jar").exists());
    }
}
