//! Actualizaciones (reemplaza electron-updater).
//!
//! Dos modos, elegidos solos:
//!
//! - **Automático** (`tauri-plugin-updater`): baja el instalador firmado de la
//!   última release, verifica la firma y ofrece "Reiniciar ahora". Requiere la
//!   clave pública en `plugins.updater.pubkey` de `tauri.conf.json` y, en Linux,
//!   correr como AppImage (un .deb instalado por dpkg no se puede reemplazar solo).
//! - **Manual**: consulta la última release de GitHub y avisa con el link
//!   para bajarla a mano. Es el modo de respaldo: se usa si no hay clave
//!   configurada, en Linux sin AppImage, o si el modo automático falla (por
//!   ejemplo, una release vieja que todavía no trae `latest.json`).
//!
//! Eventos por `updater:event` (los mismos que ya entiende el renderer):
//! `checking`, `available {version}`, `downloading {percent}`, `ready {version}`,
//! `manual {version,url}`, `not-available`, `error {message}`.

use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Mutex;

use crate::state::{Core, Emit};

/// Actualización ya descargada, esperando que el jugador reinicie.
#[derive(Default)]
pub struct State {
    pending: Mutex<Option<(Update, Vec<u8>)>>,
}

/// Compara versiones `x.y.z` simples.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split(['-', '+'])
            .next()
            .unwrap_or("")
            .split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parse(latest), parse(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// ¿Está configurada la clave pública del updater?
fn has_pubkey(app: &AppHandle) -> bool {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(Value::as_str)
        .is_some_and(|k| !k.trim().is_empty())
}

/// Linux solo puede autoactualizar el formato AppImage.
fn can_self_update() -> bool {
    !cfg!(target_os = "linux") || std::env::var_os("APPIMAGE").is_some()
}

/// Chequeo "manual" contra la API de GitHub: no descarga nada.
pub async fn check_manual(core: &Core, emit: &Emit, current: &str) -> Value {
    let result = async {
        let resp = core
            .http
            .get(&core.endpoints.github_latest_release)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("GitHub respondió {status}"));
        }
        resp.json::<Value>().await.map_err(|e| e.to_string())
    }
    .await;
    let payload = match result {
        Ok(data) => {
            let latest = data["tag_name"].as_str().unwrap_or("").trim_start_matches('v').to_string();
            if !latest.is_empty() && is_newer(&latest, current) {
                json!({ "status": "manual", "version": latest, "url": data["html_url"] })
            } else {
                json!({ "status": "not-available" })
            }
        }
        Err(message) => json!({ "status": "error", "message": message }),
    };
    emit("updater:event", payload.clone());
    payload
}

/// Modo automático. `Ok(())` si terminó de forma normal (haya o no update);
/// `Err` si falló algo y conviene caer al modo manual.
async fn check_auto(app: &AppHandle, emit: &Emit) -> Result<(), String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| e.to_string())? else {
        emit("updater:event", json!({ "status": "not-available" }));
        return Ok(());
    };
    let version = update.version.clone();
    emit("updater:event", json!({ "status": "available", "version": version }));

    let (mut done, mut last_percent) = (0u64, -1i64);
    let progress = emit.clone();
    let bytes = update
        .download(
            move |chunk, total| {
                done += chunk as u64;
                let percent = total.filter(|t| *t > 0).map_or(-1, |t| (done * 100 / t) as i64);
                if percent != last_percent {
                    last_percent = percent;
                    let pct = if percent < 0 { Value::Null } else { json!(percent) };
                    progress("updater:event", json!({ "status": "downloading", "percent": pct, "version": null }));
                }
            },
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;

    *app.state::<State>().pending.lock().await = Some((update, bytes));
    emit("updater:event", json!({ "status": "ready", "version": version }));
    Ok(())
}

/// Una consulta completa (la usan el arranque, el temporizador y el botón de Ajustes).
pub async fn check(app: &AppHandle, core: &Core, emit: &Emit) {
    let current = app.package_info().version.to_string();
    emit("updater:event", json!({ "status": "checking" }));
    if has_pubkey(app) && can_self_update() {
        match check_auto(app, emit).await {
            Ok(()) => return,
            Err(e) => eprintln!("Actualización automática falló, uso el aviso manual: {e}"),
        }
    }
    check_manual(core, emit, &current).await;
}

/// "Reiniciar ahora": instala lo ya descargado y reinicia.
pub async fn install(app: &AppHandle, emit: &Emit) -> Result<(), String> {
    let pending = app.state::<State>().pending.lock().await.take();
    let Some((update, bytes)) = pending else { return Ok(()) };
    if let Err(e) = update.install(bytes) {
        emit("updater:event", json!({ "status": "error", "message": e.to_string() }));
        return Err(e.to_string());
    }
    // En Windows el instalador cierra la app; en el resto hay que reiniciar a mano.
    app.restart();
}

/// Revisa ~8 s después de arrancar y cada 4 h. Solo en builds de release.
pub fn schedule(app: &AppHandle, core: Arc<Core>, emit: Emit) {
    if cfg!(debug_assertions) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        loop {
            check(&app, &core, &emit).await;
            tokio::time::sleep(std::time::Duration::from_secs(4 * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn version_compare() {
        assert!(is_newer("1.2.0", "1.1.6"));
        assert!(is_newer("v1.10.0", "1.9.9"));
        assert!(!is_newer("1.1.6", "1.1.6"));
        assert!(!is_newer("1.1.5", "1.1.6"));
        assert!(is_newer("2", "1.9.9"));
        assert!(!is_newer("1.1.6-beta.1", "1.1.6"));
    }

    #[tokio::test]
    async fn manual_check_against_mock_github() {
        let release = json!({ "tag_name": "v1.2.0", "html_url": "https://github.com/x/y/releases/tag/v1.2.0" });
        let routes = HashMap::from([
            ("/new".to_string(), vec![(200u16, release.to_string().into_bytes())]),
            ("/down".to_string(), vec![(500u16, b"boom".to_vec())]),
        ]);
        let (base, _) = crate::download::tests::mock_server(routes).await;
        let (_tmp, core) = crate::accounts::tests::test_core();
        let events: Arc<std::sync::Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        let emit: Emit = Arc::new(move |_, p| sink.lock().unwrap().push(p));

        let mut ep = core.endpoints.clone();
        ep.github_latest_release = format!("{base}/new");
        let core_new = Core::new(core.dirs.clone(), ep).unwrap();
        let out = check_manual(&core_new, &emit, "1.1.6").await;
        assert_eq!((out["status"].as_str(), out["version"].as_str()), (Some("manual"), Some("1.2.0")));
        assert_eq!(check_manual(&core_new, &emit, "1.2.0").await["status"], "not-available");

        let mut ep = core.endpoints.clone();
        ep.github_latest_release = format!("{base}/down");
        let core_down = Core::new(core.dirs.clone(), ep).unwrap();
        let out = check_manual(&core_down, &emit, "1.1.6").await;
        assert_eq!(out["status"], "error");
        assert!(out["message"].as_str().unwrap().contains("500"));
        assert_eq!(events.lock().unwrap().len(), 3);
    }
}
