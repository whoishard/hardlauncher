//! Mundos guardados de una instancia (port de la parte de mundos de
//! src/store/instanceStore.js y de src/core/worldNbt.js). Todas las funciones
//! son bloqueantes: `ipc.rs` las corre en un hilo aparte.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};

use crate::files::{copy_dir, folder_size, inside, instance_dir};
use crate::instances;
use crate::nbt::{self, Tag};
use crate::state::Core;
use crate::ziputil;

fn data_mut(root: &mut Tag) -> Result<&mut Tag, String> {
    match root {
        Tag::Compound(tags) => tags
            .iter_mut()
            .find(|(n, t)| n == "Data" && matches!(t, Tag::Compound(_)))
            .map(|(_, t)| t)
            .ok_or_else(|| "level.dat sin sección \"Data\" reconocible.".to_string()),
        _ => Err("level.dat sin sección \"Data\" reconocible.".into()),
    }
}

/// Dificultad como número 0-3, venga como número (formato viejo) o como texto (26.1+).
fn difficulty_value(tag: &Tag) -> Option<f64> {
    match tag {
        Tag::String(s) => match s.to_lowercase().trim_start_matches("minecraft:") {
            "peaceful" => Some(0.0),
            "easy" => Some(1.0),
            "normal" => Some(2.0),
            "hard" => Some(3.0),
            _ => None,
        },
        other => other.as_f64(),
    }
}

const DIFFICULTY_NAMES: [&str; 4] = ["peaceful", "easy", "normal", "hard"];

/// `(nombre de la raíz, raíz, info)` de un level.dat (gzip + NBT).
pub fn read_level(path: &Path) -> Result<(String, Tag, Value), String> {
    let gz = fs::read(path).map_err(|e| format!("No se pudo leer level.dat: {e}"))?;
    let mut raw = Vec::new();
    GzDecoder::new(&gz[..]).read_to_end(&mut raw).map_err(|e| format!("level.dat no es un gzip válido: {e}"))?;
    let (name, mut root) = nbt::parse(&raw)?;
    let data = data_mut(&mut root)?.clone();

    // Desde Minecraft 26.1 la dificultad y el hardcore viven en `difficulty_settings`
    // (con la dificultad como texto: "peaceful", "easy", "normal", "hard").
    let settings = data.get("difficulty_settings");
    let flag_of = |tag: Option<&Tag>| tag.and_then(Tag::as_f64).is_some_and(|v| v != 0.0);
    let difficulty = settings
        .and_then(|s| s.get("difficulty"))
        .or_else(|| data.get("difficulty"))
        .and_then(difficulty_value)
        .or_else(|| data.get("Difficulty").and_then(difficulty_value))
        .unwrap_or(2.0);
    let hardcore = flag_of(data.get("hardcore")) || flag_of(settings.and_then(|s| s.get("hardcore")));
    let allow_commands = flag_of(data.get("allowCommands")) || flag_of(data.get("allow_commands"));
    let game_type = data.get("GameType").or_else(|| data.get("game_type")).and_then(Tag::as_f64).unwrap_or(0.0);
    let seed = data
        .get("RandomSeed")
        .or_else(|| data.get("WorldGenSettings").and_then(|w| w.get("seed")))
        .map(|t| match t {
            Tag::Long(v) => v.to_string(),
            other => other.as_f64().map(|f| f.to_string()).unwrap_or_default(),
        });
    let info = json!({
        "levelName": match data.get("LevelName") { Some(Tag::String(s)) => s.clone(), _ => String::new() },
        "gameType": game_type,
        "difficulty": difficulty,
        "hardcore": hardcore,
        "allowCommands": allow_commands,
        "seed": seed,
        "lastPlayed": data.get("LastPlayed").and_then(Tag::as_f64),
    });
    Ok((name, root, info))
}

fn data_child_mut<'a>(data: &'a mut Tag, name: &str) -> Option<&'a mut Tag> {
    match data {
        Tag::Compound(tags) => tags.iter_mut().find(|(n, _)| n == name).map(|(_, t)| t),
        _ => None,
    }
}

