//! Why a request failed.

use std::fmt;

impl Error {
    /// Whether a conditional request failed because someone else changed
    /// the object (HTTP 412).
    #[must_use]
    pub fn is_precondition_failed(&self) -> bool {
        matches!(self, Error::Status { status: 412, .. })
    }

    /// Whether the server could not be reached or the connection broke, so
    /// that the next request will most likely fare no better.
    #[must_use]
    pub fn is_transport(&self) -> bool {
        matches!(self, Error::Transport(_) | Error::Tls(_))
    }

    /// Whether the server failed on its side (HTTP 5xx). A `CalDAV` server
    /// does so on a report when it cannot process one of the objects it
    /// covers, so asking in another way may still work.
    #[must_use]
    pub fn is_server_error(&self) -> bool {
        matches!(
            self,
            Error::Status {
                status: 500..=599,
                ..
            }
        )
    }
}
/// What went wrong talking to a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The configured URL or a URL from the server is not usable.
    Url(String),
    /// No connection, timeout and the like.
    Transport(String),
    /// The TLS handshake failed, for example because the server's
    /// certificate is not trusted.
    Tls(String),
    /// A redirect that is not followed: to another scheme, host or port,
    /// or one too many.
    Redirect(String),
    /// The server answered with an unexpected HTTP status.
    Status {
        method: String,
        path: String,
        status: u16,
    },
    /// The server's answer does not make sense.
    Protocol(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Url(m) => write!(f, "invalid URL: {m}"),
            Error::Transport(m) => write!(f, "connection failed: {m}"),
            Error::Tls(m) => write!(f, "TLS failed: {m}"),
            Error::Redirect(m) => write!(f, "redirect not followed: {m}"),
            Error::Status {
                method,
                path,
                status: 401,
            } => write!(
                f,
                "{method} {path}: authentication failed (HTTP 401), check username and password"
            ),
            Error::Status {
                method,
                path,
                status,
            } => write!(f, "{method} {path}: HTTP {status}"),
            Error::Protocol(m) => write!(f, "unexpected answer: {m}"),
        }
    }
}

impl std::error::Error for Error {}

/// A failed request, with TLS problems told apart from the rest.
pub(super) fn transport(error: &ureq::Error) -> Error {
    let tls = match error {
        ureq::Error::Tls(_) | ureq::Error::Pem(_) | ureq::Error::Rustls(_) => true,
        ureq::Error::Io(e) => e
            .get_ref()
            .is_some_and(|inner| inner.downcast_ref::<rustls::Error>().is_some()),
        _ => false,
    };
    if tls {
        Error::Tls(error.to_string())
    } else {
        Error::Transport(error.to_string())
    }
}
