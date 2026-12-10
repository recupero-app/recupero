//! Login to the UI: a token and a TOTP code (RFC 6238, SHA-1, 30 s, six
//! digits), then a session cookie. Without both given as files, they are
//! made at the first start, printed once to the log and kept in the UI's
//! state directory.
//!
//! Further methods (OIDC) are meant to become variants of [`Mode`].

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::throttle::{Client, Throttle};

/// Name of the session cookie.
pub const COOKIE: &str = "recupero_session";
/// File in the state directory that keeps a generated login.
pub const STATE_FILE: &str = "login.json";
/// A session ends this long after the login.
const SESSION_LIFETIME: Duration = Duration::from_hours(12);
/// Sessions kept at most; the oldest goes first.
const MAX_SESSIONS: usize = 32;
const TOTP_STEP: u64 = 30;

/// Random bytes from the operating system.
pub fn random(n: usize) -> Vec<u8> {
    let mut bytes = vec![0; n];
    getrandom::fill(&mut bytes).expect("the operating system provides random numbers");
    bytes
}

/// Base64url without padding.
pub fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32 without padding, as authenticator apps take it.
pub fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for byte in bytes {
        buffer = buffer << 8 | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(BASE32[(buffer >> bits & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(BASE32[(buffer << (5 - bits) & 31) as usize]));
    }
    out
}

/// Reads base32, ignoring case, spaces and padding.
pub fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for c in text.chars().filter(|c| !c.is_whitespace() && *c != '=') {
        let value = BASE32
            .iter()
            .position(|b| char::from(*b) == c.to_ascii_uppercase())?;
        buffer = buffer << 5 | u32::try_from(value).ok()?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from(buffer >> bits & 0xff).ok()?);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn sha256(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// HMAC-SHA1 (RFC 2104), the message authentication code of RFC 6238 that
/// authenticator apps use: a MAC keyed with the secret, never a plain hash
/// of it.
fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut mac =
        <Hmac<Sha1> as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// The six-digit TOTP code for time step `step`.
pub fn totp(secret: &[u8], step: u64) -> u32 {
    let mac = hmac_sha1(secret, &step.to_be_bytes());
    let offset = usize::from(mac[19] & 0x0f);
    let code = u32::from_be_bytes([
        mac[offset],
        mac[offset + 1],
        mac[offset + 2],
        mac[offset + 3],
    ]) & 0x7fff_ffff;
    code % 1_000_000
}

/// The current TOTP time step.
pub fn current_step() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        / TOTP_STEP
}

/// Compares in time that does not depend on where the inputs differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A login: the token (only its hash is kept) and the TOTP secret.
pub struct Login {
    token_hash: [u8; 32],
    totp: Vec<u8>,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    totp_secret: Option<String>,
}

fn read_secret(path: &Path) -> io::Result<String> {
    let text = fs::read_to_string(path)?;
    let text = text.trim();
    if text.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file is empty"));
    }
    Ok(text.to_owned())
}

