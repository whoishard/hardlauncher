//! Runtimes de Java de Mojang (port de src/core/javaManager.js).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::state::Core;
use crate::download::{self, Progress};

/// Clave de plataforma del manifest de runtimes de Mojang.
pub fn platform_key() -> &'static str {
    let arm = cfg!(target_arch = "aarch64");
    if cfg!(target_os = "windows") {
        if cfg!(target_arch = "x86_64") { "windows-x64" } else { "windows-x86" }
    } else if cfg!(target_os = "macos") {
        if arm { "mac-os-arm64" } else { "mac-os" }
    } else if arm {
        "linux-arm64"
    } else {
        "linux"
    }
}

fn java_bin_name() -> &'static str {
    if cfg!(target_os = "windows") { "javaw.exe" } else { "java" }
}

pub fn find_java_executable(dir: &Path, bin_name: &str) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                stack.push(path);
            } else if entry.file_name() == bin_name {
                return Some(path);
            }
        }
    }
    None
}

/// Ruta al `java` correcto para esta versión de Minecraft, descargando el
/// runtime si hace falta. Prioridad: Java de la instancia → override global →
/// runtime de Mojang.
pub async fn ensure_java_for_version(
    core: &Core,
    version_details: &Value,
    progress: Option<Progress>,
    instance_java_path: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(path) = instance_java_path.filter(|p| !p.is_empty() && Path::new(p).exists()) {
        return Ok(PathBuf::from(path));
    }
    let settings = crate::settings::get(core)?;
    if let Some(path) = settings.get("javaPathOverride").and_then(Value::as_str) {
        if !path.is_empty() && Path::new(path).exists() {
            return Ok(PathBuf::from(path));
        }
    }

    let component = version_details["javaVersion"]["component"].as_str().unwrap_or("jre-legacy");
    let runtime_dir = core.dirs.runtimes.join(component);
    if let Some(existing) = find_java_executable(&runtime_dir, java_bin_name()) {
        return Ok(existing);
    }

    let manifest = download::get_json(&core.http, &core.endpoints.runtime_manifest).await?;
    let entry = manifest[platform_key()][component].get(0).ok_or_else(|| {
        format!("No se encontró runtime Java para el componente \"{component}\" en esta plataforma.")
    })?;
    let file_list_url = entry["manifest"]["url"].as_str().ok_or("El manifest del runtime no trae URL.")?;
    let file_list = download::get_json(&core.http, file_list_url).await?;

    let files: Vec<(String, Value)> = file_list["files"]
        .as_object()
        .map(|o| o.iter().filter(|(_, m)| m["type"] == "file").map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();

    let client = core.http.clone();
    let dir = runtime_dir.clone();
    download::run_queue(
        files,
        12,
        move |(rel, meta)| {
            let (client, dir) = (client.clone(), dir.clone());
            async move {
                let raw = &meta["downloads"]["raw"];
                let url = raw["url"].as_str().ok_or_else(|| format!("{rel}: sin URL de descarga"))?;
                // El manifest es de Mojang, pero igual no se confía en rutas con "..".
                if rel.split('/').any(|p| p == "..") || rel.starts_with('/') {
                    return Err(format!("Ruta sospechosa en el runtime de Java: {rel}"));
                }
                let dest = dir.join(&rel);
                download::download_file(&client, url, &dest, raw["sha1"].as_str(), None, 3).await?;
                #[cfg(unix)]
                if meta["executable"] == true {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))
                        .map_err(|e| format!("No se pudo marcar como ejecutable {rel}: {e}"))?;
                }
                Ok(())
            }
        },
        crate::versions::batch_reporter(&progress, "java-runtime"),
    )
    .await?;

    find_java_executable(&runtime_dir, java_bin_name())
        .ok_or_else(|| "La descarga del runtime de Java se completó pero no se encontró el ejecutable.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Endpoints;
    use crate::download::tests::mock_server_on;
    use crate::paths::Dirs;
    use serde_json::json;
    use sha1::{Digest, Sha1};
    use std::collections::HashMap;

    #[test]
    fn encuentra_el_ejecutable_en_cualquier_profundidad() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("a/b/bin")).unwrap();
        assert!(find_java_executable(tmp.path(), "java").is_none());
        fs::write(tmp.path().join("a/b/bin/java"), "x").unwrap();
        assert_eq!(find_java_executable(tmp.path(), "java").unwrap(), tmp.path().join("a/b/bin/java"));
    }

    #[tokio::test]
    async fn descarga_el_runtime_y_marca_el_ejecutable() {
        let java = b"#!/bin/sh\necho java".to_vec();
        let lib = b"libjvm".to_vec();
        let sha = |d: &[u8]| hex::encode(Sha1::digest(d));
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");

        let all = serde_json::to_vec(&json!({
            platform_key(): {"java-runtime-gamma": [{"manifest": {"url": format!("{base}/files.json")}}]}
        })).unwrap();
        let files = serde_json::to_vec(&json!({"files": {
            "bin": {"type": "directory"},
            "bin/java": {"type": "file", "executable": true, "downloads": {"raw": {"url": format!("{base}/java"), "sha1": sha(&java)}}},
            "bin/javaw.exe": {"type": "file", "executable": false, "downloads": {"raw": {"url": format!("{base}/java"), "sha1": sha(&java)}}},
            "lib/libjvm": {"type": "file", "downloads": {"raw": {"url": format!("{base}/lib"), "sha1": sha(&lib)}}},
            "lib/enlace": {"type": "link", "target": "libjvm"}
        }})).unwrap();
        let (_, _hits) = mock_server_on(port, HashMap::from([
            ("/all.json".to_string(), vec![(200, all)]),
            ("/files.json".to_string(), vec![(200, files)]),
            ("/java".to_string(), vec![(200, java.clone())]),
            ("/lib".to_string(), vec![(200, lib.clone())]),
        ])).await;

        let tmp = tempfile::tempdir().unwrap();
        let core = Core::new(
            Dirs::new(tmp.path().to_path_buf()),
            Endpoints { runtime_manifest: format!("{base}/all.json"), ..Endpoints::default() },
        ).unwrap();

        let details = json!({"javaVersion": {"component": "java-runtime-gamma"}});
        let path = ensure_java_for_version(&core, &details, None, None).await.unwrap();
        assert!(path.ends_with(java_bin_name()), "{path:?}");
        assert_eq!(fs::read(&path).unwrap(), java);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(tmp.path().join("runtimes/java-runtime-gamma/bin/java")).unwrap().permissions().mode() & 0o111, 0o111);
        }
        // Ya instalado: se reutiliza.
        assert_eq!(ensure_java_for_version(&core, &details, None, None).await.unwrap(), path);

        // Override de la instancia gana a todo.
        let own = tmp.path().join("mi-java");
        fs::write(&own, "x").unwrap();
        let chosen = ensure_java_for_version(&core, &details, None, Some(own.to_str().unwrap())).await.unwrap();
        assert_eq!(chosen, own);

        // Componente que Mojang no publica para esta plataforma.
        let err = ensure_java_for_version(&core, &json!({"javaVersion": {"component": "inexistente"}}), None, None)
            .await
            .unwrap_err();
        assert!(err.contains("inexistente"), "{err}");
    }
}
