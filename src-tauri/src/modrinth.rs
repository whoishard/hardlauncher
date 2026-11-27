//! Cliente de la API de Modrinth (port de src/api/modrinthApi.js).
//!
//! Igual que la versión JS: máximo 4 pedidos a la vez (los "prioritarios" se
//! saltan la fila), reintento ante 429 respetando `Retry-After`, y caché de 5
//! minutos con deduplicación de pedidos en vuelo.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::state::lock;

const USER_AGENT: &str = "HardLauncher/1.0.0 (contacto@hardlauncher.app)";
const MAX_CONCURRENT: usize = 4;
const MAX_RETRIES_429: u32 = 5;
const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
struct GateState {
    active: usize,
    waiting: VecDeque<oneshot::Sender<()>>,
}

/// Semáforo con fila: un pedido prioritario pasa al frente de los que esperan.
#[derive(Default)]
struct Gate(Mutex<GateState>);

struct Permit<'a>(&'a Gate);

impl Gate {
    async fn acquire(&self, priority: bool) -> Permit<'_> {
        let rx = {
            let mut st = lock(&self.0);
            if st.active < MAX_CONCURRENT {
                st.active += 1;
                None
            } else {
                let (tx, rx) = oneshot::channel();
                if priority {
                    st.waiting.push_front(tx);
                } else {
                    st.waiting.push_back(tx);
                }
                Some(rx)
            }
        };
        if let Some(rx) = rx {
            // El permiso se transfiere directamente (`active` no baja al soltar).
            let _ = rx.await;
        }
        Permit(self)
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut st = lock(&self.0 .0);
        while let Some(next) = st.waiting.pop_front() {
            if next.send(()).is_ok() {
                return;
            }
        }
        st.active -= 1;
    }
}

type Entry = Arc<tokio::sync::Mutex<Option<(Instant, Value)>>>;

pub struct Modrinth {
    client: reqwest::Client,
    base: String,
    gate: Gate,
    cache: Mutex<HashMap<String, Entry>>,
}

