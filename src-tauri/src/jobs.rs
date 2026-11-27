//! Tareas largas en segundo plano (importaciones e instalación de modpacks).
//! Port de src/core/importJobs.js: el renderer sigue el avance con
//! `jobs:update` / `jobs:list`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::download::Progress;
use crate::state::{lock, Emit};

const MAX_LOG_LINES: usize = 150;
const BROADCAST_INTERVAL: Duration = Duration::from_millis(120);
const MAX_FINISHED_KEPT: usize = 12;

struct Job {
    data: Map<String, Value>,
    emit: Emit,
    last_sent: Option<Instant>,
    timer_pending: bool,
    seq: u64,
}

#[derive(Default)]
struct Inner {
    jobs: HashMap<String, Job>,
    counter: u64,
}

#[derive(Default)]
pub struct Jobs(Arc<Mutex<Inner>>);

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn add_log(data: &mut Map<String, Value>, line: &str) {
    let text = line.trim();
    if text.is_empty() {
        return;
    }
    if let Some(Value::Array(log)) = data.get_mut("log") {
        log.push(json!(text));
        if log.len() > MAX_LOG_LINES {
            let extra = log.len() - MAX_LOG_LINES;
            log.drain(..extra);
        }
    }
}

fn push_warning(data: &mut Map<String, Value>, text: &str) {
    if let Some(Value::Array(w)) = data.get_mut("warnings") {
        w.push(json!(text));
    }
}

