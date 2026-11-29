//! Archivos de una instancia: explorador, editor de texto, capturas, tamaño y
//! duplicado (port de la parte de archivos de src/store/instanceStore.js y de
//! storageInfo.js). Abrir/mostrar en el explorador lo hace `ipc.rs`.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::instances;
use crate::paths::unique_instance_dir;
use crate::state::{lock, Core};

const MAX_EDITABLE_FILE_BYTES: u64 = 4 * 1024 * 1024;
const SIZE_CACHE_TTL: Duration = Duration::from_secs(15);
const OUTSIDE: &str = "Ruta fuera de la carpeta de la instancia.";

pub fn instance_dir(instance: &Value) -> PathBuf {
    PathBuf::from(instance["dir"].as_str().unwrap_or_default())
}

/// `base/relative` normalizado sin tocar el disco. Error si se sale de `base`.
pub fn inside(base: &Path, relative: &str) -> Result<PathBuf, String> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for c in Path::new(relative).components() {
        match c {
            Component::Normal(p) => parts.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop().ok_or(OUTSIDE)?;
            }
            Component::RootDir | Component::Prefix(_) => return Err(OUTSIDE.into()),
        }
    }
    let mut out = base.to_path_buf();
    out.extend(parts);
    Ok(out)
}

/// Ruta absoluta que debe estar dentro de la instancia (capturas).
fn inside_abs(base: &Path, absolute: &str) -> Result<PathBuf, String> {
    let given = Path::new(absolute);
    let rel = given.strip_prefix(base).map_err(|_| OUTSIDE.to_string())?;
    inside(base, &rel.to_string_lossy())
}

fn require_dir(core: &Core, id: &str) -> Result<(Value, PathBuf), String> {
    let instance = instances::require(core, id)?;
    let dir = instance_dir(&instance);
    Ok((instance, dir))
}

fn to_relative(base: &Path, absolute: &Path) -> String {
    absolute
        .strip_prefix(base)
        .map(|p| p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/"))
        .unwrap_or_default()
}

fn ms(t: std::io::Result<std::time::SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn clean_name(raw: &str, msg: &str) -> Result<String, String> {
    let clean = raw.trim();
    if clean.is_empty() || clean.contains('/') || clean.contains('\\') {
        return Err(msg.into());
    }
    Ok(clean.to_string())
}

pub fn list_files(core: &Core, id: &str, relative: &str) -> Result<Value, String> {
    let (_, base) = require_dir(core, id)?;
    let dir = inside(&base, relative)?;
    if !dir.exists() {
        return Err("La carpeta ya no existe.".into());
    }
    if !dir.is_dir() {
        return Err("La ruta no es una carpeta.".into());
    }
    let mut entries: Vec<(bool, String, Value)> = fs::read_dir(&dir)
        .map_err(|e| format!("No se pudo leer la carpeta: {e}"))?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let full = e.path();
            let meta = fs::metadata(&full).ok()?; // sigue symlinks, como statSync
            let is_dir = meta.is_dir();
            let name = e.file_name().to_string_lossy().into_owned();
            let item = json!({
                "name": name,
                "path": to_relative(&base, &full),
                "isDirectory": is_dir,
                "size": if is_dir { Value::Null } else { json!(meta.len()) },
                "itemCount": if is_dir { json!(fs::read_dir(&full).map(|r| r.count()).unwrap_or(0)) } else { Value::Null },
                "created": ms(meta.created()),
                "modified": ms(meta.modified()),
            });
            Some((is_dir, name.to_lowercase(), item))
        })
        .collect();
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(Value::Array(entries.into_iter().map(|e| e.2).collect()))
}

pub fn create_folder(core: &Core, id: &str, relative: &str, name: &str) -> Result<Value, String> {
    let (_, base) = require_dir(core, id)?;
    let clean = clean_name(name, "Nombre de carpeta inválido.")?;
    let target = inside(&base, relative)?.join(&clean);
    if target.exists() {
        return Err("Ya existe algo con ese nombre acá.".into());
    }
    fs::create_dir_all(&target).map_err(|e| format!("No se pudo crear la carpeta: {e}"))?;
    Ok(json!({ "name": clean, "path": to_relative(&base, &target) }))
}

pub fn rename_path(core: &Core, id: &str, relative: &str, new_name: &str) -> Result<Value, String> {
    let (_, base) = require_dir(core, id)?;
    let clean = clean_name(new_name, "Nombre inválido.")?;
    let source = inside(&base, relative)?;
    if !source.exists() {
        return Err("Ya no existe en disco.".into());
    }
    let target = source.parent().unwrap_or(&base).join(&clean);
    if target != source && target.exists() {
        return Err("Ya existe algo con ese nombre acá.".into());
    }
    fs::rename(&source, &target).map_err(|e| format!("No se pudo renombrar: {e}"))?;
    Ok(json!({ "name": clean, "path": to_relative(&base, &target) }))
}

