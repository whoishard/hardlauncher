//! Contador de "jugadores en línea" (port de src/core/onlinePresence.js).
//!
//! Cada launcher abierto se une a un canal de Supabase Realtime (protocolo
//! Phoenix sobre websocket) y se anuncia con `track`; Supabase manda la lista
//! de presentes (`presence_state` / `presence_diff`) y el contador es la
//! cantidad de claves. No se envía nada identificable: la clave es un uuid al
//! azar que dura lo que dura el proceso.
//!
//! También mide "tu ping": un HEAD contra el mismo proyecto cada 15 s.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

use crate::state::{lock, Core, Emit};

pub const SUPABASE_URL: &str = "https://denhmzgvauvqheohxzdz.supabase.co";
pub const SUPABASE_ANON_KEY: &str = "sb_publishable_DhYfsMZenMlMWjTwyxoMjA_6hKbuNNK";
pub const PRESENCE_CHANNEL: &str = "hardlauncher-online";

const PING_INTERVAL: Duration = Duration::from_secs(15);
const HEARTBEAT: Duration = Duration::from_secs(25);

pub struct Presence {
    count: AtomicU32,
    ping: Mutex<Option<u64>>,
    shutdown: watch::Sender<bool>,
}

impl Default for Presence {
    fn default() -> Self {
        Self { count: AtomicU32::new(0), ping: Mutex::new(None), shutdown: watch::channel(false).0 }
    }
}

impl Presence {
    pub fn count(&self) -> u32 {
        self.count.load(Ordering::Relaxed)
    }
    pub fn ping(&self) -> Option<u64> {
        *lock(&self.ping)
    }
    /// Corta la conexión de forma prolija (avisa "leave" a los demás al instante).
    pub fn stop(&self) {
        let _ = self.shutdown.send(true);
    }
}

fn ws_url(base: &str, key: &str) -> String {
    let base = base.trim_end_matches('/');
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    format!("{ws}/realtime/v1/websocket?apikey={key}&vsn=1.0.0")
}

fn connector() -> Result<tokio_tungstenite::Connector, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_tungstenite::Connector::Rustls(Arc::new(config)))
}

/// Aplica un mensaje Phoenix al conjunto de presentes. Devuelve `true` si cambió.
fn apply_presence(keys: &mut std::collections::BTreeSet<String>, event: &str, payload: &Value) -> bool {
    let before = keys.len();
    match event {
        "presence_state" => {
            keys.clear();
            if let Some(o) = payload.as_object() {
                keys.extend(o.keys().cloned());
            }
        }
        "presence_diff" => {
            if let Some(o) = payload.get("joins").and_then(Value::as_object) {
                keys.extend(o.keys().cloned());
            }
            if let Some(o) = payload.get("leaves").and_then(Value::as_object) {
                for k in o.keys() {
                    keys.remove(k);
                }
            }
        }
        _ => return false,
    }
    keys.len() != before || event == "presence_state"
}

