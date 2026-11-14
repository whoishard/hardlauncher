//! Instancias (port de la parte de CRUD de src/store/instanceStore.js).
//!
//! Cada instancia es un `serde_json::Value` con las MISMAS claves que escribía
//! Electron, para que `instances.json` sea intercambiable entre las dos
//! versiones y no se pierda ningún campo que aún maneje código en JS.

use std::fs;
use std::io::Write;
use std::path::Path;

use base64::Engine;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};

use crate::state::Core;
use crate::paths::unique_instance_dir;
use crate::settings;

const ICON_PALETTE: &str = include_str!("../../src/shared/iconPalette.json");

/// Servidores recomendados (src/store/serverListStore.js).
pub struct RecommendedServer {
    pub name: &'static str,
    pub host: &'static str,
    pub port: u16,
}

pub const RECOMMENDED_SERVERS: [RecommendedServer; 3] = [
    RecommendedServer { name: "CaraotaMC Network", host: "144.202.83.124", port: 4016 },
    RecommendedServer { name: "Arefy Network", host: "arefy.net", port: 25565 },
    RecommendedServer { name: "Universocraft Network", host: "mc.universocraft.com", port: 25565 },
];

// ---------------------------------------------------------------------------
// servers.dat (NBT comprimido con gzip)
// ---------------------------------------------------------------------------

fn nbt_string(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn nbt_header(out: &mut Vec<u8>, tag: u8, name: &str) {
    out.push(tag);
    nbt_string(out, name);
}

/// NBT sin comprimir: compound raíz con la lista "servers".
pub fn build_servers_nbt(servers: &[RecommendedServer]) -> Vec<u8> {
    const END: u8 = 0;
    const BYTE: u8 = 1;
    const STRING: u8 = 8;
    const LIST: u8 = 9;
    const COMPOUND: u8 = 10;

    let mut out = Vec::new();
    nbt_header(&mut out, COMPOUND, "");
    nbt_header(&mut out, LIST, "servers");
    out.push(COMPOUND);
    out.extend_from_slice(&(servers.len() as i32).to_be_bytes());
    for server in servers {
        let ip = if server.port != 0 && server.port != 25565 {
            format!("{}:{}", server.host, server.port)
        } else {
            server.host.to_string()
        };
        nbt_header(&mut out, STRING, "name");
        nbt_string(&mut out, server.name);
        nbt_header(&mut out, STRING, "ip");
        nbt_string(&mut out, &ip);
        nbt_header(&mut out, BYTE, "acceptTextures");
        out.push(1);
        out.push(END);
    }
    out.push(END);
    out
}

pub fn build_servers_dat(servers: &[RecommendedServer]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&build_servers_nbt(servers))?;
    encoder.finish()
}

// ---------------------------------------------------------------------------
// Ícono aleatorio (src/core/randomInstanceIcon.js)
// ---------------------------------------------------------------------------

/// `Math.round` de JavaScript (los .5 van hacia +infinito).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Aclara (percent > 0) u oscurece (< 0) un color "#rrggbb".
fn shade(hex: &str, percent: f64) -> String {
    let num = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0) as i64;
    let amt = js_round(2.55 * percent) as i64;
    let channel = |v: i64| (v + amt).clamp(0, 255);
    format!(
        "#{:02x}{:02x}{:02x}",
        channel(num >> 16),
        channel((num >> 8) & 0xff),
        channel(num & 0xff)
    )
}

fn pick(list: &[Value]) -> &str {
    list[fastrand::usize(..list.len())].as_str().unwrap_or("#888888")
}

pub fn random_instance_icon() -> String {
    let palette: Value = serde_json::from_str(ICON_PALETTE).expect("iconPalette.json inválido");
    let backgrounds = palette["backgrounds"].as_array().cloned().unwrap_or_default();
    let ruby_colors = palette["rubyColors"].as_array().cloned().unwrap_or_default();
    icon_svg_data_url(&palette, pick(&backgrounds), pick(&ruby_colors))
}

