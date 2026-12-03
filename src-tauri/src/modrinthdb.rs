//! Perfiles de Modrinth App guardados en su base SQLite `app.db`
//! (port de loadModrinthDbProfiles de src/core/launcherImporter.js).
//!
//! Esquema actual (confirmado con un `app.db` real): `instances` tiene la
//! carpeta (`path`), el nombre y el estado de instalación; `instance_content_sets`
//! tiene versión de Minecraft y loader, indexada por `instance_id`. Para
//! versiones distintas se prueba además una detección genérica: la tabla cuya
//! columna coincide con las carpetas reales del disco.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};

const LOADERS: [&str; 4] = ["fabric", "quilt", "forge", "neoforge"];

const KEY_COLS: [&str; 5] = ["path", "id", "profile_path", "directory", "folder"];
const NAME_COLS: [&str; 2] = ["name", "title"];
const VERSION_COLS: [&str; 4] = ["game_version", "mc_version", "minecraft_version", "gameversion"];
const LOADER_COLS: [&str; 4] = ["mod_loader", "modloader", "loader", "loader_type"];
const LOADER_VERSION_COLS: [&str; 3] = ["mod_loader_version", "modloader_version", "loader_version"];
const STAGE_COLS: [&str; 3] = ["install_stage", "installstage", "stage"];

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub name: String,
    pub mc_version: String,
    pub loader: String,
    pub loader_version: Option<String>,
}

#[derive(Debug, Default)]
pub struct DbProfiles {
    map: HashMap<String, Profile>,
    pub profile_count: usize,
    pub raw_keys: Vec<String>,
    pub key_column: String,
    pub key_source: String,
    pub raw_rows: Vec<Value>,
    pub schema_text: Option<String>,
    /// Mensajes para mostrar al usuario (por qué no se pudo leer algo).
    pub diagnostics: Vec<String>,
}

impl DbProfiles {
    pub fn get(&self, folder: &str) -> Option<&Profile> {
        self.map.get(folder)
    }
}

type Row = Vec<Option<String>>;

struct Table {
    columns: Vec<String>,
    rows: Vec<Row>,
}

impl Table {
    fn idx(&self, col: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == col)
    }
    fn at<'a>(&self, row: &'a Row, col: &str) -> Option<&'a str> {
        self.idx(col).and_then(|i| row[i].as_deref())
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn read_table(conn: &Connection, name: &str) -> Option<Table> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM {}", quote(name))).ok()?;
    let columns: Vec<String> = stmt.column_names().iter().map(|c| c.to_string()).collect();
    let n = columns.len();
    let rows = stmt
        .query_map([], |row| {
            Ok((0..n)
                .map(|i| match row.get_ref(i) {
                    Ok(ValueRef::Text(t)) => Some(String::from_utf8_lossy(t).into_owned()),
                    Ok(ValueRef::Integer(v)) => Some(v.to_string()),
                    Ok(ValueRef::Real(v)) => Some(v.to_string()),
                    _ => None,
                })
                .collect::<Row>())
        })
        .ok()?
        .filter_map(Result::ok)
        .collect();
    Some(Table { columns, rows })
}

fn table_names(conn: &Connection) -> Vec<String> {
    conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(0))?.collect())
        .unwrap_or_default()
}

fn known_loader(raw: &str) -> String {
    let l = raw.to_lowercase();
    if LOADERS.contains(&l.as_str()) { l } else { "vanilla".into() }
}

fn basename(s: &str) -> String {
    s.rsplit(['/', '\\']).next().unwrap_or(s).to_string()
}

fn pick(columns: &[String], candidates: &[&str]) -> Option<String> {
    candidates.iter().find_map(|c| columns.iter().find(|col| col.eq_ignore_ascii_case(c)).cloned())
}

