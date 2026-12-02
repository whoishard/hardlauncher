//! Servidores recomendados del Inicio (port de src/store/serverListStore.js y
//! de addServerToAllInstances/addServerToDat). La lista es fija en código a
//! propósito: no hay forma de agregar o quitar desde la app.

use std::fs;
use std::io::{Read, Write};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Value};

use crate::files::instance_dir;
use crate::instances;
use crate::nbt::{self, Tag};
use crate::state::Core;

pub fn list() -> Value {
    json!([
        { "id": "caraotamc", "name": "CaraotaMC Network", "host": "144.202.83.124", "port": 4016, "displayHost": "caraotamc.top" },
        { "id": "arefy", "name": "Arefy Network", "host": "arefy.net", "port": 25565 },
        { "id": "universocraft", "name": "Universocraft Network", "host": "mc.universocraft.com", "port": 25565 },
    ])
}

pub fn find(id: &str) -> Option<Value> {
    list().as_array()?.iter().find(|s| s["id"] == id).cloned()
}

fn ip_of(server: &Value) -> String {
    let host = server["host"].as_str().unwrap_or_default();
    match server["port"].as_u64() {
        Some(p) if p != 0 && p != 25565 => format!("{host}:{p}"),
        _ => host.to_string(),
    }
}

fn gzip(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(raw).map_err(|e| e.to_string())?;
    gz.finish().map_err(|e| e.to_string())
}

fn empty_root() -> Tag {
    Tag::Compound(vec![("servers".into(), Tag::List(10, vec![]))])
}

/// Agrega `server` a un servers.dat (gzip). Si el archivo falta o está
/// corrupto se arranca de cero. Devuelve `(nuevo contenido, ¿se agregó?)`.
pub fn add_server_to_dat(existing: Option<&[u8]>, server: &Value) -> Result<(Vec<u8>, bool), String> {
    let ip = ip_of(server);
    let mut root = existing
        .and_then(|gz| {
            let mut raw = Vec::new();
            GzDecoder::new(gz).read_to_end(&mut raw).ok()?;
            nbt::parse(&raw).ok().map(|(_, root)| root)
        })
        .filter(|r| matches!(r, Tag::Compound(_)))
        .unwrap_or_else(empty_root);

    if !matches!(root.get("servers"), Some(Tag::List(..))) {
        root.set("servers", Tag::List(10, vec![]));
    }
    let already = matches!(root.get("servers"), Some(Tag::List(_, items))
        if items.iter().any(|e| matches!(e.get("ip"), Some(Tag::String(s)) if *s == ip)));
    let mut added = false;
    if !already {
        if let Tag::Compound(tags) = &mut root {
            if let Some((_, Tag::List(element, items))) = tags.iter_mut().find(|(n, _)| n == "servers") {
                *element = 10;
                items.push(Tag::Compound(vec![
                    ("name".into(), Tag::String(server["name"].as_str().unwrap_or_default().to_string())),
                    ("ip".into(), Tag::String(ip)),
                    ("acceptTextures".into(), Tag::Byte(1)),
                ]));
                added = true;
            }
        }
    }
    Ok((gzip(&nbt::write("", &root))?, added))
}

pub fn add_to_all_instances(core: &Core, server: &Value) -> Result<Value, String> {
    let all = instances::list(core)?;
    let (mut added, mut present, mut failed) = (0, 0, 0);
    for instance in &all {
        let result = (|| -> Result<bool, String> {
            let dir = instance_dir(instance);
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let dat = dir.join("servers.dat");
            let existing = fs::read(&dat).ok();
            let (buffer, was_added) = add_server_to_dat(existing.as_deref(), server)?;
            fs::write(&dat, buffer).map_err(|e| e.to_string())?;
            Ok(was_added)
        })();
        match result {
            Ok(true) => added += 1,
            Ok(false) => present += 1,
            Err(_) => failed += 1,
        }
    }
    Ok(json!({ "total": all.len(), "added": added, "alreadyPresent": present, "failed": failed }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::test_core;

    fn names(dat: &[u8]) -> Vec<(String, String)> {
        let mut raw = Vec::new();
        GzDecoder::new(dat).read_to_end(&mut raw).unwrap();
        let (_, root) = nbt::parse(&raw).unwrap();
        let Some(Tag::List(_, items)) = root.get("servers") else { panic!("sin servers") };
        items.iter().map(|e| match (e.get("name"), e.get("ip")) {
            (Some(Tag::String(n)), Some(Tag::String(i))) => (n.clone(), i.clone()),
            _ => panic!("entrada rara"),
        }).collect()
    }

    #[test]
    fn agrega_sin_duplicar_y_conserva_lo_demas() {
        let caraota = find("caraotamc").unwrap();
        let arefy = find("arefy").unwrap();
        assert!(find("nada").is_none());

        let (dat, added) = add_server_to_dat(None, &caraota).unwrap();
        assert!(added);
        assert_eq!(names(&dat), [("CaraotaMC Network".to_string(), "144.202.83.124:4016".to_string())]);
        let (dat, added) = add_server_to_dat(Some(&dat), &caraota).unwrap();
        assert!(!added);
        let (dat, added) = add_server_to_dat(Some(&dat), &arefy).unwrap();
        assert!(added);
        assert_eq!(names(&dat).iter().map(|n| n.1.as_str()).collect::<Vec<_>>(), ["144.202.83.124:4016", "arefy.net"], "25565 va sin puerto");

        // Corrupto → empieza de cero en vez de fallar.
        let (dat, added) = add_server_to_dat(Some(b"basura"), &arefy).unwrap();
        assert!(added);
        assert_eq!(names(&dat).len(), 1);
    }

    #[test]
    fn agrega_a_todas_las_instancias() {
        let (_tmp, core) = test_core();
        for n in ["A", "B"] {
            instances::create(&core, &json!({"name": n, "mcVersion": "1.20.1"})).unwrap();
        }
        let arefy = find("arefy").unwrap();
        let r = add_to_all_instances(&core, &arefy).unwrap();
        // instances::create ya deja un servers.dat con los 3 recomendados.
        assert_eq!(r, json!({"total": 2, "added": 0, "alreadyPresent": 2, "failed": 0}));
        let first = instances::list(&core).unwrap().remove(0);
        fs::remove_file(instance_dir(&first).join("servers.dat")).unwrap();
        let r = add_to_all_instances(&core, &arefy).unwrap();
        assert_eq!((r["added"].clone(), r["alreadyPresent"].clone()), (json!(1), json!(1)));
    }
}
