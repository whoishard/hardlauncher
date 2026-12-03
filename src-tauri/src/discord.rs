//! Discord Rich Presence (port de electron/discordPresence.js).
//!
//! Habla directo el protocolo IPC de Discord (sin librerías): un socket Unix
//! `discord-ipc-N` o una named pipe en Windows. Cada mensaje es
//! `[opcode u32 LE][largo u32 LE][JSON]`. Si Discord no está abierto se
//! reintenta cada 15 s mientras el ajuste esté activo.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

pub const CLIENT_ID: &str = "1548438227109679104";
const DISCORD_INVITE_URL: &str = "https://discord.gg/nz7nARPWEC";
const LAUNCHER_WEBSITE_URL: &str = "https://github.com/whoishard/hardlauncher";
const RECONNECT: Duration = Duration::from_secs(15);

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub motd: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Presence {
    Idle,
    Playing { instance: String, mc_version: String, started: u64, account: Option<String>, face_url: Option<String> },
}

enum Cmd {
    Enabled(bool),
    Accent(String),
    Playing { instance: String, mc_version: String, account: Option<String>, face_url: Option<String> },
    Server(Server),
    ClearServer,
    Idle,
}

#[derive(Clone)]
pub struct Discord {
    tx: mpsc::UnboundedSender<Cmd>,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn icon_key(accent: &str) -> &'static str {
    if accent == "purple" { "launcher_icon_purple" } else { "launcher_icon" }
}

fn address(host: &str, port: u16) -> String {
    if port != 0 && port != 25565 { format!("{host}:{port}") } else { host.to_string() }
}

fn buttons() -> Value {
    json!([
        { "label": "Unirse al Discord", "url": DISCORD_INVITE_URL },
        { "label": "Repositorio", "url": LAUNCHER_WEBSITE_URL },
    ])
}

/// Actividad a mostrar según el estado (misma lógica que `buildActivity`).
pub fn build_activity(presence: &Presence, server: Option<&Server>, accent: &str, launcher_started: u64) -> Value {
    let key = icon_key(accent);
    match presence {
        Presence::Playing { instance, mc_version, started, account, face_url } => {
            let large_text = if mc_version.is_empty() {
                "Hard Launcher".to_string()
            } else {
                format!("Hard Launcher · Minecraft {mc_version}")
            };
            if let Some(s) = server {
                let ip = address(&s.host, s.port);
                return json!({
                    "details": ip,
                    "timestamps": { "start": started },
                    "assets": {
                        "large_image": key,
                        "large_text": large_text,
                        "small_image": format!("https://api.mcsrvstat.us/icon/{}", urlencode(&ip)),
                        "small_text": s.motd.clone().unwrap_or(ip),
                    },
                    "buttons": buttons(),
                });
            }
            let mut assets = json!({ "large_image": key, "large_text": large_text });
            if let Some(face) = face_url {
                assets["small_image"] = json!(face);
                assets["small_text"] = json!(account.clone().unwrap_or(large_text));
            }
            let mut activity = json!({
                "details": format!("Jugando {instance}"),
                "timestamps": { "start": started },
                "assets": assets,
                "buttons": buttons(),
            });
            if !mc_version.is_empty() {
                activity["state"] = json!(format!("Minecraft {mc_version}"));
            }
            activity
        }
        Presence::Idle => json!({
            "details": "En el launcher",
            "timestamps": { "start": launcher_started },
            "assets": { "large_image": key, "large_text": "Hard Launcher" },
            "buttons": buttons(),
        }),
    }
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Protocolo
// ---------------------------------------------------------------------------

fn encode(op: u32, payload: &Value) -> Vec<u8> {
    let body = payload.to_string().into_bytes();
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&op.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<(u32, Value)> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head).await?;
    let op = u32::from_le_bytes(head[..4].try_into().unwrap());
    let len = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
    if len > 1 << 20 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "frame demasiado grande"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok((op, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
type Stream = Box<dyn Io>;

/// Carpetas donde Discord deja sus sockets (Unix).
fn unix_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![];
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            dirs.push(PathBuf::from(v));
        }
    }
    dirs.push(PathBuf::from("/tmp"));
    // Discord en Flatpak y Snap.
    if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let rt = PathBuf::from(rt);
        dirs.push(rt.join("app/com.discordapp.Discord"));
        dirs.push(rt.join("snap.discord"));
    }
    dirs
}

