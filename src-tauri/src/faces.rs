//! Caché de caras de las cuentas en disco (port de src/auth/faceCache.js).
//!
//! `get_face` devuelve al instante lo que haya guardado y, si falta o venció,
//! baja la imagen en segundo plano y avisa por `auth:faceUpdated`. Se guarda
//! en `config/account-faces.json`, con el mismo formato que Electron.

use std::sync::Arc;

use base64::Engine;
use serde_json::{json, Value};

use crate::state::{Core, Emit};

/// 12 h: un cambio de skin se nota en un tiempo razonable sin bajar todo en cada arranque.
const TTL_MS: u64 = 12 * 60 * 60 * 1000;
const PREMIUM_FACE_SIZE: u32 = 128;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn fetch_as_data_url(core: &Core, url: &str) -> Result<String, String> {
    let response = core
        .http
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {} pidiendo {url}", response.status().as_u16()));
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/png")
        .to_string();
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    Ok(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// Descarga y guarda; si falla (sin internet, servicio caído) deja lo que hubiera.
async fn refresh(core: &Core, key: &str, remote_url: &str) -> Option<String> {
    let data_url = fetch_as_data_url(core, remote_url).await.ok()?;
    let entry = json!({ "dataUrl": data_url, "fetchedAt": now_ms(), "ttlMs": TTL_MS });
    core.faces.update(|m| {
        m.insert(key.to_string(), entry);
    })
    .ok()?;
    Some(data_url)
}

/// Lo guardado al instante (o `null`); si hace falta, refresca en segundo plano.
pub fn get_face(core: &Arc<Core>, key: &str, remote_url: &str, emit: &Emit) -> Result<Value, String> {
    if key.is_empty() || remote_url.is_empty() {
        return Ok(Value::Null);
    }
    let cached = core.faces.get(key)?;
    let fetched_at = cached.as_ref().and_then(|c| c["fetchedAt"].as_u64());
    let ttl = cached.as_ref().and_then(|c| c["ttlMs"].as_u64()).unwrap_or(TTL_MS);
    let stale = fetched_at.map(|t| now_ms().saturating_sub(t) > ttl).unwrap_or(true);
    if stale {
        let (core, emit) = (core.clone(), emit.clone());
        let (key, url) = (key.to_string(), remote_url.to_string());
        tauri::async_runtime::spawn(async move {
            if let Some(data_url) = refresh(&core, &key, &url).await {
                emit("auth:faceUpdated", json!({ "accountId": key, "dataUrl": data_url }));
            }
        });
    }
    Ok(cached.map(|c| c["dataUrl"].clone()).filter(Value::is_string).unwrap_or(Value::Null))
}

/// Textura completa que el renderer recorta para mostrar la cara.
fn full_skin_face_url(account: &Value) -> Option<String> {
    let skin = account["skinUrl"].as_str().filter(|s| !s.is_empty())?;
    // Una skin local (data URL) no tiene nada que ir a buscar por red.
    (!skin.starts_with("data:")).then(|| skin.to_string())
}

/// Al arrancar: calienta el caché de todas las cuentas sin esperar a que el
/// jugador abra el selector. Usa las mismas claves que AccountAvatar.jsx.
pub fn prefetch_all(core: &Arc<Core>, emit: &Emit) {
    let accounts = crate::accounts::list(core).unwrap_or_default();
    for account in &accounts {
        let id = account["id"].as_str().unwrap_or_default();
        if let Some(url) = full_skin_face_url(account) {
            let _ = get_face(core, id, &url, emit);
        }
        let premium_without_skin = account["type"] == "premium"
            && account["uuid"].as_str().is_some_and(|u| !u.is_empty())
            && account["skinUrl"].as_str().map_or(true, |s| s.is_empty());
        if premium_without_skin {
            let uuid = account["uuid"].as_str().unwrap_or_default();
            let url = format!("https://mc-heads.net/avatar/{uuid}/{PREMIUM_FACE_SIZE}/true");
            let _ = get_face(core, &format!("{id}:mchead"), &url, emit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::mock_server_on;
    use crate::paths::Dirs;
    use crate::state::Endpoints;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[tokio::test]
    async fn devuelve_lo_guardado_al_instante_y_refresca_en_segundo_plano() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        mock_server_on(port, HashMap::from([("/face.png".to_string(), vec![(200, b"PNGDATA".to_vec())])])).await;
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::new(Dirs::new(tmp.path().to_path_buf()), Endpoints::default()).unwrap();
        let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let ev = events.clone();
        let emit: Emit = Arc::new(move |e, p| ev.lock().unwrap().push((e.to_string(), p)));
        let url = format!("http://127.0.0.1:{port}/face.png");

        // Nada guardado: null al instante; después llega el evento con la imagen.
        assert_eq!(get_face(&core, "acc1", &url, &emit).unwrap(), Value::Null);
        let mut got = None;
        for _ in 0..100 {
            if let Some(e) = events.lock().unwrap().first().cloned() {
                got = Some(e);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let (name, payload) = got.expect("evento auth:faceUpdated");
        assert_eq!(name, "auth:faceUpdated");
        assert_eq!(payload["accountId"], "acc1");
        let data_url = payload["dataUrl"].as_str().unwrap().to_string();
        assert_eq!(data_url, format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode("PNGDATA")));

        // Ahora sí está guardado y vigente: se devuelve sin pedir nada nuevo.
        let before = events.lock().unwrap().len();
        assert_eq!(get_face(&core, "acc1", &url, &emit).unwrap(), json!(data_url));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(events.lock().unwrap().len(), before);

        // Sin clave o sin URL: null y nada que hacer.
        assert_eq!(get_face(&core, "", &url, &emit).unwrap(), Value::Null);
        assert_eq!(get_face(&core, "x", "", &emit).unwrap(), Value::Null);
    }

    #[test]
    fn que_cara_se_precarga() {
        assert_eq!(full_skin_face_url(&json!({"skinUrl": "https://x/s.png"})).as_deref(), Some("https://x/s.png"));
        assert_eq!(full_skin_face_url(&json!({"skinUrl": "data:image/png;base64,AA"})), None);
        assert_eq!(full_skin_face_url(&json!({"skinUrl": null})), None);
    }
}
