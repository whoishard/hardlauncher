//! Estado de un servidor de Minecraft con el protocolo Server List Ping
//! (port de src/core/serverPing.js): MOTD con colores, jugadores, versión,
//! favicon y latencia.

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub const DEFAULT_PORT: u16 = 25565;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(4000);
const FAKE_PROTOCOL_VERSION: i32 = 767;

fn write_varint(out: &mut Vec<u8>, value: i32) {
    let mut v = value as u32;
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint(&mut out, payload.len() as i32);
    out.extend_from_slice(payload);
    out
}

fn handshake(host: &str, port: u16) -> Vec<u8> {
    let mut body = Vec::new();
    write_varint(&mut body, 0x00);
    write_varint(&mut body, FAKE_PROTOCOL_VERSION);
    write_varint(&mut body, host.len() as i32);
    body.extend_from_slice(host.as_bytes());
    body.extend_from_slice(&port.to_be_bytes());
    write_varint(&mut body, 1); // next state: status
    frame(&body)
}

/// `Some((valor, bytes leídos))`, o `None` si todavía faltan bytes.
fn read_varint(buf: &[u8], offset: usize) -> Result<Option<(i32, usize)>, String> {
    let (mut value, mut position, mut i) = (0u32, 0u32, offset);
    loop {
        let Some(&byte) = buf.get(i) else { return Ok(None) };
        i += 1;
        value |= ((byte & 0x7f) as u32) << position;
        if byte & 0x80 == 0 {
            return Ok(Some((value as i32, i - offset)));
        }
        position += 7;
        if position >= 32 {
            return Err("VarInt demasiado largo".into());
        }
    }
}

// ---------------------------------------------------------------------------
// MOTD
// ---------------------------------------------------------------------------

fn legacy_color(code: &str) -> Option<&'static str> {
    Some(match code {
        "0" => "#000000", "1" => "#0000AA", "2" => "#00AA00", "3" => "#00AAAA",
        "4" => "#AA0000", "5" => "#AA00AA", "6" => "#FFAA00", "7" => "#AAAAAA",
        "8" => "#555555", "9" => "#5555FF", "a" => "#55FF55", "b" => "#55FFFF",
        "c" => "#FF5555", "d" => "#FF55FF", "e" => "#FFFF55", "f" => "#FFFFFF",
        _ => return None,
    })
}

#[derive(Clone, Default, PartialEq, Debug)]
struct Style {
    color: Option<String>,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    obfuscated: bool,
}

fn segment(text: &str, s: &Style) -> Value {
    json!({
        "text": text, "color": s.color, "bold": s.bold, "italic": s.italic,
        "underline": s.underline, "strikethrough": s.strikethrough, "obfuscated": s.obfuscated,
    })
}

fn parse_legacy(text: &str, base: &Style) -> Vec<Value> {
    let mut out = Vec::new();
    let mut style = base.clone();
    let mut buffer = String::new();
    let flush = |buffer: &mut String, style: &Style, out: &mut Vec<Value>| {
        if !buffer.is_empty() {
            out.push(segment(buffer, style));
            buffer.clear();
        }
    };
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '§' && chars.peek().is_some() {
            let code = chars.next().unwrap_or(' ').to_lowercase().to_string();
            if code == "r" {
                flush(&mut buffer, &style, &mut out);
                style = Style::default();
            } else if let Some(color) = legacy_color(&code) {
                flush(&mut buffer, &style, &mut out);
                style = Style { color: Some(color.into()), ..Style::default() };
            } else if matches!(code.as_str(), "k" | "l" | "m" | "n" | "o") {
                flush(&mut buffer, &style, &mut out);
                match code.as_str() {
                    "k" => style.obfuscated = true,
                    "l" => style.bold = true,
                    "m" => style.strikethrough = true,
                    "n" => style.underline = true,
                    _ => style.italic = true,
                }
            }
        } else {
            buffer.push(c);
        }
    }
    flush(&mut buffer, &style, &mut out);
    out
}

