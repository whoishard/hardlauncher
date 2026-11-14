//! Carpetas de datos del launcher.
//!
//! Tienen que ser EXACTAMENTE las mismas que usa la versión Electron
//! (`app.getPath('userData')`), porque ahí viven las instancias, los mundos y
//! gigas de assets/librerías del jugador: si Tauri usara otra carpeta, el
//! launcher arrancaría "vacío" y habría que migrar todo.
//!
//! Electron resuelve `userData` como `<appData>/<nombre de la app>`, donde
//! `<appData>` es `%APPDATA%` (Windows), `~/Library/Application Support`
//! (macOS) o `$XDG_CONFIG_HOME`/`~/.config` (Linux) — justo lo que devuelve
//! `config_dir()` en Tauri. El nombre sale del `package.json` (`hard-launcher`),
//! pero como no se pudo comprobar contra una instalación real, también se
//! prueba `Hard Launcher` (el `productName`) y se usa la carpeta que ya exista.

use std::fs;
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};
use unicode_normalization::UnicodeNormalization;

/// Para tests y para quien quiera apuntar el launcher a otra carpeta de datos.
pub const ENV_OVERRIDE: &str = "HARD_LAUNCHER_DATA_DIR";

/// Nombres que Electron pudo usar para la carpeta, en orden de preferencia.
const FOLDER_NAMES: [&str; 2] = ["hard-launcher", "Hard Launcher"];

#[derive(Clone, Debug)]
pub struct Dirs {
    #[allow(dead_code)]
    pub user_data: PathBuf,
    /// Configuración interna: settings.json, accounts.json, instances.json...
    pub config: PathBuf,
    /// Caché compartida de Minecraft: versions/, libraries/, assets/.
    pub game: PathBuf,
    /// Runtimes de Java descargados.
    pub runtimes: PathBuf,
    /// Una carpeta por instancia.
    pub instances: PathBuf,
}

impl Dirs {
    pub fn new(user_data: PathBuf) -> Self {
        Self {
            config: user_data.join("config"),
            game: user_data.join("game"),
            runtimes: user_data.join("runtimes"),
            instances: user_data.join("instances"),
            user_data,
        }
    }

    pub fn resolve(app: &AppHandle) -> Result<Self, String> {
        if let Some(custom) = std::env::var_os(ENV_OVERRIDE) {
            return Ok(Self::new(PathBuf::from(custom)));
        }
        let base = app
            .path()
            .config_dir()
            .map_err(|e| format!("No se pudo ubicar la carpeta de datos del sistema: {e}"))?;
        Ok(Self::new(pick_user_data_dir(&base)))
    }

    /// Crea (si faltan) las carpetas que el JS creaba al vuelo con
    /// `getXxx()`: config, game, runtimes e instances.
    pub fn ensure_all(&self) -> Result<(), String> {
        for dir in [&self.config, &self.game, &self.runtimes, &self.instances] {
            fs::create_dir_all(dir)
                .map_err(|e| format!("No se pudo crear la carpeta {}: {e}", dir.display()))?;
        }
        Ok(())
    }
}

/// Elige cuál de los nombres posibles es la carpeta de datos real: la que ya
/// tiene configuración o instancias. Si ninguna existe (instalación nueva),
/// usa el nombre del `package.json`.
pub fn pick_user_data_dir(app_data: &Path) -> PathBuf {
    for name in FOLDER_NAMES {
        let candidate = app_data.join(name);
        if candidate.join("config").join("settings.json").is_file()
            || candidate.join("instances").is_dir()
        {
            return candidate;
        }
    }
    app_data.join(FOLDER_NAMES[0])
}

// ---------------------------------------------------------------------------
// Nombres de carpeta de instancia (port de src/shared/paths.js)
// ---------------------------------------------------------------------------

fn is_windows_reserved(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "con" | "prn" | "aux" | "nul") {
        return true;
    }
    // com1-9 y lpt1-9
    let bytes = lower.as_bytes();
    bytes.len() == 4
        && (lower.starts_with("com") || lower.starts_with("lpt"))
        && (b'1'..=b'9').contains(&bytes[3])
}

