//! `instance.json` and its backups. Every save is checked with the
//! worker's own [`recupero_config::parse`], refused if the file changed
//! since it was loaded (unless forced), preceded by a backup of the file as
//! it was (if it changes), and written atomically. The worker picks the new
//! file up by itself.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use recupero_config::{INSTANCE_FILE_NAME, content_hash, parse, write_atomic};
use serde::Serialize;

/// Suffix of a backup: `instance.json.<UTC time>.backup`.
const BACKUP_SUFFIX: &str = ".backup";

/// Which backups are kept: `0` (all of them), `30d` (those of the last 30
/// days) or `30` (the newest 30).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Retention {
    #[default]
    All,
    Days(u32),
    Newest(u32),
}

impl std::str::FromStr for Retention {
    type Err = String;

    /// Empty, as an empty environment variable, keeps all too.
    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if s.is_empty() || s == "0" {
            return Ok(Self::All);
        }
        let (digits, days) = s.strip_suffix('d').map_or((s, false), |n| (n, true));
        match digits.parse::<u32>() {
            Ok(n) if n > 0 && digits.bytes().all(|b| b.is_ascii_digit()) => {
                Ok(if days { Self::Days(n) } else { Self::Newest(n) })
            }
            _ => Err(format!(
                "expected 0, a number of backups such as 30, or of days such as 30d, not {s:?}"
            )),
        }
    }
}

/// The file as it is now.
#[derive(Debug, Serialize)]
pub struct Current {
    pub exists: bool,
    pub hash: Option<String>,
    pub text: Option<String>,
    /// The parsed document if it is JSON, even if it is not valid.
    pub instance: Option<serde_json::Value>,
    /// Why the file is not valid, if it is not.
    pub error: Option<Problem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Backup {
    pub name: String,
    /// When it was made (RFC 3339, UTC).
    pub created: String,
    pub size: u64,
}

/// Why a save did not happen.
#[derive(Debug)]
pub enum SaveError {
    Invalid(Problem),
    /// The file changed since `base_hash`; here is how it is now.
    Changed(Box<Current>),
    Io(String),
}

pub struct Store {
    dir: PathBuf,
    retention: Retention,
    /// One save at a time.
    saving: Mutex<()>,
}

/// Whether `name` is the name of a backup this store makes; nothing else
/// is ever read or deleted.
pub fn is_backup_name(name: &str) -> bool {
    let Some(stamp) = name
        .strip_prefix(INSTANCE_FILE_NAME)
        .and_then(|n| n.strip_prefix('.'))
        .and_then(|n| n.strip_suffix(BACKUP_SUFFIX))
    else {
        return false;
    };
    let (time, counter) = stamp.split_once('-').unwrap_or((stamp, "1"));
    let b = time.as_bytes();
    b.len() == 16
        && b[8] == b'T'
        && b[15] == b'Z'
        && b[..8].iter().chain(&b[9..15]).all(u8::is_ascii_digit)
        && !counter.is_empty()
        && counter.len() <= 4
        && counter.bytes().all(|c| c.is_ascii_digit())
}

fn created(name: &str) -> String {
    let t = &name[INSTANCE_FILE_NAME.len() + 1..INSTANCE_FILE_NAME.len() + 17];
    format!(
        "{}-{}-{}T{}:{}:{}Z",
        &t[0..4],
        &t[4..6],
        &t[6..8],
        &t[9..11],
        &t[11..13],
        &t[13..15]
    )
}

/// What the UI shows of the file's bytes (`None`: there is no file).
fn describe(bytes: Option<&[u8]>) -> Current {
    let Some(bytes) = bytes else {
        return Current {
            exists: false,
            hash: None,
            text: None,
            instance: None,
            error: None,
        };
    };
    let error = parse(bytes).err().map(|e| Problem {
        message: e.message,
        path: e.path,
    });
    Current {
        exists: true,
        hash: Some(content_hash(bytes)),
        instance: serde_json::from_slice(bytes).ok(),
        text: Some(String::from_utf8_lossy(bytes).into_owned()),
        error,
    }
}

impl Store {
    pub fn new(dir: &Path, retention: Retention) -> Self {
        Self {
            dir: dir.to_owned(),
            retention,
            saving: Mutex::new(()),
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.join(INSTANCE_FILE_NAME)
    }

    /// The file's bytes as they are on disk; `None` if there is none.
    fn read(&self) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.path()) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn current(&self) -> io::Result<Current> {
        Ok(describe(self.read()?.as_deref()))
    }