/// Esquema "instances" + "instance_content_sets" (el actual de la app).
fn from_instances_schema(conn: &Connection) -> Option<DbProfiles> {
    let inst = read_table(conn, "instances")?;
    inst.idx("path")?;
    let mut by_instance: HashMap<String, (i64, Row)> = HashMap::new();
    let cs = read_table(conn, "instance_content_sets");
    if let Some(cs) = &cs {
        if cs.idx("instance_id").is_some() {
            for row in &cs.rows {
                let Some(id) = cs.at(row, "instance_id") else { continue };
                let modified = cs.at(row, "modified").and_then(|m| m.parse::<f64>().ok()).unwrap_or(0.0) as i64;
                if by_instance.get(id).map_or(true, |(prev, _)| modified >= *prev) {
                    by_instance.insert(id.to_string(), (modified, row.clone()));
                }
            }
        }
    }

    let mut out = DbProfiles::default();
    for row in &inst.rows {
        let stage = inst.at(row, "install_stage").map(str::to_lowercase);
        if let Some(s) = &stage {
            if ["not_installed", "pending", "downloading", "error", "failed"].contains(&s.as_str()) {
                continue;
            }
        }
        let id = inst.at(row, "id").unwrap_or_default();
        let (Some(cs_t), Some((_, cs_row))) = (&cs, by_instance.get(id)) else { continue };
        let Some(mc_version) = cs_t.at(cs_row, "game_version").filter(|v| !v.is_empty()) else { continue };
        let raw_path = inst.at(row, "path").unwrap_or_default();
        let name = inst.at(row, "name").filter(|n| !n.is_empty()).unwrap_or(raw_path).to_string();
        let profile = Profile {
            name: name.clone(),
            mc_version: mc_version.to_string(),
            loader: known_loader(cs_t.at(cs_row, "loader").unwrap_or("vanilla")),
            loader_version: cs_t.at(cs_row, "loader_version").filter(|v| !v.is_empty()).map(str::to_owned),
        };
        out.map.insert(raw_path.to_string(), profile.clone());
        out.map.entry(basename(raw_path)).or_insert_with(|| profile.clone());
        out.map.entry(name).or_insert(profile);
        out.raw_keys.push(raw_path.to_string());
        out.raw_rows.push(json!({ "id": id, "path": raw_path, "install_stage": stage, "game_version": mc_version }));
    }
    out.profile_count = out.raw_keys.len();
    out.key_column = "instances.path + instance_content_sets.game_version/loader".into();
    out.key_source = "esquema instances + instance_content_sets".into();
    Some(out)
}

/// Columna de `t` cuyos valores coinciden con carpetas reales del disco.
fn folder_column(t: &Table, folders: &[String]) -> Option<(String, usize)> {
    let set: std::collections::HashSet<String> = folders.iter().map(|f| f.to_lowercase()).collect();
    t.columns
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let score = t
                .rows
                .iter()
                .filter_map(|r| r[i].as_deref())
                .filter(|v| {
                    let l = v.to_lowercase();
                    set.contains(&l) || set.contains(&basename(&l))
                })
                .count();
            (score > 0).then(|| (c.clone(), score))
        })
        .max_by_key(|(_, s)| *s)
}

/// Columna que parece guardar versiones de Minecraft ("1.20.1", "26.2"...).
fn version_like_column(t: &Table, exclude: &[Option<String>]) -> Option<String> {
    let is_version = |v: &str| {
        let core = v.trim().split(['-', '+']).next().unwrap_or("");
        let parts: Vec<&str> = core.split('.').collect();
        (2..=4).contains(&parts.len()) && parts.iter().all(|p| !p.is_empty() && p.len() <= 4 && p.bytes().all(|b| b.is_ascii_digit()))
    };
    t.columns
        .iter()
        .enumerate()
        .filter(|(_, c)| !exclude.iter().flatten().any(|e| e == *c))
        .filter_map(|(i, c)| {
            let score = t.rows.iter().filter_map(|r| r[i].as_deref()).filter(|v| is_version(v)).count();
            (score > 0).then(|| (c.clone(), score))
        })
        .max_by_key(|(_, s)| *s)
        .map(|(c, _)| c)
}

