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
use std::path::{Path, PathBuf};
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
/// File in the state directory that keeps the last TOTP step used, so that
/// a code works only once, also across restarts.
pub const STEP_FILE: &str = "totp-step";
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

/// A login: the token (only its hash is kept), the TOTP secret and where
/// the last TOTP step used is kept.
pub struct Login {
    token_hash: [u8; 32],
    totp: Vec<u8>,
    /// `None` only in tests: the step is then kept in memory alone.
    step_path: Option<PathBuf>,
    /// The last step used when the login was set up.
    used_step: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    totp_secret: Option<String>,
}

/// Shortest login token the operator may supply, in characters.
const MIN_TOKEN_CHARS: usize = 16;

/// Shortest TOTP secret the operator may supply: 128 bits (RFC 4226).
const MIN_TOTP_BYTES: usize = 16;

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

/// Reads the last TOTP step used; none kept yet is step 0.
fn read_step(path: &Path) -> io::Result<u64> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "no step number")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

/// Replaces the file at `path` with `bytes` in one step: a reader sees the
/// old or the new content, never a part. Only the owner can read it, from
/// the moment it is created.
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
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
        owner_only(&tmp)?;
        file.write_all(bytes)?;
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
        let step_path = state_dir.join(STEP_FILE);
        let used_step = read_step(&step_path)
            .map_err(|e| format!("cannot read {}: {e}", step_path.display()))?;
        let mut stored: Stored = match fs::read(&state_path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("cannot read {}: {e}", state_path.display()))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Stored::default(),
            Err(e) => return Err(format!("cannot read {}: {e}", state_path.display())),
        };
        let mut generated = Vec::new();

        let token_hash = if let Some(path) = token_file {
            let token = read_secret(path)
                .map_err(|e| format!("cannot read token file {}: {e}", path.display()))?;
            if token.chars().count() < MIN_TOKEN_CHARS {
                return Err(format!(
                    "the token in {} is too short: at least {MIN_TOKEN_CHARS} characters are needed",
                    path.display()
                ));
            }
            sha256(&token)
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
            let secret = base32_decode(
                &read_secret(path)
                    .map_err(|e| format!("cannot read TOTP file {}: {e}", path.display()))?,
            )
            .ok_or_else(|| format!("{} holds no base32 TOTP secret", path.display()))?;
            if secret.len() < MIN_TOTP_BYTES {
                return Err(format!(
                    "the TOTP secret in {} is too short: at least {MIN_TOTP_BYTES} bytes \
                     (26 base32 characters) are needed",
                    path.display()
                ));
            }
            secret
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
        Ok(Self {
            token_hash,
            totp,
            step_path: Some(step_path),
            used_step,
        })
    }

    #[cfg(test)]
    pub fn new(token: &str, totp: &[u8]) -> Self {
        Self {
            token_hash: sha256(token),
            totp: totp.to_vec(),
            step_path: None,
            used_step: 0,
        }
    }

    /// Keeps `step` as the last step used, so that its code is refused
    /// after a restart too.
    fn save_step(&self, step: u64) -> io::Result<()> {
        match &self.step_path {
            Some(path) => write_private(path, format!("{step}\n").as_bytes()),
            None => Ok(()),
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
    /// The code was right, but its step could not be kept: the login is
    /// refused, as the code would otherwise work again after a restart.
    Unsaved,
}

/// When the session cookie is marked `Secure`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SecureCookie {
    /// When the request came over HTTPS: as a trusted proxy says with
    /// `X-Forwarded-Proto` (the UI itself serves plain HTTP only).
    #[default]
    Auto,
    Always,
    Never,
}

impl std::str::FromStr for SecureCookie {
    type Err = String;

