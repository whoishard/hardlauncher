//! Motor de descargas: SHA-1 en streaming, `.part` + renombrado atómico,
//! reintentos con espera exponencial, corte por inactividad y cola paralela
//! con fail-fast. Port de `downloadFile`/`downloadQueue` de versionManager.js.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{self, StreamExt};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Callback de progreso/log: recibe el mismo JSON que Electron mandaba al
/// renderer (`{file, downloaded, total}`, `{stage, completed, total}`...).
pub type Progress = Arc<dyn Fn(Value) + Send + Sync>;

const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(250);

pub fn new_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("HardLauncher/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("No se pudo crear el cliente HTTP: {e}"))
}

/// GET que devuelve JSON, con el timeout de 30 s que tenía axios.
pub async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("No se pudo conectar con {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("{url} respondió con el código {}", status.as_u16()));
    }
    response
        .json::<Value>()
        .await
        .map_err(|e| format!("La respuesta de {url} no es JSON válido: {e}"))
}

pub async fn sha1_file(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Error de un intento: `fatal` = no tiene sentido reintentar (4xx salvo 408/429).
struct Attempt {
    message: String,
    fatal: bool,
}

fn transient(message: String) -> Attempt {
    Attempt { message, fatal: false }
}

async fn download_once(
    client: &reqwest::Client,
    url: &str,
    tmp: &Path,
    name: &str,
    expected_sha1: Option<&str>,
    progress: Option<&Progress>,
) -> Result<(), Attempt> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| transient(format!("No se pudo conectar con {url}: {e}")))?;
    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        return Err(Attempt {
            message: format!("Error {code} al descargar {url}"),
            fatal: (400..500).contains(&code) && code != 408 && code != 429,
        });
    }

    let total = response.content_length().unwrap_or(0);
    let mut file = tokio::fs::File::create(tmp)
        .await
        .map_err(|e| transient(format!("No se pudo crear {}: {e}", tmp.display())))?;
    let mut hasher = Sha1::new();
    let mut downloaded: u64 = 0;
    let mut last_tick = Instant::now() - TICK;
    let mut body = response.bytes_stream();

    loop {
        let next = tokio::time::timeout(IDLE_TIMEOUT, body.next())
            .await
            .map_err(|_| transient("La descarga se detuvo (30 s sin recibir datos).".into()))?;
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|e| transient(format!("Se cortó la descarga de {name}: {e}")))?;
        hasher.update(&chunk);
        file.write_all(&chunk)
            .await
            .map_err(|e| transient(format!("No se pudo escribir {}: {e}", tmp.display())))?;
        downloaded += chunk.len() as u64;
        if let (Some(progress), true) = (progress, total > 0) {
            if last_tick.elapsed() >= TICK || downloaded == total {
                last_tick = Instant::now();
                progress(json!({ "file": name, "downloaded": downloaded, "total": total }));
            }
        }
    }
    file.flush()
        .await
        .map_err(|e| transient(format!("No se pudo escribir {}: {e}", tmp.display())))?;
    drop(file);

    if let Some(expected) = expected_sha1 {
        if !hex::encode(hasher.finalize()).eq_ignore_ascii_case(expected) {
            return Err(transient(format!("El archivo descargado está corrupto ({name}).")));
        }
    }
    Ok(())
}

/// Descarga `url` a `dest`. Si ya existe y su SHA-1 coincide, no hace nada.
/// Hasta `retries` reintentos (espera 750 ms · 2^intento).
pub async fn download_file(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    progress: Option<&Progress>,
    retries: u32,
) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("No se pudo crear {}: {e}", parent.display()))?;
    }
    if let Some(expected) = expected_sha1 {
        if dest.is_file() {
            if let Ok(existing) = sha1_file(dest).await {
                if existing.eq_ignore_ascii_case(expected) {
                    return Ok(());
                }
            }
        }
    }

    let mut tmp_name = dest.as_os_str().to_owned();
    tmp_name.push(".part");
    let tmp = PathBuf::from(tmp_name);
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

    let mut last_error = String::new();
    for attempt in 0..=retries {
        match download_once(client, url, &tmp, &name, expected_sha1, progress).await {
            Ok(()) => {
                tokio::fs::rename(&tmp, dest)
                    .await
                    .map_err(|e| format!("No se pudo guardar {}: {e}", dest.display()))?;
                return Ok(());
            }
            Err(err) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                last_error = err.message;
                if err.fatal {
                    break;
                }
                if attempt < retries {
                    tokio::time::sleep(Duration::from_millis(750 * 2u64.pow(attempt))).await;
                }
            }
        }
    }
    Err(last_error)
}