fn motd_segments(description: &Value, inherited: Option<&Style>) -> Vec<Value> {
    match description {
        Value::Null => Vec::new(),
        Value::String(s) => parse_legacy(s, &inherited.cloned().unwrap_or_default()),
        Value::Object(_) => {
            let flag = |k: &str, from: fn(&Style) -> bool| description[k].as_bool().unwrap_or_else(|| inherited.map(from).unwrap_or(false));
            let color = match description["color"].as_str().filter(|c| !c.is_empty()) {
                Some(c) => Some(legacy_color(c).unwrap_or(c).to_string()),
                None => inherited.and_then(|i| i.color.clone()),
            };
            let style = Style {
                color,
                bold: flag("bold", |s| s.bold),
                italic: flag("italic", |s| s.italic),
                underline: flag("underline", |s| s.underline),
                strikethrough: flag("strikethrough", |s| s.strikethrough),
                obfuscated: flag("obfuscated", |s| s.obfuscated),
            };
            let mut out = Vec::new();
            if let Some(t) = description["text"].as_str().filter(|t| !t.is_empty()) {
                out.extend(parse_legacy(t, &style));
            }
            if let Some(extra) = description["extra"].as_array() {
                for part in extra {
                    out.extend(motd_segments(part, Some(&style)));
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

/// Convierte la respuesta JSON del servidor al resultado que usa el renderer (sin `ping`).
pub fn status_to_result(status: &Value) -> Value {
    let segments = motd_segments(&status["description"], None);
    let text: String = segments.iter().filter_map(|s| s["text"].as_str()).collect();
    json!({
        "online": true,
        "motd": segments,
        "motdText": text,
        "players": {
            "online": status["players"]["online"].as_i64().unwrap_or(0),
            "max": status["players"]["max"].as_i64().unwrap_or(0),
        },
        "versionName": status["version"]["name"].as_str().filter(|s| !s.is_empty()),
        "favicon": status["favicon"].as_str().filter(|s| !s.is_empty()),
    })
}

fn with_ping(mut v: Value, ping: Option<u64>) -> Value {
    v["ping"] = ping.map(Value::from).unwrap_or(Value::Null);
    v
}

fn io_code(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => "ECONNREFUSED".into(),
        ConnectionReset => "ECONNRESET".into(),
        TimedOut => "timeout".into(),
        _ if e.to_string().to_lowercase().contains("lookup") || e.to_string().contains("resolve") => "ENOTFOUND".into(),
        _ => e.to_string(),
    }
}

/// Nunca falla: si no hay respuesta devuelve `{online:false, error}`.
pub async fn ping_server(host: &str, port: u16, limit: Duration) -> Value {
    let mut stream = match timeout(limit, TcpStream::connect((host, port))).await {
        Err(_) => return json!({ "online": false, "error": "timeout" }),
        Ok(Err(e)) => return json!({ "online": false, "error": io_code(&e) }),
        Ok(Ok(s)) => s,
    };
    let mut request = handshake(host, port);
    request.extend(frame(&[0x00])); // Status Request
    if let Err(e) = stream.write_all(&request).await {
        return json!({ "online": false, "error": io_code(&e) });
    }

    let mut buf: Vec<u8> = Vec::new();
    let mut pending: Option<Value> = None;
    let mut ping_started: Option<Instant> = None;
    let mut chunk = [0u8; 8192];
    loop {
        // Procesa todos los paquetes completos que ya hay en el buffer.
        #[allow(clippy::while_let_loop)]
        loop {
            let Ok(Some((len, len_bytes))) = read_varint(&buf, 0) else { break };
            let end = len_bytes + len.max(0) as usize;
            if buf.len() < end {
                break;
            }
            let Ok(Some((packet_id, id_bytes))) = read_varint(&buf, len_bytes) else { break };
            let data_start = len_bytes + id_bytes;
            if pending.is_none() && packet_id == 0x00 {
                let parsed = (|| -> Result<Value, String> {
                    let (str_len, str_bytes) = read_varint(&buf, data_start)?.ok_or("corto")?;
                    let json_start = data_start + str_bytes;
                    let body = buf.get(json_start..json_start + str_len.max(0) as usize).ok_or("corto")?;
                    serde_json::from_slice::<Value>(body).map_err(|e| e.to_string())
                })();
                match parsed {
                    Ok(status) => {
                        pending = Some(status_to_result(&status));
                        ping_started = Some(Instant::now());
                        let mut body = vec![0x01];
                        body.extend(0i64.to_be_bytes());
                        if stream.write_all(&frame(&body)).await.is_err() {
                            return with_ping(pending.take().unwrap_or_default(), None);
                        }
                    }
                    Err(_) => return json!({ "online": false, "error": "bad_response" }),
                }
            } else if pending.is_some() && packet_id == 0x01 {
                let rtt = ping_started.map(|t| t.elapsed().as_secs_f64() * 1000.0).unwrap_or(0.0);
                return with_ping(pending.take().unwrap_or_default(), Some(rtt.round() as u64));
            }
            buf.drain(..end);
        }

        match timeout(limit, stream.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            Ok(Ok(_)) | Err(_) | Ok(Err(_)) if pending.is_some() => return with_ping(pending.take().unwrap_or_default(), None),
            Ok(Err(e)) => return json!({ "online": false, "error": io_code(&e) }),
            Err(_) => return json!({ "online": false, "error": "timeout" }),
            Ok(Ok(_)) => return json!({ "online": false, "error": "ECONNRESET" }),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Servidor SLP de mentira. `answer_ping=false` calla después del estado.
    pub(crate) async fn fake_server(status: Value, answer_ping: bool) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let Ok((mut s, _)) = listener.accept().await else { return };
            let mut buf = vec![0u8; 256];
            let _ = s.read(&mut buf).await; // handshake + status request
            let json = status.to_string();
            let mut body = vec![0x00];
            write_varint(&mut body, json.len() as i32);
            body.extend(json.as_bytes());
            // Mandar el estado en dos pedazos prueba el rearmado del buffer.
            let packet = frame(&body);
            let (a, b) = packet.split_at(packet.len() / 2);
            let _ = s.write_all(a).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = s.write_all(b).await;
            if answer_ping {
                let mut ping = vec![0u8; 16];
                let _ = s.read(&mut ping).await;
                let _ = s.write_all(&frame(&[&[0x01u8][..], &[0u8; 8]].concat())).await;
            } else {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        port
    }

    #[test]
    fn varint_ida_y_vuelta() {
        for v in [0, 1, 127, 128, 255, 25565, 2_097_151, i32::MAX, -1] {
            let mut b = Vec::new();
            write_varint(&mut b, v);
            assert_eq!(read_varint(&b, 0).unwrap(), Some((v, b.len())), "{v}");
        }
        assert_eq!(read_varint(&[0x80], 0).unwrap(), None);
        assert!(read_varint(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x01], 0).is_err());
    }

    #[test]
    fn motd_con_colores_y_extra() {
        let r = status_to_result(&json!({
            "description": {"text": "§aVerde §lnegrita§r normal", "extra": [{"text": "azul", "color": "9", "italic": true}, {"text": "hereda"}]},
            "players": {"online": 3, "max": 20}, "version": {"name": "Paper 1.20.1"}, "favicon": "data:image/png;base64,AA",
        }));
        let segs = r["motd"].as_array().unwrap();
        let view: Vec<(&str, Option<&str>, bool)> = segs.iter().map(|s| (s["text"].as_str().unwrap(), s["color"].as_str(), s["bold"].as_bool().unwrap())).collect();
        assert_eq!(view, [("Verde ", Some("#55FF55"), false), ("negrita", Some("#55FF55"), true), (" normal", None, false), ("azul", Some("#5555FF"), false), ("hereda", None, false)]);
        assert_eq!(segs[3]["italic"], true);
        assert_eq!(r["motdText"], "Verde negrita normalazulhereda");
        assert_eq!((r["players"]["online"].as_i64(), r["players"]["max"].as_i64(), r["versionName"].as_str()), (Some(3), Some(20), Some("Paper 1.20.1")));
        assert_eq!(status_to_result(&json!({"description": "§cRojo"}))["motd"][0]["color"], "#FF5555");
        assert_eq!(status_to_result(&json!({}))["players"], json!({"online": 0, "max": 0}));
        assert_eq!(status_to_result(&json!({"description": "x"}))["favicon"], Value::Null);
    }

    #[tokio::test]
    async fn pinguea_un_servidor_de_mentira() {
        let port = fake_server(json!({"description": "§6Hola", "players": {"online": 1, "max": 2}, "version": {"name": "1.21"}}), true).await;
        let r = ping_server("127.0.0.1", port, Duration::from_secs(2)).await;
        assert_eq!((r["online"].clone(), r["motdText"].clone(), r["ping"].is_u64()), (json!(true), json!("Hola"), true));

        // Responde el estado pero no el ping: online, con ping null (tras el timeout).
        let port = fake_server(json!({"description": "x"}), false).await;
        let r = ping_server("127.0.0.1", port, Duration::from_millis(300)).await;
        assert_eq!((r["online"].clone(), r["ping"].clone()), (json!(true), Value::Null));

        // Puerto cerrado.
        let closed = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let r = ping_server("127.0.0.1", closed, Duration::from_secs(1)).await;
        assert_eq!((r["online"].clone(), r["error"].clone()), (json!(false), json!("ECONNREFUSED")));
    }
}