impl Modrinth {
    pub fn new(client: reqwest::Client, base: &str) -> Self {
        Self {
            client,
            base: base.trim_end_matches('/').to_string(),
            gate: Gate::default(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    async fn request(
        &self,
        post_body: Option<&Value>,
        path: &str,
        query: &[(&str, String)],
        priority: bool,
    ) -> Result<Value, String> {
        let url = format!("{}{}", self.base, path);
        let mut attempt = 0u32;
        loop {
            let response = {
                let _permit = self.gate.acquire(priority).await;
                let builder = match post_body {
                    Some(body) => self.client.post(&url).json(body),
                    None => self.client.get(&url),
                };
                builder
                    .query(query)
                    .header("User-Agent", USER_AGENT)
                    .timeout(TIMEOUT)
                    .send()
                    .await
                    .map_err(|e| format!("No se pudo conectar con Modrinth: {e}"))?
            };
            let status = response.status();
            if status.as_u16() == 429 && attempt < MAX_RETRIES_429 {
                let wait = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .map(|s| Duration::from_millis((s * 1000.0) as u64))
                    .unwrap_or_else(|| Duration::from_millis(500 * 2u64.pow(attempt)));
                attempt += 1;
                tokio::time::sleep(wait).await;
                continue;
            }
            if !status.is_success() {
                return Err(format!("Modrinth respondió con el código {} ({path}).", status.as_u16()));
            }
            return response
                .json::<Value>()
                .await
                .map_err(|e| format!("La respuesta de Modrinth no es JSON válido: {e}"));
        }
    }

    async fn cached(&self, key: String, path: &str, query: &[(&str, String)], priority: bool) -> Result<Value, String> {
        let entry = lock(&self.cache).entry(key).or_default().clone();
        // Quien llega mientras otro pide lo mismo espera en este candado y
        // encuentra el resultado ya guardado (deduplicación en vuelo).
        let mut slot = entry.lock().await;
        if let Some((at, value)) = slot.as_ref() {
            if at.elapsed() < CACHE_TTL {
                return Ok(value.clone());
            }
        }
        let value = self.request(None, path, query, priority).await?;
        *slot = Some((Instant::now(), value.clone()));
        Ok(value)
    }

    /// `params`: `{query, projectType, mcVersions[], loaders[], categories[], index, offset, limit}`.
    pub async fn search(&self, params: &Value) -> Result<Value, String> {
        let list = |k: &str| -> Vec<String> {
            params[k]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
                .unwrap_or_default()
        };
        let mut facets: Vec<Vec<String>> = Vec::new();
        if let Some(t) = params["projectType"].as_str().filter(|s| !s.is_empty()) {
            facets.push(vec![format!("project_type:{t}")]);
        }
        for (key, prefix) in [("mcVersions", "versions"), ("loaders", "categories"), ("categories", "categories")] {
            let items = list(key);
            if !items.is_empty() {
                facets.push(items.into_iter().map(|v| format!("{prefix}:{v}")).collect());
            }
        }
        let mut query = vec![
            ("query", params["query"].as_str().unwrap_or("").to_string()),
            ("index", params["index"].as_str().filter(|s| !s.is_empty()).unwrap_or("relevance").to_string()),
            ("offset", params["offset"].as_u64().unwrap_or(0).to_string()),
            ("limit", params["limit"].as_u64().filter(|n| *n > 0).unwrap_or(20).to_string()),
        ];
        if !facets.is_empty() {
            query.push(("facets", serde_json::to_string(&facets).map_err(|e| e.to_string())?));
        }
        self.request(None, "/search", &query, false).await
    }

    pub async fn get_project(&self, id: &str, priority: bool) -> Result<Value, String> {
        self.cached(format!("project:{id}"), &format!("/project/{id}"), &[], priority).await
    }

    pub async fn get_project_versions(
        &self,
        id: &str,
        mc_version: Option<&str>,
        loader: Option<&str>,
        priority: bool,
    ) -> Result<Vec<Value>, String> {
        let mc_version = mc_version.filter(|s| !s.is_empty());
        let loader = loader.filter(|s| !s.is_empty());
        let mut query = Vec::new();
        if let Some(v) = mc_version {
            query.push(("game_versions", json!([v]).to_string()));
        }
        if let Some(l) = loader {
            query.push(("loaders", json!([l]).to_string()));
        }
        let key = format!("versions:{id}:{}:{}", mc_version.unwrap_or(""), loader.unwrap_or(""));
        let value = self.cached(key, &format!("/project/{id}/version"), &query, priority).await?;
        Ok(value.as_array().cloned().unwrap_or_default())
    }

    pub async fn get_version(&self, id: &str, priority: bool) -> Result<Value, String> {
        self.cached(format!("version:{id}"), &format!("/version/{id}"), &[], priority).await
    }

    pub async fn get_project_members(&self, id: &str, priority: bool) -> Result<Vec<Value>, String> {
        let v = self.cached(format!("members:{id}"), &format!("/project/{id}/members"), &[], priority).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub async fn get_projects_bulk(&self, ids: &[String]) -> Result<Vec<Value>, String> {
        let v = self.request(None, "/projects", &[("ids", json!(ids).to_string())], false).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    /// `{ sha1: versión }` para los hashes que Modrinth reconoce.
    pub async fn get_versions_by_hashes(&self, hashes: &[String]) -> Result<Value, String> {
        if hashes.is_empty() {
            return Ok(json!({}));
        }
        let body = json!({ "hashes": hashes, "algorithm": "sha1" });
        self.request(Some(&body), "/version_files", &[], false).await
    }

    pub async fn tag(&self, kind: &str) -> Result<Value, String> {
        self.request(None, &format!("/tag/{kind}"), &[], false).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::mock_server;

    fn route(path: &str, answers: Vec<(u16, &str)>) -> (String, Vec<(u16, Vec<u8>)>) {
        (path.to_string(), answers.into_iter().map(|(s, b)| (s, b.as_bytes().to_vec())).collect())
    }

    #[tokio::test]
    async fn cache_y_reintento_429() {
        let routes = HashMap::from([
            route("/project/sodium", vec![(200, r#"{"id":"AANobbMI","title":"Sodium"}"#)]),
            route("/version/v1", vec![(429, "x"), (200, r#"{"id":"v1"}"#)]),
        ]);
        let (base, hits) = mock_server(routes).await;
        let api = Modrinth::new(reqwest::Client::new(), &base);

        assert_eq!(api.get_project("sodium", false).await.unwrap()["title"], "Sodium");
        assert_eq!(api.get_project("sodium", false).await.unwrap()["title"], "Sodium");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1, "la segunda salió de la caché");

        // 429 sin Retry-After espera 500 ms y reintenta.
        assert_eq!(api.get_version("v1", true).await.unwrap()["id"], "v1");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 3);

        assert!(api.get_project("nope", false).await.unwrap_err().contains("404"));
    }

    #[tokio::test]
    async fn busqueda_arma_facetas_como_el_js() {
        // El mock solo mira la ruta con query completa: usamos la que debe generar.
        let facets = r#"[["project_type:mod"],["versions:1.20.1"],["categories:fabric","categories:quilt"],["categories:adventure"]]"#;
        let enc = |s: &str| url_encode(s);
        let path = format!(
            "/search?query=sod&index=relevance&offset=0&limit=20&facets={}",
            enc(facets)
        );
        let routes = HashMap::from([route(&path, vec![(200, r#"{"hits":[],"total_hits":0}"#)])]);
        let (base, _) = mock_server(routes).await;
        let api = Modrinth::new(reqwest::Client::new(), &base);
        let r = api
            .search(&json!({
                "query": "sod", "projectType": "mod", "mcVersions": ["1.20.1"],
                "loaders": ["fabric", "quilt"], "categories": ["adventure"]
            }))
            .await
            .unwrap();
        assert_eq!(r["total_hits"], 0);
    }

    fn url_encode(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn la_fila_respeta_el_limite_y_la_prioridad() {
        let gate = Arc::new(Gate::default());
        let mut held = Vec::new();
        for _ in 0..MAX_CONCURRENT {
            held.push(gate.acquire(false).await);
        }
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for (name, prio) in [("normal", false), ("prioritario", true)] {
            let (gate, order) = (gate.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let _p = gate.acquire(prio).await;
                lock(&order).push(name);
            }));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(lock(&order).is_empty());
        drop(held);
        for t in tasks {
            t.await.unwrap();
        }
        assert_eq!(*lock(&order), vec!["prioritario", "normal"]);
        assert_eq!(lock(&gate.0).active, 0);
    }
}
