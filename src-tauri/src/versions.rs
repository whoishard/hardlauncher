//! Versiones de Minecraft: manifest de Mojang, instalación del cliente,
//! librerías, nativas y assets (port de src/core/versionManager.js).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::state::Core;
use crate::download::{self, Progress};

/// Nombre de SO que usan las reglas de Mojang.
pub fn os_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

pub async fn get_version_manifest(core: &Core) -> Result<Value, String> {
    let data = download::get_json(&core.http, &core.endpoints.version_manifest).await?;
    let versions: Vec<Value> = data["versions"]
        .as_array()
        .ok_or("El manifest de Mojang no trae la lista de versiones.")?
        .iter()
        .map(|v| json!({ "id": v["id"], "type": v["type"], "releaseTime": v["releaseTime"], "url": v["url"] }))
        .collect();
    Ok(json!({ "latest": data["latest"], "versions": versions }))
}

pub async fn get_version_details(core: &Core, version_id: &str) -> Result<Value, String> {
    let manifest = get_version_manifest(core).await?;
    let entry = manifest["versions"]
        .as_array()
        .and_then(|list| list.iter().find(|v| v["id"] == version_id))
        .ok_or_else(|| format!("Versión {version_id} no encontrada en el manifest de Mojang."))?;
    download::get_json(&core.http, entry["url"].as_str().unwrap_or_default()).await
}

fn rule_applies(rule: &Value) -> bool {
    match rule["os"]["name"].as_str() {
        Some(name) => name == os_name(),
        None => true,
    }
}

/// ¿Aplica esta librería a este SO? La última regla que coincide manda.
pub fn library_allowed(lib: &Value) -> bool {
    let Some(rules) = lib["rules"].as_array() else { return true };
    let mut allowed = false;
    for rule in rules {
        if rule_applies(rule) {
            allowed = rule["action"] == "allow";
        }
    }
    allowed
}

pub struct InstallResult {
    pub version_details: Value,
    #[allow(dead_code)]
    pub client_jar: PathBuf,
    pub classpath: Vec<PathBuf>,
    pub natives_dir: PathBuf,
    pub assets_dir: PathBuf,
    pub asset_index_id: String,
    pub game_root: PathBuf,
}

fn field<'a>(v: &'a Value, path: &[&str]) -> Result<&'a str, String> {
    let mut cur = v;
    for key in path {
        cur = &cur[*key];
    }
    cur.as_str().ok_or_else(|| format!("Falta '{}' en el JSON de la versión.", path.join(".")))
}

