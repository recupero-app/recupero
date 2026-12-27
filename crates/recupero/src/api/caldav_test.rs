//! The connection test of a `CalDAV` account.

use recupero_caldav::{Client, Error};
use recupero_config::Account;
use recupero_config::api::{
    ApiError, CaldavError, CaldavResult, CaldavTest, CollectionInfo, NewAccount,
};

use super::{Shared, error};
use crate::http::Response;
use crate::redact::log;

/// Tests a saved account with its own URL, user name and secret file, or
/// a new one with the password sent for this test, and answers with a
/// summary only.
pub(super) fn caldav_test(shared: &Shared, test: &CaldavTest) -> Response {
    let result = match (&test.account, &test.new_account) {
        (Some(id), None) => {
            let Some(account) = shared
                .saved_accounts()
                .and_then(|accounts| accounts.into_iter().find(|a| a.id() == id))
            else {
                return error(
                    422,
                    format!(
                        "the saved configuration has no account \"{id}\"; save it first or test it as a new account"
                    ),
                );
            };
            let Account::Caldav {
                url,
                username,
                password,
                ..
            } = &account;
            let result = match password.resolve(&shared.secrets_dir) {
                Ok(secret) => match Client::new(&shared.agent, url, username, &secret) {
                    Ok(client) => summary(&client),
                    Err(e) => failed(category(&e), false),
                },
                Err(_) => failed(CaldavError::SecretUnavailable, false),
            };
            log!("connection test of a saved account: {}", outcome(&result));
            result
        }
        (None, Some(new)) => {
            if let Err(e) = check_new_account(new) {
                return Response::json(422, &e);
            }
            // The password is used for this client only and dropped with it.
            let result = match Client::new(&shared.agent, &new.url, &new.username, &new.password) {
                Ok(client) => summary(&client),
                Err(e) => failed(category(&e), false),
            };
            log!("connection test of a new account: {}", outcome(&result));
            result
        }
        _ => {
            return error(
                400,
                "send either the id of a saved account or a new account",
            );
        }
    };
    Response::json(200, &result)
}

/// Checks a new account's URL and user name as the configuration would.
pub(super) fn check_new_account(new: &NewAccount) -> Result<(), ApiError> {
    let problem = |path: &str, message: &str| ApiError {
        error: message.to_owned(),
        path: Some(path.to_owned()),
    };
    if !(new.url.starts_with("https://") || new.url.starts_with("http://")) {
        return Err(problem(
            "/new_account/url",
            "must start with https:// or http://",
        ));
    }
    if new.username.is_empty() {
        return Err(problem("/new_account/username", "must not be empty"));
    }
    if new.password.is_empty() {
        return Err(problem("/new_account/password", "must not be empty"));
    }
    Ok(())
}

/// Connects and lists the calendars: what the server sent is reduced to
/// whether it answered, whether it took the credentials, and the
/// calendars' paths, names and kinds.
pub(super) fn summary(client: &Client<'_>) -> CaldavResult {
    if let Err(e) = client.home() {
        return failed(category(&e), reachable(&e));
    }
    match client.calendars() {
        Ok(collections) => CaldavResult {
            reachable: true,
            auth_ok: true,
            error: None,
            collections: collections
                .into_iter()
                .map(|c| CollectionInfo {
                    path: c.href,
                    name: c.display_name,
                    tasks: c.supports_vtodo,
                    events: c.supports_vevent,
                })
                .collect(),
        },
        Err(e) => CaldavResult {
            auth_ok: true,
            ..failed(category(&e), true)
        },
    }
}

pub(super) fn failed(error: CaldavError, reachable: bool) -> CaldavResult {
    CaldavResult {
        reachable,
        auth_ok: false,
        error: Some(error),
        collections: Vec::new(),
    }
}

/// Whether the server answered over HTTP before `error`.
pub(super) fn reachable(error: &Error) -> bool {
    matches!(
        error,
        Error::Status { .. } | Error::Redirect(_) | Error::Protocol(_)
    )
}

/// What kind of failure `error` is, for the UI.
pub(super) fn category(error: &Error) -> CaldavError {
    match error {
        Error::Url(_) => CaldavError::InvalidUrl,
        Error::Transport(_) => CaldavError::Unreachable,
        Error::Tls(_) => CaldavError::Tls,
        Error::Redirect(_) => CaldavError::RedirectRefused,
        Error::Status {
            status: 401 | 403, ..
        } => CaldavError::AuthFailed,
        Error::Status {
            status: 404 | 405 | 501,
            ..
        }
        | Error::Protocol(_) => CaldavError::NotCaldav,
        Error::Status { .. } => CaldavError::ServerError,
    }
}

/// A connection test's outcome for the log: a fixed word, nothing the
/// server sent and nothing of the credentials.
pub(super) fn outcome(result: &CaldavResult) -> &'static str {
    match result.error {
        None => "ok",
        Some(CaldavError::SecretUnavailable) => "secret_unavailable",
        Some(CaldavError::InvalidUrl) => "invalid_url",
        Some(CaldavError::Unreachable) => "unreachable",
        Some(CaldavError::Tls) => "tls",
        Some(CaldavError::AuthFailed) => "auth_failed",
        Some(CaldavError::RedirectRefused) => "redirect_refused",
        Some(CaldavError::NotCaldav) => "not_caldav",
        Some(CaldavError::ServerError) => "server_error",
    }
}