#[cfg(unix)]
async fn connect_in(dirs: &[PathBuf]) -> Option<Stream> {
    for dir in dirs {
        for n in 0..10 {
            let path = dir.join(format!("discord-ipc-{n}"));
            if let Ok(s) = tokio::net::UnixStream::connect(&path).await {
                return Some(Box::new(s));
            }
        }
    }
    None
}

#[cfg(windows)]
async fn connect_in(_dirs: &[PathBuf]) -> Option<Stream> {
    for n in 0..10 {
        let name = format!(r"\\.\pipe\discord-ipc-{n}");
        if let Ok(p) = tokio::net::windows::named_pipe::ClientOptions::new().open(&name) {
            return Some(Box::new(p));
        }
    }
    None
}

#[cfg(not(any(unix, windows)))]
async fn connect_in(_dirs: &[PathBuf]) -> Option<Stream> {
    None
}

/// Conecta y hace el handshake; devuelve el stream recién que Discord dijo READY.
async fn connect(dirs: &[PathBuf]) -> Option<Stream> {
    let mut stream = connect_in(dirs).await?;
    stream.write_all(&encode(OP_HANDSHAKE, &json!({ "v": 1, "client_id": CLIENT_ID }))).await.ok()?;
    let (op, v) = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut stream)).await.ok()?.ok()?;
    (op == OP_FRAME && v["evt"] == "READY").then_some(stream)
}

enum Event {
    Closed,
    Ping(Value),
}

struct Actor {
    enabled: bool,
    accent: String,
    presence: Presence,
    server: Option<Server>,
    launcher_started: u64,
    writer: Option<tokio::io::WriteHalf<Stream>>,
}

impl Actor {
    async fn push(&mut self) {
        let Some(w) = self.writer.as_mut() else { return };
        let activity = build_activity(&self.presence, self.server.as_ref(), &self.accent, self.launcher_started);
        let msg = json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": std::process::id(), "activity": activity },
            "nonce": uuid::Uuid::new_v4().to_string(),
        });
        if w.write_all(&encode(OP_FRAME, &msg)).await.is_err() {
            self.writer = None;
        }
    }

    async fn disconnect(&mut self) {
        if let Some(mut w) = self.writer.take() {
            let _ = w.write_all(&encode(OP_CLOSE, &json!({}))).await;
            let _ = w.shutdown().await;
        }
    }
}

async fn run(mut rx: mpsc::UnboundedReceiver<Cmd>, dirs: Vec<PathBuf>) {
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Event>();
    let mut a = Actor {
        enabled: false,
        accent: "red".into(),
        presence: Presence::Idle,
        server: None,
        launcher_started: now_secs(),
        writer: None,
    };
    let mut reader: Option<tokio::task::JoinHandle<()>> = None;
    let mut retry = tokio::time::interval(RECONNECT);
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let try_connect = tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    Cmd::Enabled(v) => {
                        if v != a.enabled {
                            a.enabled = v;
                            if !v {
                                a.disconnect().await;
                                if let Some(r) = reader.take() { r.abort(); }
                            }
                        }
                        a.enabled && a.writer.is_none()
                    }
                    Cmd::Accent(v) => { a.accent = v; a.push().await; false }
                    Cmd::Playing { instance, mc_version, account, face_url } => {
                        a.server = None;
                        a.presence = Presence::Playing { instance, mc_version, started: now_secs(), account, face_url };
                        a.push().await;
                        false
                    }
                    Cmd::Server(s) => {
                        if matches!(a.presence, Presence::Playing { .. }) { a.server = Some(s); a.push().await; }
                        false
                    }
                    Cmd::ClearServer => {
                        if matches!(a.presence, Presence::Playing { .. }) && a.server.take().is_some() { a.push().await; }
                        false
                    }
                    Cmd::Idle => { a.presence = Presence::Idle; a.server = None; a.push().await; false }
                }
            }
            ev = ev_rx.recv() => {
                match ev {
                    Some(Event::Closed) => {
                        a.writer = None;
                        false
                    }
                    Some(Event::Ping(data)) => {
                        if let Some(w) = a.writer.as_mut() {
                            let _ = w.write_all(&encode(OP_PONG, &data)).await;
                        }
                        false
                    }
                    None => false,
                }
            }
            _ = retry.tick() => a.enabled && a.writer.is_none(),
        };

        if try_connect && a.writer.is_none() {
            if let Some(stream) = connect(&dirs).await {
                let (mut rd, wr) = tokio::io::split(stream);
                a.writer = Some(wr);
                let tx = ev_tx.clone();
                if let Some(r) = reader.take() { r.abort(); }
                reader = Some(tokio::spawn(async move {
                    loop {
                        match read_frame(&mut rd).await {
                            Ok((OP_PING, data)) => { let _ = tx.send(Event::Ping(data)); }
                            Ok((OP_CLOSE, _)) | Err(_) => { let _ = tx.send(Event::Closed); return; }
                            Ok(_) => {}
                        }
                    }
                }));
                a.push().await;
            }
        }
    }
    a.disconnect().await;
}

