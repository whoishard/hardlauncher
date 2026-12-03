//! Hard Launcher — proceso principal en Rust (reemplaza a electron/main.js).
//!
//! Migración por etapas: el renderer (React) sigue llamando a
//! `window.hardLauncher.*` y el puente (src/renderer/tauriBridge.js) manda todo
//! al comando `ipc` de este crate, que despacha por nombre de canal igual que
//! los `ipcMain.handle(...)` de Electron. Los canales que todavía no se
//! migraron devuelven un error claro (ver `ipc::dispatch`).

mod accounts;
mod desktop;
mod discord;
mod download;
mod faces;
mod files;
mod dragdrop;
mod instances;
mod ipc;
mod java;
mod jobs;
mod launcher;
mod launchers;
mod loaders;
mod modrinth;
mod modrinthdb;
mod content;
mod archive;
mod ziputil;
mod msauth;
mod nbt;
mod worlds;
mod msauth_window;
mod paths;
mod presence;
mod serverping;
mod servers;
mod session;
mod settings;
mod updater;
mod state;
mod store;
mod system;
mod tray;
mod versions;
mod windows;

use std::sync::atomic::AtomicBool;
use std::time::Instant;

use tauri::Manager;

/// Estado compartido de la app.
pub struct AppState {
    /// `true` cuando se está saliendo DE VERDAD (menú de bandeja → Salir,
    /// `app:quit`). Mientras sea `false`, cerrar la ventana principal solo la
    /// manda a la bandeja (mismo comportamiento que `isQuittingApp` en Electron).
    pub quitting: AtomicBool,
    /// Evita revelar la ventana principal más de una vez.
    pub main_revealed: AtomicBool,
    /// Momento de arranque, para respetar el tiempo mínimo del splash.
    pub started_at: Instant,
}

pub fn run() {
    // Modo seguro: se decide antes de crear el webview (ver session.rs).
    if let Some(config) = session::early_config_dir() {
        if session::begin(&config) {
            session::disable_gpu();
        }
    }
    tauri::Builder::default()
        // Debe ir primero: si ya hay un launcher abierto, el segundo intento
        // solo trae al frente la ventana del primero (como 'second-instance').
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            tray::show_main(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, None))
        .manage(std::sync::Arc::new(discord::Discord::start()))
        .manage(AppState {
            quitting: AtomicBool::new(false),
            main_revealed: AtomicBool::new(false),
            started_at: Instant::now(),
        })
        .manage(dragdrop::DroppedPaths::default())
        .invoke_handler(tauri::generate_handler![ipc::ipc, dragdrop::read_dropped_file])
        .setup(|app| {
            let handle = app.handle();
            let dirs = paths::Dirs::resolve(handle)?;
            let core = state::Core::new(dirs, state::Endpoints::from_env())?;
            if let Err(e) = instances::migrate_legacy_folders(&core) {
                eprintln!("No se pudieron migrar las carpetas de instancias: {e}");
            }
            app.manage(core.clone());
            // Calienta el caché de caras de las cuentas sin esperar al selector.
            faces::prefetch_all(&core, &ipc::emitter(handle));
            windows::create_splash(handle)?;
            windows::create_main(handle)?;
            let accent = settings::get(&core)
                .ok()
                .and_then(|s| s.get("accentColor").and_then(|v| v.as_str().map(str::to_owned)))
                .unwrap_or_else(|| "red".into());
            tray::create(handle, &accent)?;
            desktop::apply_at_startup(handle, &core);
            presence::start(core.clone(), ipc::emitter(handle));
            updater_schedule(handle, core);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("no se pudo iniciar Hard Launcher")
        .run(|app, event| {
            // Cinturón y tirantes: si por cualquier camino la app empieza a
            // salir, se marca como salida real para que el handler de cierre de
            // la ventana principal no la intercepte.
            if let tauri::RunEvent::Exit = event {
                if let Some(core) = app.try_state::<std::sync::Arc<state::Core>>() {
                    core.presence.stop();
                    session::mark_clean(&core.dirs.config);
                }
            }
            if let tauri::RunEvent::ExitRequested { .. } = event {
                app.state::<AppState>()
                    .quitting
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
}

/// Chequeo de actualizaciones ~8 s después de arrancar y cada 4 h. Solo en
/// builds de release (en desarrollo no hay nada que buscar).
fn updater_schedule(app: &tauri::AppHandle, core: std::sync::Arc<state::Core>) {
    if cfg!(debug_assertions) {
        return;
    }
    let emit = ipc::emitter(app);
    let version = app.package_info().version.to_string();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        loop {
            updater::check(&core, &emit, &version).await;
            tokio::time::sleep(std::time::Duration::from_secs(4 * 3600)).await;
        }
    });
}