    /// `auto`, or a yes or no as `true`/`false`, `yes`/`no`, `on`/`off`,
    /// `1`/`0` (any case). Empty, as an empty environment variable, is
    /// `auto` too.
    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Ok(Self::Auto),
            "true" | "t" | "yes" | "y" | "on" | "1" => Ok(Self::Always),
            "false" | "f" | "no" | "n" | "off" | "0" => Ok(Self::Never),
            _ => Err(format!("expected auto, true or false, not {s:?}")),
        }
    }
}

impl SecureCookie {
    /// Whether the cookie of a request that came over HTTPS (`https`) or
    /// not is marked `Secure`.
    pub fn applies(self, https: bool) -> bool {
        match self {
            Self::Auto => https,
            Self::Always => true,
            Self::Never => false,
        }
    }
}

pub struct Auth {
    pub mode: Mode,
    pub secure_cookie: SecureCookie,
    sessions: Mutex<HashMap<String, Session>>,
    throttle: Mutex<Throttle>,
    /// The last step used, so that a code works only once. Kept in
    /// [`STEP_FILE`] as well.
    last_step: Mutex<u64>,
    /// CSRF token of the UI without login.
    open_csrf: String,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Auth {
    pub fn new(mode: Mode, secure_cookie: SecureCookie) -> Self {
        let used_step = match &mode {
            Mode::Totp(login) => login.used_step,
            Mode::Open => 0,
        };
        Self {
            mode,
            secure_cookie,
            sessions: Mutex::new(HashMap::new()),
            throttle: Mutex::new(Throttle::new(Instant::now())),
            last_step: Mutex::new(used_step),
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
                    // Used up even if it cannot be kept: fail closed.
                    *last = step;
                    // A fault of the server, not of the client: it neither
                    // counts as a failure nor clears the earlier ones.
                    login.save_step(step).map_err(|_| LoginError::Unsaved)?;
                    throttle.success(client);
                }
                _ => {
                    throttle.failure(client, now);
                    return Err(LoginError::Wrong);
                }
            }
        }
        Ok(self.start_session(Instant::now()))
    }

    /// A new session from `now`; returns its id. The oldest goes if there
    /// are [`MAX_SESSIONS`] already.
    fn start_session(&self, now: Instant) -> String {
        let id = base64url(&random(32));
        let mut sessions = lock(&self.sessions);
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
        id
    }

    pub fn logout(&self, session: Option<&str>) {
        if let Some(id) = session {
            lock(&self.sessions).remove(id);
        }
    }

    /// The CSRF token of the session, if the session is valid (or no login
    /// is needed).
    pub fn csrf(&self, session: Option<&str>) -> Option<String> {
        self.csrf_at(session, Instant::now())
    }

    /// [`Auth::csrf`] as it answers at `now`.
    fn csrf_at(&self, session: Option<&str>, now: Instant) -> Option<String> {
        if matches!(self.mode, Mode::Open) {
            return Some(self.open_csrf.clone());
        }
        let sessions = lock(&self.sessions);
        let s = sessions.get(session?)?;
        (s.expires > now).then(|| s.csrf.clone())
    }

    /// Whether `token` is the CSRF token of the session.
    pub fn csrf_ok(&self, session: Option<&str>, token: Option<&str>) -> bool {
        match (self.csrf(session), token) {
            (Some(expected), Some(given)) => same(expected.as_bytes(), given.as_bytes()),
            _ => false,
        }
    }

    /// The `Set-Cookie` value for a session; an empty id clears it. `https`:
    /// whether the request came over HTTPS (see [`SecureCookie`]).
    pub fn cookie(&self, id: &str, https: bool) -> String {
        let secure = if self.secure_cookie.applies(https) {
            "; Secure"
        } else {
            ""
        };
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
    fn the_secure_cookie_setting_reads_auto_and_yes_or_no() {
        for (text, expected) in [
            ("auto", SecureCookie::Auto),
            ("", SecureCookie::Auto),
            ("AUTO", SecureCookie::Auto),
            ("true", SecureCookie::Always),
            ("1", SecureCookie::Always),
            ("Yes", SecureCookie::Always),
            ("on", SecureCookie::Always),
            ("false", SecureCookie::Never),
            ("0", SecureCookie::Never),
            ("no", SecureCookie::Never),
            ("off", SecureCookie::Never),
        ] {
            assert_eq!(text.parse::<SecureCookie>(), Ok(expected), "{text}");
        }
        for bad in ["maybe", "https"] {
            assert!(bad.parse::<SecureCookie>().is_err(), "{bad}");
        }
        assert_eq!(SecureCookie::default(), SecureCookie::Auto);
    }

    #[test]
    fn the_cookie_is_secure_over_https_unless_overridden() {
        let secure = |setting, https| {
            Auth::new(Mode::Open, setting)
                .cookie("id", https)
                .ends_with("; Secure")
        };
        assert!(secure(SecureCookie::Auto, true));
        assert!(!secure(SecureCookie::Auto, false));
        assert!(secure(SecureCookie::Always, true));
        assert!(secure(SecureCookie::Always, false));
        assert!(!secure(SecureCookie::Never, true));
        assert!(!secure(SecureCookie::Never, false));
        // Clearing the cookie follows the same rule.
        let cleared = Auth::new(Mode::Open, SecureCookie::Auto).cookie("", true);
        assert!(cleared.contains("Max-Age=0") && cleared.ends_with("; Secure"));
    }

    #[test]
    fn a_login_needs_token_and_a_fresh_code() {
        let secret = &random(20);
        let auth = Auth::new(Mode::Totp(Login::new("tok", secret)), SecureCookie::Never);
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
        let auth = Auth::new(Mode::Totp(Login::new("tok", secret)), SecureCookie::Never);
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
    fn a_used_code_stays_used_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        fs::write(&token, "token-of-16-char\n").unwrap();
        let totp_file = dir.path().join("totp");
        let secret = &random(20);
        fs::write(&totp_file, base32(secret)).unwrap();
        let start = || {
            Auth::new(
                Mode::Totp(Login::setup(Some(&token), Some(&totp_file), dir.path()).unwrap()),
                SecureCookie::Never,
            )
        };
        let step = 1000;
        let code = |s| format!("{:06}", totp(secret, s));

        let auth = start();
        assert!(
            auth.login(HOME, "token-of-16-char", &code(step), step)
                .is_ok()
        );
        let kept = fs::read_to_string(dir.path().join(STEP_FILE)).unwrap();
        assert_eq!(kept.trim(), "1000");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(STEP_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        drop(auth);

        // After a restart, the same code and the one before are refused,
        // also while they are still in the window.
        let auth = start();
        assert_eq!(
            auth.login(HOME, "token-of-16-char", &code(step), step),
            Err(LoginError::Wrong)
        );
        assert_eq!(
            auth.login(HOME, "token-of-16-char", &code(step - 1), step),
            Err(LoginError::Wrong)
        );
        // The next code works.
        assert!(
            auth.login(HOME, "token-of-16-char", &code(step + 1), step)
                .is_ok()
        );
        drop(auth);
        assert_eq!(
            start().login(HOME, "token-of-16-char", &code(step + 1), step + 1),
            Err(LoginError::Wrong)
        );

        // Replaying the used code after a restart counts as a failure of
        // that client: it is locked out, the owner elsewhere is not.
        let auth = start();
        for _ in 0..crate::throttle::FREE_FAILURES {
            assert_eq!(
                auth.login(ATTACKER, "token-of-16-char", &code(step + 1), step + 1),
                Err(LoginError::Wrong)
            );
        }
        assert!(matches!(
            auth.login(ATTACKER, "token-of-16-char", &code(step + 2), step + 1),
            Err(LoginError::Locked(_))
        ));
        assert!(
            auth.login(HOME, "token-of-16-char", &code(step + 2), step + 1)
                .is_ok()
        );
    }

    /// An `Auth` with a login, so that sessions count.
    fn with_login() -> Auth {
        Auth::new(
            Mode::Totp(Login::new("tok", &random(20))),
            SecureCookie::Never,
        )
    }

    #[test]
    fn a_session_ends_after_its_lifetime() {
        let auth = with_login();
        let start = Instant::now();
        let id = auth.start_session(start);
        let end = start + SESSION_LIFETIME;

        let before = auth.csrf_at(
            Some(&id),
            start
                + SESSION_LIFETIME
                    .checked_sub(Duration::from_secs(1))
                    .unwrap(),
        );
        let after = auth.csrf_at(Some(&id), end);

        assert!(before.is_some());
        assert_eq!(after, None);
    }

    #[test]
    fn the_oldest_session_goes_when_there_are_too_many() {
        let auth = with_login();
        let start = Instant::now();
        let ids: Vec<String> = (0..=MAX_SESSIONS as u64)
            .map(|n| auth.start_session(start + Duration::from_secs(n)))
            .collect();
        let now = start + Duration::from_secs(60);

        let valid: Vec<bool> = ids
            .iter()
            .map(|id| auth.csrf_at(Some(id), now).is_some())
            .collect();

        assert_eq!(valid.iter().position(|v| !v), Some(0));
        assert_eq!(valid.iter().filter(|v| **v).count(), MAX_SESSIONS);
    }

    #[test]
    fn expired_sessions_make_room_for_new_ones() {
        let auth = with_login();
        let start = Instant::now();
        auth.start_session(start);

        auth.start_session(start + SESSION_LIFETIME);

        assert_eq!(lock(&auth.sessions).len(), 1);
    }

    #[test]
    fn a_step_that_cannot_be_saved_refuses_the_login() {
        let dir = tempfile::tempdir().unwrap();
        let secret = &random(20);
        let mut login = Login::new("tok", secret);
        // A directory in place of the file: the rename onto it fails.
        let step_path = dir.path().join(STEP_FILE);
        fs::create_dir(&step_path).unwrap();
        fs::write(step_path.join("blocker"), "").unwrap();
        login.step_path = Some(step_path);
        let auth = Auth::new(Mode::Totp(login), SecureCookie::Never);
        let step = 1000;
        let code = format!("{:06}", totp(secret, step));
        assert_eq!(
            auth.login(HOME, "tok", &code, step),
            Err(LoginError::Unsaved)
        );
        // The code is used up all the same.
        assert_eq!(auth.login(HOME, "tok", &code, step), Err(LoginError::Wrong));
        assert!(auth.sessions.lock().unwrap().is_empty());
    }

    #[test]
    fn an_unreadable_step_file_stops_the_start() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(STEP_FILE), "not a number\n").unwrap();
        assert!(Login::setup(None, None, dir.path()).is_err());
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
        fs::write(&token, "given-token-0016\n").unwrap();
        let totp_file = dir.path().join("totp");
        fs::write(&totp_file, base32(b"0123456789abcdef")).unwrap();
        let given = Login::setup(Some(&token), Some(&totp_file), dir.path()).unwrap();
        assert_eq!(given.token_hash, sha256("given-token-0016"));
        assert_eq!(given.totp, b"0123456789abcdef");
    }

    #[test]
    fn a_supplied_secret_below_the_minimum_stops_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        let totp = dir.path().join("totp");
        let setup = |token_text: &str, secret: &[u8]| {
            fs::write(&token, token_text).unwrap();
            fs::write(&totp, base32(secret)).unwrap();
            Login::setup(Some(&token), Some(&totp), dir.path()).map(|_| ())
        };

        let error = setup("fifteen-chars-x\n", &[7; 16]).unwrap_err();
        assert!(error.contains("at least 16 characters"), "{error}");
        assert!(!error.contains("fifteen"), "{error}");
        let error = setup("sixteen-chars-xx\n", &[7; 15]).unwrap_err();
        assert!(error.contains("at least 16 bytes"), "{error}");
        assert_eq!(setup("sixteen-chars-xx\n", &[7; 16]), Ok(()));
    }
}