/// Descarga (verificando SHA-1) todo lo que necesita una versión para jugar.
/// Lo que ya está bien en disco no se vuelve a bajar.
pub async fn ensure_version_installed(
    core: &Core,
    version_id: &str,
    progress: Option<Progress>,
) -> Result<InstallResult, String> {
    let root = core.dirs.game.clone();
    let details = get_version_details(core, version_id).await?;
    let version_dir = root.join("versions").join(version_id);
    fs::create_dir_all(&version_dir).map_err(|e| format!("No se pudo crear {}: {e}", version_dir.display()))?;
    fs::write(version_dir.join(format!("{version_id}.json")), serde_json::to_vec(&details).map_err(|e| e.to_string())?)
        .map_err(|e| format!("No se pudo guardar el JSON de la versión: {e}"))?;

    let client_jar = version_dir.join(format!("{version_id}.jar"));
    download::download_file(
        &core.http,
        field(&details, &["downloads", "client", "url"])?,
        &client_jar,
        details["downloads"]["client"]["sha1"].as_str(),
        progress.as_ref(),
        3,
    )
    .await?;

    let libraries_dir = root.join("libraries");
    let natives_dir = version_dir.join("natives");
    fs::create_dir_all(&natives_dir).map_err(|e| format!("No se pudo crear {}: {e}", natives_dir.display()))?;

    // Orden del classpath = orden del JSON (el JS lo dejaba al azar según qué
    // descarga terminaba primero).
    let libs: Vec<Value> = details["libraries"]
        .as_array()
        .map(|l| l.iter().filter(|lib| library_allowed(lib)).cloned().collect())
        .unwrap_or_default();
    let mut classpath = vec![client_jar.clone()];
    for lib in &libs {
        if let Some(path) = lib["downloads"]["artifact"]["path"].as_str() {
            classpath.push(libraries_dir.join(path));
        }
    }

    let on_batch = batch_reporter(&progress, "libraries");
    let client = core.http.clone();
    let libs_dir = libraries_dir.clone();
    let natives = natives_dir.clone();
    download::run_queue(
        libs,
        12,
        move |lib| {
            let (client, libs_dir, natives) = (client.clone(), libs_dir.clone(), natives.clone());
            async move {
                let artifact = &lib["downloads"]["artifact"];
                if let (Some(url), Some(path)) = (artifact["url"].as_str(), artifact["path"].as_str()) {
                    download::download_file(&client, url, &libs_dir.join(path), artifact["sha1"].as_str(), None, 3).await?;
                }
                let native_key = lib["natives"][os_name()].as_str();
                if let Some(classifier) = native_key.and_then(|k| lib["downloads"]["classifiers"].get(k)) {
                    if let (Some(url), Some(path)) = (classifier["url"].as_str(), classifier["path"].as_str()) {
                        let dest = libs_dir.join(path);
                        download::download_file(&client, url, &dest, classifier["sha1"].as_str(), None, 3).await?;
                        let natives = natives.clone();
                        tokio::task::spawn_blocking(move || extract_native(&dest, &natives))
                            .await
                            .map_err(|e| e.to_string())??;
                    }
                }
                Ok(())
            }
        },
        on_batch,
    )
    .await?;

    let assets_dir = root.join("assets");
    let asset_index = &details["assetIndex"];
    let asset_index_id = field(asset_index, &["id"])?.to_string();
    let index_path = assets_dir.join("indexes").join(format!("{asset_index_id}.json"));
    download::download_file(
        &core.http,
        field(asset_index, &["url"])?,
        &index_path,
        asset_index["sha1"].as_str(),
        None,
        3,
    )
    .await?;
    let index_data: Value = serde_json::from_slice(
        &fs::read(&index_path).map_err(|e| format!("No se pudo leer el índice de assets: {e}"))?,
    )
    .map_err(|e| format!("El índice de assets está dañado: {e}"))?;

    let hashes: Vec<String> = index_data["objects"]
        .as_object()
        .map(|o| o.values().filter_map(|v| v["hash"].as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let client = core.http.clone();
    let objects_dir = assets_dir.join("objects");
    let resources = core.endpoints.resources.trim_end_matches('/').to_string();
    download::run_queue(
        hashes,
        16,
        move |hash| {
            let (client, objects_dir, resources) = (client.clone(), objects_dir.clone(), resources.clone());
            async move {
                let sub = hash.get(..2).ok_or_else(|| format!("Hash de asset inválido: {hash}"))?.to_string();
                let url = format!("{resources}/{sub}/{hash}");
                download::download_file(&client, &url, &objects_dir.join(&sub).join(&hash), Some(&hash), None, 3).await
            }
        },
        batch_reporter(&progress, "assets"),
    )
    .await?;

    Ok(InstallResult {
        version_details: details,
        client_jar,
        classpath,
        natives_dir,
        assets_dir,
        asset_index_id,
        game_root: root,
    })
}

/// `{stage, completed, total}` limitado a ~4 avisos por segundo: miles de
/// assets generarían miles de eventos IPC y harían lenta la interfaz.
pub fn batch_reporter(progress: &Option<Progress>, stage: &'static str) -> impl Fn(usize, usize) {
    let progress = progress.clone();
    let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
    move |completed, total| {
        let Some(progress) = &progress else { return };
        let mut last = crate::state::lock(&last);
        if completed == total || last.elapsed() >= std::time::Duration::from_millis(250) {
            *last = std::time::Instant::now();
            progress(json!({ "stage": stage, "completed": completed, "total": total }));
        }
    }
}

/// Extrae las nativas (.dll/.so/.dylib) sin carpetas ni META-INF.
pub fn extract_native(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|e| format!("No se pudo abrir {}: {e}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("{} no es un .jar válido: {e}", zip_path.display()))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() || entry.name().starts_with("META-INF") {
            continue;
        }
        // Solo el nombre del archivo: también evita rutas con "../".
        let Some(name) = Path::new(entry.name()).file_name().map(|n| n.to_owned()) else { continue };
        let mut data = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut data).map_err(|e| e.to_string())?;
        fs::write(dest_dir.join(name), data).map_err(|e| format!("No se pudo extraer una nativa: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Endpoints;
    use crate::download::tests::mock_server_on;
    use crate::paths::Dirs;
    use sha1::{Digest, Sha1};
    use std::collections::HashMap;
    use std::io::Write;
    use std::sync::atomic::Ordering;

    fn sha1_hex(data: &[u8]) -> String {
        hex::encode(Sha1::digest(data))
    }

    #[test]
    fn reglas_de_librerias() {
        let solo_linux = json!({"rules": [{"action": "allow", "os": {"name": "linux"}}]});
        let menos_osx = json!({"rules": [{"action": "allow"}, {"action": "disallow", "os": {"name": "osx"}}]});
        assert!(library_allowed(&json!({})));
        assert_eq!(library_allowed(&solo_linux), cfg!(target_os = "linux"));
        assert_eq!(library_allowed(&menos_osx), !cfg!(target_os = "macos"));
    }

    #[test]
    fn extrae_nativas_planas_y_sin_meta_inf() {
        let tmp = tempfile::tempdir().unwrap();
        let jar = tmp.path().join("n.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&jar).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", opts).unwrap();
        zip.write_all(b"x").unwrap();
        zip.start_file("linux/x64/libfoo.so", opts).unwrap();
        zip.write_all(b"so").unwrap();
        zip.start_file("../evil.txt", opts).unwrap();
        zip.write_all(b"e").unwrap();
        zip.finish().unwrap();
        let out = tmp.path().join("natives");
        fs::create_dir(&out).unwrap();
        extract_native(&jar, &out).unwrap();
        assert_eq!(fs::read(out.join("libfoo.so")).unwrap(), b"so");
        assert!(out.join("evil.txt").exists() && !tmp.path().join("evil.txt").exists());
        assert!(!out.join("MANIFEST.MF").exists());
    }

    /// Instala una "versión" completa contra un servidor local.
    #[tokio::test]
    async fn instala_una_version_completa_y_la_segunda_vez_no_descarga_nada() {
        let client_jar = b"JAR DEL CLIENTE".to_vec();
        let lib = b"LIBRERIA".to_vec();
        let asset = b"ASSET".to_vec();
        let asset_hash = sha1_hex(&asset);

        // Puerto libre reservado de antemano: los JSON necesitan conocer su propia URL.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");

        let index = serde_json::to_vec(&json!({"objects": {"un/asset.png": {"hash": asset_hash, "size": 5}}})).unwrap();
        let details = serde_json::to_vec(&json!({
            "id": "9.9", "mainClass": "net.minecraft.client.main.Main",
            "downloads": {"client": {"url": format!("{base}/client.jar"), "sha1": sha1_hex(&client_jar)}},
            "assetIndex": {"id": "idx", "url": format!("{base}/idx.json"), "sha1": sha1_hex(&index)},
            "libraries": [
                {"name": "a:b:1", "downloads": {"artifact": {"path": "a/b/1/b-1.jar", "url": format!("{base}/lib.jar"), "sha1": sha1_hex(&lib)}}},
                {"name": "x:solo-osx:1", "rules": [{"action": "allow", "os": {"name": "osx"}}],
                 "downloads": {"artifact": {"path": "x/solo.jar", "url": format!("{base}/no-existe"), "sha1": "0"}}}
            ]
        })).unwrap();
        let manifest = serde_json::to_vec(&json!({
            "latest": {"release": "9.9", "snapshot": "9.9"},
            "versions": [{"id": "9.9", "type": "release", "releaseTime": "2024", "url": format!("{base}/v.json"), "sha1": "x"}]
        })).unwrap();

        let routes: HashMap<String, Vec<(u16, Vec<u8>)>> = HashMap::from([
            ("/manifest.json".to_string(), vec![(200, manifest)]),
            ("/v.json".to_string(), vec![(200, details)]),
            ("/client.jar".to_string(), vec![(200, client_jar.clone())]),
            ("/lib.jar".to_string(), vec![(200, lib.clone())]),
            ("/idx.json".to_string(), vec![(200, index)]),
            (format!("/{}/{}", &asset_hash[..2], asset_hash), vec![(200, asset.clone())]),
        ]);
        let (_, hits) = mock_server_on(port, routes).await;

        let tmp = tempfile::tempdir().unwrap();
        let endpoints = Endpoints {
            version_manifest: format!("{base}/manifest.json"),
            resources: base.clone(),
            ..Endpoints::default()
        };
        let core = Core::new(Dirs::new(tmp.path().to_path_buf()), endpoints).unwrap();

        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let ev = events.clone();
        let progress: Progress = std::sync::Arc::new(move |v| ev.lock().unwrap().push(v));
        let result = ensure_version_installed(&core, "9.9", Some(progress)).await.unwrap();

        assert_eq!(fs::read(&result.client_jar).unwrap(), client_jar);
        assert_eq!(result.classpath.len(), 2, "cliente + la librería que aplica a este SO (la de osx no, salvo en mac)");
        assert_eq!(fs::read(&result.classpath[1]).unwrap(), lib);
        assert_eq!(result.asset_index_id, "idx");
        assert_eq!(fs::read(result.assets_dir.join("objects").join(&asset_hash[..2]).join(&asset_hash)).unwrap(), asset);
        let stages: Vec<String> = events.lock().unwrap().iter().filter_map(|e| e["stage"].as_str().map(str::to_owned)).collect();
        assert!(stages.contains(&"libraries".to_string()) && stages.contains(&"assets".to_string()));

        // Segunda pasada: solo se vuelven a pedir los dos JSON (manifest + versión).
        let before = hits.load(Ordering::SeqCst);
        ensure_version_installed(&core, "9.9", None).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst) - before, 2, "solo el manifest y el JSON de la versión");
    }
}