    /// Saves `bytes` as `instance.json`, if they are a valid configuration
    /// and the file is still the one with `base_hash` (`None`: it did not
    /// exist), or `force` is set. Returns the new hash.
    pub fn save(
        &self,
        bytes: &[u8],
        base_hash: Option<&str>,
        force: bool,
    ) -> Result<String, SaveError> {
        parse(bytes).map_err(|e| {
            SaveError::Invalid(Problem {
                message: e.message,
                path: e.path,
            })
        })?;
        let _saving = self
            .saving
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = self.read().map_err(|e| SaveError::Io(e.to_string()))?;
        if !force && old.as_deref().map(content_hash).as_deref() != base_hash {
            return Err(SaveError::Changed(Box::new(describe(old.as_deref()))));
        }
        // The backup keeps the bytes exactly as they were, even if they are
        // not UTF-8, so that a restore brings back the very same file.
        if let Some(old) = old.as_deref().filter(|old| *old != bytes) {
            self.backup(old)
                .map_err(|e| SaveError::Io(format!("cannot write the backup: {e}")))?;
        }
        write_atomic(&self.path(), bytes).map_err(|e| SaveError::Io(e.to_string()))?;
        // The configuration is saved: a failure here only leaves too many.
        if let Err(e) = self.prune(jiff::Timestamp::now()) {
            eprintln!("warning: cannot remove old backups: {e}");
        }
        let hash = content_hash(bytes);
        eprintln!("configuration saved ({hash})");
        Ok(hash)
    }

    fn backup(&self, bytes: &[u8]) -> io::Result<String> {
        let stamp = jiff::Timestamp::now()
            .strftime("%Y%m%dT%H%M%SZ")
            .to_string();
        let mut name = format!("{INSTANCE_FILE_NAME}.{stamp}{BACKUP_SUFFIX}");
        let mut n = 2;
        while self.dir.join(&name).exists() {
            name = format!("{INSTANCE_FILE_NAME}.{stamp}-{n}{BACKUP_SUFFIX}");
            n += 1;
        }
        write_atomic(&self.dir.join(&name), bytes)?;
        Ok(name)
    }

    /// Removes the backups the retention setting no longer keeps at `now`.
    fn prune(&self, now: jiff::Timestamp) -> io::Result<()> {
        let old: Vec<Backup> = match self.retention {
            Retention::All => return Ok(()),
            Retention::Newest(n) => self
                .backups()?
                .into_iter()
                .skip(usize::try_from(n).unwrap_or(usize::MAX))
                .collect(),
            Retention::Days(days) => {
                let oldest = now.as_second() - i64::from(days) * 24 * 60 * 60;
                self.backups()?
                    .into_iter()
                    .filter(|b| {
                        b.created
                            .parse::<jiff::Timestamp>()
                            .is_ok_and(|t| t.as_second() < oldest)
                    })
                    .collect()
            }
        };
        for backup in old {
            self.delete_backup(&backup.name)?;
        }
        Ok(())
    }