fn schema_text(conn: &Connection, names: &[String]) -> String {
    names
        .iter()
        .filter_map(|n| read_table(conn, n).map(|t| format!("{n}({})", t.columns.join(", "))))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Detección genérica para versiones de la app con otro esquema.
fn generic(conn: &Connection, folders: &[String], db_path: &Path) -> Result<DbProfiles, String> {
    let names = table_names(conn);
    let mut ordered: Vec<&String> = names.iter().filter(|n| *n == "profiles").collect();
    ordered.extend(names.iter().filter(|n| *n != "profiles"));

    struct Best {
        table: String,
        key: String,
        version: Option<String>,
        by_disk: bool,
    }
    let mut best: Option<(Best, usize)> = None;
    let mut first_by_name: Option<Best> = None;
    for name in ordered {
        let Some(t) = read_table(conn, name) else { continue };
        let by_name_key = pick(&t.columns, &KEY_COLS);
        let by_name_ver = pick(&t.columns, &VERSION_COLS);
        if first_by_name.is_none() {
            if let (Some(k), Some(v)) = (&by_name_key, &by_name_ver) {
                first_by_name = Some(Best { table: name.clone(), key: k.clone(), version: Some(v.clone()), by_disk: false });
            }
        }
        if let Some((col, score)) = folder_column(&t, folders) {
            if best.as_ref().map_or(true, |(_, s)| score > *s) {
                let version = by_name_ver.clone().or_else(|| {
                    version_like_column(&t, &[Some(col.clone()), pick(&t.columns, &LOADER_VERSION_COLS)])
                });
                best = Some((Best { table: name.clone(), key: col, version, by_disk: true }, score));
            }
        }
    }
    let chosen = best.map(|(b, _)| b).filter(|b| b.version.is_some()).or(first_by_name);
    let Some(chosen) = chosen else {
        let schema = schema_text(conn, &names);
        return Err(format!(
            "Encontré {} pero ninguna de sus tablas tiene el formato de perfiles esperado. Esquema completo: {}",
            db_path.display(),
            if schema.is_empty() { "(ninguna)".to_string() } else { schema }
        ));
    };

    let t = read_table(conn, &chosen.table).ok_or("No se pudo leer la tabla de perfiles.")?;
    let name_col = pick(&t.columns, &NAME_COLS);
    let loader_col = pick(&t.columns, &LOADER_COLS);
    let lv_col = pick(&t.columns, &LOADER_VERSION_COLS);
    let stage_col = pick(&t.columns, &STAGE_COLS);
    let version_col = chosen.version.clone().unwrap_or_default();

    let mut out = DbProfiles { key_column: chosen.key.clone(), key_source: if chosen.by_disk { "disco" } else { "nombre de columna" }.into(), ..Default::default() };
    for row in &t.rows {
        if let Some(v) = stage_col.as_ref().and_then(|c| t.at(row, c)) {
            if !v.is_empty() && !v.eq_ignore_ascii_case("installed") {
                continue;
            }
        }
        let Some(mc_version) = t.at(row, &version_col).filter(|v| !v.is_empty()) else { continue };
        let key = t.at(row, &chosen.key).unwrap_or_default().to_string();
        let name = name_col.as_ref().and_then(|c| t.at(row, c)).filter(|n| !n.is_empty()).unwrap_or(&key).to_string();
        let profile = Profile {
            name: name.clone(),
            mc_version: mc_version.to_string(),
            loader: known_loader(loader_col.as_ref().and_then(|c| t.at(row, c)).unwrap_or("vanilla")),
            loader_version: lv_col.as_ref().and_then(|c| t.at(row, c)).filter(|v| !v.is_empty()).map(str::to_owned),
        };
        out.map.insert(key.clone(), profile.clone());
        out.map.entry(basename(&key)).or_insert_with(|| profile.clone());
        out.map.entry(name).or_insert(profile);
        out.raw_keys.push(key);
    }
    out.profile_count = out.raw_keys.len();
    if out.profile_count == 0 && !t.rows.is_empty() {
        out.diagnostics.push(format!(
            "{}: la tabla \"{}\" tiene {} fila(s), pero ninguna pasó los filtros (versión de Minecraft y/o estado \"installed\"). Columnas detectadas: key={} (elegida por {}), mcVersion={}.",
            db_path.display(), chosen.table, t.rows.len(), chosen.key, out.key_source, version_col
        ));
    }
    // Volcado crudo (valores largos recortados) para diagnosticar a ciegas.
    let mut dumps = BTreeMap::new();
    for (i, row) in t.rows.iter().take(20).enumerate() {
        let obj: serde_json::Map<String, Value> = t
            .columns
            .iter()
            .zip(row)
            .map(|(c, v)| (c.clone(), v.as_ref().map_or(Value::Null, |s| json!(s.chars().take(150).collect::<String>()))))
            .collect();
        dumps.insert(i, Value::Object(obj));
    }
    out.raw_rows = dumps.into_values().collect();
    if !chosen.by_disk {
        out.schema_text = Some(schema_text(conn, &names));
    }
    Ok(out)
}

fn find_db(dir: &Path) -> Option<PathBuf> {
    [dir.to_path_buf(), dir.join(".."), dir.join("../..")].into_iter().map(|p| p.join("app.db")).find(|p| p.is_file())
}

/// Busca `app.db` cerca de `dir` (la carpeta "profiles", la de un perfil o la
/// raíz de datos) y devuelve los perfiles por nombre de carpeta. `None` si no
/// hay `app.db`; si hay pero no se pudo leer, devuelve un resultado vacío con el
/// motivo en `diagnostics`.
pub fn load(dir: &Path, folders: &[String]) -> Option<DbProfiles> {
    let db_path = find_db(dir)?;
    let conn = match Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
        Ok(c) => c,
        Err(e) => return Some(failed(&db_path, e.to_string())),
    };
    // Abrir no valida el archivo: esto sí falla con "file is not a database".
    if let Err(e) = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)) {
        return Some(failed(&db_path, e.to_string()));
    }
    if let Some(found) = from_instances_schema(&conn).filter(|p| p.profile_count > 0) {
        return Some(found);
    }
    Some(match generic(&conn, folders, &db_path) {
        Ok(p) => p,
        Err(msg) => DbProfiles { diagnostics: vec![msg], ..Default::default() },
    })
}

