//! Login Premium: Microsoft OAuth2 → Xbox Live → XSTS → Minecraft Services
//! (port de src/auth/microsoftAuth.js + la parte de msmc que usaba).
//!
//! El formato de la cuenta guardada es el mismo que escribía Electron, en
//! particular `msmcToken` (el objeto `mclc(true)` de msmc con el
//! `refresh_token` de Microsoft en `meta.refresh`): las sesiones ya iniciadas
//! en la versión Electron se pueden renovar acá sin volver a loguearse, y al
//! revés.

use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};

use crate::state::{Core, Endpoints};

/// Client ID público que usa msmc (el de la app oficial del launcher de Mojang).
pub const CLIENT_ID: &str = "00000000402b5328";
const TOKEN_LIFETIME_MS: u64 = 20 * 60 * 60 * 1000;
const MC_TOKEN_EXP_MS: u64 = 23 * 60 * 60 * 1000;

/// Microsoft sirve la pantalla de login nueva (con tema oscuro) según el
/// user agent; con el de WebView2/WebKit por defecto sirve la clásica.
pub const MODERN_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36 Edg/124.0.2478.80";

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// URL que se abre en la ventana de login.
pub fn authorize_url(ep: &Endpoints) -> String {
    format!(
        "{}?client_id={CLIENT_ID}&response_type=code&redirect_uri={}&scope=XboxLive.signin%20offline_access&prompt=select_account&mkt=en-US",
        ep.ms_authorize,
        urlencode(&ep.ms_redirect),
    )
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Saca el `code` de la URL a la que Microsoft redirige (si es esa URL).
pub fn code_from_redirect(ep: &Endpoints, url: &str) -> Option<String> {
    if !url.starts_with(&ep.ms_redirect) {
        return None;
    }
    let query = url.split_once('?')?.1.split('#').next()?;
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == "code" && !v.is_empty()).then(|| percent_decode(v))
    })
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------
// Errores legibles (el JS traducía los códigos de msmc desde su "lexicon")
// ---------------------------------------------------------------------------

fn http_error(what: &str, code: &str, status: reqwest::StatusCode) -> String {
    format!(
        "{what} (HTTP {} {}) [{code}]",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )
    .replace("  ", " ")
}

fn network_error(what: &str, e: reqwest::Error) -> String {
    format!("{what}: no se pudo conectar ({e})")
}