pub fn delete_paths(core: &Core, id: &str, relatives: &[Value]) -> Result<bool, String> {
    let (_, base) = require_dir(core, id)?;
    for rel in relatives {
        let resolved = inside(&base, rel.as_str().unwrap_or_default())?;
        if resolved == base {
            continue; // nunca borrar la raíz misma
        }
        if resolved.is_dir() {
            fs::remove_dir_all(&resolved).map_err(|e| format!("No se pudo borrar {}: {e}", resolved.display()))?;
        } else if resolved.exists() {
            fs::remove_file(&resolved).map_err(|e| format!("No se pudo borrar {}: {e}", resolved.display()))?;
        }
    }
    Ok(true)
}

/// Ruta existente dentro de la instancia (para revelar/abrir).
pub fn existing_path(core: &Core, id: &str, relative: &str) -> Result<PathBuf, String> {
    let (_, base) = require_dir(core, id)?;
    let resolved = inside(&base, relative)?;
    if !resolved.exists() {
        return Err("Ya no existe en disco.".into());
    }
    Ok(resolved)
}

pub fn read_text(core: &Core, id: &str, relative: &str) -> Result<String, String> {
    let (_, base) = require_dir(core, id)?;
    let resolved = inside(&base, relative)?;
    let meta = fs::metadata(&resolved).map_err(|e| format!("No se pudo leer el archivo: {e}"))?;
    if !meta.is_file() {
        return Err("No es un archivo.".into());
    }
    if meta.len() > MAX_EDITABLE_FILE_BYTES {
        return Err("El archivo es demasiado grande para editarlo acá.".into());
    }
    let bytes = fs::read(&resolved).map_err(|e| format!("No se pudo leer el archivo: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn write_text(core: &Core, id: &str, relative: &str, content: &str) -> Result<bool, String> {
    let (_, base) = require_dir(core, id)?;
    let resolved = inside(&base, relative)?;
    fs::write(&resolved, content).map_err(|e| format!("No se pudo guardar el archivo: {e}"))?;
    Ok(true)
}

/// Copia archivos sueltos a `relative` (crea la carpeta si falta). Los que
/// fallan o son carpetas se omiten. Devuelve los nombres copiados.
pub fn import_files(core: &Core, id: &str, relative: &str, files: &[PathBuf], skip_errors: bool) -> Result<Vec<String>, String> {
    let (_, base) = require_dir(core, id)?;
    let target = inside(&base, relative)?;
    fs::create_dir_all(&target).map_err(|e| format!("No se pudo crear {}: {e}", target.display()))?;
    let mut copied = Vec::new();
    for file in files {
        let Some(name) = file.file_name() else { continue };
        let result = if skip_errors && file.is_dir() {
            continue;
        } else {
            fs::copy(file, target.join(name)).map(|_| ())
        };
        match result {
            Ok(()) => copied.push(name.to_string_lossy().into_owned()),
            Err(_) if skip_errors => {}
            Err(e) => return Err(format!("No se pudo copiar {}: {e}", file.display())),
        }
    }
    Ok(copied)
}

/// Carpeta de destino de `instances:importFiles` (se crea si falta).
pub fn import_target(core: &Core, id: &str, relative: &str) -> Result<PathBuf, String> {
    let (_, base) = require_dir(core, id)?;
    let target = inside(&base, relative)?;
    fs::create_dir_all(&target).map_err(|e| format!("No se pudo crear {}: {e}", target.display()))?;
    Ok(target)
}

// ---------------------------------------------------------------------------
// Capturas
// ---------------------------------------------------------------------------

pub fn list_screenshots(core: &Core, id: &str) -> Result<Value, String> {
    let (_, base) = require_dir(core, id)?;
    let dir = base.join("screenshots");
    let Ok(read) = fs::read_dir(&dir) else { return Ok(json!([])) };
    let mut shots: Vec<(f64, Value)> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            if !(lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")) {
                return None;
            }
            let modified = ms(e.metadata().ok()?.modified());
            Some((modified, json!({ "name": name, "path": e.path().to_string_lossy(), "lastModified": modified })))
        })
        .collect();
    shots.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    Ok(Value::Array(shots.into_iter().map(|s| s.1).collect()))
}