/// Una conexión completa. Vuelve cuando se corta o cuando se pide parar
/// (`Ok(true)` = parada pedida).
async fn session(
    url: &str,
    api_key: &str,
    key: &str,
    on_count: &(dyn Fn(u32) + Send + Sync),
    shutdown: &mut watch::Receiver<bool>,
) -> Result<bool, String> {
    let tls = if url.starts_with("wss://") { Some(connector()?) } else { None };
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async_tls_with_config(url, None, false, tls),
    )
    .await
    .map_err(|_| "tiempo de espera agotado al conectar".to_string())?
    .map_err(|e| e.to_string())?;

    let topic = format!("realtime:{PRESENCE_CHANNEL}");
    let mut seq = 0u64;
    let mut next_ref = || {
        seq += 1;
        seq.to_string()
    };
    let join = json!({
        "topic": topic, "event": "phx_join", "ref": next_ref(),
        "payload": {
            "config": {
                "broadcast": { "ack": false, "self": false },
                "presence": { "key": key },
                "postgres_changes": [],
                "private": false
            },
            "access_token": api_key
        }
    });
    ws.send(Message::text(join.to_string())).await.map_err(|e| e.to_string())?;

    let mut keys = std::collections::BTreeSet::new();
    let mut tracked = false;
    let mut hb = tokio::time::interval(HEARTBEAT);
    hb.tick().await;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    let leave = json!({"topic": topic, "event": "phx_leave", "payload": {}, "ref": next_ref()});
                    let _ = ws.send(Message::text(leave.to_string())).await;
                    let _ = ws.close(None).await;
                    return Ok(true);
                }
            }
            _ = hb.tick() => {
                let beat = json!({"topic": "phoenix", "event": "heartbeat", "payload": {}, "ref": next_ref()});
                ws.send(Message::text(beat.to_string())).await.map_err(|e| e.to_string())?;
            }
            msg = ws.next() => {
                let msg = match msg {
                    None => return Err("conexión cerrada".into()),
                    Some(Err(e)) => return Err(e.to_string()),
                    Some(Ok(m)) => m,
                };
                match msg {
                    Message::Text(t) => {
                        let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else { continue };
                        let event = v["event"].as_str().unwrap_or("");
                        if event == "phx_reply" && !tracked && v["topic"] == topic.as_str() {
                            if v["payload"]["status"] == "ok" {
                                tracked = true;
                                let track = json!({
                                    "topic": topic, "event": "presence", "ref": next_ref(),
                                    "payload": {"type": "presence", "event": "track",
                                                "payload": {"joined_at": now_ms()}}
                                });
                                ws.send(Message::text(track.to_string())).await.map_err(|e| e.to_string())?;
                            } else {
                                return Err(format!("no se pudo unir al canal: {}", v["payload"]));
                            }
                        } else if event == "phx_close" || event == "phx_error" {
                            return Err(format!("el canal terminó ({event})"));
                        } else if apply_presence(&mut keys, event, &v["payload"]) {
                            on_count(keys.len() as u32);
                        }
                    }
                    Message::Ping(p) => {
                        let _ = ws.send(Message::Pong(p)).await;
                    }
                    Message::Close(_) => return Err("conexión cerrada".into()),
                    _ => {}
                }
            }
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Un round-trip HTTP contra el proyecto (cualquier respuesta, incluso 401/404, sirve).
async fn measure_ping(core: &Core) -> Option<u64> {
    let started = Instant::now();
    core.http
        .head(&core.endpoints.supabase_url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()
        .map(|_| started.elapsed().as_millis() as u64)
}

/// Arranca el contador y el ping. Cada cambio se emite como
/// `onlinePlayers:update` / `onlinePlayers:pingUpdate`. Reintenta solo si se corta.
pub fn start(core: Arc<Core>, emit: Emit) {
    if core.endpoints.supabase_url.is_empty() {
        return;
    }
    let presence = core.presence.clone();

    let (c, e, p) = (core.clone(), emit.clone(), presence.clone());
    tauri::async_runtime::spawn(async move {
        let mut shutdown = p.shutdown.subscribe();
        let url = ws_url(&c.endpoints.supabase_url, &c.endpoints.supabase_key);
        let key = uuid::Uuid::new_v4().to_string();
        let mut delay = Duration::from_secs(2);
        loop {
            let (p2, e2) = (p.clone(), e.clone());
            let on_count = move |n: u32| {
                if p2.count.swap(n, Ordering::Relaxed) != n {
                    e2("onlinePlayers:update", json!(n));
                }
            };
            let started = Instant::now();
            if let Ok(true) = session(&url, &c.endpoints.supabase_key, &key, &on_count, &mut shutdown).await {
                return;
            }
            // Si se cortó, el contador local ya no es confiable.
            if p.count.swap(0, Ordering::Relaxed) != 0 {
                e("onlinePlayers:update", json!(0));
            }
            if started.elapsed() > Duration::from_secs(60) {
                delay = Duration::from_secs(2);
            }
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = shutdown.changed() => return,
            }
            delay = (delay * 2).min(Duration::from_secs(60));
        }
    });

    tauri::async_runtime::spawn(async move {
        let mut shutdown = presence.shutdown.subscribe();
        loop {
            let ms = measure_ping(&core).await;
            *lock(&presence.ping) = ms;
            emit("onlinePlayers:pingUpdate", json!(ms));
            tokio::select! {
                _ = tokio::time::sleep(PING_INTERVAL) => {}
                _ = shutdown.changed() => return,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use tokio::net::TcpListener;

    #[test]
    fn url_scheme() {
        assert_eq!(ws_url("https://x.supabase.co/", "K"), "wss://x.supabase.co/realtime/v1/websocket?apikey=K&vsn=1.0.0");
        assert_eq!(ws_url("http://127.0.0.1:9", "K"), "ws://127.0.0.1:9/realtime/v1/websocket?apikey=K&vsn=1.0.0");
    }

    #[test]
    fn presence_events() {
        let mut keys = BTreeSet::new();
        apply_presence(&mut keys, "presence_state", &json!({"a": {}, "b": {}}));
        assert_eq!(keys.len(), 2);
        apply_presence(&mut keys, "presence_diff", &json!({"joins": {"c": {}}, "leaves": {"a": {}}}));
        assert_eq!(keys.into_iter().collect::<Vec<_>>(), ["b", "c"]);
        assert!(!apply_presence(&mut BTreeSet::new(), "otro", &json!({})));
    }

    /// Servidor Phoenix de mentira: acepta el join, recibe el track, manda
    /// el estado y un diff; cuando el cliente se va, avisa por el canal `done`.
    #[tokio::test]
    async fn counts_from_mock_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<Vec<String>>();
        tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let mut events = vec![];
            while let Some(Ok(m)) = ws.next().await {
                let Message::Text(t) = m else { continue };
                let v: Value = serde_json::from_str(t.as_str()).unwrap();
                let ev = v["event"].as_str().unwrap().to_string();
                events.push(ev.clone());
                match ev.as_str() {
                    "phx_join" => {
                        let r = json!({"topic": v["topic"], "event": "phx_reply", "ref": v["ref"],
                                       "payload": {"status": "ok", "response": {}}});
                        ws.send(Message::text(r.to_string())).await.unwrap();
                    }
                    "presence" => {
                        for msg in [
                            json!({"topic": v["topic"], "event": "presence_state", "payload": {"x": {}, "y": {}}}),
                            json!({"topic": v["topic"], "event": "presence_diff",
                                   "payload": {"joins": {"z": {}, "w": {}}, "leaves": {"x": {}}}}),
                        ] {
                            ws.send(Message::text(msg.to_string())).await.unwrap();
                        }
                    }
                    "phx_leave" => break,
                    _ => {}
                }
            }
            let _ = seen_tx.send(events);
        });

        let counts = Arc::new(Mutex::new(vec![]));
        let c2 = counts.clone();
        let on_count = move |n: u32| c2.lock().unwrap().push(n);
        let (tx, mut rx) = watch::channel(false);
        let url = ws_url(&format!("http://127.0.0.1:{port}"), "KEY");
        let task = tokio::spawn(async move { session(&url, "KEY", "mi-clave", &on_count, &mut rx).await });
        for _ in 0..100 {
            if counts.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tx.send(true).unwrap();
        assert_eq!(task.await.unwrap(), Ok(true));
        assert_eq!(*counts.lock().unwrap(), vec![2, 3]);
        let events = tokio::time::timeout(Duration::from_secs(3), seen_rx).await.unwrap().unwrap();
        assert_eq!(events, ["phx_join", "presence", "phx_leave"]);
    }
}