fn icon_svg_data_url(palette: &Value, bg: &str, ruby_color: &str) -> String {
    let ruby = &palette["ruby"];
    let from = shade(bg, 16.0);
    let to = shade(bg, -8.0);
    let h = &ruby["highlight"];
    // Mismo factor que RUBY_PREVIEW_SCALE del estudio de íconos.
    let ruby_scale = 44.0 / 76.0;

    let mut inner = String::new();
    inner.push_str("<ellipse cx=\"8\" cy=\"14.6\" rx=\"5.4\" ry=\"1.15\" fill=\"#000\" opacity=\"0.28\"/>");
    inner.push_str(&format!(
        "<path d=\"{}\" fill=\"{}\"/>",
        ruby["outline"].as_str().unwrap_or(""),
        shade(ruby_color, -10.0)
    ));
    for facet in ruby["facets"].as_array().into_iter().flatten() {
        inner.push_str(&format!(
            "<path d=\"{}\" fill=\"{}\"/>",
            facet["d"].as_str().unwrap_or(""),
            shade(ruby_color, facet["shade"].as_f64().unwrap_or(0.0))
        ));
    }
    let num = |v: &Value| v.as_f64().unwrap_or(0.0);
    inner.push_str(&format!(
        "<ellipse cx=\"{cx}\" cy=\"{cy}\" rx=\"{rx}\" ry=\"{ry}\" fill=\"{fill}\" opacity=\"{op}\" transform=\"rotate({rot} {cx} {cy})\"/>",
        cx = num(&h["cx"]),
        cy = num(&h["cy"]),
        rx = num(&h["rx"]),
        ry = num(&h["ry"]),
        fill = shade(ruby_color, 85.0),
        op = num(&h["opacity"]),
        rot = num(&h["rotate"]),
    ));

    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\">\
<defs><linearGradient id=\"bgg\" x1=\"0\" y1=\"0\" x2=\"16\" y2=\"16\"><stop offset=\"0\" stop-color=\"{from}\"/><stop offset=\"1\" stop-color=\"{to}\"/></linearGradient></defs>\
<rect width=\"16\" height=\"16\" fill=\"url(#bgg)\"/>\
<g transform=\"translate(8 8) scale({ruby_scale}) translate(-8 -8)\">{inner}</g></svg>"
    );
    format!(
        "data:image/svg+xml;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(svg)
    )
}

// ---------------------------------------------------------------------------
// CRUD
// ---------------------------------------------------------------------------

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Verdad "a lo JavaScript": null, false, 0, "" y ausente son falsos.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `data[key] || fallback` de JavaScript.
fn or_default(data: &Value, key: &str, fallback: Value) -> Value {
    match data.get(key) {
        Some(v) if truthy(v) => v.clone(),
        _ => fallback,
    }
}

pub fn list(core: &Core) -> Result<Vec<Value>, String> {
    Ok(core
        .instances
        .get("instances")?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default())
}

pub fn get(core: &Core, id: &str) -> Result<Option<Value>, String> {
    Ok(list(core)?.into_iter().find(|i| i["id"] == id))
}

pub fn require(core: &Core, id: &str) -> Result<Value, String> {
    get(core, id)?.ok_or_else(|| "Instancia no encontrada.".to_string())
}

fn save_all(core: &Core, instances: Vec<Value>) -> Result<(), String> {
    core.instances.update(|m| {
        m.insert("instances".into(), Value::Array(instances));
    })
}

