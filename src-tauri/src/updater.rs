//! Búsqueda de actualizaciones (port del chequeo "manual" de electron/updater.js).
//!
//! Consulta la última release de GitHub y avisa por `updater:event`:
//! `checking` → `manual {version,url}` | `not-available` | `error {message}`.
//! No descarga ni instala nada: la auto-actualización en sitio necesita
//! `tauri-plugin-updater` y claves de firma (ver README).

use serde_json::{json, Value};

use crate::state::{Core, Emit};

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

/// Una consulta completa; emite los estados y devuelve el último.
pub async fn check(core: &Core, emit: &Emit, current: &str) -> Value {
    emit("updater:event", json!({ "status": "checking" }));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_compare() {
        assert!(is_newer("1.2.0", "1.1.6"));
        assert!(is_newer("v1.10.0", "1.9.9"));
        assert!(!is_newer("1.1.6", "1.1.6"));
        assert!(!is_newer("1.1.5", "1.1.6"));
        assert!(is_newer("2", "1.9.9"));
        assert!(!is_newer("1.1.6-beta.1", "1.1.6"));
    }
}
