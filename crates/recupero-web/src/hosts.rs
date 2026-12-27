//! The hosts the UI answers to, against DNS rebinding: a page on a foreign
//! name that resolves to the UI's address sends that foreign name as
//! `Host`, so the UI refuses every `Host` that is not on the list.

use std::fmt;

/// One allowed `Host`: a name or IP address, with a port or without (then
/// any port, or none, matches).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    port: Option<u16>,
}

/// The `Host` values the UI answers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedHosts {
    entries: Vec<Entry>,
}

/// An entry of the list that is not a host.
#[derive(Debug, PartialEq, Eq)]
pub struct InvalidHost(pub String);

impl fmt::Display for InvalidHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "not a host for --allowed-hosts: {:?} (expected a name or IP address, optionally with :port)",
            self.0
        )
    }
}

impl AllowedHosts {
    /// The default: the loopback names with the port the UI listens on.
    pub fn loopback(port: u16) -> Self {
        Self {
            entries: ["localhost", "127.0.0.1", "[::1]"]
                .into_iter()
                .map(|name| Entry {
                    name: name.to_owned(),
                    port: Some(port),
                })
                .collect(),
        }
    }

    /// The list from the command line or the environment; empty: the
    /// default for `port`.
    pub fn parse<S: AsRef<str>>(values: &[S], port: u16) -> Result<Self, InvalidHost> {
        let entries = values
            .iter()
            .map(AsRef::as_ref)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| split(v).ok_or_else(|| InvalidHost(v.to_owned())))
            .collect::<Result<Vec<_>, _>>()?;
        if entries.is_empty() {
            Ok(Self::loopback(port))
        } else {
            Ok(Self { entries })
        }
    }

    /// Whether `host`, a `Host` header or the authority of an `Origin`, is
    /// on the list.
    pub fn allows(&self, host: &str) -> bool {
        let Some(host) = split(host) else {
            return false;
        };
        self.entries
            .iter()
            .any(|e| e.name == host.name && e.port.is_none_or(|p| host.port == Some(p)))
    }
}

/// Splits `name[:port]` or `[ipv6][:port]` and checks its characters; the
/// name in lower case.
fn split(value: &str) -> Option<Entry> {
    let (name, port) = if value.starts_with('[') {
        let end = value.find(']')?;
        let (name, rest) = value.split_at(end + 1);
        let inner = &name[1..end];
        if inner.is_empty()
            || !inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return None;
        }
        match rest {
            "" => (name, None),
            _ => (name, Some(rest.strip_prefix(':')?)),
        }
    } else {
        match value.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (value, None),
        }
    };
    let valid_name = !name.is_empty()
        && name.len() <= 255
        && (name.starts_with('[')
            || name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')));
    if !valid_name {
        return None;
    }
    let port = match port {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => Some(p.parse().ok()?),
        Some(_) => return None,
    };
    Some(Entry {
        name: name.to_ascii_lowercase(),
        port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_allows_loopback_with_the_port_only() {
        let hosts = AllowedHosts::parse::<&str>(&[], 8082).unwrap();
        for ok in [
            "localhost:8082",
            "LocalHost:8082",
            "127.0.0.1:8082",
            "[::1]:8082",
        ] {
            assert!(hosts.allows(ok), "{ok}");
        }
        for refused in [
            "localhost",
            "localhost:8083",
            "127.0.0.1",
            "[::1]",
            "evil.test:8082",
            "127.0.0.2:8082",
            "localhost.:8082",
            "",
            "localhost:8082:1",
            "user@localhost:8082",
            "localhost:+8082",
        ] {
            assert!(!hosts.allows(refused), "{refused}");
        }
    }

    #[test]
    fn entries_without_a_port_allow_any_port() {
        let hosts = AllowedHosts::parse(&["ui.example.test", " 192.0.2.5:8443 "], 8082).unwrap();
        assert!(hosts.allows("ui.example.test"));
        assert!(hosts.allows("UI.example.test:443"));
        assert!(hosts.allows("192.0.2.5:8443"));
        assert!(!hosts.allows("192.0.2.5"));
        assert!(
            !hosts.allows("localhost:8082"),
            "the list replaces the default"
        );
        assert!(!hosts.allows("ui.example.test.evil.test"));
    }

    #[test]
    fn invalid_entries_are_refused() {
        for bad in [
            "*",
            "http://ui",
            "ui/x",
            "ui:",
            "ui:99999",
            "[::1",
            "[]",
            "a b",
            "[::1]x",
        ] {
            assert_eq!(
                AllowedHosts::parse(&[bad], 8082),
                Err(InvalidHost(bad.to_owned())),
                "{bad}"
            );
        }
        assert_eq!(
            AllowedHosts::parse(&["", " "], 8082),
            Ok(AllowedHosts::loopback(8082))
        );
    }
}