impl Discord {
    /// Arranca el actor en segundo plano (apagado hasta `set_enabled(true)`).
    pub fn start() -> Self {
        Self::start_with(unix_dirs())
    }

    fn start_with(dirs: Vec<PathBuf>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        tauri::async_runtime::spawn(run(rx, dirs));
        Self { tx }
    }

    pub fn set_enabled(&self, v: bool) {
        let _ = self.tx.send(Cmd::Enabled(v));
    }
    pub fn set_accent(&self, accent: &str) {
        let _ = self.tx.send(Cmd::Accent(accent.to_string()));
    }
    pub fn playing(&self, instance: &str, mc_version: &str, account: Option<&Value>) {
        let face_url = account
            .filter(|a| a["type"] == "premium")
            .and_then(|a| a["uuid"].as_str())
            .filter(|u| !u.is_empty())
            .map(|u| format!("https://mc-heads.net/avatar/{u}/128/true"));
        let _ = self.tx.send(Cmd::Playing {
            instance: instance.to_string(),
            mc_version: mc_version.to_string(),
            account: account.and_then(|a| a["username"].as_str()).map(str::to_owned),
            face_url,
        });
    }
    pub fn server(&self, host: &str, port: u16, motd: Option<&str>) {
        let _ = self.tx.send(Cmd::Server(Server { host: host.to_string(), port, motd: motd.map(str::to_owned) }));
    }
    pub fn clear_server(&self) {
        let _ = self.tx.send(Cmd::ClearServer);
    }
    pub fn idle(&self) {
        let _ = self.tx.send(Cmd::Idle);
    }
}

/// Mira una línea del log del juego: `Connecting to host, port` (entró a un
/// server) o `disconnected with reason` (se fue). Port de CONNECTING_TO_RE y
/// DISCONNECTED_RE de core/launcher.js.
#[derive(Debug, PartialEq)]
pub enum LogEvent {
    Connect(String, u16),
    Disconnect,
}

