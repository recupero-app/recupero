use std::fs;
use std::io;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A reference to a secret. The configuration never contains the secret
/// itself, only the name of a file in the secrets directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretRef {
    /// File name inside the secrets directory. Paths are not allowed.
    #[schemars(regex(pattern = r"^[A-Za-z0-9_-][A-Za-z0-9._-]*$"))]
    pub secret_file: String,
}

impl SecretRef {
    /// Whether the name is a plain file name that cannot leave the secrets
    /// directory.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let name = &self.secret_file;
        !name.is_empty()
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    }

    /// Reads the secret from `secrets_dir`. One trailing line break is
    /// removed, as secret files commonly end with one.
    pub fn resolve(&self, secrets_dir: &Path) -> io::Result<String> {
        if !self.is_valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "secret_file must be a plain file name",
            ));
        }
        let mut secret = fs::read_to_string(secrets_dir.join(&self.secret_file))?;
        if secret.ends_with('\n') {
            secret.pop();
            if secret.ends_with('\r') {
                secret.pop();
            }
        }
        Ok(secret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(name: &str) -> SecretRef {
        SecretRef {
            secret_file: name.to_owned(),
        }
    }

    #[test]
    fn rejects_names_that_could_leave_the_directory() {
        for name in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "/etc/passwd",
            ".hidden",
        ] {
            assert!(!secret(name).is_valid(), "{name:?} must be invalid");
        }
        assert!(secret("caldav_home-password.txt").is_valid());
    }

    #[test]
    fn resolves_and_trims_one_trailing_line_break() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("pw"), "s3cret \n").unwrap();
        assert_eq!(secret("pw").resolve(dir.path()).unwrap(), "s3cret ");
        assert!(secret("missing").resolve(dir.path()).is_err());
        assert!(secret("../pw").resolve(dir.path()).is_err());
    }
}
