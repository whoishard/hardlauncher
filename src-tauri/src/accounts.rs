//! Cuentas guardadas (port de src/auth/accountManager.js y offlineAuth.js).
//!
//! Se guardan en `config/accounts.json` con el mismo formato que la versión
//! Electron: se pueden abrir con cualquiera de las dos.

use md5::{Digest, Md5};
use serde_json::{json, Value};

use crate::state::Core;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn list(core: &Core) -> Result<Vec<Value>, String> {
    Ok(core.accounts.get("accounts")?.and_then(|v| v.as_array().cloned()).unwrap_or_default())
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(true),
        _ => true,
    }
}

pub fn active(core: &Core) -> Result<Option<Value>, String> {
    let Some(active_id) = core.accounts.get("activeAccountId")?.filter(truthy) else {
        return Ok(None);
    };
    Ok(list(core)?.into_iter().find(|a| a["id"] == active_id))
}

/// Inserta o reemplaza por `id`. La primera cuenta pasa a ser la activa.
pub fn save(core: &Core, account: &Value) -> Result<Value, String> {
    let mut stored = account.clone();
    // `_raw` era el objeto vivo de msmc en Electron: nunca se guarda.
    if let Some(map) = stored.as_object_mut() {
        map.remove("_raw");
    }
    let id = stored["id"].clone();
    core.accounts.update(|m| {
        let mut accounts = m.get("accounts").and_then(|v| v.as_array().cloned()).unwrap_or_default();
        match accounts.iter().position(|a| a["id"] == id) {
            Some(i) => accounts[i] = stored.clone(),
            None => accounts.push(stored.clone()),
        }
        m.insert("accounts".into(), Value::Array(accounts));
        if !m.get("activeAccountId").is_some_and(truthy) {
            m.insert("activeAccountId".into(), id.clone());
        }
    })?;
    Ok(stored)
}

pub fn remove(core: &Core, account_id: &str) -> Result<bool, String> {
    core.accounts.update(|m| {
        let accounts: Vec<Value> = m
            .get("accounts")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a["id"] != account_id)
            .collect();
        if m.get("activeAccountId").and_then(Value::as_str) == Some(account_id) {
            m.insert("activeAccountId".into(), accounts.first().map(|a| a["id"].clone()).unwrap_or(Value::Null));
        }
        m.insert("accounts".into(), Value::Array(accounts));
    })?;
    Ok(true)
}

pub fn set_active(core: &Core, account_id: &str) -> Result<Option<Value>, String> {
    if !list(core)?.iter().any(|a| a["id"] == account_id) {
        return Err("Cuenta no encontrada.".into());
    }
    core.accounts.update(|m| {
        m.insert("activeAccountId".into(), json!(account_id));
    })?;
    active(core)
}

/// Cambia la skin (data URL o URL) de una cuenta ya creada.
pub fn update_skin(core: &Core, account_id: &str, skin_url: Option<&str>) -> Result<Value, String> {
    let mut accounts = list(core)?;
    let idx = accounts
        .iter()
        .position(|a| a["id"] == account_id)
        .ok_or_else(|| "Cuenta no encontrada.".to_string())?;
    let skin = skin_url.filter(|s| !s.is_empty());
    if let Some(account) = accounts[idx].as_object_mut() {
        account.insert("skinUrl".into(), skin.map(Value::from).unwrap_or(Value::Null));
        account.insert("skinSource".into(), json!(if skin.is_some() { "file" } else { "default" }));
    }
    let updated = accounts[idx].clone();
    core.accounts.update(|m| {
        m.insert("accounts".into(), Value::Array(accounts));
    })?;
    Ok(updated)
}

// ---------------------------------------------------------------------------
// Cuentas offline
// ---------------------------------------------------------------------------