/// Convierte el nombre "lindo" de una instancia en un nombre de carpeta válido
/// en Windows/macOS/Linux: sin caracteres prohibidos, sin espacios o puntos al
/// final, sin nombres reservados y con largo razonable. Si no queda nada
/// usable, devuelve `instancia`.
pub fn sanitize_folder_name(raw: &str) -> String {
    const FALLBACK: &str = "instancia";

    let normalized: String = raw.nfc().collect();
    let replaced: String = normalized
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if (c as u32) < 0x20 => ' ',
            c => c,
        })
        .collect();

    // `\s+` → un solo espacio, y trim.
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut name = collapsed.trim_end_matches(['.', ' ']).to_string();

    if name.chars().count() > 60 {
        name = name.chars().take(60).collect::<String>().trim().to_string();
    }
    if name.is_empty() || is_windows_reserved(&name) {
        return FALLBACK.to_string();
    }
    name
}

/// Carpeta de instancia distinguible a simple vista: el nombre sanitizado y,
/// si ya existe, un sufijo numerado ("Nombre (2)").
pub fn unique_instance_dir(instances_root: &Path, desired_name: &str) -> PathBuf {
    let base = sanitize_folder_name(desired_name);
    let mut candidate = base.clone();
    let mut suffix = 1;
    while instances_root.join(&candidate).exists() {
        suffix += 1;
        candidate = format!("{base} ({suffix})");
    }
    instances_root.join(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Los casos esperados salen de correr sanitizeFolderName de src/shared/paths.js.
    #[test]
    fn sanitize_coincide_con_el_js() {
        let casos = [
            ("SkyFactory 4 ⚡", "SkyFactory 4 ⚡"),
            ("a/b\\c:d*e?f\"g<h>i|j", "a b c d e f g h i j"),
            ("   hola   mundo   ", "hola mundo"),
            ("nombre...", "nombre"),
            ("nombre . .", "nombre"),
            ("CON", "instancia"),
            ("com1", "instancia"),
            ("LPT9", "instancia"),
            ("com10", "com10"),
            ("", "instancia"),
            ("???", "instancia"),
            ("Cafe\u{0301}", "Caf\u{e9}"), // NFC
        ];
        for (entrada, esperado) in casos {
            assert_eq!(sanitize_folder_name(entrada), esperado, "entrada: {entrada:?}");
        }
        let largo = "x".repeat(80);
        assert_eq!(sanitize_folder_name(&largo), "x".repeat(60));
    }

    #[test]
    fn carpeta_unica_agrega_sufijo() {
        let tmp = tempfile::tempdir().unwrap();
        let a = unique_instance_dir(tmp.path(), "Mi Pack");
        assert_eq!(a, tmp.path().join("Mi Pack"));
        fs::create_dir(&a).unwrap();
        let b = unique_instance_dir(tmp.path(), "Mi Pack");
        assert_eq!(b, tmp.path().join("Mi Pack (2)"));
        fs::create_dir(&b).unwrap();
        assert_eq!(unique_instance_dir(tmp.path(), "Mi Pack"), tmp.path().join("Mi Pack (3)"));
    }

    #[test]
    fn elige_la_carpeta_de_datos_que_ya_existe() {
        let tmp = tempfile::tempdir().unwrap();
        // Instalación nueva: usa el nombre del package.json.
        assert_eq!(pick_user_data_dir(tmp.path()), tmp.path().join("hard-launcher"));
        // Existe solo la variante con el productName.
        fs::create_dir_all(tmp.path().join("Hard Launcher").join("instances")).unwrap();
        assert_eq!(pick_user_data_dir(tmp.path()), tmp.path().join("Hard Launcher"));
        // Si existen las dos, gana la del package.json.
        fs::create_dir_all(tmp.path().join("hard-launcher").join("config")).unwrap();
        fs::write(tmp.path().join("hard-launcher/config/settings.json"), "{}").unwrap();
        assert_eq!(pick_user_data_dir(tmp.path()), tmp.path().join("hard-launcher"));
    }
}