fn xsts_error(code: u64) -> Option<(&'static str, &'static str)> {
    Some(match code {
        2148916233 => ("error.auth.xsts.userNotFound", "La cuenta de Microsoft no tiene una cuenta de Xbox asociada. Crea una en xbox.com e inténtalo de nuevo."),
        2148916235 => ("error.auth.xsts.bannedCountry", "La cuenta de Microsoft es de un país donde Xbox Live no está disponible."),
        2148916236 | 2148916237 => ("error.auth.xsts.child.SK", "Ley de Corea del Sur: entra a la página de Xbox y concede los permisos parentales para continuar."),
        2148916238 => ("error.auth.xsts.child", "La cuenta es de un menor de 18 años y no puede continuar hasta que un adulto la agregue a un grupo familiar de Microsoft."),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Pasos de la cadena de autenticación
// ---------------------------------------------------------------------------

struct MsTokens {
    access_token: String,
    refresh_token: String,
}

async fn ms_token_request(core: &Core, form: &[(&str, &str)]) -> Result<MsTokens, String> {
    let response = core
        .http
        .post(&core.endpoints.ms_token)
        .timeout(Duration::from_secs(30))
        .form(form)
        .send()
        .await
        .map_err(|e| network_error("Falló el inicio de sesión en Microsoft", e))?;
    if !response.status().is_success() {
        return Err(http_error("Falló el inicio de sesión en Microsoft", "error.auth.microsoft", response.status()));
    }
    let body: Value = response.json().await.map_err(|e| format!("Respuesta de Microsoft inválida: {e}"))?;
    Ok(MsTokens {
        access_token: body["access_token"].as_str().ok_or("Microsoft no devolvió access_token.")?.to_string(),
        refresh_token: body["refresh_token"].as_str().unwrap_or_default().to_string(),
    })
}

async fn post_json(core: &Core, url: &str, body: &Value) -> Result<reqwest::Response, reqwest::Error> {
    core.http
        .post(url)
        .timeout(Duration::from_secs(30))
        .header("Accept", "application/json")
        .json(body)
        .send()
        .await
}

async fn xbl_authenticate(core: &Core, ms_access_token: &str) -> Result<String, String> {
    let response = post_json(
        core,
        &core.endpoints.xbl_authenticate,
        &json!({
            "Properties": {"AuthMethod": "RPS", "SiteName": "user.auth.xboxlive.com", "RpsTicket": format!("d={ms_access_token}")},
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }),
    )
    .await
    .map_err(|e| network_error("Falló el inicio de sesión en Xbox Live", e))?;
    if !response.status().is_success() {
        return Err(http_error("Falló el inicio de sesión en Xbox Live", "error.auth.xboxLive", response.status()));
    }
    let body: Value = response.json().await.map_err(|e| format!("Respuesta de Xbox Live inválida: {e}"))?;
    body["Token"].as_str().map(str::to_owned).ok_or_else(|| "Xbox Live no devolvió el token.".to_string())
}

/// Devuelve la cabecera `XBL3.0 x=<uhs>;<token>`.
async fn xsts(core: &Core, xbl_token: &str, relying_party: &str) -> Result<String, String> {
    let response = post_json(
        core,
        &core.endpoints.xsts_authorize,
        &json!({
            "Properties": {"SandboxId": "RETAIL", "UserTokens": [xbl_token]},
            "RelyingParty": relying_party,
            "TokenType": "JWT",
        }),
    )
    .await
    .map_err(|e| network_error("Falló el token de seguridad de Xbox Live", e))?;
    let body: Value = response.json().await.map_err(|e| format!("Respuesta de XSTS inválida: {e}"))?;
    if let Some(code) = body["XErr"].as_u64() {
        return Err(match xsts_error(code) {
            Some((name, message)) => format!("{message} [{name}]"),
            None => format!("Error desconocido al obtener el token de seguridad de Xbox Live [error.auth.xsts] (XErr {code})"),
        });
    }
    let uhs = body["DisplayClaims"]["xui"][0]["uhs"].as_str().ok_or("XSTS no devolvió uhs.")?;
    let token = body["Token"].as_str().ok_or("XSTS no devolvió el token.")?;
    Ok(format!("XBL3.0 x={uhs};{token}"))
}

/// Perfil resuelto de Minecraft.
struct McSession {
    mc_token: String,
    uuid_raw: String,
    name: String,
    skin_url: Option<String>,
    demo: bool,
    xuid: String,
}

fn xuid_from_token(mc_token: &str) -> String {
    let payload = mc_token.split('.').nth(1).unwrap_or("");
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    decoded.and_then(|v| v["xuid"].as_str().map(str::to_owned)).unwrap_or_default()
}

async fn minecraft_session(core: &Core, xbl_token: &str) -> Result<McSession, String> {
    const NO_LICENSE: &str = "La cuenta de Microsoft no posee licencia de Minecraft: Java Edition.";
    let identity = xsts(core, xbl_token, "rp://api.minecraftservices.com/").await?;
    let response = post_json(core, &core.endpoints.mc_login, &json!({ "identityToken": identity }))
        .await
        .map_err(|e| network_error("Falló la autenticación con Mojang", e))?;
    if !response.status().is_success() {
        return Err(http_error("Falló la autenticación con Mojang con la cuenta de Xbox indicada", "error.auth.minecraft.login", response.status()));
    }
    let login: Value = response.json().await.map_err(|e| format!("Respuesta de Mojang inválida: {e}"))?;
    let mc_token = login["access_token"].as_str().ok_or("Mojang no devolvió access_token.")?.to_string();
    let login_username = login["username"].as_str().unwrap_or_default().to_string();

    let profile_response = core
        .http
        .get(&core.endpoints.mc_profile)
        .timeout(Duration::from_secs(30))
        .header("Accept", "application/json")
        .bearer_auth(&mc_token)
        .send()
        .await
        .map_err(|e| network_error("No se pudo pedir el perfil de Minecraft", e))?;
    let profile_status = profile_response.status();
    let profile: Value = profile_response.json().await.unwrap_or(Value::Null);
    let has_profile = profile_status.is_success() && profile["error"].is_null() && profile["id"].is_string();
    let xuid = xuid_from_token(&mc_token);

    if has_profile {
        return Ok(McSession {
            uuid_raw: profile["id"].as_str().unwrap_or_default().to_string(),
            name: profile["name"].as_str().unwrap_or_default().to_string(),
            skin_url: profile["skins"][0]["url"].as_str().map(str::to_owned),
            demo: false,
            mc_token,
            xuid,
        });
    }

    // Sin perfil: puede ser Game Pass (entitlements) o una cuenta sin licencia.
    let entitlements = core
        .http
        .get(&core.endpoints.mc_entitlements)
        .timeout(Duration::from_secs(30))
        .bearer_auth(&mc_token)
        .send()
        .await
        .map_err(|e| network_error("No se pudieron pedir los derechos de la cuenta", e))?;
    if !entitlements.status().is_success() {
        return Err(NO_LICENSE.to_string());
    }
    let items: Value = entitlements.json().await.unwrap_or(Value::Null);
    let owns = items["items"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|i| matches!(i["name"].as_str(), Some("game_minecraft") | Some("product_minecraft")));
    if !owns {
        return Err(NO_LICENSE.to_string());
    }
    // Game Pass: el nombre sale del Gamertag de Xbox.
    let social = xsts(core, xbl_token, "http://xboxlive.com").await?;
    let xbox: Value = core
        .http
        .get(format!(
            "{}?settings=GameDisplayName,GameDisplayPicRaw,Gamerscore,Gamertag",
            core.endpoints.xbox_profile
        ))
        .timeout(Duration::from_secs(30))
        .header("x-xbl-contract-version", "2")
        .header("Authorization", social)
        .send()
        .await
        .map_err(|e| network_error("No se pudo pedir el perfil de Xbox", e))?
        .json()
        .await
        .map_err(|e| format!("Respuesta de Xbox inválida: {e}"))?;
    let gamertag = xbox["profileUsers"][0]["settings"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|s| s["id"] == "Gamertag")
        .and_then(|s| s["value"].as_str())
        .ok_or("No se pudo leer el Gamertag de la cuenta de Xbox.")?
        .to_string();
    Ok(McSession { mc_token, uuid_raw: login_username, name: gamertag, skin_url: None, demo: false, xuid })
}

fn format_uuid(raw: &str) -> String {
    if raw.contains('-') || raw.len() < 32 {
        return raw.to_string();
    }
    format!("{}-{}-{}-{}-{}", &raw[..8], &raw[8..12], &raw[12..16], &raw[16..20], &raw[20..])
}

/// El objeto `mclc(true)` de msmc: guarda el refresh_token de Microsoft.
fn mclc_token(session: &McSession, refresh_token: &str) -> Value {
    let mut meta = json!({
        "xuid": session.xuid,
        "type": "msa",
        "exp": now_ms() + MC_TOKEN_EXP_MS,
        "refresh": refresh_token,
    });
    if session.demo {
        meta["demo"] = json!(true);
    }
    json!({
        "access_token": session.mc_token,
        "client_token": uuid::Uuid::new_v4().to_string(),
        "uuid": session.uuid_raw,
        "name": session.name,
        "meta": meta,
        "user_properties": {},
    })
}

async fn resolve(core: &Core, ms: MsTokens) -> Result<(McSession, String), String> {
    let xbl = xbl_authenticate(core, &ms.access_token).await?;
    let session = minecraft_session(core, &xbl).await?;
    Ok((session, ms.refresh_token))
}

/// Cuenta nueva a partir del `code` que devolvió la ventana de Microsoft.
pub async fn login_with_code(core: &Core, code: &str) -> Result<Value, String> {
    let ms = ms_token_request(
        core,
        &[
            ("client_id", CLIENT_ID),
            ("code", code),
            ("grant_type", "authorization_code"),
            ("redirect_uri", &core.endpoints.ms_redirect),
        ],
    )
    .await?;
    let (session, refresh) = resolve(core, ms).await?;
    let now = now_ms();
    Ok(json!({
        "id": format!("premium-{}", session.uuid_raw),
        "type": "premium",
        "username": session.name,
        "uuid": format_uuid(&session.uuid_raw),
        "accessToken": session.mc_token,
        "xuid": session.xuid,
        "clientId": session.uuid_raw,
        "expiresAt": now + TOKEN_LIFETIME_MS,
        "skinUrl": session.skin_url,
        "createdAt": now,
        "msmcToken": mclc_token(&session, &refresh),
    }))
}

/// Se refresca si falta menos de una hora para que venza (o ya venció).
pub fn needs_refresh(account: &Value) -> bool {
    if account["type"] != "premium" {
        return false;
    }
    match account["expiresAt"].as_u64() {
        Some(exp) if exp > 0 => now_ms() > exp.saturating_sub(60 * 60 * 1000),
        _ => true,
    }
}

/// Renueva el token con el `refresh_token` guardado, sin mostrar ventanas.
pub async fn refresh(core: &Core, account: &Value) -> Result<Value, String> {
    let refresh_token = account["msmcToken"]["meta"]["refresh"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("La sesión de Microsoft expiró. Vuelve a iniciar sesión.")?;
    let ms = ms_token_request(
        core,
        &[("client_id", CLIENT_ID), ("refresh_token", refresh_token), ("grant_type", "refresh_token")],
    )
    .await?;
    // Microsoft siempre rota el refresh_token; si no lo mandara, se conserva el viejo.
    let ms = MsTokens {
        refresh_token: if ms.refresh_token.is_empty() { refresh_token.to_string() } else { ms.refresh_token },
        ..ms
    };
    let (session, refresh) = resolve(core, ms).await?;
    let mut updated = account.clone();
    updated["username"] = json!(session.name);
    updated["accessToken"] = json!(session.mc_token);
    updated["xuid"] = json!(session.xuid);
    updated["expiresAt"] = json!(now_ms() + TOKEN_LIFETIME_MS);
    updated["msmcToken"] = mclc_token(&session, &refresh);
    Ok(updated)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::download::tests::mock_server_on;
    use crate::paths::Dirs;
    use std::collections::HashMap;
    use std::sync::Arc;

    pub(crate) fn jwt(payload: &Value) -> String {
        let enc = |v: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        format!("{}.{}.firma", enc(b"{}"), enc(payload.to_string().as_bytes()))
    }

    /// Servidor que imita Microsoft + Xbox + Minecraft Services.
    pub(crate) async fn auth_server(
        profile: (u16, Value),
        entitlements: (u16, Value),
        xsts_body: Value,
    ) -> (String, Arc<Core>, tempfile::TempDir) {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let j = |status: u16, v: Value| vec![(status, serde_json::to_vec(&v).unwrap())];
        mock_server_on(
            port,
            HashMap::from([
                ("/oauth/token".to_string(), j(200, json!({"access_token": "ms-access", "refresh_token": "ms-refresh-NUEVO"}))),
                ("/xbl".to_string(), j(200, json!({"Token": "xbl-token"}))),
                ("/xsts".to_string(), j(200, xsts_body)),
                ("/mc/login".to_string(), j(200, json!({"username": "xuid-abc", "access_token": jwt(&json!({"xuid": "2535"}))}))),
                ("/mc/profile".to_string(), j(profile.0, profile.1)),
                ("/mc/entitlements".to_string(), j(entitlements.0, entitlements.1)),
                ("/xbox/profile?settings=GameDisplayName,GameDisplayPicRaw,Gamerscore,Gamertag".to_string(),
                    j(200, json!({"profileUsers": [{"settings": [{"id": "Gamertag", "value": "GamerPass"}]}]}))),
            ]),
        )
        .await;
        let ep = Endpoints {
            ms_token: format!("{base}/oauth/token"),
            ms_redirect: format!("{base}/oauth20_desktop.srf"),
            xbl_authenticate: format!("{base}/xbl"),
            xsts_authorize: format!("{base}/xsts"),
            mc_login: format!("{base}/mc/login"),
            mc_profile: format!("{base}/mc/profile"),
            mc_entitlements: format!("{base}/mc/entitlements"),
            xbox_profile: format!("{base}/xbox/profile"),
            ..Endpoints::default()
        };
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::new(Dirs::new(tmp.path().to_path_buf()), ep).unwrap();
        (base, core, tmp)
    }

    fn xsts_ok() -> Value {
        json!({"Token": "xsts-token", "DisplayClaims": {"xui": [{"uhs": "uhs-1"}]}})
    }

    fn real_profile() -> (u16, Value) {
        (200, json!({"id": "0123456789abcdef0123456789abcdef", "name": "HardPremium", "skins": [{"url": "http://skins/x.png"}]}))
    }

    #[test]
    fn url_de_login_y_codigo_de_redireccion() {
        let ep = Endpoints::default();
        let url = authorize_url(&ep);
        assert_eq!(
            url,
            "https://login.live.com/oauth20_authorize.srf?client_id=00000000402b5328&response_type=code&redirect_uri=https%3A%2F%2Flogin.live.com%2Foauth20_desktop.srf&scope=XboxLive.signin%20offline_access&prompt=select_account&mkt=en-US"
        );
        let redirect = "https://login.live.com/oauth20_desktop.srf?code=M.C531_BAY.2.U.abc-123&lc=3082";
        assert_eq!(code_from_redirect(&ep, redirect).as_deref(), Some("M.C531_BAY.2.U.abc-123"));
        assert_eq!(code_from_redirect(&ep, "https://login.live.com/oauth20_desktop.srf?error=access_denied"), None);
        assert_eq!(code_from_redirect(&ep, "https://otro.com/?code=x"), None);
        assert_eq!(code_from_redirect(&ep, "https://login.live.com/oauth20_desktop.srf?code=a%2Bb%21"), Some("a+b!".to_string()));
    }

    #[tokio::test]
    async fn login_completo_produce_la_misma_cuenta_que_electron() {
        let (_base, core, _tmp) = auth_server(real_profile(), (200, json!({"items": []})), xsts_ok()).await;
        let account = login_with_code(&core, "codigo").await.unwrap();
        assert_eq!(account["id"], "premium-0123456789abcdef0123456789abcdef");
        assert_eq!(account["type"], "premium");
        assert_eq!(account["username"], "HardPremium");
        assert_eq!(account["uuid"], "01234567-89ab-cdef-0123-456789abcdef");
        assert_eq!(account["xuid"], "2535");
        assert_eq!(account["clientId"], "0123456789abcdef0123456789abcdef");
        assert_eq!(account["skinUrl"], "http://skins/x.png");
        assert!(account["expiresAt"].as_u64().unwrap() > now_ms() + 19 * 3600 * 1000);
        let mclc = &account["msmcToken"];
        assert_eq!(mclc["meta"]["refresh"], "ms-refresh-NUEVO");
        assert_eq!(mclc["meta"]["type"], "msa");
        assert_eq!(mclc["uuid"], "0123456789abcdef0123456789abcdef");
        assert_eq!(mclc["access_token"], account["accessToken"]);
        assert!(!needs_refresh(&account));

        // Se puede guardar y es lo que `game:launch` lee después.
        crate::accounts::save(&core, &account).unwrap();
        assert_eq!(crate::accounts::active(&core).unwrap().unwrap()["username"], "HardPremium");
    }

    #[tokio::test]
    async fn renovar_usa_el_refresh_token_guardado_y_lo_rota() {
        let (_base, core, _tmp) = auth_server(real_profile(), (200, json!({"items": []})), xsts_ok()).await;
        let old = json!({
            "id": "premium-0123456789abcdef0123456789abcdef", "type": "premium", "username": "Viejo", "accessToken": "vencido",
            "expiresAt": 1, "createdAt": 5,
            "msmcToken": {"access_token": "vencido", "meta": {"refresh": "ms-refresh-VIEJO", "type": "msa"}}
        });
        assert!(needs_refresh(&old));
        let fresh = refresh(&core, &old).await.unwrap();
        assert_eq!(fresh["username"], "HardPremium");
        assert_ne!(fresh["accessToken"], "vencido");
        assert_eq!(fresh["createdAt"], 5, "lo demás de la cuenta no se toca");
        assert_eq!(fresh["msmcToken"]["meta"]["refresh"], "ms-refresh-NUEVO");
        assert!(!needs_refresh(&fresh));

        let sin_token = json!({"type": "premium", "expiresAt": 1});
        assert_eq!(refresh(&core, &sin_token).await.unwrap_err(), "La sesión de Microsoft expiró. Vuelve a iniciar sesión.");
        assert!(!needs_refresh(&json!({"type": "offline"})));
        assert!(needs_refresh(&json!({"type": "premium"})));
    }

    #[tokio::test]
    async fn cuenta_sin_licencia_y_game_pass() {
        let sin_perfil = (404, json!({"error": "NOT_FOUND"}));
        let (_b, core, _t) = auth_server(sin_perfil.clone(), (200, json!({"items": []})), xsts_ok()).await;
        let err = login_with_code(&core, "c").await.unwrap_err();
        assert_eq!(err, "La cuenta de Microsoft no posee licencia de Minecraft: Java Edition.");

        let (_b, core, _t) = auth_server(sin_perfil, (200, json!({"items": [{"name": "game_minecraft"}]})), xsts_ok()).await;
        let account = login_with_code(&core, "c").await.unwrap();
        assert_eq!(account["username"], "GamerPass", "Game Pass: usa el Gamertag");
    }

    #[tokio::test]
    async fn errores_de_xsts_se_explican_en_claro() {
        for (code, expected) in [
            (2148916233u64, "no tiene una cuenta de Xbox"),
            (2148916235, "país donde Xbox Live no está disponible"),
            (2148916238, "menor de 18 años"),
            (1, "Error desconocido"),
        ] {
            let (_b, core, _t) =
                auth_server(real_profile(), (200, json!({"items": []})), json!({"XErr": code})).await;
            let err = login_with_code(&core, "c").await.unwrap_err();
            assert!(err.contains(expected), "{code}: {err}");
        }
    }

    #[tokio::test]
    async fn un_codigo_rechazado_por_microsoft_da_un_error_con_el_http() {
        let (_b, mut core, _t) = auth_server(real_profile(), (200, json!({"items": []})), xsts_ok()).await;
        Arc::get_mut(&mut core).unwrap().endpoints.ms_token.push_str("-inexistente");
        let err = login_with_code(&core, "c").await.unwrap_err();
        assert!(err.contains("HTTP 404") && err.contains("[error.auth.microsoft]"), "{err}");
    }
}