/// UUID v3 sobre "OfflinePlayer:<nombre>": el mismo que calcula el cliente de
/// Minecraft sin autenticar y el que esperan los servidores con online-mode=false.
pub fn offline_uuid(username: &str) -> String {
    let mut hash: [u8; 16] = Md5::digest(format!("OfflinePlayer:{username}").as_bytes()).into();
    hash[6] = (hash[6] & 0x0f) | 0x30;
    hash[8] = (hash[8] & 0x3f) | 0x80;
    let hex = hex::encode(hash);
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// 3-16 caracteres: letras ASCII, números o "_".
pub fn is_valid_username(name: &str) -> bool {
    (3..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn create_offline(core: &Core, username: &str, skin_url: Option<&str>) -> Result<Value, String> {
    if !is_valid_username(username) {
        return Err("El nombre de usuario debe tener 3-16 caracteres (letras, números o \"_\").".into());
    }
    let uuid = offline_uuid(username);
    let skin = skin_url.filter(|s| !s.is_empty());
    let account = json!({
        "id": format!("offline-{uuid}"),
        "type": "offline",
        "username": username,
        "uuid": uuid,
        "accessToken": uuid::Uuid::new_v4().simple().to_string(), // token local: no lo verifica Mojang
        "skinUrl": skin,
        "skinSource": if skin.is_some() { "url" } else { "default" },
        "createdAt": now_ms(),
    });
    save(core, &account)?;
    Ok(account)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::paths::Dirs;
    use crate::state::Endpoints;
    use std::sync::Arc;

    pub(crate) fn test_core() -> (tempfile::TempDir, Arc<Core>) {
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::new(Dirs::new(tmp.path().to_path_buf()), Endpoints::default()).unwrap();
        (tmp, core)
    }

    // Valores de referencia obtenidos con generateOfflineUUID de offlineAuth.js.
    #[test]
    fn uuid_offline_igual_al_del_js() {
        assert_eq!(offline_uuid("Hard"), "17cdd556-f372-323f-aa1b-48c6843f14d9");
        assert_eq!(offline_uuid("Notch"), "b50ad385-829d-3141-a216-7e7d7539ba7f");
    }

    #[test]
    fn nombres_validos() {
        for ok in ["abc", "Hard_01", "a".repeat(16).as_str()] {
            assert!(is_valid_username(ok), "{ok}");
        }
        for bad in ["ab", "a".repeat(17).as_str(), "con espacio", "ñandú", "a-b", ""] {
            assert!(!is_valid_username(bad), "{bad}");
        }
    }

    #[test]
    fn ciclo_completo_de_cuentas() {
        let (_tmp, core) = test_core();
        assert!(active(&core).unwrap().is_none());

        let a = create_offline(&core, "Hard", None).unwrap();
        let b = create_offline(&core, "Otro_1", Some("https://ely.by/x.png")).unwrap();
        assert_eq!(a["skinSource"], "default");
        assert_eq!(b["skinSource"], "url");
        assert!(create_offline(&core, "no valido!", None).is_err());
        assert_eq!(list(&core).unwrap().len(), 2);
        assert_eq!(active(&core).unwrap().unwrap()["id"], a["id"], "la primera queda activa");

        // Guardar de nuevo la misma cuenta la reemplaza (no duplica) y descarta `_raw`.
        let mut again = a.clone();
        again["_raw"] = json!({"viva": true});
        again["username"] = json!("Hard");
        save(&core, &again).unwrap();
        assert_eq!(list(&core).unwrap().len(), 2);
        assert!(list(&core).unwrap()[0].get("_raw").is_none());

        assert_eq!(set_active(&core, b["id"].as_str().unwrap()).unwrap().unwrap()["username"], "Otro_1");
        assert!(set_active(&core, "nope").is_err());

        let skinned = update_skin(&core, a["id"].as_str().unwrap(), Some("data:image/png;base64,AAAA")).unwrap();
        assert_eq!((skinned["skinSource"].as_str(), skinned["skinUrl"].as_str()), (Some("file"), Some("data:image/png;base64,AAAA")));
        let cleared = update_skin(&core, a["id"].as_str().unwrap(), None).unwrap();
        assert_eq!((cleared["skinSource"].as_str(), cleared["skinUrl"].is_null()), (Some("default"), true));
        assert!(update_skin(&core, "nope", None).is_err());

        // Quitar la activa pasa a la primera que quede; quitar la última deja null.
        assert!(remove(&core, b["id"].as_str().unwrap()).unwrap());
        assert_eq!(active(&core).unwrap().unwrap()["id"], a["id"]);
        remove(&core, a["id"].as_str().unwrap()).unwrap();
        assert!(active(&core).unwrap().is_none());
        assert_eq!(core.accounts.get("activeAccountId").unwrap(), Some(Value::Null));
    }
}