fn failed(db_path: &Path, err: String) -> DbProfiles {
    DbProfiles { diagnostics: vec![format!("No pude leer {}: {err}", db_path.display())], ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_db(path: &Path, sql: &str) {
        Connection::open(path).unwrap().execute_batch(sql).unwrap();
    }

    #[test]
    fn instances_schema() {
        let d = tempfile::tempdir().unwrap();
        make_db(
            &d.path().join("app.db"),
            "CREATE TABLE instances (id TEXT, path TEXT, name TEXT, install_stage TEXT, icon BLOB);
             CREATE TABLE instance_content_sets (instance_id TEXT, game_version TEXT, loader TEXT, loader_version TEXT, status TEXT, modified INTEGER);
             INSERT INTO instances VALUES ('1','Mi Pack','Mi Pack bonito','installed', NULL),
                                          ('2','Roto','Roto','not_installed', NULL),
                                          ('3','Vainilla','Vainilla','installed', NULL),
                                          ('4','SinVersion','SinVersion','installed', NULL);
             INSERT INTO instance_content_sets VALUES ('1','1.20.1','fabric','0.15.7','ok',1),
                                                      ('1','1.21.1','neoforge','21.1.5','ok',9),
                                                      ('2','1.19','forge','x','ok',1),
                                                      ('3','1.8.9','','', 'ok',1);",
        );
        std::fs::create_dir_all(d.path().join("profiles")).unwrap();
        let p = load(&d.path().join("profiles"), &["Mi Pack".into()]).unwrap();
        assert_eq!(p.profile_count, 2);
        // Gana el content set más reciente.
        let mi = p.get("Mi Pack").unwrap();
        assert_eq!((mi.mc_version.as_str(), mi.loader.as_str(), mi.loader_version.as_deref()), ("1.21.1", "neoforge", Some("21.1.5")));
        assert_eq!(p.get("Mi Pack bonito"), p.get("Mi Pack"));
        let v = p.get("Vainilla").unwrap();
        assert_eq!((v.loader.as_str(), v.loader_version.clone()), ("vanilla", None));
        assert!(p.get("Roto").is_none() && p.get("SinVersion").is_none());
    }

    #[test]
    fn generic_schema_matches_disk_folders() {
        let d = tempfile::tempdir().unwrap();
        make_db(
            &d.path().join("app.db"),
            "CREATE TABLE perfiles_raros (carpeta_real TEXT, titulo TEXT, v TEXT, extra TEXT);
             INSERT INTO perfiles_raros VALUES ('Pack A','A bonito','1.20.4','x'),('Pack B','B','26.2','y');",
        );
        let folders = vec!["Pack A".to_string(), "Pack B".to_string()];
        let p = load(d.path(), &folders).unwrap();
        assert_eq!(p.key_source, "disco");
        assert_eq!(p.get("Pack A").unwrap().mc_version, "1.20.4");
        assert_eq!(p.get("Pack B").unwrap().mc_version, "26.2");
    }

    #[test]
    fn unreadable_and_missing() {
        let d = tempfile::tempdir().unwrap();
        assert!(load(d.path(), &[]).is_none());
        std::fs::write(d.path().join("app.db"), "sqlite").unwrap();
        let p = load(d.path(), &[]).unwrap();
        assert_eq!(p.profile_count, 0);
        assert!(p.diagnostics[0].contains("app.db"));

        make_db(&d.path().join("otra.db"), "CREATE TABLE nada (x TEXT);");
        std::fs::rename(d.path().join("otra.db"), d.path().join("app.db")).unwrap();
        let p = load(d.path(), &[]).unwrap();
        assert!(p.diagnostics[0].contains("nada(x)"));
    }
}
