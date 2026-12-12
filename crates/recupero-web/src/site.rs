//! The pages, scripts and styles of the UI, read once at start into
//! memory. Only files read then can be served, so no request can reach
//! anything else on disk.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

/// Largest file taken into the site.
const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 8;

pub struct File {
    pub content_type: &'static str,
    pub bytes: Vec<u8>,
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
            files.insert(
                path,
                File {
                    content_type,
                    bytes: fs::read(entry.path())?,
                },
            );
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
        assert_eq!(site.get("/").unwrap().bytes, b"<!doctype html>");
        assert_eq!(site.get("/pwa/").unwrap().bytes, b"pwa");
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
