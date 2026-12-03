//! Efectos de escritorio de los ajustes (lo que hacía `settings:update` en
//! electron/main.js además de guardar): Discord Rich Presence, ícono según el
//! color de acento e inicio con el sistema.

use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::discord::Discord;
use crate::{settings, state::Core, tray};

fn has(partial: &Value, key: &str) -> bool {
    partial.get(key).is_some()
}

/// Registra o quita el inicio automático. En desarrollo no hace nada: se
/// registraría el binario de depuración, que no tiene sentido.
pub fn apply_autostart(app: &AppHandle, enabled: bool) {
    if cfg!(debug_assertions) {
        return;
    }
    use tauri_plugin_autostart::ManagerExt;
    let manager = app.autolaunch();
    let result = if enabled { manager.enable() } else { manager.disable() };
    if let Err(e) = result {
        eprintln!("No se pudo registrar el inicio con el sistema: {e}");
    }
}

/// Se llama tras guardar `partial` en los ajustes.
pub fn after_settings_update(app: &AppHandle, partial: &Value) {
    let discord = app.state::<Arc<Discord>>();
    if has(partial, "discordRichPresence") {
        discord.set_enabled(partial["discordRichPresence"].as_bool().unwrap_or(false));
    }
    if let Some(accent) = partial.get("accentColor").and_then(Value::as_str) {
        tray::apply_accent(app, accent);
        discord.set_accent(accent);
    }
    if has(partial, "launchAtStartup") {
        apply_autostart(app, partial["launchAtStartup"].as_bool().unwrap_or(false));
    }
}

/// Estado inicial al arrancar: se re-aplica en cada inicio para no
/// desincronizarse con lo que el sistema tenga registrado.
pub fn apply_at_startup(app: &AppHandle, core: &Core) {
    let current = Value::Object(settings::get(core).unwrap_or_default());
    let discord = app.state::<Arc<Discord>>();
    discord.set_accent(current["accentColor"].as_str().unwrap_or("red"));
    discord.set_enabled(current["discordRichPresence"].as_bool().unwrap_or(false));
    apply_autostart(app, current["launchAtStartup"].as_bool().unwrap_or(false));
    if let Some(accent) = current["accentColor"].as_str() {
        tray::apply_accent(app, accent);
    }
}
