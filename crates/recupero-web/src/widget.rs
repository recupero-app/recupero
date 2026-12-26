//! Read-only access for dashboard widgets such as Homepage's `customapi`:
//! `GET /api/widget` with a token of its own as `Authorization: Bearer
//! <token>`. It answers with a summary of the worker's status and plan
//! (see [`recupero_config::widget`]) and opens nothing else: no session,
//! no other route.
//!
//! The token is in a file the owner makes; without one the route is off.
//! The file is read for every request, so a new token works at once.
//! Wrong tokens are throttled per client like logins, but on a count of
//! their own, so that a widget with an old token cannot lock out the
//! login.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use recupero_config::api_key::{MAX_KEY_LEN, MIN_KEY_LEN, authorizes, read_key};

use crate::throttle::{Client, Throttle};

pub struct WidgetAccess {
    token_file: PathBuf,
    /// Whether the summary names the tasks of the blocks.
    pub titles: bool,
    throttle: Mutex<Throttle>,
}

/// Why a request is refused.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No or a wrong token.
    Wrong,
    /// Too many wrong tokens from this client; it waits this long.
    Locked(Duration),
    /// The token file cannot be read (any more).
    Unreadable,
}

fn read_token(path: &Path) -> Result<String, String> {
    read_key(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::InvalidData => format!(
            "the widget token file {} must hold {MIN_KEY_LEN} to {MAX_KEY_LEN} visible ASCII characters",
            path.display()
        ),
        _ => format!("cannot read the widget token file {}: {e}", path.display()),
    })
}

impl WidgetAccess {
    /// Access with the token in `token_file`, which must be readable now.
    /// The error never contains the token.
    pub fn new(token_file: &Path, titles: bool) -> Result<Self, String> {
        read_token(token_file)?;
        Ok(Self {
            token_file: token_file.to_owned(),
            titles,
            throttle: Mutex::new(Throttle::new(Instant::now()).named("widget token")),
        })
    }

    /// Checks the `Authorization` header (`None`: none or more than one)
    /// of a request from `client`.
    pub fn check(&self, client: IpAddr, authorization: Option<&str>) -> Result<(), Refusal> {
        let client = Client::new(client);
        let mut throttle = self.throttle.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        throttle.check(client, now).map_err(Refusal::Locked)?;
        let token = read_token(&self.token_file).map_err(|e| {
            eprintln!("error: {e}");
            Refusal::Unreadable
        })?;
        if authorization.is_some_and(|header| authorizes(header, &token)) {
            throttle.success(client);
            Ok(())
        } else {
            throttle.failure(client, now);
            Err(Refusal::Wrong)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::net::Ipv4Addr;

    const TOKEN: &str = "widget-token-0123456789abcdef0123456789";
    const CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));

    fn access(dir: &tempfile::TempDir) -> (PathBuf, WidgetAccess) {
        let path = dir.path().join("widget-token");
        fs::write(&path, format!("{TOKEN}\n")).unwrap();
        let access = WidgetAccess::new(&path, true).unwrap();
        (path, access)
    }

    #[test]
    fn lets_only_the_token_in() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let (_, access) = access(&dir);

        // Act & Assert
        assert_eq!(
            access.check(CLIENT, Some(&format!("Bearer {TOKEN}"))),
            Ok(())
        );
        assert_eq!(
            access.check(CLIENT, Some(&format!("bearer {TOKEN}"))),
            Ok(())
        );
        assert_eq!(access.check(CLIENT, None), Err(Refusal::Wrong));
        assert_eq!(access.check(CLIENT, Some(TOKEN)), Err(Refusal::Wrong));
        assert_eq!(
            access.check(CLIENT, Some("Bearer widget-token-wrong")),
            Err(Refusal::Wrong)
        );
    }

    #[test]
    fn refuses_a_short_or_missing_token_file_at_the_start() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let short = dir.path().join("short");
        fs::write(&short, "secret").unwrap();

        // Act
        let too_short = WidgetAccess::new(&short, true).err().unwrap();
        let missing = WidgetAccess::new(&dir.path().join("missing"), true)
            .err()
            .unwrap();

        // Assert
        assert!(too_short.contains("visible ASCII"), "{too_short}");
        assert!(!too_short.contains("secret"), "{too_short}");
        assert!(missing.contains("cannot read"), "{missing}");
    }

    #[test]
    fn reads_a_new_token_at_once() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let (path, access) = access(&dir);
        let new = "another-widget-token-0123456789abcdef";
        fs::write(&path, new).unwrap();

        // Act & Assert
        assert_eq!(access.check(CLIENT, Some(&format!("Bearer {new}"))), Ok(()));
        assert_eq!(
            access.check(CLIENT, Some(&format!("Bearer {TOKEN}"))),
            Err(Refusal::Wrong)
        );
        fs::remove_file(&path).unwrap();
        assert_eq!(
            access.check(CLIENT, Some(&format!("Bearer {new}"))),
            Err(Refusal::Unreadable)
        );
    }

    #[test]
    fn too_many_wrong_tokens_lock_the_client() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let (_, access) = access(&dir);
        for _ in 0..crate::throttle::FREE_FAILURES {
            assert_eq!(
                access.check(CLIENT, Some("Bearer nope")),
                Err(Refusal::Wrong)
            );
        }

        // Act
        let locked = access.check(CLIENT, Some(&format!("Bearer {TOKEN}")));

        // Assert
        assert!(matches!(locked, Err(Refusal::Locked(_))), "{locked:?}");
    }
}
