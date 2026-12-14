//! The key of the worker's internal API (see [`crate::api`]): a shared
//! secret in a file that the worker makes at its first start and the
//! configuration UI reads. Every request to the API carries it as
//! `Authorization: Bearer <key>`.
//!
//! The key is never logged, and no error here quotes it.

use std::fs;
use std::io;
use std::path::Path;

/// Where the worker keeps the key and the UI reads it, unless
/// `RECUPERO_API_KEY_FILE` says otherwise: in a volume of its own, which
/// the worker mounts read-write and the UI read-only.
pub const DEFAULT_API_KEY_FILE: &str = "/api-key/key";

/// Fewest characters a key must have; the worker writes 64.
pub const MIN_KEY_LEN: usize = 32;
/// Most characters a key may have.
pub const MAX_KEY_LEN: usize = 256;

/// Reads the key from `path`: its content without surrounding white
/// space. A key must have [`MIN_KEY_LEN`] to [`MAX_KEY_LEN`] visible ASCII
/// characters, so that it fits into a header as it is.
pub fn read_key(path: &Path) -> io::Result<String> {
    let text = fs::read_to_string(path)?;
    let key = text.trim();
    if !(MIN_KEY_LEN..=MAX_KEY_LEN).contains(&key.len())
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the API key file must hold {MIN_KEY_LEN} to {MAX_KEY_LEN} visible ASCII characters"
            ),
        ));
    }
    Ok(key.to_owned())
}

/// The value of the `Authorization` header that carries `key`.
#[must_use]
pub fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

/// Whether `header`, the value of an `Authorization` header, carries
/// `key`. The scheme is matched without regard to case (RFC 9110); the
/// key itself in time that does not depend on where it differs.
#[must_use]
pub fn authorizes(header: &str, key: &str) -> bool {
    let Some((scheme, token)) = header.trim().split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer") && same(token.trim().as_bytes(), key.as_bytes())
}

/// Compares in time that does not depend on where the inputs differ; only
/// their lengths, which are no secret, may tell.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn reads_a_key_without_surrounding_white_space() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        fs::write(&path, format!("  {KEY}\n")).unwrap();

        // Act
        let key = read_key(&path).unwrap();

        // Assert
        assert_eq!(key, KEY);
    }

    #[test]
    fn refuses_a_short_long_or_odd_key_without_quoting_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        for bad in [
            String::new(),
            "short-but-secret".to_owned(),
            "x".repeat(MAX_KEY_LEN + 1),
            format!("{KEY} {KEY}"),
            format!("{KEY}\u{e9}"),
        ] {
            fs::write(&path, &bad).unwrap();
            let error = read_key(&path).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(bad.is_empty() || !error.to_string().contains(&bad));
        }
        assert_eq!(
            read_key(&dir.path().join("gone")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn only_the_bearer_with_the_key_authorizes() {
        assert!(authorizes(&bearer(KEY), KEY));
        assert!(authorizes(&format!("bearer  {KEY} "), KEY));
        assert!(!authorizes(&bearer(&KEY[1..]), KEY));
        assert!(!authorizes(&bearer(&format!("{KEY}0")), KEY));
        assert!(!authorizes(&bearer(&KEY.replace('f', "e")), KEY));
        assert!(!authorizes(&format!("Basic {KEY}"), KEY));
        assert!(!authorizes(KEY, KEY));
        assert!(!authorizes("Bearer ", KEY));
        assert!(!authorizes("", KEY));
    }
}