    /// All backups, newest first.
    pub fn backups(&self) -> io::Result<Vec<Backup>> {
        let mut list: Vec<Backup> = fs::read_dir(&self.dir)?
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                is_backup_name(&name).then_some(())?;
                let size = entry.metadata().ok()?.len();
                Some(Backup {
                    created: created(&name),
                    name,
                    size,
                })
            })
            .collect();
        list.sort_by(|a, b| {
            (&b.created, b.name.len(), &b.name).cmp(&(&a.created, a.name.len(), &a.name))
        });
        Ok(list)
    }

    /// The content of a backup; `None` if there is no such backup.
    pub fn read_backup(&self, name: &str) -> io::Result<Option<String>> {
        if !is_backup_name(name) {
            return Ok(None);
        }
        match fs::read(self.dir.join(name)) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Deletes a backup; `false` if there is no such backup.
    pub fn delete_backup(&self, name: &str) -> io::Result<bool> {
        if !is_backup_name(name) {
            return Ok(false);
        }
        match fs::remove_file(self.dir.join(name)) {
            Ok(()) => {
                eprintln!("backup {name} deleted");
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r#"{"schema_version": 3, "timezone": "UTC"}"#;
    const TWO: &str = r#"{"schema_version": 3, "timezone": "Europe/Berlin"}"#;

    #[test]
    fn backup_names_are_strict() {
        assert!(is_backup_name("instance.json.20261210T101500Z.backup"));
        assert!(is_backup_name("instance.json.20261210T101500Z-2.backup"));
        for name in [
            "instance.json",
            "instance.json.backup",
            "../instance.json.20261210T101500Z.backup",
            "instance.json.20261210T101500Z.backup/",
            "instance.json.2026121XT101500Z.backup",
            "instance.json.20261210T101500Z-.backup",
            "x.json.20261210T101500Z.backup",
        ] {
            assert!(!is_backup_name(name), "{name}");
        }
        assert_eq!(
            created("instance.json.20261210T101500Z-2.backup"),
            "2026-12-10T10:15:00Z"
        );
    }

    #[test]
    fn saves_checks_and_backs_up() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), Retention::All);
        assert!(!store.current().unwrap().exists);

        // Invalid: refused with the path of the problem.
        let Err(SaveError::Invalid(p)) = store.save(br#"{"schema_version":3}"#, None, false) else {
            panic!("expected an invalid configuration");
        };
        assert_eq!(p.path.as_deref(), None);
        let Err(SaveError::Invalid(p)) =
            store.save(br#"{"schema_version":3,"timezone":"Nowhere"}"#, None, false)
        else {
            panic!("expected an invalid time zone");
        };
        assert_eq!(p.path.as_deref(), Some("/timezone"));

        let first = store.save(ONE.as_bytes(), None, false).unwrap();
        assert!(
            store.backups().unwrap().is_empty(),
            "nothing to back up yet"
        );
        let current = store.current().unwrap();
        assert_eq!(current.hash.as_deref(), Some(first.as_str()));
        assert!(current.error.is_none());

        // Changed meanwhile (by hand): refused, unless forced.
        fs::write(dir.path().join(INSTANCE_FILE_NAME), TWO).unwrap();
        let Err(SaveError::Changed(now)) = store.save(ONE.as_bytes(), Some(&first), false) else {
            panic!("expected a conflict");
        };
        assert_eq!(now.text.as_deref(), Some(TWO));
        store.save(ONE.as_bytes(), Some(&first), true).unwrap();

        let backups = store.backups().unwrap();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            store.read_backup(&backups[0].name).unwrap().as_deref(),
            Some(TWO)
        );
        assert!(store.read_backup("../etc/passwd").unwrap().is_none());

        // A second backup in the same second gets a counter.
        let hash = store.current().unwrap().hash.unwrap();
        store.save(TWO.as_bytes(), Some(&hash), false).unwrap();
        assert_eq!(store.backups().unwrap().len(), 2);

        assert!(store.delete_backup(&backups[0].name).unwrap());
        assert!(!store.delete_backup(&backups[0].name).unwrap());
        assert!(!store.delete_backup(INSTANCE_FILE_NAME).unwrap());
        assert!(dir.path().join(INSTANCE_FILE_NAME).is_file());
    }

    #[test]
    fn the_retention_setting_has_three_forms() {
        assert_eq!("0".parse(), Ok(Retention::All));
        assert_eq!("".parse(), Ok(Retention::All));
        assert_eq!("30".parse(), Ok(Retention::Newest(30)));
        assert_eq!("30d".parse(), Ok(Retention::Days(30)));
        for wrong in ["-1", "+1", "0d", "d", "30w", "all", "1.5", "30 d"] {
            let error = wrong.parse::<Retention>().unwrap_err();
            assert!(error.contains("expected 0"), "{error}");
        }
    }

    #[test]
    fn an_unchanged_save_makes_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), Retention::All);
        let hash = store.save(ONE.as_bytes(), None, false).unwrap();
        store.save(ONE.as_bytes(), Some(&hash), false).unwrap();
        assert!(store.backups().unwrap().is_empty());
    }

    /// The names of backups made at these days of December 2026, and the
    /// days still there after a save.
    fn days_kept(retention: Retention, days: &[u8]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        for day in days {
            let name = format!("instance.json.202612{day:02}T000000Z.backup");
            fs::write(dir.path().join(name), ONE).unwrap();
        }
        let store = Store::new(dir.path(), retention);
        store.save(TWO.as_bytes(), None, false).unwrap();
        store
            .backups()
            .unwrap()
            .into_iter()
            .map(|b| b.created[8..10].to_owned())
            .collect()
    }

    #[test]
    fn a_save_removes_the_backups_beyond_the_setting() {
        assert_eq!(days_kept(Retention::All, &[1, 2, 3]), ["03", "02", "01"]);
        assert_eq!(days_kept(Retention::Newest(2), &[1, 2, 3]), ["03", "02"]);

        let dir = tempfile::tempdir().unwrap();
        let old = "instance.json.20200101T000000Z.backup";
        fs::write(dir.path().join(old), ONE).unwrap();
        let store = Store::new(dir.path(), Retention::Days(30));
        store.save(ONE.as_bytes(), None, false).unwrap();
        let hash = store.current().unwrap().hash.unwrap();
        // The backup made now stays.
        store.save(TWO.as_bytes(), Some(&hash), false).unwrap();
        let backups = store.backups().unwrap();
        assert_eq!(backups.len(), 1);
        assert_ne!(backups[0].name, old);
    }

    #[test]
    fn a_backup_keeps_the_exact_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path(), Retention::All);
        // Not UTF-8: a backup made from the shown text would lose these.
        let odd = b"{\"schema_version\": 3, \"timezone\": \"UTC\"} \xff\xfe\n";
        fs::write(dir.path().join(INSTANCE_FILE_NAME), odd).unwrap();
        let base = store.current().unwrap().hash.unwrap();
        assert_eq!(base, content_hash(odd));
        store.save(ONE.as_bytes(), Some(&base), false).unwrap();
        let backups = store.backups().unwrap();
        assert_eq!(fs::read(dir.path().join(&backups[0].name)).unwrap(), odd);
    }
}
