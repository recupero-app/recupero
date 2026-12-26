//! Keeps what identifies the user out of the log, `status.json` and
//! notifications. The worker fills a table from what it knows: the user
//! names, passwords and hosts of the accounts, the paths of the calendars
//! and task lists, the ntfy server, topic and token. Every log line and
//! every error that is reported passes through [`text`], which puts a
//! placeholder in place of each of them:
//!
//! - passwords and tokens: `<secret>`, wherever they appear
//! - the path of a configured calendar or task list: `<calendar:id>` or
//!   `<tasks:id>` with its id from `instance.json`
//! - a calendar object below it, or any `.ics` file: a short hash of its
//!   path and the first characters of its name, as in
//!   `object 3f9a1c2e ("recu…")`
//! - a path segment that is a user name: `<user>`
//! - the host of an account or of the ntfy server: `<host:id>`
//! - the ntfy topic: `<topic>`
//!
//! Paths are recognised as words that start with `/` or hold `://`; only
//! whole path segments and whole words are replaced, so a short user name
//! does not cut up the rest of a message.

use std::path::Path;
use std::sync::RwLock;

use recupero_config::{Account, Instance, Status, content_hash};

use crate::api::percent_decode;

/// Shortest password or token that is replaced wherever it appears. A
/// shorter one would cut up ordinary words.
const MIN_SECRET_LEN: usize = 4;

static TABLE: RwLock<Redactor> = RwLock::new(Redactor::new());

/// Writes a line to the log, with everything the table knows replaced.
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("{}", $crate::redact::text(&format!($($arg)*)))
    };
}
pub(crate) use log;

/// `s` with everything the table knows replaced.
pub(crate) fn text(s: &str) -> String {
    match TABLE.read() {
        Ok(table) => table.text(s),
        Err(poisoned) => poisoned.into_inner().text(s),
    }
}

/// Replaces the table, for a newly loaded configuration.
pub(crate) fn set(redactor: Redactor) {
    match TABLE.write() {
        Ok(mut table) => *table = redactor,
        Err(poisoned) => *poisoned.into_inner() = redactor,
    }
}

/// Adds a collection found on the server, such as a discovered task list.
pub(crate) fn add_collection(path: &str, label: &str) {
    match TABLE.write() {
        Ok(mut table) => table.add_collection(path, label),
        Err(poisoned) => poisoned.into_inner().add_collection(path, label),
    }
}

/// `status` with every error message passed through [`text`].
pub(crate) fn status(status: Status) -> Status {
    match TABLE.read() {
        Ok(table) => table.status(status),
        Err(poisoned) => poisoned.into_inner().status(status),
    }
}

/// Names a calendar object without its path or UID, which may hold a user
/// name or an e-mail address: the first 8 hex digits of the SHA-256 of its
/// path, stable across reads, plus the first 4 characters of its file name
/// as a hint for finding it, for example `object 3f9a1c2e ("recu…")`.
pub(crate) fn object_label(href: &str) -> String {
    let hash = content_hash(href.as_bytes());
    let hash = hash.strip_prefix("sha256:").unwrap_or(&hash);
    let name = href
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    let hint: String = name.chars().take(4).collect();
    let more = if name.chars().count() > 4 { "…" } else { "" };
    format!("object {} (\"{hint}{more}\")", &hash[..8])
}

/// What to replace, and by what.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Redactor {
    /// Passwords and tokens, replaced wherever they appear.
    secrets: Vec<String>,
    /// Hosts and the like with their placeholder, replaced as whole words.
    words: Vec<(String, String)>,
    /// User names, replaced as whole path segments.
    users: Vec<String>,
    /// Collection paths, percent-decoded, ending with `/`, with their
    /// placeholder.
    collections: Vec<(String, String)>,
}

impl Redactor {
    pub(crate) const fn new() -> Self {
        Self {
            secrets: Vec::new(),
            words: Vec::new(),
            users: Vec::new(),
            collections: Vec::new(),
        }
    }

    /// Everything `instance` names that identifies the user, with the
    /// passwords and tokens read from `secrets_dir` (those that cannot be
    /// read are left out).
    pub(crate) fn from_instance(instance: &Instance, secrets_dir: &Path) -> Self {
        let mut redactor = Self::new();
        for account in &instance.accounts {
            let Account::Caldav {
                id,
                url,
                username,
                password,
            } = account;
            redactor.add_user(username);
            redactor.add_host(url, &format!("<host:{id}>"));
            if let Ok(secret) = password.resolve(secrets_dir) {
                redactor.add_secret(&secret);
            }
        }
        for calendar in &instance.calendars {
            redactor.add_collection(&calendar.collection, &format!("<calendar:{}>", calendar.id));
        }
        for source in &instance.task_sources {
            if let Some(path) = &source.collection {
                redactor.add_collection(path, &format!("<tasks:{}>", source.id));
            }
        }
        if let Some(ntfy) = &instance.notifications.ntfy {
            redactor.add_host(&ntfy.url, "<host:ntfy>");
            redactor.add_word(&ntfy.topic, "<topic>");
            if let Some(token) = ntfy
                .token
                .as_ref()
                .and_then(|t| t.resolve(secrets_dir).ok())
            {
                redactor.add_secret(&token);
            }
        }
        redactor
    }

