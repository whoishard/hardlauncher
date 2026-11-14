//! Mod loaders: Fabric, Quilt, Forge y NeoForge (port de src/core/loaderManager.js).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::state::Core;
use crate::download::{self, Progress};

/// Evita que en Windows aparezca una ventana de consola al lanzar procesos.
pub fn hide_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

pub async fn list_loader_versions(core: &Core, loader: &str, mc_version: &str) -> Result<Value, String> {
    let ep = &core.endpoints;
    let http = &core.http;
    let out: Vec<Value> = match loader {
        "fabric" => {
            let data = download::get_json(http, &format!("{}/versions/loader/{mc_version}", ep.fabric_meta)).await?;
            data.as_array()
                .into_iter()
                .flatten()
                .map(|v| json!({ "version": v["loader"]["version"], "stable": v["loader"]["stable"] }))
                .collect()
        }
        "quilt" => {
            let data = download::get_json(http, &format!("{}/versions/loader/{mc_version}", ep.quilt_meta)).await?;
            data.as_array()
                .into_iter()
                .flatten()
                .map(|v| {
                    let version = v["loader"]["version"].as_str().unwrap_or_default();
                    json!({ "version": version, "stable": !version.to_ascii_lowercase().contains("-beta.") })
                })
                .collect()
        }
        "forge" => {
            let data = download::get_json(http, &ep.forge_promos).await?;
            // key = "<mc>-latest" / "<mc>-recommended"; el JS usa startsWith(mcVersion)
            // (así "1.2" también agarra "1.20.1-…"; se conserva para no cambiar lo que ve el jugador).
            let mut by_version: Vec<(String, bool)> = Vec::new();
            for (key, value) in data["promos"].as_object().into_iter().flatten() {
                if !key.starts_with(mc_version) {
                    continue;
                }
                let Some(version) = value.as_str() else { continue };
                let recommended = key.ends_with("-recommended");
                match by_version.iter_mut().find(|(v, _)| v == version) {
                    Some(existing) => existing.1 = existing.1 || recommended,
                    None => by_version.push((version.to_string(), recommended)),
                }
            }
            by_version.into_iter().map(|(v, stable)| json!({ "version": v, "stable": stable })).collect()
        }
        "neoforge" => {
            let data = download::get_json(http, &ep.neoforge_versions).await?;
            // 1.21.1 → "21.1."; el JS usa startsWith(mcVersion sin el "1." inicial).
            let prefix = mc_version.strip_prefix("1.").unwrap_or(mc_version);
            let mut versions: Vec<&str> = data["versions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|v| v.starts_with(prefix))
                .collect();
            versions.reverse(); // el endpoint es ascendente; primero la más nueva
            versions
                .into_iter()
                .map(|v| json!({ "version": v, "stable": !v.to_ascii_lowercase().contains("-beta") }))
                .collect()
        }
        _ => Vec::new(),
    };
    Ok(Value::Array(out))
}

pub struct FabricLike {
    pub main_class: String,
    pub extra_libraries: Vec<PathBuf>,
}

pub async fn install_fabric_like(
    core: &Core,
    loader: &str,
    mc_version: &str,
    loader_version: &str,
    progress: Option<Progress>,
) -> Result<FabricLike, String> {
    let base = if loader == "fabric" { &core.endpoints.fabric_meta } else { &core.endpoints.quilt_meta };
    let profile =
        download::get_json(&core.http, &format!("{base}/versions/loader/{mc_version}/{loader_version}/profile/json")).await?;

    let libraries_dir = core.dirs.game.join("libraries");
    let mut jobs = Vec::new();
    for lib in profile["libraries"].as_array().into_iter().flatten() {
        let name = lib["name"].as_str().ok_or("Una librería del loader no tiene nombre.")?;
        let rel = maven_path_from_name(name).ok_or_else(|| format!("Nombre de librería inválido: {name}"))?;
        let repo = lib["url"].as_str().unwrap_or(&core.endpoints.fabric_maven);
        jobs.push((format!("{repo}{rel}"), libraries_dir.join(&rel)));
    }
    // Una a una, como en el JS: son pocas y así el progreso por archivo es legible.
    let mut extra = Vec::new();
    for (url, dest) in jobs {
        download::download_file(&core.http, &url, &dest, None, progress.as_ref(), 3).await?;
        extra.push(dest);
    }
    Ok(FabricLike {
        main_class: profile["mainClass"].as_str().unwrap_or_default().to_string(),
        extra_libraries: extra,
    })
}

/// `group:artifact:version[:classifier][@ext]` → ruta relativa de Maven.
pub fn maven_path_from_name(name: &str) -> Option<String> {
    let (coords, ext) = name.split_once('@').unwrap_or((name, "jar"));
    let mut parts = coords.split(':');
    let (group, artifact, version) = (parts.next()?, parts.next()?, parts.next()?);
    let classifier = parts.next();
    if group.is_empty() || artifact.is_empty() || version.is_empty() {
        return None;
    }
    let file = match classifier {
        Some(c) => format!("{artifact}-{version}-{c}.{ext}"),
        None => format!("{artifact}-{version}.{ext}"),
    };
    Some(format!("{}/{artifact}/{version}/{file}", group.replace('.', "/")))
}

/// Quita prefijos ("neoforge-", "forge-") y el "<mc>-" inicial.
pub fn normalize_forge_like_version(loader: &str, mc_version: &str, loader_version: &str) -> String {
    let mut v = loader_version.trim().to_string();
    for prefix in [format!("{loader}-"), "forge-".to_string()] {
        if v.len() >= prefix.len() && v[..prefix.len()].eq_ignore_ascii_case(&prefix) {
            v = v[prefix.len()..].to_string();
        }
    }
    if !mc_version.is_empty() {
        if let Some(rest) = v.strip_prefix(&format!("{mc_version}-")) {
            v = rest.to_string();
        }
    }
    v
}

fn forge_like_version_ids(loader: &str, mc_version: &str, version: &str) -> Vec<String> {
    if loader == "forge" {
        vec![
            format!("{mc_version}-forge-{version}"),
            format!("{mc_version}-forge{mc_version}-{version}"),
            format!("{mc_version}-Forge{version}"),
        ]
    } else {
        vec![format!("neoforge-{version}")]
    }
}

fn read_profile_if_present(versions_dir: &Path, ids: &[String]) -> Option<(String, Value)> {
    for id in ids {
        let file = versions_dir.join(id).join(format!("{id}.json"));
        if let Ok(text) = fs::read_to_string(&file) {
            if let Ok(profile) = serde_json::from_str::<Value>(&text) {
                return Some((id.clone(), profile));
            }
        }
    }
    None
}

#[derive(Debug)]
pub struct ForgeLike {
    pub version_id: String,
    pub profile: Value,
    pub loader_version: String,
}

/// Instala Forge/NeoForge ejecutando el instalador oficial (`--installClient`).
/// Si el perfil ya está en disco, no hace nada.
pub async fn install_forge_like(
    core: &Core,
    loader: &str,
    mc_version: &str,
    loader_version: Option<&str>,
    java_bin: &Path,
    progress: Option<Progress>,
    on_log: &(dyn Fn(String) + Send + Sync),
) -> Result<ForgeLike, String> {
    let normalized = normalize_forge_like_version(loader, mc_version, loader_version.unwrap_or(""));
    let version = if normalized.is_empty() {
        let available = list_loader_versions(core, loader, mc_version).await?;
        let list = available.as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            return Err(format!("No hay versiones de {loader} disponibles para Minecraft {mc_version}."));
        }
        let pick = list.iter().find(|v| v["stable"] == true).unwrap_or(&list[0]);
        pick["version"].as_str().unwrap_or_default().to_string()
    } else {
        normalized
    };

    let game_root = &core.dirs.game;
    let versions_dir = game_root.join("versions");
    let expected_ids = forge_like_version_ids(loader, mc_version, &version);

    if let Some((version_id, profile)) = read_profile_if_present(&versions_dir, &expected_ids) {
        return Ok(ForgeLike { version_id, profile, loader_version: version });
    }

    let ep = &core.endpoints;
    let installer_url = if loader == "forge" {
        format!(
            "{}/net/minecraftforge/forge/{mc_version}-{version}/forge-{mc_version}-{version}-installer.jar",
            ep.forge_maven.trim_end_matches('/')
        )
    } else {
        format!(
            "{}/net/neoforged/neoforge/{version}/neoforge-{version}-installer.jar",
            ep.neoforge_maven.trim_end_matches('/')
        )
    };
    let installer = game_root.join("installers").join(format!("{loader}-{mc_version}-{version}.jar"));
    if let Err(e) = download::download_file(&core.http, &installer_url, &installer, None, progress.as_ref(), 3).await {
        let _ = fs::remove_file(&installer);
        return Err(format!("No se pudo descargar el instalador de {loader} {version}: {e}"));
    }

    // El instalador exige que exista launcher_profiles.json.
    let profiles = game_root.join("launcher_profiles.json");
    if !profiles.exists() {
        fs::write(&profiles, "{\n  \"profiles\": {},\n  \"version\": 3\n}")
            .map_err(|e| format!("No se pudo crear launcher_profiles.json: {e}"))?;
    }

    let before: std::collections::HashSet<String> = fs::read_dir(&versions_dir)
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();

    let mut command = Command::new(java_bin);
    command
        .args(["-jar"])
        .arg(&installer)
        .arg("--installClient")
        .arg(game_root)
        .current_dir(game_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut command);

    let mut tail = String::new();
    let outcome = run_collecting_lines(command, |line| {
        tail.push_str(line);
        tail.push('\n');
        if tail.len() > 4000 {
            let cut = tail.len() - 4000;
            let cut = (cut..tail.len()).find(|i| tail.is_char_boundary(*i)).unwrap_or(0);
            tail.drain(..cut);
        }
        if !is_installer_noise(line) && !line.trim().is_empty() {
            on_log(line.to_string());
        }
    })
    .await;

    match outcome {
        Ok(Some(0)) => {}
        other => {
            let _ = fs::remove_file(&installer);
            let reason = match other {
                Ok(code) => format!("código {}", code.map(|c| c.to_string()).unwrap_or_else(|| "desconocido".into())),
                Err(e) => e,
            };
            let last: Vec<&str> = tail.trim().lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect();
            let detail = if last.is_empty() { String::new() } else { format!("\n{}", last.join("\n")) };
            return Err(format!("Falló el instalador de {loader} {version} ({reason}).{detail}"));
        }
    }

    let mut found = read_profile_if_present(&versions_dir, &expected_ids);
    if found.is_none() {
        // Algunas versiones nombran distinto la carpeta: se busca por loader + versión,
        // dando prioridad a las que no existían antes del instalador.
        let mut candidates: Vec<String> = fs::read_dir(&versions_dir)
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        candidates.retain(|n| n.to_ascii_lowercase().contains(loader) && n.contains(&version));
        candidates.sort_by_key(|n| before.contains(n));
        found = read_profile_if_present(&versions_dir, &candidates);
    }
    let (version_id, profile) =
        found.ok_or_else(|| format!("No se pudo localizar el perfil generado por el instalador de {loader}."))?;
    Ok(ForgeLike { version_id, profile, loader_version: version })
}

