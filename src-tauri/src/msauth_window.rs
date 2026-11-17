//! Ventana de login de Microsoft.
//!
//! Se abre la página oficial de Microsoft en una ventana propia; el jugador
//! nunca escribe credenciales dentro del launcher. En cuanto Microsoft
//! redirige a la URL de retorno se corta esa navegación y se toma el `code`.

use std::sync::{Arc, Mutex};

use tauri::window::Color;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tokio::sync::oneshot;

use crate::msauth;
use crate::state::Core;

const LABEL: &str = "msauth";

type Sender = Arc<Mutex<Option<oneshot::Sender<Result<String, String>>>>>;

fn finish(tx: &Sender, result: Result<String, String>) {
    if let Some(sender) = tx.lock().unwrap_or_else(|p| p.into_inner()).take() {
        let _ = sender.send(result);
    }
}

/// Abre la ventana y espera el `code` de autorización.
pub async fn get_code(app: &AppHandle, core: &Core) -> Result<String, String> {
    if let Some(existing) = app.get_webview_window(LABEL) {
        let _ = existing.set_focus();
        return Err("Ya hay una ventana de inicio de sesión de Microsoft abierta.".into());
    }
    let url = msauth::authorize_url(&core.endpoints)
        .parse()
        .map_err(|e| format!("URL de login inválida: {e}"))?;
    let (tx, rx) = oneshot::channel();
    let tx: Sender = Arc::new(Mutex::new(Some(tx)));

    let endpoints = core.endpoints.clone();
    let nav_tx = tx.clone();
    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(url))
        .title("Microsoft")
        .inner_size(500.0, 650.0)
        .resizable(false)
        .center()
        .background_color(Color(27, 27, 31, 255))
        .user_agent(msauth::MODERN_UA)
        .on_navigation(move |target| {
            let target = target.as_str();
            if let Some(code) = msauth::code_from_redirect(&endpoints, target) {
                finish(&nav_tx, Ok(code));
                return false;
            }
            if target.starts_with(&endpoints.ms_redirect) {
                // Volvió a la URL de retorno pero sin código (el jugador rechazó el acceso).
                finish(&nav_tx, Err("Microsoft no completó el inicio de sesión.".into()));
                return false;
            }
            true
        });
    // La sesión de Microsoft se recuerda entre aperturas, como en cualquier app oficial.
    #[cfg(not(target_os = "macos"))]
    let builder = builder.data_directory(core.dirs.user_data.join("msauth-webview"));

    let window = builder.build().map_err(|e| format!("No se pudo abrir la ventana de Microsoft: {e}"))?;
    let close_tx = tx.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed) {
            finish(&close_tx, Err("Cerraste la ventana de Microsoft antes de terminar el inicio de sesión.".into()));
        }
    });

    let result = rx.await.unwrap_or_else(|_| Err("Se canceló el inicio de sesión.".into()));
    let _ = window.destroy();
    result
}