pub fn create(core: &Core, data: &Value) -> Result<Value, String> {
    let id = uuid::Uuid::new_v4().to_string();
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Nueva Instancia")
        .to_string();
    let dir = unique_instance_dir(&core.dirs.instances, &name);
    for sub in ["", "mods", "resourcepacks", "shaderpacks", "datapacks"] {
        let path = dir.join(sub);
        fs::create_dir_all(&path).map_err(|e| format!("No se pudo crear {}: {e}", path.display()))?;
    }

    // Lista de servidores recomendados precargada (solo al crear).
    match build_servers_dat(&RECOMMENDED_SERVERS) {
        Ok(dat) => {
            if let Err(e) = fs::write(dir.join("servers.dat"), dat) {
                eprintln!("No se pudo precargar servers.dat en la instancia nueva: {e}");
            }
        }
        Err(e) => eprintln!("No se pudo generar servers.dat: {e}"),
    }

    let d = settings::get(core)?;
    let default = |k: &str| settings::value(&d, k);
    let default_text = |k: &str| match d.get(k) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let has = |k: &str| !default_text(k).is_empty();

    let instance = json!({
        "id": id,
        "name": name,
        "icon": data.get("icon").filter(|v| truthy(v)).cloned().unwrap_or_else(|| Value::String(random_instance_icon())),
        "modpackIcon": data.get("modpackIcon").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null),
        "mcVersion": data.get("mcVersion").cloned().unwrap_or(Value::Null),
        "versionType": or_default(data, "versionType", json!("release")),
        "loader": or_default(data, "loader", json!("vanilla")),
        "loaderVersion": or_default(data, "loaderVersion", Value::Null),
        "memoryMin": or_default(data, "memoryMin", default("defaultMemoryMin")),
        "memoryMax": or_default(data, "memoryMax", default("defaultMemoryMax")),
        "jvmArgs": or_default(data, "jvmArgs", json!(default_text("defaultJvmArgs"))),
        "resolutionWidth": or_default(data, "resolutionWidth", default("defaultResolutionWidth")),
        "resolutionHeight": or_default(data, "resolutionHeight", default("defaultResolutionHeight")),
        "customWindow": false,
        "fullscreen": truthy(&default("defaultFullscreen")),
        "customJava": false,
        "javaPath": null,
        "customMemory": false,
        "customJvmArgs": has("defaultJvmArgs"),
        "customEnvVars": has("defaultEnvVars"),
        "envVars": default_text("defaultEnvVars"),
        "customHooks": has("defaultPreLaunchHook") || has("defaultWrapperHook") || has("defaultPostExitHook"),
        "preLaunchHook": default_text("defaultPreLaunchHook"),
        "wrapperHook": default_text("defaultWrapperHook"),
        "postExitHook": default_text("defaultPostExitHook"),
        "content": [],
        "createdAt": now_ms(),
        "lastPlayed": null,
        "totalPlaytime": 0,
        "dir": dir.to_string_lossy(),
    });

    let mut all = list(core)?;
    all.push(instance.clone());
    save_all(core, all)?;
    Ok(instance)
}

/// Mezcla `data` sobre la instancia (`{...instancia, ...data}`).
pub fn update(core: &Core, id: &str, data: &Value) -> Result<Value, String> {
    let mut all = list(core)?;
    let idx = all
        .iter()
        .position(|i| i["id"] == id)
        .ok_or_else(|| "Instancia no encontrada.".to_string())?;
    if let (Some(target), Some(changes)) = (all[idx].as_object_mut(), data.as_object()) {
        for (k, v) in changes {
            target.insert(k.clone(), v.clone());
        }
    }
    let updated = all[idx].clone();
    save_all(core, all)?;
    Ok(updated)
}

/// Quita el registro al instante y borra la carpeta en segundo plano.
pub fn delete(core: &Core, id: &str) -> Result<bool, String> {
    let instance = get(core, id)?;
    let remaining: Vec<Value> = list(core)?.into_iter().filter(|i| i["id"] != id).collect();
    save_all(core, remaining)?;
    if let Some(dir) = instance.as_ref().and_then(|i| i["dir"].as_str()).map(str::to_owned) {
        if Path::new(&dir).exists() {
            std::thread::spawn(move || {
                if let Err(e) = fs::remove_dir_all(&dir) {
                    eprintln!("No se pudo borrar la carpeta de la instancia {dir}: {e}");
                }
            });
        }
    }
    Ok(true)
}