fn is_installer_noise(line: &str) -> bool {
    let first = line.trim_start().split(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
    ["slim", "keep", "filtered", "considering", "skipping"].iter().any(|w| first.eq_ignore_ascii_case(w))
}

/// Ejecuta el comando entregando cada línea de stdout/stderr a `on_line` y
/// devuelve el código de salida.
async fn run_collecting_lines(mut command: Command, mut on_line: impl FnMut(&str)) -> Result<Option<i32>, String> {
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let mut out = BufReader::new(child.stdout.take().ok_or("sin stdout")?).lines();
    let mut err = BufReader::new(child.stderr.take().ok_or("sin stderr")?).lines();
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        tokio::select! {
            line = out.next_line(), if out_open => match line {
                Ok(Some(l)) => on_line(&l),
                _ => out_open = false,
            },
            line = err.next_line(), if err_open => match line {
                Ok(Some(l)) => on_line(&l),
                _ => err_open = false,
            },
        }
    }
    let status = child.wait().await.map_err(|e| e.to_string())?;
    Ok(status.code())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Endpoints;
    use crate::download::tests::mock_server_on;
    use crate::paths::Dirs;
    use std::collections::HashMap;

    #[test]
    fn rutas_maven() {
        assert_eq!(maven_path_from_name("net.fabricmc:fabric-loader:0.15.0").unwrap(), "net/fabricmc/fabric-loader/0.15.0/fabric-loader-0.15.0.jar");
        assert_eq!(
            maven_path_from_name("net.minecraftforge:forge:1.20.1-47.2.0:universal").unwrap(),
            "net/minecraftforge/forge/1.20.1-47.2.0/forge-1.20.1-47.2.0-universal.jar"
        );
        assert_eq!(maven_path_from_name("a.b:c:1@zip").unwrap(), "a/b/c/1/c-1.zip");
        assert!(maven_path_from_name("solo:dos").is_none());
    }

    #[test]
    fn normaliza_versiones_de_forge_y_neoforge() {
        assert_eq!(normalize_forge_like_version("forge", "1.20.1", "1.20.1-47.2.0"), "47.2.0");
        assert_eq!(normalize_forge_like_version("forge", "1.20.1", "forge-1.20.1-47.2.0"), "47.2.0");
        assert_eq!(normalize_forge_like_version("neoforge", "1.21.1", "neoforge-21.1.5"), "21.1.5");
        assert_eq!(normalize_forge_like_version("neoforge", "1.21.1", "  21.1.5 "), "21.1.5");
        assert_eq!(normalize_forge_like_version("forge", "1.20.1", ""), "");
    }

    #[test]
    fn ruido_del_instalador() {
        assert!(is_installer_noise("Slim: algo"));
        assert!(is_installer_noise("  Considering library x"));
        assert!(!is_installer_noise("Downloading libraries"));
    }

    async fn core_with(endpoints: Endpoints) -> (tempfile::TempDir, std::sync::Arc<Core>) {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::new(Dirs::new(tmp.path().to_path_buf()), endpoints).unwrap();
        (tmp, core)
    }

    #[tokio::test]
    async fn lista_versiones_de_cada_loader() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let j = |v: Value| vec![(200, serde_json::to_vec(&v).unwrap())];
        mock_server_on(port, HashMap::from([
            ("/fabric/versions/loader/1.20.1".to_string(), j(json!([{"loader": {"version": "0.15.0", "stable": true}}, {"loader": {"version": "0.16.0-beta.1", "stable": false}}]))),
            ("/quilt/versions/loader/1.20.1".to_string(), j(json!([{"loader": {"version": "0.26.0"}}, {"loader": {"version": "0.27.0-beta.2"}}]))),
            ("/promos".to_string(), j(json!({"promos": {"1.20.1-latest": "47.3.0", "1.20.1-recommended": "47.2.0", "1.19.4-latest": "45.0.0", "1.20.1-latest-b": "47.2.0"}}))),
            ("/neo".to_string(), j(json!({"versions": ["20.4.1", "21.1.1", "21.1.2-beta", "21.0.5"]}))),
        ])).await;
        let (_tmp, core) = core_with(Endpoints {
            fabric_meta: format!("{base}/fabric"),
            quilt_meta: format!("{base}/quilt"),
            forge_promos: format!("{base}/promos"),
            neoforge_versions: format!("{base}/neo"),
            ..Endpoints::default()
        }).await;

        let fabric = list_loader_versions(&core, "fabric", "1.20.1").await.unwrap();
        assert_eq!(fabric, json!([{"version": "0.15.0", "stable": true}, {"version": "0.16.0-beta.1", "stable": false}]));
        let quilt = list_loader_versions(&core, "quilt", "1.20.1").await.unwrap();
        assert_eq!(quilt, json!([{"version": "0.26.0", "stable": true}, {"version": "0.27.0-beta.2", "stable": false}]));
        let forge = list_loader_versions(&core, "forge", "1.20.1").await.unwrap();
        assert_eq!(forge, json!([{"version": "47.3.0", "stable": false}, {"version": "47.2.0", "stable": true}]));
        let neo = list_loader_versions(&core, "neoforge", "1.21.1").await.unwrap();
        assert_eq!(neo, json!([{"version": "21.1.2-beta", "stable": false}, {"version": "21.1.1", "stable": true}]));
        assert_eq!(list_loader_versions(&core, "vanilla", "1.20.1").await.unwrap(), json!([]));
    }

    #[tokio::test]
    async fn instala_fabric_descargando_sus_librerias() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let profile = json!({"mainClass": "net.fabricmc.loader.impl.launch.knot.KnotClient",
            "libraries": [{"name": "net.fabricmc:fabric-loader:0.15.0", "url": format!("{base}/maven/")},
                          {"name": "org.ow2.asm:asm:9.6", "url": format!("{base}/maven/")}]});
        mock_server_on(port, HashMap::from([
            ("/fabric/versions/loader/1.20.1/0.15.0/profile/json".to_string(), vec![(200, serde_json::to_vec(&profile).unwrap())]),
            ("/maven/net/fabricmc/fabric-loader/0.15.0/fabric-loader-0.15.0.jar".to_string(), vec![(200, b"loader".to_vec())]),
            ("/maven/org/ow2/asm/asm/9.6/asm-9.6.jar".to_string(), vec![(200, b"asm".to_vec())]),
        ])).await;
        let (tmp, core) = core_with(Endpoints { fabric_meta: format!("{base}/fabric"), ..Endpoints::default() }).await;
        let result = install_fabric_like(&core, "fabric", "1.20.1", "0.15.0", None).await.unwrap();
        assert_eq!(result.main_class, "net.fabricmc.loader.impl.launch.knot.KnotClient");
        assert_eq!(result.extra_libraries.len(), 2);
        assert_eq!(fs::read(tmp.path().join("game/libraries/org/ow2/asm/asm/9.6/asm-9.6.jar")).unwrap(), b"asm");
    }

    /// Forge con un "java" falso (script) que simula al instalador oficial.
    #[cfg(unix)]
    #[tokio::test]
    async fn instala_forge_con_un_instalador_simulado_y_reporta_errores() {
        use std::os::unix::fs::PermissionsExt;
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        mock_server_on(port, HashMap::from([
            ("/net/minecraftforge/forge/1.20.1-47.2.0/forge-1.20.1-47.2.0-installer.jar".to_string(), vec![(200, b"jar".to_vec())]),
            ("/net/minecraftforge/forge/1.20.1-47.9.9/forge-1.20.1-47.9.9-installer.jar".to_string(), vec![(200, b"jar".to_vec())]),
        ])).await;
        let (tmp, core) = core_with(Endpoints { forge_maven: base.clone(), ..Endpoints::default() }).await;

        // "java -jar <installer> --installClient <root>": crea el perfil como lo haría Forge.
        let fake_ok = tmp.path().join("java-ok");
        fs::write(&fake_ok, "#!/bin/sh\necho 'Slim algo'\necho 'Descargando cosas'\nmkdir -p \"$4/versions/1.20.1-forge-47.2.0\"\necho '{\"mainClass\":\"cpw.mods.bootstraplauncher.BootstrapLauncher\"}' > \"$4/versions/1.20.1-forge-47.2.0/1.20.1-forge-47.2.0.json\"\n").unwrap();
        fs::set_permissions(&fake_ok, fs::Permissions::from_mode(0o755)).unwrap();

        let logs = std::sync::Mutex::new(Vec::<String>::new());
        let on_log = |l: String| logs.lock().unwrap().push(l);
        let result = install_forge_like(&core, "forge", "1.20.1", Some("1.20.1-47.2.0"), &fake_ok, None, &on_log).await.unwrap();
        assert_eq!(result.version_id, "1.20.1-forge-47.2.0");
        assert_eq!(result.loader_version, "47.2.0");
        assert_eq!(result.profile["mainClass"], "cpw.mods.bootstraplauncher.BootstrapLauncher");
        assert_eq!(*logs.lock().unwrap(), vec!["Descargando cosas".to_string()], "el ruido 'Slim' se filtra");
        assert!(tmp.path().join("game/launcher_profiles.json").is_file());

        // Ya instalado → no vuelve a ejecutar nada (java inexistente no importa).
        let again = install_forge_like(&core, "forge", "1.20.1", Some("47.2.0"), Path::new("/no/existe"), None, &on_log).await.unwrap();
        assert_eq!(again.version_id, "1.20.1-forge-47.2.0");

        // Instalador que falla: error con las últimas líneas de la salida.
        let fake_bad = tmp.path().join("java-bad");
        fs::write(&fake_bad, "#!/bin/sh\necho 'algo salio mal' >&2\nexit 3\n").unwrap();
        fs::set_permissions(&fake_bad, fs::Permissions::from_mode(0o755)).unwrap();
        let err = install_forge_like(&core, "forge", "1.20.1", Some("47.9.9"), &fake_bad, None, &on_log).await.unwrap_err();
        assert!(err.contains("código 3") && err.contains("algo salio mal"), "{err}");
        assert!(!tmp.path().join("game/installers/forge-1.20.1-47.9.9.jar").exists(), "el instalador fallido se borra");
    }
}