fn set_in(tags: &mut Vec<(String, Tag)>, name: &str, value: Tag) {
    match tags.iter_mut().find(|(n, _)| n == name) {
        Some((_, t)) => *t = value,
        None => tags.push((name.to_string(), value)),
    }
}

/// Aplica `changes` ({levelName, gameType, difficulty, hardcore, allowCommands}).
pub fn write_level(path: &Path, name: &str, mut root: Tag, changes: &Value) -> Result<(), String> {
    {
        let data = data_mut(&mut root)?;
        if let Some(n) = changes["levelName"].as_str() {
            data.set("LevelName", Tag::String(n.to_string()));
        }
        if let Some(v) = changes["gameType"].as_f64() {
            data.set("GameType", Tag::Int(v as i32));
        }
        let new_format = matches!(data.get("difficulty_settings"), Some(Tag::Compound(_)));
        if let Some(v) = changes["difficulty"].as_f64() {
            if new_format {
                let name = DIFFICULTY_NAMES[(v as usize).min(3)];
                if let Some(Tag::Compound(tags)) = data_child_mut(data, "difficulty_settings") {
                    set_in(tags, "difficulty", Tag::String(name.to_string()));
                }
            } else {
                data.set("Difficulty", Tag::Byte(v as i8));
            }
        }
        for key in ["hardcore", "allowCommands"] {
            if let Some(b) = changes.get(key).filter(|v| !v.is_null()) {
                let on = match b {
                    Value::Bool(b) => *b,
                    Value::Number(n) => n.as_f64() != Some(0.0),
                    _ => true,
                };
                if new_format && key == "hardcore" {
                    if let Some(Tag::Compound(tags)) = data_child_mut(data, "difficulty_settings") {
                        set_in(tags, "hardcore", Tag::Byte(on as i8));
                    }
                } else {
                    data.set(key, Tag::Byte(on as i8));
                }
            }
        }
    }
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&nbt::write(name, &root)).map_err(|e| e.to_string())?;
    fs::write(path, gz.finish().map_err(|e| e.to_string())?).map_err(|e| format!("No se pudo guardar level.dat: {e}"))
}

