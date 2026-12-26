//! The pages, scripts and styles of the UI, read once at start into
//! memory, with the compressed copies the image build puts next to the text
//! files (`ui/scripts/precompress.mjs`). Only files read then can be served,
//! so no request can reach anything else on disk.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use axum::body::Bytes;
use axum::http::HeaderValue;
use sha2::{Digest, Sha256};

/// Largest file taken into the site.
const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 8;

/// One representation of a file: its bytes, shared by all answers, and its
/// strong `ETag`.
pub struct Variant {
    pub bytes: Bytes,
    pub etag: HeaderValue,
}

impl Variant {
    fn new(bytes: Vec<u8>) -> Self {
        let mut etag = String::from("\"");
        for byte in &Sha256::digest(&bytes)[..16] {
            let _ = write!(etag, "{byte:02x}");
        }
        etag.push('"');
        Self {
            bytes: bytes.into(),
            etag: HeaderValue::try_from(etag).expect("hex digits make a header value"),
        }
    }
}

pub struct File {
    pub content_type: &'static str,
    pub identity: Variant,
    brotli: Option<Variant>,
    gzip: Option<Variant>,
}

impl File {
    /// Whether the answer depends on `Accept-Encoding`.
    pub fn has_encodings(&self) -> bool {
        self.brotli.is_some() || self.gzip.is_some()
    }

    /// The representation for the values of a request's `Accept-Encoding`,
    /// with its `Content-Encoding`: of the copies there are, the one the
    /// client wants most, brotli over gzip if it wants both alike; else the
    /// file as it is.
    pub fn negotiate(&self, accepted: &[&str]) -> (Option<&'static str>, &Variant) {
        let mut best = (None, &self.identity);
        let mut best_quality = 0.0;
        for (coding, variant) in [("br", &self.brotli), ("gzip", &self.gzip)] {
            if let Some(variant) = variant {
                let quality = quality(accepted, coding);
                if quality > best_quality {
                    best = (Some(coding), variant);
                    best_quality = quality;
                }
            }
        }
        best
    }
}

/// The quality `Accept-Encoding` gives `coding`: its own entry's, else that
/// of `*`, else 0 (not accepted).
fn quality(accepted: &[&str], coding: &str) -> f32 {
    let mut any = 0.0;
    for entry in accepted.iter().flat_map(|value| value.split(',')) {
        let mut parts = entry.split(';');
        let name = parts.next().unwrap_or_default().trim();
        let quality = parts
            .find_map(|p| p.trim().strip_prefix("q="))
            .map_or(1.0, |q| q.parse().unwrap_or(0.0));
        if name.eq_ignore_ascii_case(coding) {
            return quality;
        }
        if name == "*" {
            any = quality;
        }
    }
    any
}

pub struct Site {
    files: HashMap<String, File>,
}

fn content_type(name: &str) -> Option<&'static str> {
    Some(match name.rsplit_once('.')?.1 {
        "html" => "text/html; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        "woff2" => "font/woff2",
        _ => return None,
    })
}

/// Whether a file of this type may have compressed copies: text only, as
/// images and fonts are compressed already.
fn compressible(content_type: &str) -> bool {
    content_type.starts_with("text/")
        || matches!(
            content_type,
            "application/json" | "application/manifest+json" | "image/svg+xml"
        )
}

/// The compressed copy `<path>.<extension>`, if there is one.
fn copy(path: &Path, extension: &str) -> io::Result<Option<Variant>> {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(extension);
    match fs::read(name) {
        Ok(bytes) => Ok(Some(Variant::new(bytes))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read(path: &Path, content_type: &'static str) -> io::Result<File> {
    let identity = Variant::new(fs::read(path)?);
    // A copy that is no smaller than the file saves nothing.
    let smaller = |v: &Variant| v.bytes.len() < identity.bytes.len();
    let (brotli, gzip) = if compressible(content_type) {
        (
            copy(path, "br")?.filter(smaller),
            copy(path, "gz")?.filter(smaller),
        )
    } else {
        (None, None)
    };
    Ok(File {
        content_type,
        identity,
        brotli,
        gzip,
    })
}

fn walk(
    dir: &Path,
    prefix: &str,
    depth: usize,
    files: &mut HashMap<String, File>,
) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        let path = format!("{prefix}/{name}");
        if kind.is_dir() {
            walk(&entry.path(), &path, depth + 1, files)?;
        } else if kind.is_file()
            && entry.metadata()?.len() <= MAX_FILE
            && let Some(content_type) = content_type(&name)
        {
            files.insert(path, read(&entry.path(), content_type)?);
        }
    }
    Ok(())
}

impl Site {
    pub fn load(dir: &Path) -> io::Result<Self> {
        let mut files = HashMap::new();
        walk(dir, "", 0, &mut files)?;
        if !files.contains_key("/index.html") {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} has no index.html", dir.display()),
            ));
        }
        Ok(Self { files })
    }

    /// The file for a request path; a path ending in `/` (such as `/` or
    /// `/pwa/`) is the `index.html` in it.
    pub fn get(&self, path: &str) -> Option<&File> {
        if path.ends_with('/') {
            self.files.get(&format!("{path}index.html"))
        } else {
            self.files.get(path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_known_files_read_at_start() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("index.html"), "<!doctype html>").unwrap();
        fs::create_dir(dir.path().join("pages")).unwrap();
        fs::write(dir.path().join("pages/status.md"), "# Status").unwrap();
        fs::write(dir.path().join(".secret.md"), "no").unwrap();
        fs::write(dir.path().join("run.sh"), "no").unwrap();
        fs::create_dir(dir.path().join("pwa")).unwrap();
        fs::write(dir.path().join("pwa/index.html"), "pwa").unwrap();
        fs::write(dir.path().join("pwa/manifest.webmanifest"), "{}").unwrap();
        let site = Site::load(dir.path()).unwrap();
        assert_eq!(site.get("/").unwrap().identity.bytes, "<!doctype html>");
        assert_eq!(site.get("/pwa/").unwrap().identity.bytes, "pwa");
        assert!(site.get("/pages/").is_none());
        assert_eq!(
            site.get("/pwa/manifest.webmanifest").unwrap().content_type,
            "application/manifest+json"
        );
        assert_eq!(
            site.get("/pages/status.md").unwrap().content_type,
            "text/markdown; charset=utf-8"
        );
        assert!(site.get("/.secret.md").is_none());
        assert!(site.get("/run.sh").is_none());
        assert!(site.get("/pages/../index.html").is_none());
    }
}
