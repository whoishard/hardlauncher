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
    // --- Login de Microsoft / Minecraft ---
    pub ms_authorize: String,
    /// Dirección a la que Microsoft redirige con `?code=...` al terminar el login.
    pub ms_redirect: String,
    pub ms_token: String,
    pub xbl_authenticate: String,
    pub xsts_authorize: String,
    pub mc_login: String,
    pub mc_profile: String,
    pub mc_entitlements: String,
    pub xbox_profile: String,
    // --- Modrinth / CurseForge ---
    pub modrinth_api: String,
    pub supabase_url: String,
    pub supabase_key: String,
    pub github_latest_release: String,
    pub curseforge_download: String,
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
            ms_authorize: "https://login.live.com/oauth20_authorize.srf".into(),
            ms_redirect: "https://login.live.com/oauth20_desktop.srf".into(),
            ms_token: "https://login.live.com/oauth20_token.srf".into(),
            xbl_authenticate: "https://user.auth.xboxlive.com/user/authenticate".into(),
            xsts_authorize: "https://xsts.auth.xboxlive.com/xsts/authorize".into(),
            mc_login: "https://api.minecraftservices.com/authentication/login_with_xbox".into(),
            mc_profile: "https://api.minecraftservices.com/minecraft/profile".into(),
            mc_entitlements: "https://api.minecraftservices.com/entitlements/mcstore".into(),
            xbox_profile: "https://profile.xboxlive.com/users/me/profile/settings".into(),
            modrinth_api: "https://api.modrinth.com/v2".into(),
            supabase_url: crate::presence::SUPABASE_URL.into(),
            supabase_key: crate::presence::SUPABASE_ANON_KEY.into(),
            github_latest_release: "https://api.github.com/repos/whoishard/hardlauncher/releases/latest".into(),
            curseforge_download: "https://www.curseforge.com/api/v1/mods".into(),
        }
    }
}

impl Endpoints {
    /// Solo en compilaciones de desarrollo: `HARD_LAUNCHER_AUTH_TEST_BASE=http://127.0.0.1:PUERTO`
    /// manda todo el login a un servidor de pruebas local. En las de producción
    /// esta variable se ignora por completo.
    pub fn from_env() -> Self {
        let mut ep = Self::default();
        if cfg!(debug_assertions) {
            if let Ok(base) = std::env::var("HARD_LAUNCHER_AUTH_TEST_BASE") {
                let base = base.trim_end_matches('/');
                ep.ms_authorize = format!("{base}/oauth/authorize");
                ep.ms_redirect = format!("{base}/oauth20_desktop.srf");
                ep.ms_token = format!("{base}/oauth/token");
                ep.xbl_authenticate = format!("{base}/xbl");
                ep.xsts_authorize = format!("{base}/xsts");
                ep.mc_login = format!("{base}/mc/login");
                ep.mc_profile = format!("{base}/mc/profile");
                ep.mc_entitlements = format!("{base}/mc/entitlements");
                ep.xbox_profile = format!("{base}/xbox/profile");
            }
        }
        ep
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
    pub faces: JsonStore,
    pub http: reqwest::Client,
    pub endpoints: Endpoints,
    pub modrinth: crate::modrinth::Modrinth,
    pub jobs: crate::jobs::Jobs,
    pub presence: Arc<crate::presence::Presence>,
    pub running: Mutex<HashMap<String, Arc<RunningGame>>>,
}

impl Core {
    pub fn new(dirs: Dirs, endpoints: Endpoints) -> Result<Arc<Self>, String> {
        dirs.ensure_all()?;
        let core = Arc::new(Self {
            settings: JsonStore::new(dirs.config.join("settings.json")),
            instances: JsonStore::new(dirs.config.join("instances.json")),
            accounts: JsonStore::new(dirs.config.join("accounts.json")),
            faces: JsonStore::new(dirs.config.join("account-faces.json")),
            http: download::new_client()?,
            modrinth: crate::modrinth::Modrinth::new(download::new_client()?, &endpoints.modrinth_api),
            jobs: crate::jobs::Jobs::default(),
            presence: Arc::new(crate::presence::Presence::default()),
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