/// Ejecuta `task` sobre cada item con hasta `concurrency` a la vez. En cuanto
/// una falla, se cancela el resto y se devuelve ese error (fail-fast).
pub async fn run_queue<T, F, Fut>(
    items: Vec<T>,
    concurrency: usize,
    task: F,
    on_batch: impl Fn(usize, usize),
) -> Result<(), String>
where
    F: FnMut(T) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let total = items.len();
    let mut completed = 0;
    let mut results = stream::iter(items).map(task).buffer_unordered(concurrency.max(1));
    while let Some(result) = results.next().await {
        result?;
        completed += 1;
        on_batch(completed, total);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Servidor HTTP mínimo: `routes` mapea ruta → lista de respuestas
    /// sucesivas (status, cuerpo); la última se repite.
    pub(crate) async fn mock_server(routes: HashMap<String, Vec<(u16, Vec<u8>)>>) -> (String, Arc<AtomicUsize>) {
        mock_server_on(0, routes).await
    }

    pub(crate) async fn mock_server_on(port: u16, routes: HashMap<String, Vec<(u16, Vec<u8>)>>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counts: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
        let routes = Arc::new(routes);
        let hits_task = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else { return };
                let routes = routes.clone();
                let counts = counts.clone();
                let hits = hits_task.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                    hits.fetch_add(1, Ordering::SeqCst);
                    let (status, body) = match routes.get(&path) {
                        Some(list) => {
                            let mut c = counts.lock().unwrap();
                            let i = c.entry(path.clone()).or_insert(0);
                            let r = list[(*i).min(list.len() - 1)].clone();
                            *i += 1;
                            r
                        }
                        None => (404, b"no".to_vec()),
                    };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn sha1_hex(data: &[u8]) -> String {
        hex::encode(Sha1::digest(data))
    }

    #[tokio::test]
    async fn descarga_verifica_sha1_y_no_deja_part() {
        let body = b"hola mundo".to_vec();
        let (base, _) = mock_server(HashMap::from([("/a".into(), vec![(200, body.clone())])])).await;
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("sub/a.bin");
        let client = new_client().unwrap();
        download_file(&client, &format!("{base}/a"), &dest, Some(&sha1_hex(&body)), None, 0)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!tmp.path().join("sub/a.bin.part").exists());
    }

    #[tokio::test]
    async fn archivo_ya_valido_no_se_vuelve_a_descargar() {
        let body = b"contenido".to_vec();
        let (base, hits) = mock_server(HashMap::from([("/a".into(), vec![(200, body.clone())])])).await;
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("a.bin");
        std::fs::write(&dest, &body).unwrap();
        let client = new_client().unwrap();
        download_file(&client, &format!("{base}/a"), &dest, Some(&sha1_hex(&body)), None, 3)
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn sha1_incorrecto_falla_y_no_pisa_el_destino() {
        let (base, hits) = mock_server(HashMap::from([("/a".into(), vec![(200, b"malo".to_vec())])])).await;
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("a.bin");
        let client = new_client().unwrap();
        let err = download_file(&client, &format!("{base}/a"), &dest, Some(&"0".repeat(40)), None, 1)
            .await
            .unwrap_err();
        assert!(err.contains("corrupto"), "{err}");
        assert!(!dest.exists());
        assert!(!tmp.path().join("a.bin.part").exists());
        assert_eq!(hits.load(Ordering::SeqCst), 2, "1 intento + 1 reintento");
    }

    #[tokio::test]
    async fn reintenta_errores_5xx_y_se_recupera() {
        let body = b"ok".to_vec();
        let (base, hits) = mock_server(HashMap::from([(
            "/a".into(),
            vec![(503, b"x".to_vec()), (200, body.clone())],
        )]))
        .await;
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("a.bin");
        let client = new_client().unwrap();
        download_file(&client, &format!("{base}/a"), &dest, Some(&sha1_hex(&body)), None, 3)
            .await
            .unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn un_404_no_se_reintenta() {
        let (base, hits) = mock_server(HashMap::new()).await;
        let tmp = tempfile::tempdir().unwrap();
        let client = new_client().unwrap();
        let err = download_file(&client, &format!("{base}/nada"), &tmp.path().join("a"), None, None, 3)
            .await
            .unwrap_err();
        assert!(err.contains("404"), "{err}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn la_cola_respeta_el_limite_de_paralelismo_y_cuenta_el_progreso() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (a, p, s) = (active.clone(), peak.clone(), seen.clone());
        run_queue(
            (0..20).collect::<Vec<_>>(),
            4,
            move |_| {
                let (a, p) = (a.clone(), p.clone());
                async move {
                    let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                    p.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    a.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                }
            },
            move |done, total| s.lock().unwrap().push((done, total)),
        )
        .await
        .unwrap();
        assert!(peak.load(Ordering::SeqCst) <= 4);
        assert_eq!(seen.lock().unwrap().last(), Some(&(20, 20)));
    }

    #[tokio::test]
    async fn la_cola_corta_al_primer_error() {
        let started = Arc::new(AtomicUsize::new(0));
        let st = started.clone();
        let err = run_queue(
            (0..100).collect::<Vec<_>>(),
            2,
            move |i| {
                let st = st.clone();
                async move {
                    st.fetch_add(1, Ordering::SeqCst);
                    if i == 3 {
                        Err("falló el 3".to_string())
                    } else {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        Ok(())
                    }
                }
            },
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(err, "falló el 3");
        assert!(started.load(Ordering::SeqCst) < 100, "no debe seguir con toda la cola");
    }
}