/// Reordena según `ordered_ids`; las que no aparezcan van al final.
pub fn reorder(core: &Core, ordered_ids: &[Value]) -> Result<Vec<Value>, String> {
    let mut remaining = list(core)?;
    let mut reordered = Vec::with_capacity(remaining.len());
    for id in ordered_ids {
        if let Some(pos) = remaining.iter().position(|i| &i["id"] == id) {
            reordered.push(remaining.remove(pos));
        }
    }
    reordered.extend(remaining);
    save_all(core, reordered.clone())?;
    Ok(reordered)
}

/// Instancias viejas cuya carpeta se llama como su id (uuid) pasan a tener un
/// nombre legible. Best-effort: si un rename falla, esa instancia sigue igual.
pub fn migrate_legacy_folders(core: &Core) -> Result<(), String> {
    let mut all = list(core)?;
    let mut changed = false;
    for instance in all.iter_mut() {
        let (Some(dir), Some(id)) = (instance["dir"].as_str().map(str::to_owned), instance["id"].as_str()) else {
            continue;
        };
        let current = Path::new(&dir).file_name().map(|n| n.to_string_lossy().into_owned());
        if current.as_deref() != Some(id) || !Path::new(&dir).exists() {
            continue;
        }
        let name = instance["name"].as_str().unwrap_or("instancia").to_string();
        let new_dir = unique_instance_dir(&core.dirs.instances, &name);
        match fs::rename(&dir, &new_dir) {
            Ok(()) => {
                instance["dir"] = Value::String(new_dir.to_string_lossy().into_owned());
                changed = true;
            }
            Err(e) => eprintln!("No se pudo renombrar la carpeta de la instancia \"{name}\": {e}"),
        }
    }
    if changed {
        save_all(core, all)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Cuentas (solo lectura; el login llega en el paso 3)
// ---------------------------------------------------------------------------

pub fn list_accounts(core: &Core) -> Result<Vec<Value>, String> {
    Ok(core
        .accounts
        .get("accounts")?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default())
}

pub fn active_account(core: &Core) -> Result<Option<Value>, String> {
    let Some(active_id) = core.accounts.get("activeAccountId")?.filter(truthy) else {
        return Ok(None);
    };
    Ok(list_accounts(core)?.into_iter().find(|a| a["id"] == active_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Endpoints;
    use crate::paths::Dirs;
    use flate2::read::GzDecoder;
    use std::io::Read;
    use std::sync::Arc;

    pub(crate) fn test_core() -> (tempfile::TempDir, Arc<Core>) {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::new(Dirs::new(tmp.path().to_path_buf()), Endpoints::default()).unwrap();
        (tmp, core)
    }

    #[test]
    fn shade_coincide_con_el_js() {
        // Valores obtenidos corriendo shade() de randomInstanceIcon.js.
        assert_eq!(shade("#d81f33", -10.0), "#bf061a");
        assert_eq!(shade("#d81f33", 85.0), "#fff8ff");
        assert_eq!(shade("#d81f33", -30.0), "#8c0000");
        assert_eq!(shade("#06b6d4", -8.0), "#00a2c0");
        assert_eq!(shade("#92400e", 16.0), "#bb6937");
        assert_eq!(shade("#ffffff", 50.0), "#ffffff");
        assert_eq!(shade("#000000", -50.0), "#000000");
    }

    #[test]
    fn servers_dat_es_gzip_con_la_estructura_esperada() {
        let dat = build_servers_dat(&RECOMMENDED_SERVERS).unwrap();
        let mut nbt = Vec::new();
        GzDecoder::new(&dat[..]).read_to_end(&mut nbt).unwrap();
        assert_eq!(nbt, build_servers_nbt(&RECOMMENDED_SERVERS));
        // cabecera: compound sin nombre + lista "servers" de compounds
        assert_eq!(&nbt[..3], &[10, 0, 0]);
        let text = String::from_utf8_lossy(&nbt);
        assert!(text.contains("144.202.83.124:4016"));
        assert!(text.contains("arefy.net") && !text.contains("arefy.net:25565"));
    }

    #[test]
    fn crear_actualizar_reordenar_y_borrar() {
        let (_tmp, core) = test_core();
        let a = create(&core, &json!({"name": "Uno", "mcVersion": "1.20.1"})).unwrap();
        let b = create(&core, &json!({"name": "Uno", "mcVersion": "1.21", "loader": "fabric", "memoryMax": 0})).unwrap();

        // Carpetas legibles y únicas, con servers.dat precargado.
        assert!(a["dir"].as_str().unwrap().ends_with("Uno"));
        assert!(b["dir"].as_str().unwrap().ends_with("Uno (2)"));
        assert!(Path::new(a["dir"].as_str().unwrap()).join("servers.dat").is_file());
        assert!(Path::new(a["dir"].as_str().unwrap()).join("mods").is_dir());

        // Herencia de defaults: memoryMax 0 es "falso" como en JS.
        let defaults = settings::get(&core).unwrap();
        assert_eq!(b["memoryMax"], defaults["defaultMemoryMax"]);
        assert_eq!(b["versionType"], "release");
        assert_eq!(a["loader"], "vanilla");
        assert!(a["icon"].as_str().unwrap().starts_with("data:image/svg+xml;base64,"));

        let updated = update(&core, a["id"].as_str().unwrap(), &json!({"name": "Renombrada", "customMemory": true})).unwrap();
        assert_eq!(updated["name"], "Renombrada");
        assert_eq!(updated["mcVersion"], "1.20.1");
        assert_eq!(get(&core, a["id"].as_str().unwrap()).unwrap().unwrap()["customMemory"], true);
        assert!(update(&core, "nope", &json!({})).is_err());

        let order = reorder(&core, &[b["id"].clone(), json!("fantasma")]).unwrap();
        assert_eq!(order[0]["id"], b["id"]);
        assert_eq!(order[1]["id"], a["id"]);

        let dir_a = a["dir"].as_str().unwrap().to_string();
        assert!(delete(&core, a["id"].as_str().unwrap()).unwrap());
        assert_eq!(list(&core).unwrap().len(), 1);
        for _ in 0..50 {
            if !Path::new(&dir_a).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!Path::new(&dir_a).exists());
    }

    #[test]
    fn migra_carpetas_con_nombre_uuid() {
        let (_tmp, core) = test_core();
        let id = "3fa8e2c1-0000-4000-8000-000000000000";
        let old = core.dirs.instances.join(id);
        fs::create_dir_all(&old).unwrap();
        save_all(&core, vec![json!({"id": id, "name": "Mi Pack", "dir": old.to_string_lossy()})]).unwrap();
        migrate_legacy_folders(&core).unwrap();
        let after = list(&core).unwrap();
        assert!(after[0]["dir"].as_str().unwrap().ends_with("Mi Pack"));
        assert!(!old.exists() && core.dirs.instances.join("Mi Pack").is_dir());
    }

    #[test]
    fn cuenta_activa() {
        let (_tmp, core) = test_core();
        assert!(active_account(&core).unwrap().is_none());
        core.accounts
            .update(|m| {
                m.insert("accounts".into(), json!([{"id": "a", "username": "Hard"}, {"id": "b"}]));
                m.insert("activeAccountId".into(), json!("a"));
            })
            .unwrap();
        assert_eq!(active_account(&core).unwrap().unwrap()["username"], "Hard");
        assert_eq!(list_accounts(&core).unwrap().len(), 2);
    }
}