pub fn parse_log_line(line: &str) -> Option<LogEvent> {
    let lower = line.to_ascii_lowercase();
    if let Some(i) = lower.find("connecting to ") {
        let rest = &line[i + "connecting to ".len()..];
        if let Some((host, port)) = rest.split_once(',') {
            let digits: String = port.trim_start().chars().take_while(char::is_ascii_digit).collect();
            if let (false, Ok(p)) = (host.trim().is_empty(), digits.parse::<u16>()) {
                return Some(LogEvent::Connect(host.trim().to_string(), p));
            }
        }
        return None;
    }
    lower.contains("disconnected with reason").then_some(LogEvent::Disconnect)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_shapes() {
        let idle = build_activity(&Presence::Idle, None, "purple", 100);
        assert_eq!(idle["details"], "En el launcher");
        assert_eq!(idle["timestamps"]["start"], 100);
        assert_eq!(idle["assets"]["large_image"], "launcher_icon_purple");

        let p = Presence::Playing {
            instance: "Survival".into(),
            mc_version: "1.21.1".into(),
            started: 50,
            account: Some("Hard".into()),
            face_url: Some("https://x/face".into()),
        };
        let a = build_activity(&p, None, "red", 0);
        assert_eq!(a["details"], "Jugando Survival");
        assert_eq!(a["state"], "Minecraft 1.21.1");
        assert_eq!(a["assets"]["small_image"], "https://x/face");
        assert_eq!(a["assets"]["small_text"], "Hard");
        assert_eq!(a["assets"]["large_image"], "launcher_icon");

        let s = Server { host: "mc.example.com".into(), port: 4016, motd: None };
        let a = build_activity(&p, Some(&s), "red", 0);
        assert_eq!(a["details"], "mc.example.com:4016");
        assert_eq!(a["assets"]["small_image"], "https://api.mcsrvstat.us/icon/mc.example.com%3A4016");
        assert!(a.get("state").is_none());
        assert_eq!(a["buttons"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn log_lines() {
        assert_eq!(
            parse_log_line("[12:00:00] [Render thread/INFO]: Connecting to mc.universocraft.com, 25565"),
            Some(LogEvent::Connect("mc.universocraft.com".into(), 25565))
        );
        assert_eq!(parse_log_line("Connecting to 1.2.3.4,4016"), Some(LogEvent::Connect("1.2.3.4".into(), 4016)));
        assert_eq!(parse_log_line("Connecting to nada"), None);
        assert_eq!(
            parse_log_line("Client disconnected with reason: Timed out"),
            Some(LogEvent::Disconnect)
        );
        assert_eq!(parse_log_line("[Hard Launcher] Uniéndose directo a x:1..."), None);
    }

    #[test]
    fn frame_roundtrip() {
        let bytes = encode(OP_FRAME, &json!({ "a": 1 }));
        assert_eq!(&bytes[..4], &1u32.to_le_bytes());
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (op, v) = rt.block_on(read_frame(&mut &bytes[..])).unwrap();
        assert_eq!((op, v["a"].as_i64()), (OP_FRAME, Some(1)));
    }

    /// Discord de mentira sobre un socket Unix: handshake, READY y los SET_ACTIVITY.
    #[cfg(unix)]
    #[tokio::test]
    async fn talks_to_mock_discord() {
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(dir.path().join("discord-ipc-0")).unwrap();
        let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let (op, hello) = read_frame(&mut s).await.unwrap();
            assert_eq!(op, OP_HANDSHAKE);
            assert_eq!(hello["client_id"], CLIENT_ID);
            s.write_all(&encode(OP_FRAME, &json!({ "cmd": "DISPATCH", "evt": "READY" }))).await.unwrap();
            while let Ok((op, v)) = read_frame(&mut s).await {
                if op == OP_FRAME {
                    let _ = seen_tx.send(v);
                }
            }
        });

        let d = Discord::start_with(vec![dir.path().to_path_buf()]);
        d.set_enabled(true);
        let first = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv()).await.unwrap().unwrap();
        assert_eq!(first["cmd"], "SET_ACTIVITY");
        assert_eq!(first["args"]["activity"]["details"], "En el launcher");

        d.playing("Mi mundo", "1.20.1", Some(&json!({ "type": "premium", "uuid": "abc", "username": "Hard" })));
        let second = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv()).await.unwrap().unwrap();
        assert_eq!(second["args"]["activity"]["details"], "Jugando Mi mundo");
        assert_eq!(second["args"]["activity"]["assets"]["small_image"], "https://mc-heads.net/avatar/abc/128/true");

        d.server("play.test", 25565, Some("Test Net"));
        let third = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv()).await.unwrap().unwrap();
        assert_eq!(third["args"]["activity"]["details"], "play.test");
        assert_eq!(third["args"]["activity"]["assets"]["small_text"], "Test Net");

        d.set_accent("purple");
        let fourth = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv()).await.unwrap().unwrap();
        assert_eq!(fourth["args"]["activity"]["assets"]["large_image"], "launcher_icon_purple");

        d.idle();
        let fifth = tokio::time::timeout(Duration::from_secs(5), seen_rx.recv()).await.unwrap().unwrap();
        assert_eq!(fifth["args"]["activity"]["details"], "En el launcher");
    }
}