/// Lets only the owner read `path`: it holds the TOTP secret.
#[cfg(unix)]
fn owner_only(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn owner_only(_path: &Path) -> io::Result<()> {
    Ok(())
}

impl Login {
    /// Takes the token and the TOTP secret from their files, if given, and
    /// otherwise from the state directory; makes what is missing, keeps it
    /// there and prints it once.
    pub fn setup(
        token_file: Option<&Path>,
        totp_file: Option<&Path>,
        state_dir: &Path,
    ) -> Result<Self, String> {
        let state_path = state_dir.join(STATE_FILE);
        let mut stored: Stored = match fs::read(&state_path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("cannot read {}: {e}", state_path.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Stored::default(),
            Err(e) => return Err(format!("cannot read {}: {e}", state_path.display())),
        };
        let mut generated = Vec::new();

        let token_hash = if let Some(path) = token_file {
            sha256(
                &read_secret(path)
                    .map_err(|e| format!("cannot read token file {}: {e}", path.display()))?,
            )
        } else if let Some(hash) = &stored.token_sha256 {
            let bytes: Vec<u8> = (0..hash.len())
                .step_by(2)
                .filter_map(|i| {
                    hash.get(i..i + 2)
                        .and_then(|h| u8::from_str_radix(h, 16).ok())
                })
                .collect();
            bytes
                .try_into()
                .map_err(|_| format!("{} holds no valid token hash", state_path.display()))?
        } else {
            let token = base64url(&random(32));
            let hash = sha256(&token);
            stored.token_sha256 = Some(hex(&hash));
            generated.push(format!("token:       {token}"));
            hash
        };

        let totp = if let Some(path) = totp_file {
            base32_decode(
                &read_secret(path)
                    .map_err(|e| format!("cannot read TOTP file {}: {e}", path.display()))?,
            )
            .ok_or_else(|| format!("{} holds no base32 TOTP secret", path.display()))?
        } else if let Some(secret) = &stored.totp_secret {
            base32_decode(secret)
                .ok_or_else(|| format!("{} holds no valid TOTP secret", state_path.display()))?
        } else {
            let secret = random(20);
            let text = base32(&secret);
            generated.push(format!("TOTP secret: {text}"));
            generated.push(format!(
                "TOTP URI:    otpauth://totp/Recupero:ui?secret={text}&issuer=Recupero"
            ));
            stored.totp_secret = Some(text);
            secret
        };

        if !generated.is_empty() {
            let mut json = serde_json::to_vec_pretty(&stored).expect("serialises");
            json.push(b'\n');
            recupero_config::write_atomic(&state_path, &json)
                .and_then(|()| owner_only(&state_path))
                .map_err(|e| format!("cannot write {}: {e}", state_path.display()))?;
            eprintln!("A login for the configuration UI was generated. It is shown only now:");
            for line in &generated {
                eprintln!("  {line}");
            }
            eprintln!(
                "Add the TOTP secret to an authenticator app. To start over, delete {STATE_FILE} in the state directory."
            );
        }
        Ok(Self { token_hash, totp })
    }

    #[cfg(test)]
    pub fn new(token: &str, totp: &[u8]) -> Self {
        Self {
            token_hash: sha256(token),
            totp: totp.to_vec(),
        }
    }

    /// The step of `code`, if the token is right and `code` is the code of
    /// the step before, at or after `now_step`.
    fn check(&self, token: &str, code: &str, now_step: u64) -> Option<u64> {
        let token_ok = same(&sha256(token), &self.token_hash);
        let code = code.trim();
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let code: u32 = code.parse().ok()?;
        let step =
            (now_step.saturating_sub(1)..=now_step + 1).find(|s| totp(&self.totp, *s) == code);
        step.filter(|_| token_ok)
    }
}

/// How the UI is entered.
pub enum Mode {
    /// Token and TOTP code.
    Totp(Login),
    /// No login at all: only with `--auth none`.
    Open,
}

struct Session {
    csrf: String,
    expires: Instant,
}

/// Why a login failed.
#[derive(Debug, PartialEq, Eq)]
pub enum LoginError {
    Wrong,
    /// Too many failures; try again after this long.
    Locked(Duration),
}

pub struct Auth {
    pub mode: Mode,
    pub secure_cookie: bool,
    sessions: Mutex<HashMap<String, Session>>,
    throttle: Mutex<Throttle>,
    /// Steps already used, so that a code works only once.
    last_step: Mutex<u64>,
    /// CSRF token of the UI without login.
    open_csrf: String,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Auth {
    pub fn new(mode: Mode, secure_cookie: bool) -> Self {
        Self {
            mode,
            secure_cookie,
            sessions: Mutex::new(HashMap::new()),
            throttle: Mutex::new(Throttle::new(Instant::now())),
            last_step: Mutex::new(0),
            open_csrf: base64url(&random(24)),
        }
    }

    /// Checks a login from `client`; on success starts a session and
    /// returns its id. Failures are throttled per client and for all
    /// clients together (see [`crate::throttle`]).
    pub fn login(
        &self,
        client: IpAddr,
        token: &str,
        code: &str,
        now_step: u64,
    ) -> Result<String, LoginError> {
        let Mode::Totp(login) = &self.mode else {
            return Ok(String::new());
        };
        let client = Client::new(client);
        {
            let mut throttle = lock(&self.throttle);
            let now = Instant::now();
            throttle.check(client, now).map_err(LoginError::Locked)?;
            let step = login.check(token, code, now_step);
            let mut last = lock(&self.last_step);
            match step {
                Some(step) if step > *last => {
                    *last = step;
                    throttle.success(client);
                }
                _ => {
                    throttle.failure(client, now);
                    return Err(LoginError::Wrong);
                }
            }
        }
        let id = base64url(&random(32));
        let mut sessions = lock(&self.sessions);
        let now = Instant::now();
        sessions.retain(|_, s| s.expires > now);
        if sessions.len() >= MAX_SESSIONS
            && let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, s)| s.expires)
                .map(|(k, _)| k.clone())
        {
            sessions.remove(&oldest);
        }
        sessions.insert(
            id.clone(),
            Session {
                csrf: base64url(&random(24)),
                expires: now + SESSION_LIFETIME,
            },
        );
        Ok(id)
    }

    pub fn logout(&self, session: Option<&str>) {
        if let Some(id) = session {
            lock(&self.sessions).remove(id);
        }
    }

    /// The CSRF token of the session, if the session is valid (or no login
    /// is needed).
    pub fn csrf(&self, session: Option<&str>) -> Option<String> {
        if matches!(self.mode, Mode::Open) {
            return Some(self.open_csrf.clone());
        }
        let sessions = lock(&self.sessions);
        let s = sessions.get(session?)?;
        (s.expires > Instant::now()).then(|| s.csrf.clone())
    }

    /// Whether `token` is the CSRF token of the session.
    pub fn csrf_ok(&self, session: Option<&str>, token: Option<&str>) -> bool {
        match (self.csrf(session), token) {
            (Some(expected), Some(given)) => same(expected.as_bytes(), given.as_bytes()),
            _ => false,
        }
    }

    /// The `Set-Cookie` value for a session; an empty id clears it.
    pub fn cookie(&self, id: &str) -> String {
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        let age = if id.is_empty() {
            0
        } else {
            SESSION_LIFETIME.as_secs()
        };
        format!("{COOKIE}={id}; Path=/; HttpOnly; SameSite=Strict; Max-Age={age}{secure}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published test vectors, kept as data in tests/fixtures.
    fn vectors() -> serde_json::Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/hmac-totp-vectors.json"
        );
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn totp_matches_rfc_6238() {
        let vectors = vectors();
        let secret = vectors["rfc6238"]["secret"].as_str().unwrap().as_bytes();
        for case in vectors["rfc6238"]["codes"].as_array().unwrap() {
            let time = case["time"].as_u64().unwrap();
            let code = u32::try_from(case["code"].as_u64().unwrap()).unwrap();
            assert_eq!(totp(secret, time / 30), code, "time {time}");
        }
    }

    #[test]
    fn hmac_matches_rfc_2202() {
        for case in vectors()["rfc2202"].as_array().unwrap() {
            let key = unhex(case["key_hex"].as_str().unwrap());
            let mac = hmac_sha1(&key, case["data"].as_str().unwrap().as_bytes());
            assert_eq!(hex(&mac), case["mac"].as_str().unwrap());
        }
    }

    #[test]
    fn encodings_round_trip() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_decode("mzxw 6ytb oi==").unwrap(), b"foobar");
        assert!(base32_decode("not base32!").is_none());
        assert_eq!(base64url(b"\xfb\xff"), "-_8");
        assert_eq!(base64url(b"foob"), "Zm9vYg");
    }

    #[test]
    fn a_login_needs_token_and_a_fresh_code() {
        let secret = &random(20);
        let auth = Auth::new(Mode::Totp(Login::new("tok", secret)), false);
        let step = 1000;
        let code = format!("{:06}", totp(secret, step));
        assert_eq!(
            auth.login(HOME, "wrong", &code, step),
            Err(LoginError::Wrong)
        );
        assert_eq!(
            auth.login(HOME, "tok", "000000x", step),
            Err(LoginError::Wrong)
        );
        let id = auth.login(HOME, "tok", &code, step).unwrap();
        let csrf = auth.csrf(Some(&id)).unwrap();
        assert!(auth.csrf_ok(Some(&id), Some(&csrf)));
        assert!(!auth.csrf_ok(Some(&id), Some("other")));
        assert!(!auth.csrf_ok(None, Some(&csrf)));
        // The same code does not work twice.
        assert_eq!(auth.login(HOME, "tok", &code, step), Err(LoginError::Wrong));
        auth.logout(Some(&id));
        assert!(auth.csrf(Some(&id)).is_none());
    }

    #[test]
    fn a_code_is_exactly_six_digits() {
        let secret = &random(20);
        let login = Login::new("tok", secret);
        // Six characters that parse as the right number, but not six digits.
        let step = (0..1000).find(|s| totp(secret, *s) < 100_000).unwrap();
        let code = totp(secret, step);
        assert_eq!(login.check("tok", &format!("{code:06}"), step), Some(step));
        assert_eq!(login.check("tok", &format!("+{code:05}"), step), None);
        assert_eq!(
            login.check("tok", &format!(" {code:06} "), step),
            Some(step)
        );
    }

    const HOME: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1));
    const ATTACKER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 7));

    #[test]
    fn too_many_failures_lock_the_login() {
        let secret = &random(20);
        let auth = Auth::new(Mode::Totp(Login::new("tok", secret)), false);
        for _ in 0..crate::throttle::FREE_FAILURES {
            assert_eq!(
                auth.login(ATTACKER, "tok", "000000", 1),
                Err(LoginError::Wrong)
            );
        }
        let code = format!("{:06}", totp(secret, 5));
        assert!(matches!(
            auth.login(ATTACKER, "tok", &code, 5),
            Err(LoginError::Locked(_))
        ));
        // The owner, elsewhere, still gets in.
        assert!(auth.login(HOME, "tok", &code, 5).is_ok());
    }

    #[test]
    fn generates_a_login_once_and_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = Login::setup(None, None, dir.path()).unwrap();
        let stored = fs::read_to_string(dir.path().join(STATE_FILE)).unwrap();
        assert!(stored.contains("token_sha256") && stored.contains("totp_secret"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(STATE_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "only the owner reads the secret");
        }
        let again = Login::setup(None, None, dir.path()).unwrap();
        assert_eq!(first.token_hash, again.token_hash);
        assert_eq!(first.totp, again.totp);

        let token = dir.path().join("token");
        fs::write(&token, "given-token\n").unwrap();
        let totp_file = dir.path().join("totp");
        fs::write(&totp_file, "MZXW6YTBOI\n").unwrap();
        let given = Login::setup(Some(&token), Some(&totp_file), dir.path()).unwrap();
        assert_eq!(given.token_hash, sha256("given-token"));
        assert_eq!(given.totp, b"foobar");
    }
}