    fn add_secret(&mut self, secret: &str) {
        if secret.chars().count() >= MIN_SECRET_LEN && !self.secrets.iter().any(|s| s == secret) {
            self.secrets.push(secret.to_owned());
            // Longest first, so that one secret inside another is not
            // left half replaced.
            self.secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        }
    }

    fn add_word(&mut self, word: &str, label: &str) {
        if !word.is_empty() && !self.words.iter().any(|(w, _)| w.eq_ignore_ascii_case(word)) {
            self.words.push((word.to_owned(), label.to_owned()));
            self.words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
        }
    }

    fn add_user(&mut self, username: &str) {
        if username.is_empty() {
            return;
        }
        if !self.users.iter().any(|u| u.eq_ignore_ascii_case(username)) {
            self.users.push(username.to_owned());
        }
        // An e-mail address as user name also turns up outside paths.
        if username.contains(['@', '.']) {
            self.add_word(username, "<user>");
        }
    }

    /// Adds the host of `url`, with and without its port.
    fn add_host(&mut self, url: &str, label: &str) {
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let authority = authority.rsplit('@').next().unwrap_or_default();
        self.add_word(authority, label);
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or_default(),
            None => authority.split(':').next().unwrap_or_default(),
        };
        self.add_word(host, label);
    }

    fn add_collection(&mut self, path: &str, label: &str) {
        let path = decoded(path.trim());
        if path.trim_matches('/').is_empty() {
            return;
        }
        let path = format!("{}/", path.trim_end_matches('/'));
        if !self.collections.iter().any(|(p, _)| p == &path) {
            self.collections.push((path, label.to_owned()));
            self.collections
                .sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        }
    }

    /// `status` with every error message masked.
    fn status(&self, mut status: Status) -> Status {
        let clean = |message: &mut Option<String>| {
            if let Some(m) = message {
                *m = self.text(m);
            }
        };
        if let Some(error) = &mut status.config.last_error {
            error.message = self.text(&error.message);
        }
        if let Some(sync) = &mut status.sync {
            clean(&mut sync.error);
            for source in &mut sync.sources {
                clean(&mut source.error);
            }
        }
        if let Some(plan) = &mut status.plan {
            clean(&mut plan.error);
            for calendar in &mut plan.calendars {
                clean(&mut calendar.error);
            }
            if let Some(write) = &mut plan.writes {
                clean(&mut write.error);
            }
        }
        status
    }

    /// `s` with everything in the table replaced.
    pub(crate) fn text(&self, s: &str) -> String {
        let mut s = s.to_owned();
        for secret in &self.secrets {
            s = s.replace(secret.as_str(), "<secret>");
        }
        let mut out = String::with_capacity(s.len());
        let mut word = String::new();
        for c in s.chars() {
            if c.is_whitespace() {
                out.push_str(&self.token(&word));
                word.clear();
                out.push(c);
            } else {
                word.push(c);
            }
        }
        out.push_str(&self.token(&word));
        for (needle, label) in &self.words {
            out = replace_word(&out, needle, label);
        }
        out
    }

    /// One word of a message: a path or URL is masked, anything else is
    /// left as it is.
    fn token(&self, word: &str) -> String {
        let start = word
            .find(|c: char| !matches!(c, '"' | '\'' | '(' | '[' | '<' | '`'))
            .unwrap_or(word.len());
        let end = word
            .rfind(|c: char| {
                !matches!(
                    c,
                    '"' | '\'' | ')' | ']' | '>' | '`' | ',' | ';' | ':' | '.'
                )
            })
            .map_or(start, |i| {
                i + word[i..].chars().next().map_or(1, char::len_utf8)
            });
        if start >= end {
            return word.to_owned();
        }
        let core = &word[start..end];
        let masked = if let Some((scheme, rest)) = core.split_once("://") {
            let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
            let host = self
                .words
                .iter()
                .find(|(w, _)| w.eq_ignore_ascii_case(authority))
                .map_or_else(|| format!("{scheme}://{authority}"), |(_, l)| l.clone());
            if path.is_empty() {
                host
            } else {
                format!("{host}{}", self.path(path))
            }
        } else if core.starts_with('/') {
            self.path(core)
        } else {
            return word.to_owned();
        };
        format!("{}{masked}{}", &word[..start], &word[end..])
    }

    /// A path on a server, masked.
    fn path(&self, path: &str) -> String {
        let plain = decoded(path);
        for (prefix, label) in &self.collections {
            if plain.starts_with(prefix.as_str()) || format!("{plain}/") == *prefix {
                let rest = plain.get(prefix.len()..).unwrap_or_default();
                return if rest.is_empty() {
                    label.clone()
                } else {
                    format!("{label} {}", object_label(path))
                };
            }
        }
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let is_object = Path::new(name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("ics") || e.eq_ignore_ascii_case("vcf"));
        let segments = |p: &str| -> String {
            p.split('/')
                .map(|segment| {
                    let plain = decoded(segment);
                    if self.users.iter().any(|u| u.eq_ignore_ascii_case(&plain)) {
                        "<user>"
                    } else {
                        segment
                    }
                })
                .collect::<Vec<_>>()
                .join("/")
        };
        if is_object {
            format!("{}/ {}", segments(dir), object_label(path))
        } else {
            segments(path)
        }
    }
}

