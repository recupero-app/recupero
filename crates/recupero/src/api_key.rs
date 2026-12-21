//! The key of the internal API (see [`recupero_config::api_key`]): made at
//! the first start, kept in its file after that. To change it, delete the
//! file and restart the worker; the UI reads the new one when the worker
//! first refuses the old.

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::Path;

use recupero_config::api_key::read_key;

use crate::redact::log;

/// Random bytes in a new key: 256 bits.
const KEY_BYTES: usize = 32;

/// The key in `path`; if there is no such file yet, a new random key,
/// written there first. The error never contains the key.
pub fn load_or_create(path: &Path) -> Result<String, String> {
    match read_key(path) {
        Ok(key) => return Ok(key),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read the API key {}: {e}", path.display())),
    }
    let key = new_key();
    create(path, &key).map_err(|e| format!("cannot write the API key {}: {e}", path.display()))?;
    log!("API key created in {}", path.display());
    Ok(key)
}

/// A new key: [`KEY_BYTES`] random bytes from the operating system, as
/// hex.
fn new_key() -> String {
    let mut bytes = [0; KEY_BYTES];
    getrandom::fill(&mut bytes).expect("the operating system provides random numbers");
    bytes
        .iter()
        .fold(String::with_capacity(2 * KEY_BYTES), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

/// Writes `key` to `path` in one step, readable by the owner alone from
/// the moment it is created: the UI, which reads it, runs as the same
/// user. A reader sees no file or the whole key, never a part.
fn create(path: &Path, key: &str) -> io::Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = dir.join(tmp_name);

    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        // The mode above does not apply to a file left over from before.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
        }
        writeln!(file, "{key}")?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        // Makes the rename itself durable.
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_a_random_256_bit_key_once() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api-key").join("key");

        // Act
        let first = load_or_create(&path).unwrap();
        let again = load_or_create(&path).unwrap();

        // Assert
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(again, first);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{first}\n"));
        let other = tempfile::tempdir().unwrap();
        assert_ne!(load_or_create(&other.path().join("key")).unwrap(), first);
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        load_or_create(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn keeps_a_key_that_is_there() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let given = "a-key-given-by-the-admin-0123456789";
        fs::write(&path, format!("{given}\n")).unwrap();

        // Act
        let key = load_or_create(&path).unwrap();

        // Assert
        assert_eq!(key, given);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{given}\n"));
    }

    #[test]
    fn an_unusable_key_is_an_error_and_stays_as_it_is() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        fs::write(&path, "too-short-secret").unwrap();

        // Act
        let error = load_or_create(&path).unwrap_err();

        // Assert
        assert!(error.contains("cannot read the API key"), "{error}");
        assert!(!error.contains("too-short-secret"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "too-short-secret");
    }
}
