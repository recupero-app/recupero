//! A `CalDAV` client for a configured account.

use std::path::Path;

use recupero_caldav::{Agent, Client};
use recupero_config::Account;

/// A client for `account`, with its password from the secrets directory.
pub fn client<'a>(
    agent: &'a Agent,
    secrets_dir: &Path,
    account: &Account,
) -> Result<Client<'a>, String> {
    let Account::Caldav {
        url,
        username,
        password,
        ..
    } = account;
    let secret = password
        .resolve(secrets_dir)
        .map_err(|e| format!("cannot read secret file \"{}\": {e}", password.secret_file))?;
    Client::new(agent, url, username, &secret).map_err(|e| e.to_string())
}
