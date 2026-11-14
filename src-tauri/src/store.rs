//! Almacén JSON compatible con `electron-store`.
//!
//! electron-store guarda cada almacén como un objeto JSON plano en
//! `<config>/<nombre>.json` (indentado con tabulaciones). Acá se lee y escribe
//! el mismo formato, con los valores como `serde_json::Value` en vez de
//! structs tipados a propósito: así cualquier campo que no conozca esta
//! versión (los que agregan los módulos que todavía están en JS) se conserva
//! tal cual en vez de perderse al reescribir el archivo.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::ser::{PrettyFormatter, Serializer};
use serde_json::{Map, Value};

pub type Object = Map<String, Value>;

pub struct JsonStore {
    path: PathBuf,
    /// Serializa leer-modificar-escribir dentro de este proceso.
    lock: Mutex<()>,
}

impl JsonStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Un archivo que no existe es un almacén vacío. Un archivo corrupto es un
    /// ERROR (no un almacén vacío): si se tomara por vacío, el próximo guardado
    /// lo pisaría y el jugador perdería todas sus instancias o cuentas.
    fn load(&self) -> Result<Object, String> {
        let text = match fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Object::new()),
            Err(e) => return Err(format!("No se pudo leer {}: {e}", self.path.display())),
        };
        let text = text.trim_start_matches('\u{feff}');
        if text.trim().is_empty() {
            return Ok(Object::new());
        }
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err(format!("{} no contiene un objeto JSON", self.path.display())),
            Err(e) => Err(format!(
                "{} está dañado y no se tocó para no perder datos ({e}). Arréglalo o muévelo para que el launcher cree uno nuevo.",
                self.path.display()
            )),
        }
    }

    fn save(&self, map: &Object) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("No se pudo crear {}: {e}", parent.display()))?;
        }
        let mut out = Vec::new();
        let formatter = PrettyFormatter::with_indent(b"\t");
        let mut serializer = Serializer::with_formatter(&mut out, formatter);
        map.serialize(&mut serializer)
            .map_err(|e| format!("No se pudo serializar {}: {e}", self.path.display()))?;

        // Se escribe a un temporal y se renombra: un corte a mitad de escritura
        // no deja el archivo real a medias.
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, &out).map_err(|e| format!("No se pudo escribir {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .map_err(|e| format!("No se pudo reemplazar {}: {e}", self.path.display()))
    }

    pub fn read(&self) -> Result<Object, String> {
        let _guard = self.guard();
        self.load()
    }

    pub fn get(&self, key: &str) -> Result<Option<Value>, String> {
        Ok(self.read()?.get(key).cloned())
    }

    /// Lee, aplica `change` y guarda, todo bajo el mismo candado.
    pub fn update<R>(&self, change: impl FnOnce(&mut Object) -> R) -> Result<R, String> {
        let _guard = self.guard();
        let mut map = self.load()?;
        let result = change(&mut map);
        self.save(&map)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn guarda_con_tabulaciones_y_conserva_claves_y_orden() {
        let tmp = tempfile::tempdir().unwrap();
        let store = JsonStore::new(tmp.path().join("x.json"));
        store
            .update(|m| {
                m.insert("zeta".into(), json!(1));
                m.insert("alfa".into(), json!({"a": [1, 2]}));
            })
            .unwrap();
        let text = fs::read_to_string(tmp.path().join("x.json")).unwrap();
        assert_eq!(text, "{\n\t\"zeta\": 1,\n\t\"alfa\": {\n\t\t\"a\": [\n\t\t\t1,\n\t\t\t2\n\t\t]\n\t}\n}");
        assert_eq!(store.get("zeta").unwrap(), Some(json!(1)));
    }

    #[test]
    fn lee_lo_que_escribio_electron_store_y_no_pierde_campos_desconocidos() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("instances.json");
        fs::write(
            &path,
            "{\n\t\"instances\": [\n\t\t{\"id\": \"a\", \"campoDeUnModuloEnJs\": {\"x\": 1}}\n\t]\n}",
        )
        .unwrap();
        let store = JsonStore::new(&path);
        store.update(|m| {
            m.insert("otra".into(), json!(true));
        })
        .unwrap();
        let after = store.read().unwrap();
        assert_eq!(after["instances"][0]["campoDeUnModuloEnJs"]["x"], json!(1));
        assert_eq!(after["otra"], json!(true));
    }

    #[test]
    fn un_archivo_danado_da_error_y_no_se_pisa() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("instances.json");
        fs::write(&path, "{ esto no es json").unwrap();
        let store = JsonStore::new(&path);
        assert!(store.read().is_err());
        assert!(store.update(|m| m.clear()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ esto no es json");
    }

    #[test]
    fn archivo_inexistente_es_un_almacen_vacio() {
        let tmp = tempfile::tempdir().unwrap();
        let store = JsonStore::new(tmp.path().join("nada.json"));
        assert!(store.read().unwrap().is_empty());
        assert!(!store.exists());
    }
}