/// Valida que `file_path` esté dentro de la instancia y devuelve la ruta.
pub fn screenshot_path(core: &Core, id: &str, file_path: &str) -> Result<PathBuf, String> {
    let (_, base) = require_dir(core, id)?;
    inside_abs(&base, file_path)
}

pub fn delete_screenshot(core: &Core, id: &str, file_path: &str) -> Result<bool, String> {
    let path = screenshot_path(core, id, file_path)?;
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("No se pudo borrar la captura: {e}"))?;
    }
    Ok(true)
}

pub fn read_image_data_url(core: &Core, id: &str, file_path: &str) -> Result<String, String> {
    let path = screenshot_path(core, id, file_path)?;
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mime = if ext == "jpg" { "jpeg".to_string() } else { ext };
    let bytes = fs::read(&path).map_err(|e| format!("No se pudo leer la imagen: {e}"))?;
    Ok(format!("data:image/{mime};base64,{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes)))
}

// ---------------------------------------------------------------------------
// Tamaño de carpetas
// ---------------------------------------------------------------------------

pub fn folder_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(read) = fs::read_dir(&current) else { continue };
        for entry in read.filter_map(Result::ok) {
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(_) => total += entry.metadata().map(|m| m.len()).unwrap_or(0),
                Err(_) => {}
            }
        }
    }
    total
}

fn size_cache() -> &'static Mutex<HashMap<PathBuf, (Instant, u64)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, u64)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Tamaño de la carpeta de la instancia, con caché de 15 s. 0 si no existe.
pub async fn instance_size(core: &Core, id: &str) -> Result<u64, String> {
    let Some(instance) = instances::get(core, id)? else { return Ok(0) };
    let dir = instance_dir(&instance);
    if !dir.exists() {
        return Ok(0);
    }
    if let Some((at, size)) = lock(size_cache()).get(&dir) {
        if at.elapsed() < SIZE_CACHE_TTL {
            return Ok(*size);
        }
    }
    let d = dir.clone();
    let size = tauri::async_runtime::spawn_blocking(move || folder_size(&d)).await.map_err(|e| e.to_string())?;
    lock(size_cache()).insert(dir, (Instant::now(), size));
    Ok(size)
}

pub async fn storage_info(core: &Core) -> Result<Value, String> {
    let roots = [core.dirs.instances.clone(), core.dirs.game.clone(), core.dirs.runtimes.clone()];
    let sizes = tauri::async_runtime::spawn_blocking(move || roots.map(|r| (r.clone(), folder_size(&r))))
        .await
        .map_err(|e| e.to_string())?;
    let item = |(path, bytes): &(PathBuf, u64)| json!({ "path": path.to_string_lossy(), "bytes": bytes });
    Ok(json!({ "instances": item(&sizes[0]), "gameFiles": item(&sizes[1]), "javaRuntimes": item(&sizes[2]) }))
}

// ---------------------------------------------------------------------------
// Duplicar
// ---------------------------------------------------------------------------

pub fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

