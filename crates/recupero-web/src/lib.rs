//! Recupero's configuration UI: serves the pages (Markdown with forms,
//! rendered in the browser by markdown-pages.js) and a JSON API that edits
//! `instance.json` and passes status, plan, connection tests, previews and
//! the to-dos with their controls on from the worker's internal API.

// The library exists for the binary and its tests, not as a public API.
#![allow(clippy::must_use_candidate, clippy::missing_panics_doc)]

pub mod app;
pub mod auth;
pub mod hosts;
pub mod site;
pub mod store;
pub mod throttle;
pub mod widget;
pub mod worker;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::net::TcpListener;

/// Everything the UI needs to start.
pub struct Options {
    pub addr: SocketAddr,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub site_dir: PathBuf,
    pub worker_url: String,
    /// The file with the worker's API key.
    pub api_key_file: PathBuf,
    /// `None`: no login at all.
    pub login: Option<(Option<PathBuf>, Option<PathBuf>)>,
    /// When the session cookie is marked `Secure`.
    pub secure_cookie: auth::SecureCookie,
    /// `Host` values to answer to (`name` or `name:port`); empty: only
    /// `localhost`, `127.0.0.1` and `[::1]` with the port of `addr`.
    pub allowed_hosts: Vec<String>,
    /// Proxies whose `X-Forwarded-For` names the client and whose
    /// `X-Forwarded-Proto` says whether it used HTTPS; empty: the peer is
    /// the client, and no request counts as HTTPS.
    pub trusted_proxies: Vec<throttle::Cidr>,
    /// The file with the token for dashboard widgets; `None`: no widget
    /// access.
    pub widget_token_file: Option<PathBuf>,
    /// Whether the widget summary names the tasks of the blocks.
    pub widget_titles: bool,
    /// Which backups of `instance.json` are kept.
    pub backups: store::Retention,
}

/// Builds the app from `options`.
pub fn build(options: &Options) -> Result<Arc<app::App>, String> {
    let hosts = hosts::AllowedHosts::parse(&options.allowed_hosts, options.addr.port())
        .map_err(|e| e.to_string())?;
    let mode = match &options.login {
        Some((token, totp)) => auth::Mode::Totp(auth::Login::setup(
            token.as_deref(),
            totp.as_deref(),
            &options.state_dir,
        )?),
        None => auth::Mode::Open,
    };
    let site = site::Site::load(&options.site_dir).map_err(|e| {
        format!(
            "cannot read the site in {}: {e}",
            options.site_dir.display()
        )
    })?;
    Ok(Arc::new(app::App {
        auth: auth::Auth::new(mode, options.secure_cookie),
        store: store::Store::new(&options.config_dir, options.backups),
        worker: worker::Worker::new(&options.worker_url, &options.api_key_file)?,
        site,
        hosts,
        trusted_proxies: options.trusted_proxies.clone(),
        widget: options
            .widget_token_file
            .as_deref()
            .map(|file| widget::WidgetAccess::new(file, options.widget_titles))
            .transpose()?,
    }))
}

/// Serves `app` on `listener` until the process is told to stop.
pub async fn serve(listener: TcpListener, app: Arc<app::App>) -> std::io::Result<()> {
    axum::serve(
        listener,
        app::router(app).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}