/// Traduce un evento de progreso (`{stage: ...}`) a los campos del job.
fn apply_progress(data: &mut Map<String, Value>, p: &Value) {
    if !p.is_object() {
        return;
    }
    if let Some(id) = p["instance"]["id"].as_str() {
        data.insert("instanceId".into(), json!(id));
        if let Some(name) = p["instance"]["name"].as_str().filter(|s| !s.is_empty()) {
            data.insert("instanceName".into(), json!(name));
        }
    }
    let text = |k: &str| p[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    match p["stage"].as_str().unwrap_or("") {
        "instance-created" => {
            data.insert("phase".into(), json!("preparing"));
            data.insert("detail".into(), Value::Null);
            let name = p["instance"]["name"].as_str().map(str::to_owned).or_else(|| text("project")).unwrap_or_default();
            add_log(data, &format!("Instancia creada: {name}"));
        }
        "extracting" => {
            data.insert("phase".into(), json!("extracting"));
            let file = p["file"].as_str().unwrap_or("");
            if let Some((a, b)) = file.split_once('/') {
                if let (Ok(done), Ok(total)) = (a.parse::<u64>(), b.parse::<u64>()) {
                    data.insert("completed".into(), json!(done));
                    data.insert("total".into(), json!(total));
                    data.insert("percent".into(), if total > 0 { json!(done as f64 / total as f64 * 100.0) } else { Value::Null });
                    data.insert("detail".into(), Value::Null);
                }
            }
        }
        "downloading" => {
            data.insert("phase".into(), json!("downloading"));
            if let Some(total) = p["total"].as_u64().filter(|t| *t > 0) {
                let done = p["completed"].as_u64().unwrap_or(0);
                data.insert("completed".into(), json!(done));
                data.insert("total".into(), json!(total));
                data.insert("percent".into(), json!(done as f64 / total as f64 * 100.0));
            }
            if let Some(f) = text("file") {
                data.insert("detail".into(), json!(f));
            }
        }
        "progress" => {
            data.insert("phase".into(), json!("downloading"));
            if let Some(f) = text("file") {
                data.insert("detail".into(), json!(f));
            }
            if let (Some(total), true) = (p["total"].as_f64().filter(|t| *t > 0.0), data["total"].is_null()) {
                data.insert("percent".into(), json!(p["downloaded"].as_f64().unwrap_or(0.0) / total * 100.0));
            }
        }
        "dependency" => {
            data.insert("phase".into(), json!("downloading"));
            data.insert("detail".into(), text("dependsOn").map(Value::from).unwrap_or(Value::Null));
        }
        "resolving" => {
            data.insert("phase".into(), json!("resolving"));
            for k in ["percent", "completed", "total", "detail"] {
                data.insert(k.into(), Value::Null);
            }
        }
        "importing" => {
            data.insert("phase".into(), json!("importing"));
            data.insert("detail".into(), text("name").map(Value::from).unwrap_or(Value::Null));
            data.insert("percent".into(), Value::Null);
            let format = text("format").map(|f| format!(" ({f})")).unwrap_or_default();
            add_log(data, &format!("Importando \"{}\"{format}", p["name"].as_str().unwrap_or("")));
        }
        "warning" => {
            if let Some(m) = text("message") {
                push_warning(data, &m);
                add_log(data, &format!("Aviso: {m}"));
            }
        }
        "log" => {
            if let Some(m) = text("message") {
                add_log(data, &m);
            }
        }
        _ => {}
    }
}

impl Jobs {
    fn send(inner: &Arc<Mutex<Inner>>, id: &str, force: bool) {
        let (emit, snapshot, schedule) = {
            let mut guard = lock(inner);
            let Some(job) = guard.jobs.get_mut(id) else { return };
            if !force && job.last_sent.is_some_and(|t| t.elapsed() < BROADCAST_INTERVAL) {
                let schedule = !job.timer_pending;
                job.timer_pending = true;
                (job.emit.clone(), None, schedule)
            } else {
                job.last_sent = Some(Instant::now());
                job.timer_pending = false;
                (job.emit.clone(), Some(Value::Object(job.data.clone())), false)
            }
        };
        if let Some(snapshot) = snapshot {
            emit("jobs:update", snapshot);
        } else if schedule {
            let (inner, id) = (inner.clone(), id.to_string());
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(BROADCAST_INTERVAL).await;
                Jobs::send(&inner, &id, true);
            });
        }
    }

    /// Lanza `run` en segundo plano y devuelve de inmediato la foto inicial.
    /// `run` recibe el callback de progreso y devuelve las instancias creadas.
    pub fn start<F, Fut>(&self, emit: Emit, kind: &str, title: &str, run: F) -> Value
    where
        F: FnOnce(Progress) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Vec<Value>, String>> + Send + 'static,
    {
        let inner = self.0.clone();
        let title = if title.is_empty() { "Importación" } else { title };
        let (id, first) = {
            let mut guard = lock(&inner);
            guard.counter += 1;
            let id = format!("job-{}-{}", now_ms(), guard.counter);
            let mut data = Map::new();
            for (k, v) in [
                ("id", json!(id)), ("kind", json!(kind)), ("title", json!(title)), ("status", json!("running")),
                ("phase", json!("preparing")), ("percent", Value::Null), ("completed", Value::Null),
                ("total", Value::Null), ("detail", Value::Null), ("instanceId", Value::Null),
                ("instanceName", Value::Null), ("results", json!([])), ("warnings", json!([])),
                ("error", Value::Null), ("log", json!([])), ("startedAt", json!(now_ms())), ("finishedAt", Value::Null),
            ] {
                data.insert(k.into(), v);
            }
            add_log(&mut data, &format!("Iniciando: {title}"));
            let seq = guard.counter;
            guard.jobs.insert(id.clone(), Job { data: data.clone(), emit: emit.clone(), last_sent: None, timer_pending: false, seq });
            (id, Value::Object(data))
        };
        Jobs::send(&inner, &id, true);

        let report: Progress = {
            let (inner, id) = (inner.clone(), id.clone());
            Arc::new(move |p: Value| {
                if let Some(job) = lock(&inner).jobs.get_mut(&id) {
                    apply_progress(&mut job.data, &p);
                }
                Jobs::send(&inner, &id, false);
            })
        };

        let task_id = id.clone();
        tauri::async_runtime::spawn(async move {
            let outcome = run(report).await;
            {
                let mut guard = lock(&inner);
                if let Some(job) = guard.jobs.get_mut(&task_id) {
                    let d = &mut job.data;
                    match outcome {
                        Ok(list) => {
                            let list: Vec<Value> = list.into_iter().filter(|v| !v.is_null()).collect();
                            d.insert("results".into(), Value::Array(list.iter().map(|i| json!({"id": i["id"], "name": i["name"]})).collect()));
                            for w in list.iter().flat_map(|i| i["importWarnings"].as_array().cloned().unwrap_or_default()) {
                                if let Some(w) = w.as_str() {
                                    push_warning(d, w);
                                }
                            }
                            if let Some(first) = list.first() {
                                if d["instanceId"].is_null() {
                                    d.insert("instanceId".into(), first["id"].clone());
                                }
                                if d["instanceName"].is_null() {
                                    d.insert("instanceName".into(), first["name"].clone());
                                }
                            }
                            d.insert("status".into(), json!("done"));
                            d.insert("phase".into(), json!("done"));
                            d.insert("percent".into(), json!(100));
                            d.insert("detail".into(), Value::Null);
                            add_log(d, "Listo.");
                        }
                        Err(e) => {
                            d.insert("status".into(), json!("error"));
                            d.insert("error".into(), json!(e));
                            add_log(d, &format!("Error: {e}"));
                        }
                    }
                    d.insert("finishedAt".into(), json!(now_ms()));
                }
                // Conserva solo las 12 terminadas más recientes.
                let mut finished: Vec<(u64, String)> = guard
                    .jobs
                    .iter()
                    .filter(|(_, j)| j.data["status"] != "running")
                    .map(|(id, j)| (j.seq, id.clone()))
                    .collect();
                if finished.len() > MAX_FINISHED_KEPT {
                    finished.sort();
                    for (_, old) in finished.iter().take(finished.len() - MAX_FINISHED_KEPT) {
                        if *old != task_id {
                            guard.jobs.remove(old);
                        }
                    }
                }
            }
            Jobs::send(&inner, &task_id, true);
        });
        first
    }

    fn sorted(&self) -> Vec<(u64, Value)> {
        let guard = lock(&self.0);
        let mut all: Vec<(u64, Value)> = guard.jobs.values().map(|j| (j.seq, Value::Object(j.data.clone()))).collect();
        all.sort_by_key(|(s, _)| *s);
        all
    }

    pub fn list(&self) -> Value {
        Value::Array(self.sorted().into_iter().map(|(_, v)| v).collect())
    }

    pub fn dismiss(&self, id: &str) {
        let mut guard = lock(&self.0);
        if guard.jobs.get(id).is_some_and(|j| j.data["status"] != "running") {
            guard.jobs.remove(id);
        }
    }

    pub fn clear_finished(&self) {
        lock(&self.0).jobs.retain(|_, j| j.data["status"] == "running");
    }

    #[allow(dead_code)]
    pub fn has_running(&self) -> bool {
        lock(&self.0).jobs.values().any(|j| j.data["status"] == "running")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn ciclo_de_vida_y_progreso() {
        let events: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = events.clone();
        let emit: Emit = Arc::new(move |name, v| {
            assert_eq!(name, "jobs:update");
            lock(&sink).push(v);
        });
        let jobs = Jobs::default();
        let first = jobs.start(emit, "archive", "Mi pack", |report| async move {
            report(json!({"stage": "instance-created", "instance": {"id": "i1", "name": "Pack"}}));
            report(json!({"stage": "extracting", "file": "25/100"}));
            report(json!({"stage": "downloading", "completed": 1, "total": 4, "file": "a.jar"}));
            report(json!({"stage": "warning", "message": "ojo"}));
            Ok(vec![json!({"id": "i1", "name": "Pack", "importWarnings": ["2 fallaron"]})])
        });
        assert_eq!((first["status"].as_str(), first["title"].as_str()), (Some("running"), Some("Mi pack")));

        for _ in 0..100 {
            if jobs.list()[0]["status"] == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let job = jobs.list()[0].clone();
        assert_eq!(job["status"], "done");
        assert_eq!(job["percent"], 100);
        assert_eq!(job["instanceId"], "i1");
        assert_eq!(job["results"], json!([{"id": "i1", "name": "Pack"}]));
        assert_eq!(job["warnings"], json!(["ojo", "2 fallaron"]));
        assert_eq!(job["total"], 4);
        let log = job["log"].as_array().unwrap();
        assert_eq!(log.first().unwrap(), "Iniciando: Mi pack");
        assert_eq!(log.last().unwrap(), "Listo.");
        // El último evento emitido es el estado final.
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(lock(&events).last().unwrap()["status"], "done");

        jobs.dismiss(job["id"].as_str().unwrap());
        assert!(jobs.list().as_array().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn error_y_limpieza() {
        let emit: Emit = Arc::new(|_, _| {});
        let jobs = Jobs::default();
        jobs.start(emit.clone(), "modpack", "", |_| async { Err("boom".to_string()) });
        for _ in 0..100 {
            if jobs.list()[0]["status"] == "error" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(jobs.list()[0]["error"], "boom");
        assert_eq!(jobs.list()[0]["title"], "Importación");
        assert!(!jobs.has_running());
        jobs.clear_finished();
        assert!(jobs.list().as_array().unwrap().is_empty());
    }
}