pub fn duplicate_instance(core: &Core, id: &str) -> Result<Value, String> {
    let source = instances::require(core, id)?;
    let name = format!("{} (copia)", source["name"].as_str().unwrap_or_default());
    let new_dir = unique_instance_dir(&core.dirs.instances, &name);
    let src_dir = instance_dir(&source);
    if src_dir.exists() {
        copy_dir(&src_dir, &new_dir).map_err(|e| format!("No se pudo copiar la instancia: {e}"))?;
    } else {
        fs::create_dir_all(&new_dir).map_err(|e| e.to_string())?;
    }
    let mut copy = source.clone();
    if let Some(m) = copy.as_object_mut() {
        m.insert("id".into(), json!(uuid::Uuid::new_v4().to_string()));
        m.insert("dir".into(), json!(new_dir.to_string_lossy()));
        m.insert("name".into(), json!(name));
        m.insert("createdAt".into(), json!(std::time::SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)));
        m.insert("lastPlayed".into(), Value::Null);
        m.insert("totalPlaytime".into(), json!(0));
    }
    let stored = copy.clone();
    core.instances.update(|m| {
        let mut all = m.get("instances").and_then(|v| v.as_array().cloned()).unwrap_or_default();
        all.push(stored);
        m.insert("instances".into(), Value::Array(all));
    })?;
    Ok(copy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::test_core;

    #[test]
    fn rutas_dentro_de_la_instancia() {
        let base = Path::new("/inst");
        assert_eq!(inside(base, "").unwrap(), PathBuf::from("/inst"));
        assert_eq!(inside(base, "mods/./a/../b.jar").unwrap(), PathBuf::from("/inst/mods/b.jar"));
        for bad in ["..", "../x", "mods/../../x", "/etc/passwd"] {
            assert!(inside(base, bad).is_err(), "{bad}");
        }
        assert!(inside_abs(base, "/inst/screenshots/a.png").is_ok());
        assert!(inside_abs(base, "/inst2/a.png").is_err(), "prefijo parecido pero otra carpeta");
        assert!(inside_abs(base, "/inst/../etc/x").is_err());
    }

    #[test]
    fn explorador_editor_capturas_y_duplicado() {
        let (_tmp, core) = test_core();
        let inst = instances::create(&core, &json!({"name": "Mi mundo", "mcVersion": "1.20.1"})).unwrap();
        let id = inst["id"].as_str().unwrap();
        let dir = instance_dir(&inst);
        fs::write(dir.join("options.txt"), "hola").unwrap();
        fs::create_dir_all(dir.join("screenshots")).unwrap();
        fs::write(dir.join("screenshots/a.png"), [1, 2, 3]).unwrap();
        fs::write(dir.join("screenshots/b.txt"), "x").unwrap();

        // Carpetas primero y luego por nombre sin distinguir mayúsculas.
        let root = list_files(&core, id, "").unwrap();
        let names: Vec<&str> = root.as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(&names[..4], ["datapacks", "mods", "resourcepacks", "screenshots"]);
        assert!(names.contains(&"options.txt"));
        let mods = root.as_array().unwrap().iter().find(|e| e["name"] == "mods").unwrap();
        assert_eq!((mods["isDirectory"].clone(), mods["itemCount"].clone(), mods["size"].clone()), (json!(true), json!(0), Value::Null));
        assert!(list_files(&core, id, "../..").is_err());
        assert!(list_files(&core, id, "options.txt").unwrap_err().contains("no es una carpeta"));

        assert_eq!(create_folder(&core, id, "", "config").unwrap()["path"], "config");
        assert!(create_folder(&core, id, "", "config").unwrap_err().contains("Ya existe"));
        assert!(create_folder(&core, id, "", "a/b").is_err());
        let renamed = rename_path(&core, id, "config", "cfg").unwrap();
        assert_eq!(renamed["path"], "cfg");
        assert!(rename_path(&core, id, "nada", "x").is_err());

        assert_eq!(read_text(&core, id, "options.txt").unwrap(), "hola");
        write_text(&core, id, "options.txt", "chau").unwrap();
        assert_eq!(read_text(&core, id, "options.txt").unwrap(), "chau");
        assert!(read_text(&core, id, "cfg").unwrap_err().contains("No es un archivo"));
        fs::write(dir.join("grande.bin"), vec![0u8; 4 * 1024 * 1024 + 1]).unwrap();
        assert!(read_text(&core, id, "grande.bin").unwrap_err().contains("demasiado grande"));

        let shots = list_screenshots(&core, id).unwrap();
        assert_eq!(shots.as_array().unwrap().len(), 1);
        let shot = shots[0]["path"].as_str().unwrap().to_string();
        assert!(read_image_data_url(&core, id, &shot).unwrap().starts_with("data:image/png;base64,AQID"));
        assert!(read_image_data_url(&core, id, "/etc/passwd").is_err());
        assert!(delete_screenshot(&core, id, &shot).unwrap());
        assert!(!Path::new(&shot).exists());

        let src = _tmp.path().join("suelto.txt");
        fs::write(&src, "s").unwrap();
        let copied = import_files(&core, id, "nueva/sub", &[src.clone(), _tmp.path().to_path_buf()], true).unwrap();
        assert_eq!(copied, ["suelto.txt"]);
        assert!(dir.join("nueva/sub/suelto.txt").exists());

        assert!(instance_size(&core, id).await_ok() > 4 * 1024 * 1024);

        // Duplicar copia todo y resetea tiempo jugado.
        let dup = duplicate_instance(&core, id).unwrap();
        assert_eq!(dup["name"], "Mi mundo (copia)");
        assert_ne!(dup["id"], inst["id"]);
        assert!(instance_dir(&dup).join("options.txt").exists());
        assert_eq!(instances::list(&core).unwrap().len(), 2);

        assert!(delete_paths(&core, id, &[json!("nueva"), json!(""), json!("no-existe")]).unwrap());
        assert!(!dir.join("nueva").exists() && dir.exists(), "la raíz nunca se borra");
        assert!(delete_paths(&core, id, &[json!("../fuera")]).is_err());
    }

    trait AwaitOk {
        fn await_ok(self) -> u64;
    }
    impl<F: std::future::Future<Output = Result<u64, String>>> AwaitOk for F {
        fn await_ok(self) -> u64 {
            tauri::async_runtime::block_on(self).unwrap()
        }
    }
}
