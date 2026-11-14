//! Ajustes globales (port de src/store/settingsStore.js).

use serde_json::{json, Map, Value};

use crate::state::Core;
use crate::store::Object;

/// Valores por defecto de electron-store. Memoria e idioma se calculan en el
/// primer arranque (`init_first_run`); estos son los de respaldo del JS.
fn defaults() -> Object {
    let Value::Object(map) = json!({
        "defaultMemoryMin": 1024,
        "defaultMemoryMax": 4096,
        "defaultResolutionWidth": 854,
        "defaultResolutionHeight": 480,
        "defaultFullscreen": false,
        "javaPathOverride": null,
        "keepLauncherOpenWhilePlaying": true,
        "discordRichPresence": true,
        "theme": "oled",
        "accentColor": "red",
        "language": "es",
        "launchAtStartup": true,
        "termsAcceptedVersion": null,
        "defaultJvmArgs": "",
        "defaultEnvVars": "",
        "defaultPreLaunchHook": "",
        "defaultWrapperHook": "",
        "defaultPostExitHook": ""
    }) else {
        unreachable!()
    };
    map
}

/// Mitad de la RAM, redondeada a 512 MB, entre 1536 y 8192.
pub fn recommended_max_memory_mb(total_mb: u64) -> u64 {
    let half = ((total_mb as f64 / 2.0 / 512.0).round() as u64) * 512;
    half.clamp(1536, 8192)
}

/// Un cuarto de la máxima, redondeado a 256 MB, con piso de 512 MB.
pub fn recommended_min_memory_mb(max_mb: u64) -> u64 {
    let quarter = ((max_mb as f64 / 4.0 / 256.0).round() as u64) * 256;
    quarter.max(512).min(max_mb)
}

/// es / pt según el idioma del sistema; cualquier otro → inglés.
pub fn language_from_locale(locale: &str) -> &'static str {
    match locale.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase().as_str() {
        "es" => "es",
        "pt" => "pt",
        _ => "en",
    }
}

/// Primera vez (no existe settings.json): calcula y persiste memoria e idioma.
pub fn init_first_run(core: &Core) -> Result<(), String> {
    if core.settings.exists() {
        return Ok(());
    }
    let total_mb = crate::system::total_memory_mb().unwrap_or(8192);
    let max = recommended_max_memory_mb(total_mb);
    let min = recommended_min_memory_mb(max);
    let language = language_from_locale(&sys_locale::get_locale().unwrap_or_default());
    core.settings.update(|m| {
        m.insert("defaultMemoryMin".into(), json!(min));
        m.insert("defaultMemoryMax".into(), json!(max));
        m.insert("language".into(), json!(language));
    })
}

/// Defaults + lo guardado (lo guardado manda), como `store.store`.
pub fn get(core: &Core) -> Result<Object, String> {
    let mut merged = defaults();
    for (key, value) in core.settings.read()? {
        merged.insert(key, value);
    }
    Ok(merged)
}

pub fn update(core: &Core, partial: &Value) -> Result<Object, String> {
    let Some(changes) = partial.as_object() else {
        return Err("Los ajustes a guardar deben ser un objeto.".into());
    };
    core.settings.update(|m| {
        for (key, value) in changes {
            m.insert(key.clone(), value.clone());
        }
    })?;
    get(core)
}

/// Atajo para leer un ajuste ya con su valor por defecto.
pub fn value(settings: &Map<String, Value>, key: &str) -> Value {
    settings.get(key).cloned().unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Valores esperados: detectRecommendedMaxMemoryMb / MinMemoryMb del JS.
    #[test]
    fn memoria_recomendada_como_en_el_js() {
        assert_eq!(recommended_max_memory_mb(4096), 2048);
        assert_eq!(recommended_max_memory_mb(2048), 1536); // piso
        assert_eq!(recommended_max_memory_mb(16384), 8192);
        assert_eq!(recommended_max_memory_mb(65536), 8192); // techo
        assert_eq!(recommended_max_memory_mb(8000), 4096); // 4000/512=7.81 → 8 → 4096
        assert_eq!(recommended_min_memory_mb(8192), 2048);
        assert_eq!(recommended_min_memory_mb(1536), 512);
        assert_eq!(recommended_min_memory_mb(2048), 512);
    }

    #[test]
    fn idioma_por_defecto() {
        assert_eq!(language_from_locale("es-UY"), "es");
        assert_eq!(language_from_locale("pt_BR"), "pt");
        assert_eq!(language_from_locale("fr-FR"), "en");
        assert_eq!(language_from_locale(""), "en");
    }
}
