//! Lectura/extracción segura de .zip (port de src/core/zipReader.js).

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
}

fn open(path: &Path) -> Result<zip::ZipArchive<fs::File>, String> {
    let file = fs::File::open(path).map_err(|e| format!("No se pudo abrir {}: {e}", path.display()))?;
    zip::ZipArchive::new(file).map_err(|_| "No se pudo abrir el archivo: no es un .zip válido.".to_string())
}

fn norm(name: &str) -> String {
    name.replace('\\', "/")
}

/// Nombres (con `/`) de todas las entradas, en el orden del .zip.
pub fn entries(path: &Path) -> Result<Vec<Entry>, String> {
    let mut archive = open(path)?;
    let mut out = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let f = archive.by_index_raw(i).map_err(|e| format!("El directorio del .zip está dañado: {e}"))?;
        let name = norm(f.name());
        out.push(Entry { is_dir: name.ends_with('/'), name });
    }
    Ok(out)
}

pub fn read_text(path: &Path, name: &str) -> Result<String, String> {
    let mut archive = open(path)?;
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).map_err(|e| entry_error(name, e))?;
        if norm(f.name()) == name {
            let mut buf = Vec::new();
            f.read_to_end(&mut buf).map_err(|e| format!("No se pudo leer \"{name}\": {e}"))?;
            let text = String::from_utf8_lossy(&buf).into_owned();
            return Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text));
        }
    }
    Err(format!("\"{name}\" no está en el .zip."))
}

fn entry_error(name: &str, e: zip::result::ZipError) -> String {
    match e {
        zip::result::ZipError::UnsupportedArchive(m) if m.to_lowercase().contains("password") => {
            format!("\"{name}\" está cifrado con contraseña; no se puede importar.")
        }
        other => format!("No se pudo leer \"{name}\": {other}"),
    }
}

/// `root/relative` solo si no se sale de `root` (protección zip-slip).
pub fn safe_dest(root: &Path, relative: &str) -> Option<PathBuf> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for c in Path::new(relative).components() {
        match c {
            Component::Normal(p) => parts.push(p),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut dest = root.to_path_buf();
    dest.extend(parts);
    Some(dest)
}

/// Extrae las entradas cuyo nombre empieza por alguno de `prefixes` (en el
/// orden del .zip), quitando el prefijo. Ignora `__MACOSX/`. Devuelve cuántos
/// archivos escribió. `tick(hechos, total)` se llama tras cada archivo.
pub fn extract_prefixes(
    path: &Path,
    prefixes: &[String],
    dest_dir: &Path,
    tick: Option<&(dyn Fn(usize, usize) + Send + Sync)>,
) -> Result<usize, String> {
    let mut archive = open(path)?;
    let mut todo: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        let f = archive.by_index_raw(i).map_err(|e| format!("El directorio del .zip está dañado: {e}"))?;
        let name = norm(f.name());
        if name.ends_with('/') || name.starts_with("__MACOSX/") {
            continue;
        }
        if let Some(prefix) = prefixes.iter().find(|p| name.starts_with(p.as_str()) && name.len() > p.len()) {
            todo.push((i, name[prefix.len()..].to_string()));
        }
    }
    let total = todo.len();
    for (n, (index, relative)) in todo.into_iter().enumerate() {
        if let Some(dest) = safe_dest(dest_dir, &relative) {
            let mut f = archive.by_index(index).map_err(|e| entry_error(&relative, e))?;
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("No se pudo crear {}: {e}", parent.display()))?;
            }
            let mut out = fs::File::create(&dest).map_err(|e| format!("No se pudo escribir {}: {e}", dest.display()))?;
            std::io::copy(&mut f, &mut out).map_err(|e| format!("No se pudo extraer {}: {e}", dest.display()))?;
            out.flush().map_err(|e| e.to_string())?;
        }
        if let Some(t) = tick {
            t(n + 1, total);
        }
    }
    Ok(total)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn make_zip(path: &Path, files: &[(&str, &str)]) {
        let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        for (name, body) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap();
    }

    #[test]
    fn rutas_seguras() {
        let root = Path::new("/r");
        assert_eq!(safe_dest(root, "a/b.txt"), Some(PathBuf::from("/r/a/b.txt")));
        assert_eq!(safe_dest(root, "a/../b.txt"), Some(PathBuf::from("/r/b.txt")));
        assert_eq!(safe_dest(root, "../x"), None);
        assert_eq!(safe_dest(root, "a/../../x"), None);
        assert_eq!(safe_dest(root, "/etc/passwd"), None);
        assert_eq!(safe_dest(root, ""), None);
    }

    #[test]
    fn extrae_con_prefijo_y_sin_escapar() {
        let tmp = tempfile::tempdir().unwrap();
        let zip_path = tmp.path().join("p.zip");
        make_zip(
            &zip_path,
            &[
                ("modrinth.index.json", "\u{feff}{\"a\":1}"),
                ("overrides/config/a.toml", "A"),
                ("client-overrides/options.txt", "O"),
                ("overrides/../../evil.txt", "X"),
                ("__MACOSX/overrides/junk", "J"),
                ("otra/cosa.txt", "no"),
            ],
        );
        assert_eq!(read_text(&zip_path, "modrinth.index.json").unwrap(), "{\"a\":1}");
        assert!(read_text(&zip_path, "falta").is_err());
        let dest = tmp.path().join("out");
        let n = extract_prefixes(&zip_path, &["overrides/".into(), "client-overrides/".into()], &dest, None).unwrap();
        assert_eq!(n, 3);
        assert_eq!(fs::read_to_string(dest.join("config/a.toml")).unwrap(), "A");
        assert_eq!(fs::read_to_string(dest.join("options.txt")).unwrap(), "O");
        assert!(!tmp.path().join("evil.txt").exists() && !dest.join("evil.txt").exists());
        assert!(entries(&tmp.path().join("nope.zip")).is_err());
        fs::write(tmp.path().join("x.zip"), b"no es zip").unwrap();
        assert!(entries(&tmp.path().join("x.zip")).unwrap_err().contains("no es un .zip"));
    }
}