/// `s` percent-decoded, or as it is if it is not valid.
fn decoded(s: &str) -> String {
    percent_decode(s).unwrap_or_else(|| s.to_owned())
}

/// `haystack` with every occurrence of `needle` (ignoring ASCII case) that
/// is a whole word replaced by `label`. Letters, digits, `.`, `-` and `_`
/// count as part of a word, so a host is not found inside a longer one.
fn replace_word(haystack: &str, needle: &str, label: &str) -> String {
    let in_word = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '_');
    let lower = haystack.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle_lower) {
        let at = from + found;
        let end = at + needle_lower.len();
        let before = haystack[..at].chars().next_back();
        let after = haystack[end..].chars().next();
        // A trailing dot ends a sentence rather than a host name.
        let after_ends_word = after.is_none_or(|c| !in_word(c))
            || (after == Some('.')
                && haystack[end + 1..]
                    .chars()
                    .next()
                    .is_none_or(|c| !in_word(c)));
        if before.is_none_or(|c| !in_word(c)) && after_ends_word {
            out.push_str(&haystack[from..at]);
            out.push_str(label);
        } else {
            out.push_str(&haystack[from..end]);
        }
        from = end;
    }
    out.push_str(&haystack[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor() -> Redactor {
        let mut r = Redactor::new();
        r.add_user("alex");
        r.add_user("kim@example.test");
        r.add_secret("zq7-test-secret");
        r.add_secret("abc");
        r.add_host("https://nas.home.arpa:8443/dav.php/", "<host:home>");
        r.add_host("https://ntfy.other.test", "<host:ntfy>");
        r.add_word("my-secret-topic", "<topic>");
        r.add_collection("/dav.php/calendars/alex/work/", "<calendar:work>");
        r.add_collection("/dav.php/calendars/alex/tasks", "<tasks:privat>");
        r
    }

    #[test]
    fn a_user_name_in_a_path_becomes_a_placeholder() {
        let r = redactor();
        assert_eq!(
            r.text("PROPFIND /dav.php/calendars/alex/: HTTP 404"),
            "PROPFIND /dav.php/calendars/<user>/: HTTP 404"
        );
        assert_eq!(
            r.text("no calendar-home-set for /dav.php/principals/ALEX"),
            "no calendar-home-set for /dav.php/principals/<user>"
        );
        assert_eq!(
            r.text("PROPFIND /remote.php/dav/calendars/kim%40example.test/x/: HTTP 403"),
            "PROPFIND /remote.php/dav/calendars/<user>/x/: HTTP 403"
        );
    }

    #[test]
    fn a_short_user_name_cuts_up_nothing_else() {
        let r = redactor();
        assert_eq!(
            r.text("alex wrote /dav.php/alexander/"),
            "alex wrote /dav.php/alexander/"
        );
    }

    #[test]
    fn known_collections_are_named_by_their_id() {
        let r = redactor();
        assert_eq!(
            r.text("PROPFIND /dav.php/calendars/alex/work/: HTTP 404"),
            "PROPFIND <calendar:work>: HTTP 404"
        );
        assert_eq!(
            r.text("REPORT /dav.php/calendars/alex/tasks/: HTTP 500"),
            "REPORT <tasks:privat>: HTTP 500"
        );
        assert_eq!(
            r.text("unexpected answer: /dav.php/calendars/alex/work is not a calendar collection"),
            "unexpected answer: <calendar:work> is not a calendar collection"
        );
    }

    #[test]
    fn objects_are_named_by_hash() {
        let r = redactor();
        let href = "/dav.php/calendars/alex/work/recupero-1234.ics";
        assert_eq!(
            r.text(&format!("PUT {href}: HTTP 412")),
            format!("PUT <calendar:work> {}: HTTP 412", object_label(href))
        );
        let other = "/dav.php/calendars/alex/elsewhere/a-uid.ics";
        let masked = r.text(&format!("GET {other}: HTTP 500"));
        assert_eq!(
            masked,
            format!(
                "GET /dav.php/calendars/<user>/elsewhere/ {}: HTTP 500",
                object_label(other)
            )
        );
        assert!(!masked.contains("a-uid.ics"), "{masked}");
    }

    #[test]
    fn hosts_and_urls_are_named_by_account() {
        let r = redactor();
        assert_eq!(
            r.text("connection failed: https://nas.home.arpa:8443/dav.php/calendars/alex/ refused"),
            "connection failed: <host:home>/dav.php/calendars/<user>/ refused"
        );
        assert_eq!(
            r.text("dns failed for nas.home.arpa."),
            "dns failed for <host:home>."
        );
        assert_eq!(
            r.text("nas.home.arpa.example stays"),
            "nas.home.arpa.example stays"
        );
        assert_eq!(
            r.text("ntfy: https://ntfy.other.test/my-secret-topic: HTTP 429"),
            "ntfy: <host:ntfy>/<topic>: HTTP 429"
        );
        assert_eq!(r.text("topic my-secret-topic"), "topic <topic>");
    }

    #[test]
    fn secrets_go_wherever_they_appear_but_short_ones_are_left() {
        let r = redactor();
        assert_eq!(r.text("x=zq7-test-secret;y"), "x=<secret>;y");
        assert_eq!(r.text("abc stays"), "abc stays");
    }

    #[test]
    fn e_mail_user_names_go_outside_paths_too() {
        let r = redactor();
        assert_eq!(
            r.text("login of kim@example.test failed"),
            "login of <user> failed"
        );
    }

    #[test]
    fn text_without_anything_known_stays() {
        let r = redactor();
        for s in [
            "",
            "task source \"privat\": 3 to-dos (1 open) in 1 list(s)",
            "such as /dav.php/calendars/<user>/<calendar>/",
            "  spaced\tout  ",
        ] {
            assert_eq!(r.text(s), s);
        }
    }

    #[test]
    fn the_status_reports_errors_masked() {
        let mut table = redactor();
        table.add_collection("/dav.php/calendars/alex/found/", "<tasks:auto>");
        let error = "PROPFIND /dav.php/calendars/alex/found/: HTTP 404";
        let status: Status = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "updated_at": "2027-01-04T08:00:00Z",
            "worker": { "version": "0", "started_at": "2027-01-04T08:00:00Z" },
            "config": {
                "state": "invalid",
                "active_hash": null,
                "loaded_at": null,
                "last_error": {
                    "at": "2027-01-04T08:00:00Z",
                    "hash": null,
                    "message": "account \"home\": https://nas.home.arpa:8443/ refused",
                    "path": null
                }
            },
            "sync": {
                "last_sync_at": "2027-01-04T08:00:00Z",
                "last_success_at": null,
                "task_count": 0,
                "open_task_count": 0,
                "error": error,
                "sources": [{
                    "id": "auto",
                    "list_count": 1,
                    "task_count": 0,
                    "open_task_count": 0,
                    "skipped_count": 0,
                    "last_success_at": null,
                    "error": error
                }]
            }
        }))
        .unwrap();
        let status = table.status(status);
        assert_eq!(
            status.config.last_error.unwrap().message,
            "account \"home\": <host:home>/ refused"
        );
        let sync = status.sync.unwrap();
        assert_eq!(
            sync.error.as_deref(),
            Some("PROPFIND <tasks:auto>: HTTP 404")
        );
        assert_eq!(
            sync.sources[0].error.as_deref(),
            Some("PROPFIND <tasks:auto>: HTTP 404")
        );
    }

    #[test]
    fn a_table_is_built_from_the_configuration() {
        let dir = std::env::temp_dir().join(format!("recupero-redact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pw"), "s3cret-pass\n").unwrap();
        let instance: Instance = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "timezone": "Europe/Berlin",
            "accounts": [{
                "type": "caldav",
                "id": "home",
                "url": "https://dav.example.test/dav.php/",
                "username": "alex",
                "password": { "secret_file": "pw" }
            }],
            "task_sources": [{ "id": "privat", "account": "home", "collection": "/dav.php/calendars/alex/tasks/" }],
            "calendars": []
        }))
        .unwrap();
        let r = Redactor::from_instance(&instance, &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            r.text("https://dav.example.test/dav.php/calendars/alex/tasks/ said s3cret-pass"),
            "<host:home><tasks:privat> said <secret>"
        );
        assert_eq!(
            r.text("PROPFIND /dav.php/principals/alex/: HTTP 401"),
            "PROPFIND /dav.php/principals/<user>/: HTTP 401"
        );
    }
}
