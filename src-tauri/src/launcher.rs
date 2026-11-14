//! Lanzamiento del juego (port de src/core/launcher.js).
//!
//! `build_launch_command` es una función pura (sin red ni disco) para poder
//! comparar sus argumentos, uno a uno, contra los que arma la versión JS.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::{oneshot, watch};

use crate::state::{lock, Core, Emit, RunningGame};
use crate::download::Progress;
use crate::loaders::{self, hide_console, FabricLike};
use crate::versions::{self, InstallResult};
use crate::{instances, java};

#[cfg(windows)]
const CLASSPATH_SEPARATOR: &str = ";";
#[cfg(not(windows))]
const CLASSPATH_SEPARATOR: &str = ":";

// ---------------------------------------------------------------------------
// Argumentos de lanzamiento
// ---------------------------------------------------------------------------

/// Cómo escribiría JavaScript este valor dentro de un template string.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Reemplaza `${clave}`; las claves desconocidas quedan tal cual.
pub fn resolve_placeholders(text: &str, values: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after.find('}') {
            Some(end)
                if !after[..end].is_empty() && after[..end].chars().all(|c| c.is_alphanumeric() || c == '_') =>
            {
                let key = &after[..end];
                match values.get(key) {
                    Some(v) => out.push_str(v),
                    None => {
                        out.push_str("${");
                        out.push_str(key);
                        out.push('}');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn rule_matches(rule: &Value, features: &HashMap<&str, bool>) -> bool {
    if let Some(name) = rule["os"]["name"].as_str() {
        if name != versions::os_name() {
            return false;
        }
    }
    if let Some(required) = rule["features"].as_object() {
        for (key, expected) in required {
            let actual = features.get(key.as_str()).copied().unwrap_or(false);
            let expected = match expected {
                Value::Bool(b) => *b,
                other => other.as_i64().map(|n| n != 0).unwrap_or(!other.is_null()),
            };
            if actual != expected {
                return false;
            }
        }
    }
    true
}

fn rules_allow(rules: &[Value], features: &HashMap<&str, bool>) -> bool {
    let mut allowed = false;
    for rule in rules {
        if rule_matches(rule, features) {
            allowed = rule["action"] == "allow";
        }
    }
    allowed
}

/// Aplana la lista `arguments.jvm`/`arguments.game` de un JSON de versión.
pub fn extract_args(
    args_field: &Value,
    values: &HashMap<String, String>,
    features: &HashMap<&str, bool>,
) -> Vec<String> {
    let mut out = Vec::new();
    for arg in args_field.as_array().into_iter().flatten() {
        match arg {
            Value::String(s) => out.push(resolve_placeholders(s, values)),
            Value::Object(_) => {
                let Some(rules) = arg["rules"].as_array() else { continue };
                if !rules_allow(rules, features) {
                    continue;
                }
                match &arg["value"] {
                    Value::Array(list) => {
                        out.extend(list.iter().map(|v| resolve_placeholders(&js_string(v), values)))
                    }
                    other => out.push(resolve_placeholders(&js_string(other), values)),
                }
            }
            _ => {}
        }
    }
    out
}

/// Clave "grupo/artefacto + sufijo (clasificador)" de una librería: dos
/// versiones de la misma librería comparten clave y la del loader pisa a la
/// vanilla (evita el choque típico de ASM/jopt-simple duplicadas).
pub fn library_key(lib_path: &str) -> String {
    let path = Path::new(lib_path);
    let file = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let version_dir = path.parent().unwrap_or(Path::new(""));
    let version = version_dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let artifact_dir = version_dir.parent().unwrap_or(Path::new(""));
    let artifact = artifact_dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let prefix = format!("{artifact}-{version}");
    let suffix = file.strip_prefix(&prefix).unwrap_or(&file);
    format!("{}|{}", artifact_dir.to_string_lossy(), suffix)
}

pub struct LaunchInput<'a> {
    pub instance: &'a Value,
    pub account: &'a Value,
    pub settings: &'a Map<String, Value>,
    pub install: &'a InstallResult,
    pub java_bin: &'a Path,
    /// Perfil que dejó el instalador de Forge/NeoForge, ya con sus librerías.
    pub loader_profile: Option<&'a Value>,
    pub loader_libraries: &'a [PathBuf],
    pub fabric: Option<&'a FabricLike>,
    pub direct_connect: Option<&'a Value>,
    pub quick_play_singleplayer: Option<&'a str>,
}

#[derive(Debug)]
pub struct LaunchCommand {
    pub java_bin: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub fullscreen: bool,
    pub used_quick_play_singleplayer: bool,
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

pub fn build_launch_command(input: &LaunchInput) -> LaunchCommand {
    let LaunchInput { instance, account, settings, install, java_bin, .. } = input;
    let setting = |k: &str| settings.get(k).cloned().unwrap_or(Value::Null);
    let custom = |k: &str| truthy(&instance[k]);

    let (res_w, res_h, fullscreen) = if custom("customWindow") {
        (instance["resolutionWidth"].clone(), instance["resolutionHeight"].clone(), truthy(&instance["fullscreen"]))
    } else {
        (setting("defaultResolutionWidth"), setting("defaultResolutionHeight"), truthy(&setting("defaultFullscreen")))
    };
    let (mem_min, mem_max) = if custom("customMemory") {
        (instance["memoryMin"].clone(), instance["memoryMax"].clone())
    } else {
        (setting("defaultMemoryMin"), setting("defaultMemoryMax"))
    };

    // Classpath: base vanilla + librerías del loader (las del loader pisan a las iguales).
    let mut classpath: Vec<String> = install.classpath.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let mut main_class = install.version_details["mainClass"].as_str().unwrap_or_default().to_string();
    if let Some(profile) = input.loader_profile {
        let mut by_key: HashMap<String, usize> =
            classpath.iter().enumerate().map(|(i, p)| (library_key(p), i)).collect();
        for lib in input.loader_libraries {
            let lib = lib.to_string_lossy().into_owned();
            let key = library_key(&lib);
            match by_key.get(&key) {
                Some(&i) => classpath[i] = lib,
                None => {
                    by_key.insert(key, classpath.len());
                    classpath.push(lib);
                }
            }
        }
        if let Some(mc) = profile["mainClass"].as_str().filter(|s| !s.is_empty()) {
            main_class = mc.to_string();
        }
    }
    if let Some(fabric) = input.fabric {
        classpath.extend(fabric.extra_libraries.iter().map(|p| p.to_string_lossy().into_owned()));
        main_class = fabric.main_class.clone();
    }
    let classpath = classpath.join(CLASSPATH_SEPARATOR);

    let s = |v: &Value| js_string(v);
    let acct = |k: &str| account[k].as_str().unwrap_or("undefined").to_string();
    let mut values: HashMap<String, String> = HashMap::new();
    let mut put = |k: &str, v: String| {
        values.insert(k.to_string(), v);
    };
    put("auth_player_name", acct("username"));
    put("version_name", s(&instance["mcVersion"]));
    put("game_directory", s(&instance["dir"]));
    put("assets_root", install.assets_dir.to_string_lossy().into_owned());
    put("assets_index_name", install.asset_index_id.clone());
    put("auth_uuid", acct("uuid"));
    put("auth_access_token", acct("accessToken"));
    put("user_type", if account["type"] == "premium" { "msa" } else { "legacy" }.to_string());
    put("version_type", s(&instance["versionType"]));
    put("natives_directory", install.natives_dir.to_string_lossy().into_owned());
    put("launcher_name", "Hard Launcher".to_string());
    put("launcher_version", "1.0.0".to_string());
    put("classpath", classpath.clone());
    put("library_directory", install.game_root.join("libraries").to_string_lossy().into_owned());
    put("classpath_separator", CLASSPATH_SEPARATOR.to_string());
    put("auth_xuid", account["xuid"].as_str().filter(|s| !s.is_empty()).unwrap_or("0").to_string());
    put(
        "clientid",
        account["clientId"].as_str().filter(|s| !s.is_empty()).unwrap_or("00000000-0000-0000-0000-000000000000").to_string(),
    );
    put("resolution_width", s(&res_w));
    put("resolution_height", s(&res_h));

    let direct = input.direct_connect.filter(|d| truthy(&d["host"]));
    let quick_single = input.quick_play_singleplayer.filter(|s| !s.is_empty());
    if let Some(d) = direct {
        let host = s(&d["host"]);
        let port = d["port"].as_u64().unwrap_or(0);
        put(
            "quickPlayMultiplayer",
            if port != 0 && port != 25565 { format!("{host}:{port}") } else { host },
        );
    } else if let Some(world) = quick_single {
        put("quickPlaySingleplayer", world.to_string());
    }

    let features: HashMap<&str, bool> = HashMap::from([
        ("is_demo_user", false),
        ("has_custom_resolution", true),
        ("has_quick_plays_support", direct.is_some() || quick_single.is_some()),
        ("is_quick_play_singleplayer", quick_single.is_some()),
        ("is_quick_play_multiplayer", direct.is_some()),
        ("is_quick_play_realms", false),
    ]);

    let details = &install.version_details;
    let profile = input.loader_profile.unwrap_or(&Value::Null);
    let mut jvm_from_version = extract_args(&details["arguments"]["jvm"], &values, &features);
    jvm_from_version.extend(extract_args(&profile["arguments"]["jvm"], &values, &features));
    let mut game_from_version = extract_args(&details["arguments"]["game"], &values, &features);
    game_from_version.extend(extract_args(&profile["arguments"]["game"], &values, &features));

    // Formato viejo (< 1.13): una sola cadena con los argumentos del juego.
    let legacy = profile["minecraftArguments"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| details["minecraftArguments"].as_str().filter(|s| !s.is_empty()));
    let legacy_game: Vec<String> = legacy
        .map(|a| resolve_placeholders(a, &values).split(' ').map(str::to_owned).collect())
        .unwrap_or_default();

    let custom_jvm: Vec<String> = if custom("customJvmArgs") {
        instance["jvmArgs"].as_str().unwrap_or("").split(' ').filter(|s| !s.is_empty()).map(str::to_owned).collect()
    } else {
        Vec::new()
    };

    let mut args: Vec<String> = vec![
        format!("-Xms{}M", s(&mem_min)),
        format!("-Xmx{}M", s(&mem_max)),
        format!("-Djava.library.path={}", install.natives_dir.to_string_lossy()),
    ];
    args.extend(custom_jvm);
    if jvm_from_version.is_empty() {
        args.push("-cp".into());
        args.push(classpath.clone());
    } else {
        args.extend(jvm_from_version);
    }
    args.push(main_class.clone());
    args.extend(if game_from_version.is_empty() { legacy_game } else { game_from_version });

    if !args.iter().any(|a| a == "-cp") {
        let at = args.iter().position(|a| *a == main_class).unwrap_or(args.len());
        args.insert(at, classpath.clone());
        args.insert(at, "-cp".into());
    }

    if let Some(d) = direct {
        if !args.iter().any(|a| a == "--quickPlayMultiplayer") {
            let port = d["port"].as_u64().filter(|p| *p != 0).unwrap_or(25565);
            args.extend(["--server".to_string(), s(&d["host"]), "--port".to_string(), port.to_string()]);
        }
    }

    let used_quick_play_singleplayer = args.iter().any(|a| a == "--quickPlaySingleplayer");
    LaunchCommand {
        java_bin: java_bin.to_path_buf(),
        args,
        cwd: PathBuf::from(s(&instance["dir"])),
        fullscreen,
        used_quick_play_singleplayer,
    }
}

/// Fuerza `fullscreen:true` en options.txt (el juego no tiene argumento para eso).
pub fn apply_fullscreen_option(instance_dir: &Path, fullscreen: bool) -> std::io::Result<()> {
    if !fullscreen {
        return Ok(());
    }
    let path = instance_dir.join("options.txt");
    let mut lines: Vec<String> = match fs::read_to_string(&path) {
        Ok(text) => text.split('\n').filter(|l| !l.is_empty()).map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    };
    match lines.iter().position(|l| l.starts_with("fullscreen:")) {
        Some(i) => lines[i] = "fullscreen:true".into(),
        None => lines.push("fullscreen:true".into()),
    }
    fs::write(path, lines.join("\n") + "\n")
}

/// `CLAVE=valor` por línea; ignora vacías y comentarios (#).
pub fn parse_env_vars(text: &str) -> Vec<(String, String)> {
    text.split('\n')
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            Some((k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Procesos
// ---------------------------------------------------------------------------

/// Una línea de shell ejecutada con el intérprete del sistema (como `exec`/`shell:true` de Node).
fn shell_command(line: &str) -> Command {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.raw_arg(format!("/D /S /C \"{line}\""));
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(line);
        c
    };
    hide_console(&mut cmd);
    cmd
}

async fn run_hook(command: &str, cwd: &Path, label: &str, emit: &Emit) {
    if command.trim().is_empty() {
        return;
    }
    emit("game:log", json!(format!("[Hard Launcher] Ejecutando hook ({label}): {command}")));
    let mut cmd = shell_command(command);
    cmd.current_dir(cwd).stdin(Stdio::null());
    match cmd.output().await {
        Ok(out) => {
            for text in [&out.stdout, &out.stderr] {
                let text = String::from_utf8_lossy(text);
                if !text.trim().is_empty() {
                    emit("game:log", json!(text.trim_end()));
                }
            }
            if !out.status.success() {
                emit(
                    "game:log",
                    json!(format!("[Hard Launcher] El hook de {label} terminó con error: código {}", out.status.code().map(|c| c.to_string()).unwrap_or_else(|| "desconocido".into()))),
                );
            }
        }
        Err(e) => emit("game:log", json!(format!("[Hard Launcher] El hook de {label} terminó con error: {e}"))),
    }
}

fn pump_lines<R: AsyncRead + Unpin + Send + 'static>(reader: R, emit: Emit) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        // Los bytes inválidos en UTF-8 no deben cortar el log (Windows usa codepages).
        while let Ok(Some(line)) = lines.next_line().await {
            emit("game:log", json!(line));
        }
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub async fn stop_instance(core: &Core, instance_id: &str) -> bool {
    let entry = lock(&core.running).get(instance_id).cloned();
    let Some(entry) = entry else { return false };
    if let Some(tx) = lock(&entry.kill).take() {
        let _ = tx.send(());
    }
    let mut done = entry.done.clone();
    let _ = done.wait_for(|finished| *finished).await;
    true
}

pub fn is_running(core: &Core, instance_id: &str) -> bool {
    lock(&core.running).contains_key(instance_id)
}

// ---------------------------------------------------------------------------
// Preparación (Forge/NeoForge/Fabric/Quilt)
// ---------------------------------------------------------------------------

/// Librerías de un perfil del loader, descargando las que falten.
async fn resolve_loader_libraries(
    core: &Core,
    profile: &Value,
    progress: Option<&Progress>,
) -> Vec<PathBuf> {
    let libraries_dir = core.dirs.game.join("libraries");
    let mut out = Vec::new();
    for lib in profile["libraries"].as_array().into_iter().flatten() {
        if lib["rules"].is_array() && !versions::library_allowed(lib) {
            continue;
        }
        let artifact = &lib["downloads"]["artifact"];
        let rel = artifact["path"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| lib["name"].as_str().and_then(loaders::maven_path_from_name));
        let Some(rel) = rel else { continue };
        let dest = libraries_dir.join(&rel);
        if !dest.exists() {
            let url = match (artifact["url"].as_str().filter(|u| !u.is_empty()), lib["url"].as_str()) {
                (Some(u), _) => u.to_string(),
                (None, Some(base)) => format!("{}/{rel}", base.trim_end_matches('/')),
                // Lo genera un procesador del instalador, o no aplica a este perfil.
                (None, None) => continue,
            };
            if crate::download::download_file(&core.http, &url, &dest, artifact["sha1"].as_str(), progress, 3)
                .await
                .is_err()
            {
                continue;
            }
        }
        out.push(dest);
    }
    out
}

struct Prepared {
    install: InstallResult,
    java_bin: PathBuf,
    loader_profile: Option<Value>,
    loader_libraries: Vec<PathBuf>,
    fabric: Option<FabricLike>,
}

async fn prepare_forge_like(
    core: &Core,
    instance: &Value,
    java_bin: &Path,
    progress: Option<Progress>,
    emit: &Emit,
) -> Result<(Value, Vec<PathBuf>, String), String> {
    let loader = instance["loader"].as_str().unwrap_or_default();
    let mc = instance["mcVersion"].as_str().unwrap_or_default();
    let wanted = instance["loaderVersion"].as_str().filter(|s| !s.is_empty());
    if let Some(p) = &progress {
        p(json!({ "stage": "loader" }));
    }
    emit(
        "game:log",
        json!(format!("[Hard Launcher] Verificando {loader} {}...", wanted.unwrap_or("(última recomendada)"))),
    );
    let log_emit = emit.clone();
    let on_log = move |line: String| log_emit("game:log", json!(line));
    let result =
        loaders::install_forge_like(core, loader, mc, wanted, java_bin, progress.clone(), &on_log).await?;
    if wanted != Some(result.loader_version.as_str()) {
        instances::update(core, instance["id"].as_str().unwrap_or_default(), &json!({ "loaderVersion": result.loader_version }))?;
    }
    let libraries = resolve_loader_libraries(core, &result.profile, progress.as_ref()).await;
    Ok((result.profile, libraries, result.version_id))
}

/// Fabric/Quilt: si la instancia no tiene versión de loader, se elige y guarda la más nueva.
async fn prepare_fabric_like(
    core: &Core,
    instance: &Value,
    progress: Option<Progress>,
) -> Result<FabricLike, String> {
    let loader = instance["loader"].as_str().unwrap_or_default();
    let mc = instance["mcVersion"].as_str().unwrap_or_default();
    let mut loader_version = instance["loaderVersion"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    if loader_version.is_none() {
        let available = loaders::list_loader_versions(core, loader, mc).await?;
        let first = available.as_array().and_then(|l| l.first()).ok_or_else(|| {
            format!("No hay versiones de {loader} disponibles para Minecraft {mc}.")
        })?;
        let version = first["version"].as_str().unwrap_or_default().to_string();
        instances::update(core, instance["id"].as_str().unwrap_or_default(), &json!({ "loaderVersion": version }))?;
        loader_version = Some(version);
    }
    loaders::install_fabric_like(core, loader, mc, &loader_version.unwrap_or_default(), progress).await
}

async fn prepare(
    core: &Core,
    instance: &mut Value,
    progress: Option<Progress>,
    emit: &Emit,
) -> Result<Prepared, String> {
    let install = versions::ensure_version_installed(core, instance["mcVersion"].as_str().unwrap_or_default(), progress.clone()).await?;
    let instance_java = if truthy(&instance["customJava"]) { instance["javaPath"].as_str() } else { None };
    let java_bin = java::ensure_java_for_version(core, &install.version_details, progress.clone(), instance_java).await?;
    emit("game:log", json!(format!("[Hard Launcher] Usando Java: {}", java_bin.display())));

    let mut prepared = Prepared { install, java_bin, loader_profile: None, loader_libraries: Vec::new(), fabric: None };
    match instance["loader"].as_str().unwrap_or("vanilla") {
        "forge" | "neoforge" => {
            let (profile, libs, version_id) =
                prepare_forge_like(core, instance, &prepared.java_bin, progress, emit).await?;
            prepared.loader_profile = Some(profile);
            prepared.loader_libraries = libs;
            emit("game:log", json!(format!("[Hard Launcher] Usando {version_id}.")));
            if let Some(fresh) = instances::get(core, instance["id"].as_str().unwrap_or_default())? {
                *instance = fresh;
            }
        }
        "fabric" | "quilt" => {
            prepared.fabric = Some(prepare_fabric_like(core, instance, progress).await?);
            if let Some(fresh) = instances::get(core, instance["id"].as_str().unwrap_or_default())? {
                *instance = fresh;
            }
        }
        _ => {}
    }
    Ok(prepared)
}

// ---------------------------------------------------------------------------
// launch / repair
// ---------------------------------------------------------------------------

pub struct Hooks {
    pub emit: Emit,
    /// Se llama cuando el proceso del juego termina (código de salida).
    pub on_exit: Arc<dyn Fn(Option<i32>) + Send + Sync>,
}

/// Prepara todo, lanza el juego y devuelve el pid. El proceso se vigila en
/// segundo plano: al terminar actualiza el tiempo jugado y emite `game:exit`.
pub async fn launch(
    core: &Arc<Core>,
    mut instance: Value,
    account: Value,
    hooks: Hooks,
    direct_connect: Option<Value>,
    quick_play_singleplayer: Option<String>,
) -> Result<Value, String> {
    let emit = hooks.emit.clone();
    let id = instance["id"].as_str().unwrap_or_default().to_string();
    if is_running(core, &id) {
        return Err("Esta instancia ya se está ejecutando.".into());
    }
    let progress = Core::progress_from(&emit, "game:downloadProgress");
    let name = js_string(&instance["name"]);
    emit(
        "game:log",
        json!(format!(
            "[Hard Launcher] Preparando instancia \"{name}\" ({} / {})...",
            js_string(&instance["mcVersion"]),
            js_string(&instance["loader"])
        )),
    );
    let dir = PathBuf::from(js_string(&instance["dir"]));
    fs::create_dir_all(&dir).map_err(|e| format!("No se pudo crear la carpeta de la instancia: {e}"))?;

    if truthy(&instance["customHooks"]) {
        if let Some(cmd) = instance["preLaunchHook"].as_str() {
            run_hook(cmd, &dir, "pre-lanzamiento", &emit).await;
        }
    }

    let prepared = prepare(core, &mut instance, Some(progress), &emit).await?;
    emit(
        "game:log",
        json!(format!(
            "[Hard Launcher] Cuenta activa: {} ({})",
            js_string(&account["username"]),
            if account["type"] == "premium" { "Premium/Microsoft" } else { "No-Premium/Offline" }
        )),
    );

    let direct = direct_connect.filter(|d| truthy(&d["host"]));
    if let Some(d) = &direct {
        let port = d["port"].as_u64().filter(|p| *p != 0).unwrap_or(25565);
        emit("game:log", json!(format!("[Hard Launcher] Uniéndose directo a {}:{port}...", js_string(&d["host"]))));
    } else if let Some(world) = quick_play_singleplayer.as_deref().filter(|w| !w.is_empty()) {
        emit("game:log", json!(format!("[Hard Launcher] Entrando directo al mundo \"{world}\"...")));
    }

    let settings = crate::settings::get(core)?;
    let command = build_launch_command(&LaunchInput {
        instance: &instance,
        account: &account,
        settings: &settings,
        install: &prepared.install,
        java_bin: &prepared.java_bin,
        loader_profile: prepared.loader_profile.as_ref(),
        loader_libraries: &prepared.loader_libraries,
        fabric: prepared.fabric.as_ref(),
        direct_connect: direct.as_ref(),
        quick_play_singleplayer: quick_play_singleplayer.as_deref().filter(|w| !w.is_empty()),
    });

    if quick_play_singleplayer.as_deref().is_some_and(|w| !w.is_empty()) && !command.used_quick_play_singleplayer {
        emit(
            "game:log",
            json!("[Hard Launcher] Esta versión de Minecraft es anterior a 1.20 y no soporta entrar directo a un mundo: se abre en el menú principal."),
        );
    }
    if let Err(e) = apply_fullscreen_option(&command.cwd, command.fullscreen) {
        emit("game:log", json!(format!("[Hard Launcher] No se pudo activar pantalla completa: {e}")));
    }

    let wrapper = if truthy(&instance["customHooks"]) { instance["wrapperHook"].as_str().unwrap_or("").trim() } else { "" };
    let mut process = if wrapper.is_empty() {
        let mut c = Command::new(&command.java_bin);
        c.args(&command.args);
        c
    } else {
        let quoted: Vec<String> = command.args.iter().map(|a| format!("\"{a}\"")).collect();
        shell_command(&format!("{wrapper} \"{}\" {}", command.java_bin.display(), quoted.join(" ")))
    };
    process
        .current_dir(&command.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if truthy(&instance["customEnvVars"]) {
        process.envs(parse_env_vars(instance["envVars"].as_str().unwrap_or("")));
    }
    hide_console(&mut process);

    let mut child = process.spawn().map_err(|e| format!("No se pudo iniciar Java ({}): {e}", command.java_bin.display()))?;
    let pid = child.id();
    let started = now_ms();
    let out_task = child.stdout.take().map(|s| pump_lines(s, emit.clone()));
    let err_task = child.stderr.take().map(|s| pump_lines(s, emit.clone()));

    let (kill_tx, kill_rx) = oneshot::channel::<()>();
    let (done_tx, done_rx) = watch::channel(false);
    lock(&core.running).insert(
        id.clone(),
        Arc::new(RunningGame { kill: std::sync::Mutex::new(Some(kill_tx)), done: done_rx }),
    );

    let core = core.clone();
    let post_exit = if truthy(&instance["customHooks"]) { instance["postExitHook"].as_str().map(str::to_owned) } else { None };
    tokio::spawn(async move {
        let status = tokio::select! {
            status = child.wait() => status,
            _ = kill_rx => {
                let _ = child.start_kill();
                child.wait().await
            }
        };
        // Un proceso hijo (p. ej. con un wrapper) puede seguir con las tuberías
        // abiertas: no se espera más que un momento por las últimas líneas.
        for task in [out_task, err_task].into_iter().flatten() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        }
        let code = status.ok().and_then(|s| s.code());
        lock(&core.running).remove(&id);

        emit(
            "game:log",
            json!(format!(
                "[Hard Launcher] El proceso del juego terminó con código {}.",
                code.map(|c| c.to_string()).unwrap_or_else(|| "null".into())
            )),
        );
        let previous = instances::get(&core, &id).ok().flatten().and_then(|i| i["totalPlaytime"].as_u64()).unwrap_or(0);
        let _ = instances::update(
            &core,
            &id,
            &json!({ "lastPlayed": now_ms(), "totalPlaytime": previous + now_ms().saturating_sub(started) }),
        );
        if let Some(cmd) = post_exit.filter(|c| !c.trim().is_empty()) {
            run_hook(&cmd, &dir, "post-cierre", &emit).await;
        }
        let _ = done_tx.send(true);
        emit("game:exit", code.map(Value::from).unwrap_or(Value::Null));
        (hooks.on_exit)(code);
    });

    Ok(json!({ "pid": pid }))
}

/// Vuelve a verificar/descargar todo lo de la instancia (versión, librerías,
/// assets, Java y loader).
pub async fn repair_instance(core: &Arc<Core>, mut instance: Value, emit: Emit) -> Result<(), String> {
    emit(
        "instances:repairLog",
        json!(format!("[Hard Launcher] Reparando instancia \"{}\"...", js_string(&instance["name"]))),
    );
    // Los mensajes del loader/Java van al log de reparación, no al del juego.
    let repair_emit: Emit = {
        let emit = emit.clone();
        Arc::new(move |event, payload| {
            let event = if event == "game:log" { "instances:repairLog" } else { event };
            emit(event, payload)
        })
    };
    let progress = Core::progress_from(&emit, "instances:repairProgress");
    prepare(core, &mut instance, Some(progress), &repair_emit).await?;
    emit("instances:repairLog", json!("[Hard Launcher] Reparación completa."));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cada caso de tests/golden/launch_cases.json lo generó el launcher.js REAL
    /// (scripts/golden-launch.cjs); el port de Rust tiene que armar exactamente
    /// los mismos argumentos, en el mismo orden.
    #[cfg(unix)]
    #[test]
    fn argumentos_identicos_a_los_del_launcher_js() {
        let cases: Value = serde_json::from_str(include_str!("../tests/golden/launch_cases.json")).unwrap();
        let cases = cases["cases"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let paths = |v: &Value| -> Vec<PathBuf> {
                v.as_array().unwrap().iter().map(|p| PathBuf::from(p.as_str().unwrap())).collect()
            };
            let install = InstallResult {
                version_details: case["details"].clone(),
                client_jar: PathBuf::new(),
                classpath: paths(&case["install"]["classpath"]),
                natives_dir: PathBuf::from(case["install"]["nativesDir"].as_str().unwrap()),
                assets_dir: PathBuf::from(case["install"]["assetsDir"].as_str().unwrap()),
                asset_index_id: case["install"]["assetIndexId"].as_str().unwrap().to_string(),
                game_root: PathBuf::from(case["install"]["gameRoot"].as_str().unwrap()),
            };
            let settings = case["settings"].as_object().unwrap();
            let fabric = case["fabric"].as_object().map(|f| FabricLike {
                main_class: f["mainClass"].as_str().unwrap().to_string(),
                extra_libraries: paths(&f["extraLibraries"]),
            });
            let loader_libraries = paths(&case["loaderLibraries"]);
            let loader_profile = if case["loaderProfile"].is_null() { None } else { Some(&case["loaderProfile"]) };
            let direct = if case["directConnect"].is_null() { None } else { Some(&case["directConnect"]) };

            let command = build_launch_command(&LaunchInput {
                instance: &case["instance"],
                account: &case["account"],
                settings,
                install: &install,
                java_bin: Path::new("/usr/bin/java"),
                loader_profile,
                loader_libraries: &loader_libraries,
                fabric: fabric.as_ref(),
                direct_connect: direct,
                quick_play_singleplayer: case["quickPlay"].as_str(),
            });

            let expected = &case["expected"];
            let expected_args: Vec<String> =
                expected["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
            assert_eq!(command.args, expected_args, "caso: {name}");
            assert_eq!(command.fullscreen, expected["fullscreen"].as_bool().unwrap(), "fullscreen, caso: {name}");
            assert_eq!(
                command.used_quick_play_singleplayer,
                expected["usedQuickPlaySingleplayer"].as_bool().unwrap(),
                "quickPlaySingleplayer, caso: {name}"
            );
            assert_eq!(command.cwd, PathBuf::from(expected["cwd"].as_str().unwrap()), "cwd, caso: {name}");
        }
    }

    #[test]
    fn placeholders() {
        let values = HashMap::from([("a".to_string(), "1".to_string())]);
        assert_eq!(resolve_placeholders("x${a}y${b}z${", &values), "x1y${b}z${");
        assert_eq!(resolve_placeholders("${a}${a}", &values), "11");
        assert_eq!(resolve_placeholders("${}", &values), "${}");
        assert_eq!(resolve_placeholders("$ {a}", &values), "$ {a}");
    }

    #[test]
    fn clave_de_libreria_ignora_la_version() {
        assert_eq!(
            library_key("/g/libraries/org/ow2/asm/asm/9.3/asm-9.3.jar"),
            library_key("/g/libraries/org/ow2/asm/asm/9.5/asm-9.5.jar")
        );
        assert_ne!(
            library_key("/g/libraries/org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1.jar"),
            library_key("/g/libraries/org/lwjgl/lwjgl/3.3.1/lwjgl-3.3.1-natives-linux.jar")
        );
    }

    #[test]
    fn env_vars_y_fullscreen() {
        assert_eq!(
            parse_env_vars("# comentario\n\nA=1\n  B = dos = tres \nSINIGUAL\n"),
            vec![("A".to_string(), "1".to_string()), ("B".to_string(), "dos = tres".to_string())]
        );
        let tmp = tempfile::tempdir().unwrap();
        apply_fullscreen_option(tmp.path(), false).unwrap();
        assert!(!tmp.path().join("options.txt").exists());
        fs::write(tmp.path().join("options.txt"), "fov:70\nfullscreen:false\n").unwrap();
        apply_fullscreen_option(tmp.path(), true).unwrap();
        assert_eq!(fs::read_to_string(tmp.path().join("options.txt")).unwrap(), "fov:70\nfullscreen:true\n");
    }

    // ---- Lanzamiento real de punta a punta (java simulado con un script) ----

    #[cfg(unix)]
    mod e2e {
        use super::*;
        use crate::download::tests::mock_server_on;
        use crate::paths::Dirs;
        use crate::state::Endpoints;
        use sha1::{Digest, Sha1};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Mutex;
        use std::time::Duration;

        fn sha1_hex(d: &[u8]) -> String {
            hex::encode(Sha1::digest(d))
        }

        async fn setup() -> (tempfile::TempDir, Arc<Core>) {
            let jar = b"JAR".to_vec();
            let index = serde_json::to_vec(&json!({"objects": {}})).unwrap();
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let base = format!("http://127.0.0.1:{port}");
            let details = serde_json::to_vec(&json!({
                "id": "9.9", "mainClass": "net.minecraft.client.main.Main",
                "minecraftArguments": "--username ${auth_player_name} --gameDir ${game_directory}",
                "downloads": {"client": {"url": format!("{base}/client.jar"), "sha1": sha1_hex(&jar)}},
                "assetIndex": {"id": "idx", "url": format!("{base}/idx.json"), "sha1": sha1_hex(&index)},
                "libraries": []
            })).unwrap();
            let manifest = serde_json::to_vec(&json!({"latest": {}, "versions": [
                {"id": "9.9", "type": "release", "releaseTime": "x", "url": format!("{base}/v.json")}]})).unwrap();
            mock_server_on(port, std::collections::HashMap::from([
                ("/manifest.json".to_string(), vec![(200, manifest)]),
                ("/v.json".to_string(), vec![(200, details)]),
                ("/client.jar".to_string(), vec![(200, jar)]),
                ("/idx.json".to_string(), vec![(200, index)]),
            ])).await;
            let tmp = tempfile::tempdir().unwrap();
            let core = Core::new(
                Dirs::new(tmp.path().to_path_buf()),
                Endpoints { version_manifest: format!("{base}/manifest.json"), ..Endpoints::default() },
            ).unwrap();
            (tmp, core)
        }

        fn fake_java(dir: &Path, body: &str) -> PathBuf {
            let path = dir.join("fake-java");
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        fn new_instance(core: &Core, java: &Path, extra: Value) -> Value {
            let inst = instances::create(core, &json!({"name": "E2E", "mcVersion": "9.9"})).unwrap();
            let mut patch = json!({"customJava": true, "javaPath": java.to_string_lossy()});
            for (k, v) in extra.as_object().unwrap() {
                patch[k] = v.clone();
            }
            instances::update(core, inst["id"].as_str().unwrap(), &patch).unwrap()
        }

        struct Capture {
            events: Arc<Mutex<Vec<(String, Value)>>>,
            exit: Arc<Mutex<Option<Option<i32>>>>,
        }
        impl Capture {
            fn hooks(&self) -> Hooks {
                let events = self.events.clone();
                let exit = self.exit.clone();
                Hooks {
                    emit: Arc::new(move |e, p| events.lock().unwrap().push((e.to_string(), p))),
                    on_exit: Arc::new(move |c| *exit.lock().unwrap() = Some(c)),
                }
            }
            fn new() -> Self {
                Self { events: Arc::default(), exit: Arc::default() }
            }
            fn logs(&self) -> Vec<String> {
                self.events.lock().unwrap().iter().filter(|(e, _)| e == "game:log").map(|(_, p)| p.as_str().unwrap().to_string()).collect()
            }
            async fn wait_exit(&self) -> Option<i32> {
                for _ in 0..200 {
                    if let Some(code) = *self.exit.lock().unwrap() {
                        return code;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                panic!("el juego no terminó; logs: {:?}", self.logs());
            }
        }

        fn account() -> Value {
            json!({"id": "o", "type": "offline", "username": "Hard", "uuid": "u", "accessToken": "t"})
        }

        #[tokio::test]
        async fn lanza_captura_logs_hooks_y_registra_el_tiempo_jugado() {
            let (tmp, core) = setup().await;
            let java = fake_java(tmp.path(), "echo \"args: $*\"; echo \"error de prueba\" >&2; exit 7");
            let instance = new_instance(&core, &java, json!({
                "customHooks": true, "preLaunchHook": "echo pre-hook-ok", "postExitHook": "echo post-hook-ok",
                "customEnvVars": true, "envVars": "MI_VAR=1",
            }));
            let id = instance["id"].as_str().unwrap().to_string();

            let cap = Capture::new();
            let result = launch(&core, instance, account(), cap.hooks(), None, None).await.unwrap();
            assert!(result["pid"].as_u64().unwrap() > 0);
            assert_eq!(cap.wait_exit().await, Some(7));

            let logs = cap.logs().join("\n");
            assert!(logs.contains("pre-hook-ok") && logs.contains("post-hook-ok"), "{logs}");
            assert!(logs.contains("args: -Xms") && logs.contains("--username Hard"), "{logs}");
            assert!(logs.contains("error de prueba"), "stderr también va al log");
            assert!(logs.contains("terminó con código 7"), "{logs}");
            let events = cap.events.lock().unwrap();
            let exit_event = events.iter().find(|(e, _)| e == "game:exit").unwrap();
            assert_eq!(exit_event.1, json!(7));
            assert!(events.iter().any(|(e, p)| e == "game:downloadProgress" && p["file"] == "9.9.jar"));
            drop(events);

            assert!(!is_running(&core, &id));
            let after = instances::get(&core, &id).unwrap().unwrap();
            assert!(after["lastPlayed"].as_u64().unwrap() > 0);
            assert!(after["totalPlaytime"].as_u64().is_some());
        }

        #[tokio::test]
        async fn se_puede_detener_y_no_deja_lanzar_dos_veces() {
            let (tmp, core) = setup().await;
            let java = fake_java(tmp.path(), "echo listo; sleep 30");
            let instance = new_instance(&core, &java, json!({}));
            let id = instance["id"].as_str().unwrap().to_string();
            let cap = Capture::new();
            launch(&core, instance.clone(), account(), cap.hooks(), None, None).await.unwrap();
            assert!(is_running(&core, &id));

            let again = launch(&core, instance, account(), Capture::new().hooks(), None, None).await.unwrap_err();
            assert!(again.contains("ya se está ejecutando"), "{again}");

            for _ in 0..100 {
                if cap.logs().iter().any(|l| l == "listo") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(stop_instance(&core, &id).await);
            assert!(!is_running(&core, &id));
            assert!(cap.exit.lock().unwrap().is_some(), "on_exit se llamó");
            assert!(!stop_instance(&core, &id).await, "ya no hay nada que detener");
        }

        #[tokio::test]
        async fn un_java_inexistente_da_un_error_claro() {
            let (tmp, mut core) = setup().await;
            // Sin Java propio y con el servicio de runtimes inalcanzable (puerto cerrado).
            let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            Arc::get_mut(&mut core).unwrap().endpoints.runtime_manifest = format!("http://127.0.0.1:{closed}/all.json");
            let instance = new_instance(&core, &tmp.path().join("nada"), json!({"customJava": false}));
            let err = launch(&core, instance, account(), Capture::new().hooks(), None, None).await.unwrap_err();
            assert!(err.contains("No se pudo conectar"), "{err}");
        }
    }
}
