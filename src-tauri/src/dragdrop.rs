//! Arrastrar y soltar archivos desde el sistema sobre la ventana.
//!
//! En Electron, un `drop` de HTML5 trae `File` con ruta (`webUtils`). En Tauri
//! el webview NO entrega eso: avisa aparte con eventos que traen solo rutas. Acá
//! se convierten en el evento `files:drag` (en píxeles lógicos) y el puente de
//! JS (src/renderer/tauriBridge.js) los vuelve a convertir en eventos
//! `dragenter/dragover/dragleave/drop` para que los handlers de React no cambien.
//!
//! Seguridad: el renderer nunca puede pedir leer una ruta cualquiera.
//! `read_dropped_file` solo sirve archivos que el usuario acaba de soltar, y solo
//! imágenes chicas (lo único que el launcher necesita leer por contenido: los
//! íconos de instancia). Todo lo demás viaja como ruta y lo copia Rust.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};
use tauri::ipc::Response;
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, PhysicalPosition};

const IMAGE_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

/// Rutas del último arrastre. Se vacía al empezar uno nuevo.
#[derive(Default)]
pub struct DroppedPaths(Mutex<HashSet<PathBuf>>);

impl DroppedPaths {
    fn replace(&self, paths: &[PathBuf]) {
        if let Ok(mut set) = self.0.lock() {
            set.clear();
            set.extend(paths.iter().cloned());
        }
    }

    fn contains(&self, path: &Path) -> bool {
        self.0.lock().map(|set| set.contains(path)).unwrap_or(false)
    }
}

fn strings(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Tauri da la posición en píxeles físicos; el DOM trabaja en lógicos.
fn logical(pos: &PhysicalPosition<f64>, scale: f64) -> (f64, f64) {
    (pos.x / scale, pos.y / scale)
}

/// Llamado desde el handler de eventos de la ventana principal.
pub fn on_event(app: &AppHandle, scale: f64, event: &DragDropEvent) {
    let state = app.state::<DroppedPaths>();
    let payload: Value = match event {
        DragDropEvent::Enter { paths, position } => {
            state.replace(paths);
            let (x, y) = logical(position, scale);
            json!({ "kind": "enter", "paths": strings(paths), "x": x, "y": y })
        }
        DragDropEvent::Over { position } => {
            let (x, y) = logical(position, scale);
            json!({ "kind": "over", "x": x, "y": y })
        }
        DragDropEvent::Drop { paths, position } => {
            state.replace(paths);
            let (x, y) = logical(position, scale);
            json!({ "kind": "drop", "paths": strings(paths), "x": x, "y": y })
        }
        DragDropEvent::Leave => json!({ "kind": "leave" }),
        _ => return,
    };
    let _ = app.emit("files:drag", payload);
}

/// Contenido (binario, sin pasar por JSON) de una imagen recién soltada.
#[tauri::command]
pub async fn read_dropped_file(
    state: tauri::State<'_, DroppedPaths>,
    path: String,
) -> Result<Response, String> {
    let path = PathBuf::from(path);
    if !state.contains(&path) {
        return Err("Ese archivo no se soltó sobre la ventana".into());
    }
    let is_image = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false);
    if !is_image {
        return Err("Solo se puede leer el contenido de imágenes".into());
    }

    let bytes = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let len = std::fs::metadata(&path)
            .map_err(|e| format!("No se pudo leer el archivo: {e}"))?
            .len();
        if len > MAX_IMAGE_BYTES {
            return Err(format!(
                "La imagen pesa {} MB y el máximo es {} MB",
                len / (1024 * 1024),
                MAX_IMAGE_BYTES / (1024 * 1024)
            ));
        }
        std::fs::read(&path).map_err(|e| format!("No se pudo leer el archivo: {e}"))
    })
    .await
    .map_err(|e| e.to_string())??;

    Ok(Response::new(bytes))
}