fn ms(t: std::io::Result<std::time::SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn saves_dir(instance: &Value) -> PathBuf {
    instance_dir(instance).join("saves")
}

fn world_entry(saves: &Path, folder: &str) -> Result<Value, String> {
    let path = saves.join(folder);
    let meta = fs::metadata(&path).map_err(|e| format!("No se pudo leer el mundo: {e}"))?;
    let icon = fs::read(path.join("icon.png"))
        .ok()
        .map(|b| format!("data:image/png;base64,{}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b)));
    let level = path.join("level.dat");
    let info = if level.exists() { read_level(&level).ok().map(|(_, _, i)| i) } else { None };
    let display = info.as_ref().and_then(|i| i["levelName"].as_str()).filter(|s| !s.is_empty()).unwrap_or(folder).to_string();
    Ok(json!({
        "name": folder,
        "displayName": display,
        "path": path.to_string_lossy(),
        "lastModified": ms(meta.modified()),
        "size": folder_size(&path),
        "icon": icon,
        "hasNether": path.join("DIM-1").exists(),
        "hasEnd": path.join("DIM1").exists(),
        "info": info,
    }))
}

pub fn list_worlds(core: &Core, id: &str) -> Result<Value, String> {
    let instance = instances::require(core, id)?;
    let saves = saves_dir(&instance);
    let Ok(read) = fs::read_dir(&saves) else { return Ok(json!([])) };
    let mut folders: Vec<String> = read
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    folders.sort();
    let mut worlds: Vec<Value> = folders.iter().filter_map(|f| world_entry(&saves, f).ok()).collect();
    worlds.sort_by(|a, b| b["lastModified"].as_f64().partial_cmp(&a["lastModified"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    Ok(Value::Array(worlds))
}

struct World {
    saves: PathBuf,
    path: PathBuf,
    folder: String,
}

/// `world_path` debe ser una carpeta que cuelgue directamente de `saves/`.
fn resolve_world(core: &Core, id: &str, world_path: &str) -> Result<World, String> {
    let instance = instances::require(core, id)?;
    let saves = saves_dir(&instance);
    let invalid = || "Ruta de mundo inválida.".to_string();
    let rel = Path::new(world_path).strip_prefix(&saves).map_err(|_| invalid())?;
    let path = inside(&saves, &rel.to_string_lossy()).map_err(|_| invalid())?;
    if path.parent() != Some(saves.as_path()) {
        return Err(invalid());
    }
    if !path.is_dir() {
        return Err("El mundo ya no existe en disco.".into());
    }
    let folder = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(World { saves, path, folder })
}

/// Para "abrir carpeta": valida y devuelve la ruta del mundo.
pub fn world_path(core: &Core, id: &str, world_path: &str) -> Result<PathBuf, String> {
    Ok(resolve_world(core, id, world_path)?.path)
}

fn free_name(saves: &Path, base: &str) -> String {
    let mut candidate = base.to_string();
    let mut n = 2;
    while saves.join(&candidate).exists() {
        candidate = format!("{base} ({n})");
        n += 1;
    }
    candidate
}

pub fn import_world(core: &Core, id: &str, source: &str) -> Result<Value, String> {
    let instance = instances::require(core, id)?;
    let saves = saves_dir(&instance);
    fs::create_dir_all(&saves).map_err(|e| format!("No se pudo crear {}: {e}", saves.display()))?;
    let src = Path::new(source);
    let is_zip = source.to_lowercase().ends_with(".zip");
    let base = if is_zip { src.file_stem() } else { src.file_name() }
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Mundo importado".into());
    let folder = free_name(&saves, &base);
    let dest = saves.join(&folder);

    let result = if is_zip {
        let entries = ziputil::entries(src)?;
        let level = entries
            .iter()
            .find(|e| !e.is_dir && (e.name == "level.dat" || e.name.to_lowercase().ends_with("/level.dat")))
            .ok_or("Ese .zip no contiene un mundo de Minecraft válido (no se encontró level.dat).")?;
        let prefix = level.name[..level.name.len() - "level.dat".len()].to_string();
        fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        ziputil::extract_prefixes(src, &[prefix], &dest, None).map(|_| ())
    } else {
        copy_world_folder(src, &dest)
    };
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&dest);
        return Err(e);
    }
    world_entry(&saves, &folder)
}

fn copy_world_folder(src: &Path, dest: &Path) -> Result<(), String> {
    if !src.is_dir() {
        return Err("Arrastrá la carpeta del mundo o un .zip que la contenga.".into());
    }
    let mut root = src.to_path_buf();
    if !root.join("level.dat").exists() {
        let mut children: Vec<PathBuf> = fs::read_dir(src)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        children.sort();
        root = children
            .into_iter()
            .find(|c| c.join("level.dat").exists())
            .ok_or("Esa carpeta no parece ser un mundo de Minecraft (no se encontró level.dat).")?;
    }
    copy_dir(&root, dest).map_err(|e| format!("No se pudo copiar el mundo: {e}"))
}

fn set_level_name(level: &Path, name: &str) {
    if let Ok((root_name, root, _)) = read_level(level) {
        let _ = write_level(level, &root_name, root, &json!({ "levelName": name }));
    }
}

pub fn duplicate_world(core: &Core, id: &str, world_path: &str) -> Result<Value, String> {
    let w = resolve_world(core, id, world_path)?;
    let new_folder = free_name(&w.saves, &format!("{} (copia)", w.folder));
    let new_path = w.saves.join(&new_folder);
    copy_dir(&w.path, &new_path).map_err(|e| format!("No se pudo copiar el mundo: {e}"))?;
    let level = new_path.join("level.dat");
    if level.exists() {
        if let Ok((root_name, root, info)) = read_level(&level) {
            let current = info["levelName"].as_str().filter(|s| !s.is_empty()).unwrap_or(&w.folder).to_string();
            let _ = write_level(&level, &root_name, root, &json!({ "levelName": format!("{current} (copia)") }));
        }
    }
    world_entry(&w.saves, &new_folder)
}

pub fn rename_world(core: &Core, id: &str, world_path: &str, new_name: &str) -> Result<Value, String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err("El nombre no puede estar vacío.".into());
    }
    let safe: String = trimmed.chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
    let w = resolve_world(core, id, world_path)?;
    let mut final_path = w.path.clone();
    if safe != w.folder {
        final_path = w.saves.join(free_name(&w.saves, &safe));
        fs::rename(&w.path, &final_path).map_err(|e| format!("No se pudo renombrar el mundo: {e}"))?;
    }
    let level = final_path.join("level.dat");
    if level.exists() {
        set_level_name(&level, trimmed);
    }
    world_entry(&w.saves, &final_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
}

pub fn update_world_settings(core: &Core, id: &str, world_path: &str, changes: &Value) -> Result<Value, String> {
    let w = resolve_world(core, id, world_path)?;
    let level = w.path.join("level.dat");
    if !level.exists() {
        return Err("Este mundo no tiene un level.dat legible.".into());
    }
    let (name, root, _) = read_level(&level)?;
    write_level(&level, &name, root, changes)?;
    world_entry(&w.saves, &w.folder)
}

pub fn delete_world(core: &Core, id: &str, world_path: &str) -> Result<bool, String> {
    let w = resolve_world(core, id, world_path)?;
    fs::remove_dir_all(&w.path).map_err(|e| format!("No se pudo borrar el mundo: {e}"))?;
    Ok(true)
}

fn add_folder(zip: &mut zip::ZipWriter<fs::File>, dir: &Path, prefix: &str) -> Result<(), String> {
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut entries: Vec<_> = fs::read_dir(dir).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let name = format!("{prefix}/{}", e.file_name().to_string_lossy());
        if e.file_type().map_err(|e| e.to_string())?.is_dir() {
            add_folder(zip, &e.path(), &name)?;
        } else {
            zip.start_file(&name, opts).map_err(|e| e.to_string())?;
            let mut f = fs::File::open(e.path()).map_err(|e| format!("No se pudo leer {name}: {e}"))?;
            std::io::copy(&mut f, zip).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Zip con la estructura de un servidor: world/, world_nether/DIM-1, world_the_end/DIM1.
pub fn export_for_server(core: &Core, id: &str, world_path: &str, dest_zip: &Path) -> Result<Value, String> {
    let w = resolve_world(core, id, world_path)?;
    let file = fs::File::create(dest_zip).map_err(|e| format!("No se pudo crear {}: {e}", dest_zip.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut top: Vec<_> = fs::read_dir(&w.path).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
    top.sort_by_key(|e| e.file_name());
    for e in top {
        let name = e.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), "DIM-1" | "DIM1" | "session.lock") {
            continue;
        }
        if e.file_type().map_err(|e| e.to_string())?.is_dir() {
            add_folder(&mut zip, &e.path(), &format!("world/{name}"))?;
        } else {
            zip.start_file(format!("world/{name}"), opts).map_err(|e| e.to_string())?;
            let mut f = fs::File::open(e.path()).map_err(|e| e.to_string())?;
            std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
        }
    }
    if w.path.join("DIM-1").exists() {
        add_folder(&mut zip, &w.path.join("DIM-1"), "world_nether/DIM-1")?;
    }
    if w.path.join("DIM1").exists() {
        add_folder(&mut zip, &w.path.join("DIM1"), "world_the_end/DIM1")?;
    }
    zip.finish().map_err(|e| e.to_string())?;
    let size = fs::metadata(dest_zip).map(|m| m.len()).unwrap_or(0);
    Ok(json!({ "path": dest_zip.to_string_lossy(), "size": size }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::test_core;
    use crate::ziputil::tests::make_zip;

    fn data_child<'a>(root: &'a Tag, name: &str) -> Option<&'a Tag> {
        root.get(name)
    }

    pub(crate) fn make_level(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        let root = Tag::Compound(vec![(
            "Data".into(),
            Tag::Compound(vec![
                ("LevelName".into(), Tag::String(name.into())),
                ("GameType".into(), Tag::Int(1)),
                ("Difficulty".into(), Tag::Byte(3)),
                ("hardcore".into(), Tag::Byte(0)),
                ("RandomSeed".into(), Tag::Long(-4172144997902289642)),
                ("LastPlayed".into(), Tag::Long(1_700_000_000_000)),
                ("Version".into(), Tag::Compound(vec![("Name".into(), Tag::String("1.20.1".into()))])),
            ]),
        )]);
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&nbt::write("", &root)).unwrap();
        fs::write(dir.join("level.dat"), gz.finish().unwrap()).unwrap();
    }

    /// Formato de Minecraft 26.1+: dificultad (texto) y hardcore dentro de `difficulty_settings`.
    #[test]
    fn level_dat_formato_26() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Tag::Compound(vec![(
            "Data".into(),
            Tag::Compound(vec![
                ("LevelName".into(), Tag::String("Hardcore 26".into())),
                ("GameType".into(), Tag::Int(0)),
                (
                    "difficulty_settings".into(),
                    Tag::Compound(vec![
                        ("difficulty".into(), Tag::String("hard".into())),
                        ("hardcore".into(), Tag::Byte(1)),
                        ("locked".into(), Tag::Byte(0)),
                    ]),
                ),
            ]),
        )]);
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&nbt::write("", &root)).unwrap();
        let level = tmp.path().join("level.dat");
        fs::write(&level, gz.finish().unwrap()).unwrap();

        let (name, root, info) = read_level(&level).unwrap();
        assert_eq!((info["difficulty"].as_f64(), info["hardcore"].as_bool(), info["gameType"].as_f64()), (Some(3.0), Some(true), Some(0.0)));

        // Al editar se escribe en el mismo lugar (no se crean las claves viejas).
        write_level(&level, &name, root, &json!({"difficulty": 1, "hardcore": false})).unwrap();
        let (_, root, info) = read_level(&level).unwrap();
        assert_eq!((info["difficulty"].as_f64(), info["hardcore"].as_bool()), (Some(1.0), Some(false)));
        let data = data_child(&root, "Data").unwrap();
        assert!(data.get("Difficulty").is_none() && data.get("hardcore").is_none());
        assert!(matches!(data.get("difficulty_settings").and_then(|s| s.get("difficulty")), Some(Tag::String(d)) if d == "easy"));
    }

    #[test]
    fn lee_y_escribe_level_dat() {
        let tmp = tempfile::tempdir().unwrap();
        make_level(tmp.path(), "Mi Mundo");
        let level = tmp.path().join("level.dat");
        let (name, root, info) = read_level(&level).unwrap();
        assert_eq!(info, json!({
            "levelName": "Mi Mundo", "gameType": 1.0, "difficulty": 3.0, "hardcore": false, "allowCommands": false,
            "seed": "-4172144997902289642", "lastPlayed": 1.7e12,
        }));
        write_level(&level, &name, root, &json!({"levelName": "Otro", "gameType": 0, "difficulty": 1, "hardcore": true, "allowCommands": true})).unwrap();
        let (_, root2, info2) = read_level(&level).unwrap();
        assert_eq!((info2["levelName"].as_str(), info2["gameType"].as_f64(), info2["difficulty"].as_f64(), info2["hardcore"].as_bool(), info2["allowCommands"].as_bool()),
                   (Some("Otro"), Some(0.0), Some(1.0), Some(true), Some(true)));
        // Lo que no se tocó sigue ahí (Version, seed).
        assert_eq!(root2.get("Data").unwrap().get("Version").unwrap().get("Name"), Some(&Tag::String("1.20.1".into())));
        assert_eq!(info2["seed"], "-4172144997902289642");
        fs::write(&level, b"basura").unwrap();
        assert!(read_level(&level).is_err());
    }

    #[test]
    fn ciclo_de_mundos() {
        let (tmp, core) = test_core();
        let inst = instances::create(&core, &json!({"name": "W", "mcVersion": "1.20.1"})).unwrap();
        let id = inst["id"].as_str().unwrap();
        let saves = saves_dir(&inst);
        assert_eq!(list_worlds(&core, id).unwrap(), json!([]));

        // Importar carpeta con el mundo dentro de otra carpeta.
        let src = tmp.path().join("descarga");
        make_level(&src.join("Aventura"), "Aventura Épica");
        fs::create_dir_all(src.join("Aventura/DIM-1")).unwrap();
        fs::write(src.join("Aventura/icon.png"), [137, 80]).unwrap();
        fs::write(src.join("Aventura/session.lock"), "x").unwrap();
        fs::write(src.join("Aventura/DIM-1/n.dat"), "n").unwrap();
        let w = import_world(&core, id, src.to_str().unwrap()).unwrap();
        assert_eq!((w["name"].as_str(), w["displayName"].as_str(), w["hasNether"].clone(), w["hasEnd"].clone()), (Some("descarga"), Some("Aventura Épica"), json!(true), json!(false)));
        assert!(w["icon"].as_str().unwrap().starts_with("data:image/png;base64,"));
        // Otra vez: nombre libre con sufijo.
        assert_eq!(import_world(&core, id, src.to_str().unwrap()).unwrap()["name"], "descarga (2)");
        assert!(import_world(&core, id, tmp.path().join("vacia").to_str().unwrap()).is_err());
        fs::create_dir_all(tmp.path().join("vacia")).unwrap();
        assert!(import_world(&core, id, tmp.path().join("vacia").to_str().unwrap()).unwrap_err().contains("level.dat"));

        // Importar zip con prefijo.
        let zip_path = tmp.path().join("Mundo Zip.zip");
        make_zip(&zip_path, &[("raiz/level.dat", "no gzip"), ("raiz/region/r.0.0.mca", "R"), ("otro/x", "x")]);
        let wz = import_world(&core, id, zip_path.to_str().unwrap()).unwrap();
        assert_eq!(wz["name"], "Mundo Zip");
        assert!(saves.join("Mundo Zip/region/r.0.0.mca").exists() && !saves.join("Mundo Zip/otro").exists());
        assert_eq!(wz["info"], Value::Null, "level.dat ilegible → sin info, pero el mundo se lista");
        let sin = tmp.path().join("sin.zip");
        make_zip(&sin, &[("a.txt", "a")]);
        assert!(import_world(&core, id, sin.to_str().unwrap()).unwrap_err().contains("level.dat"));
        assert!(!saves.join("sin").exists(), "no deja carpetas a medias");

        let path = saves.join("descarga");
        let path = path.to_str().unwrap();
        let dup = duplicate_world(&core, id, path).unwrap();
        assert_eq!((dup["name"].as_str(), dup["displayName"].as_str()), (Some("descarga (copia)"), Some("Aventura Épica (copia)")));

        let ren = rename_world(&core, id, path, "  Nuevo: nombre? ").unwrap();
        assert_eq!((ren["name"].as_str(), ren["displayName"].as_str()), (Some("Nuevo_ nombre_"), Some("Nuevo: nombre?")));
        assert!(rename_world(&core, id, saves.join("Nuevo_ nombre_").to_str().unwrap(), "  ").is_err());
        assert!(rename_world(&core, id, path, "x").unwrap_err().contains("ya no existe"));

        let np = saves.join("Nuevo_ nombre_");
        let upd = update_world_settings(&core, id, np.to_str().unwrap(), &json!({"gameType": 2, "hardcore": true})).unwrap();
        assert_eq!((upd["info"]["gameType"].as_f64(), upd["info"]["hardcore"].as_bool()), (Some(2.0), Some(true)));
        assert!(update_world_settings(&core, id, saves.join("Mundo Zip").to_str().unwrap(), &json!({})).is_err(), "level.dat roto");

        // Rutas fuera de saves/ se rechazan.
        for bad in [tmp.path().to_str().unwrap().to_string(), saves.join("../x").to_string_lossy().into(), saves.join("a/b").to_string_lossy().into(), "relativa".to_string()] {
            assert!(delete_world(&core, id, &bad).is_err(), "{bad}");
        }

        // Exportar para servidor.
        let out = tmp.path().join("out.zip");
        let r = export_for_server(&core, id, np.to_str().unwrap(), &out).unwrap();
        assert!(r["size"].as_u64().unwrap() > 0);
        let names: Vec<String> = ziputil::entries(&out).unwrap().into_iter().map(|e| e.name).collect();
        assert!(names.contains(&"world/level.dat".to_string()));
        assert!(names.contains(&"world_nether/DIM-1/n.dat".to_string()));
        assert!(!names.iter().any(|n| n.contains("session.lock")));

        assert!(delete_world(&core, id, np.to_str().unwrap()).unwrap());
        assert!(!np.exists());
        assert_eq!(list_worlds(&core, id).unwrap().as_array().unwrap().len(), 4 - 1);
    }
}
