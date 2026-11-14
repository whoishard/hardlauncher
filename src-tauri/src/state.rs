//! Estado del núcleo del juego: carpetas, almacenes JSON, cliente HTTP,
//! URLs de los servicios y procesos del juego en ejecución.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::{oneshot, watch};

use crate::download::{self, Progress};
use crate::paths::Dirs;
use crate::store::JsonStore;

/// Callback para emitir eventos al renderer (`game:log`, `game:exit`...).
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// URLs de los servicios externos. Se pueden reemplazar (tests con un
/// servidor local; no hay variables de entorno para esto a propósito).
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub version_manifest: String,
    pub runtime_manifest: String,
    pub resources: String,
    pub fabric_meta: String,
    pub quilt_meta: String,
    pub forge_promos: String,
    pub forge_maven: String,
    pub neoforge_versions: String,
    pub neoforge_maven: String,
    pub fabric_maven: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            version_manifest: "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json".into(),
            runtime_manifest: "https://piston-meta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json".into(),
            resources: "https://resources.download.minecraft.net".into(),
            fabric_meta: "https://meta.fabricmc.net/v2".into(),
            quilt_meta: "https://meta.quiltmc.org/v3".into(),
            forge_promos: "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json".into(),
            forge_maven: "https://maven.minecraftforge.net".into(),
            neoforge_versions: "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge".into(),
            neoforge_maven: "https://maven.neoforged.net/releases".into(),
            fabric_maven: "https://maven.fabricmc.net/".into(),
        }
    }
}

/// Un juego en ejecución: permite pedirle que se cierre y esperar a que lo haga.
pub struct RunningGame {
    pub kill: Mutex<Option<oneshot::Sender<()>>>,
    pub done: watch::Receiver<bool>,
}

pub struct Core {
    pub dirs: Dirs,
    pub settings: JsonStore,
    pub instances: JsonStore,
    pub accounts: JsonStore,
    pub http: reqwest::Client,
    pub endpoints: Endpoints,
    pub running: Mutex<HashMap<String, Arc<RunningGame>>>,
}

impl Core {
    pub fn new(dirs: Dirs, endpoints: Endpoints) -> Result<Arc<Self>, String> {
        dirs.ensure_all()?;
        let core = Arc::new(Self {
            settings: JsonStore::new(dirs.config.join("settings.json")),
            instances: JsonStore::new(dirs.config.join("instances.json")),
            accounts: JsonStore::new(dirs.config.join("accounts.json")),
            http: download::new_client()?,
            endpoints,
            running: Mutex::new(HashMap::new()),
            dirs,
        });
        crate::settings::init_first_run(&core)?;
        Ok(core)
    }

    pub fn progress_from(emit: &Emit, event: &'static str) -> Progress {
        let emit = emit.clone();
        Arc::new(move |value| emit(event, value))
    }
}

pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}
