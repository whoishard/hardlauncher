//! Marca de sesión y modo seguro (port de `session-marker.json` de main.js).
//!
//! Si la sesión anterior no cerró "limpio" (el proceso se cayó), o si el
//! jugador activó el modo seguro a mano, el launcher arranca sin aceleración
//! por GPU. Esto se decide ANTES de crear el webview, así que lee el archivo
//! directo de disco y no depende del `Core`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

fn marker_path(config: &Path) -> PathBuf {
    config.join("session-marker.json")
}

/// Lee la marca. Sin archivo (o ilegible) = sesión limpia y modo seguro apagado.
pub fn read(config: &Path) -> Value {
    std::fs::read_to_string(marker_path(config))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "cleanExit": true, "safeMode": false }))
}

/// Mezcla `partial` sobre la marca actual y la guarda (errores ignorados:
/// si ni esto se puede escribir no hay mucho más por hacer).
pub fn write(config: &Path, partial: Value) {
    let mut current = read(config);
    if let (Some(cur), Some(new)) = (current.as_object_mut(), partial.as_object()) {
        for (k, v) in new {
            cur.insert(k.clone(), v.clone());
        }
    }
    let _ = std::fs::create_dir_all(config);
    let _ = std::fs::write(marker_path(config), current.to_string());
}

pub fn safe_mode(config: &Path) -> bool {
    read(config).get("safeMode").and_then(Value::as_bool).unwrap_or(false)
}

pub fn set_safe_mode(config: &Path, value: bool) -> bool {
    write(config, json!({ "safeMode": value }));
    value
}

/// Decide si esta sesión arranca en modo seguro y la deja marcada como
/// "sucia": si el cierre es normal se vuelve a limpiar con `mark_clean`.
pub fn begin(config: &Path) -> bool {
    let prev = read(config);
    let safe = prev.get("safeMode").and_then(Value::as_bool).unwrap_or(false)
        || prev.get("cleanExit").and_then(Value::as_bool) == Some(false);
    write(config, json!({ "cleanExit": false }));
    safe
}

pub fn mark_clean(config: &Path) {
    write(config, json!({ "cleanExit": true }));
}

/// Carpeta `config` de datos del usuario, resuelta sin `AppHandle` (hace falta
/// antes de crear el webview). Misma lógica que `Dirs::resolve`.
pub fn early_config_dir() -> Option<PathBuf> {
    let user_data = if let Some(custom) = std::env::var_os(crate::paths::ENV_OVERRIDE) {
        PathBuf::from(custom)
    } else {
        let base = if cfg!(target_os = "windows") {
            PathBuf::from(std::env::var_os("APPDATA")?)
        } else if cfg!(target_os = "macos") {
            PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support")
        } else if let Some(x) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(x)
        } else {
            PathBuf::from(std::env::var_os("HOME")?).join(".config")
        };
        crate::paths::pick_user_data_dir(&base)
    };
    Some(user_data.join("config"))
}

/// Apaga la aceleración por GPU del webview del sistema. Hay que llamarlo
/// antes de crear la ventana.
pub fn disable_gpu() {
    if cfg!(target_os = "windows") {
        let mut args = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        if !args.contains("--disable-gpu") {
            if !args.is_empty() {
                args.push(' ');
            }
            args.push_str("--disable-gpu");
        }
        std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", args);
    } else if cfg!(target_os = "linux") {
        std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let c = dir.path();
        // Primera vez: limpio y sin modo seguro.
        assert!(!begin(c));
        // Quedó sucia: la próxima arranca en modo seguro (una vez).
        assert!(begin(c));
        mark_clean(c);
        assert!(!begin(c));
        mark_clean(c);
        // Modo seguro manual persiste.
        assert!(set_safe_mode(c, true));
        assert!(safe_mode(c));
        assert!(begin(c));
        mark_clean(c);
        assert!(begin(c));
        set_safe_mode(c, false);
        mark_clean(c);
        assert!(!begin(c));
    }

    #[test]
    fn unreadable_marker_is_clean() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("session-marker.json"), "no es json").unwrap();
        assert!(!begin(dir.path()));
    }
}
