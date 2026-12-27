//! The HTTP side: the JSON API under `/api`, the site, `/healthz`, and the
//! security headers on every answer.
//!
//! Every request that changes something must come from the UI's own
//! origin (`Origin`, `Sec-Fetch-Site`) and carry the session's CSRF token
//! in `X-CSRF-Token`; the session cookie is `SameSite=Strict`. Only
//! requests to an allowed `Host` are answered (against DNS rebinding).

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Request, State};
use axum::http::uri::Authority;
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use recupero_config::VERSION;
use recupero_config::api::{CaldavTest, ControlsChange, PlanView};
use recupero_config::widget::{StatusPart, summarize};

use crate::auth::{self, Auth, LoginError, Mode};
use crate::hosts::AllowedHosts;
use crate::site::Site;
use crate::store::{SaveError, Store};
use crate::throttle::{self, Cidr};
use crate::widget::{Refusal, WidgetAccess};
use crate::worker::Worker;

/// Largest request body: a configuration with room to spare.
const MAX_BODY: usize = 1024 * 1024;

/// Largest body of a small request (login, restore, the controls of a
/// to-do): a few fields.
const MAX_SMALL_BODY: usize = 4 * 1024;

/// The Content Security Policy of every answer: everything from the UI
/// itself, nothing inline, no frames.
pub const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; font-src 'self'; manifest-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

pub struct App {
    pub auth: Auth,
    pub store: Store,
    pub worker: Worker,
    pub site: Site,
    pub hosts: AllowedHosts,
    /// Proxies whose `X-Forwarded-For` names the client and whose
    /// `X-Forwarded-Proto` says whether it used HTTPS.
    pub trusted_proxies: Vec<Cidr>,
    /// Read-only access for dashboard widgets; `None`: off.
    pub widget: Option<WidgetAccess>,
}

pub fn router(app: Arc<App>) -> Router {
    let protected = Router::new()
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/validate", post(validate))
        .route("/api/backups", get(list_backups))
        .route("/api/backups/{name}", get(get_backup).delete(delete_backup))
        .route(
            "/api/backups/{name}/restore",
            post(restore_backup).layer(DefaultBodyLimit::max(MAX_SMALL_BODY)),
        )
        .route("/api/status", get(worker_status))
        .route("/api/plan", get(worker_plan))
        .route("/api/categories", get(worker_categories))
        .route("/api/version", get(versions))
        .route(
            "/api/caldav-test",
            post(caldav_test).layer(DefaultBodyLimit::max(MAX_SMALL_BODY)),
        )
        .route("/api/preview", post(preview))
        .route("/api/preview/{id}", delete(discard_preview))
        .route("/api/tasks", get(worker_tasks))
        .route(
            "/api/tasks/{uid}/controls",
            put(change_controls).layer(DefaultBodyLimit::max(MAX_SMALL_BODY)),
        )
        .route("/api/tasks/{uid}/reset", post(reset_task))
        .route("/api/blocks/{uid}", delete(reschedule_block))
        .route_layer(middleware::from_fn_with_state(Arc::clone(&app), guard));
    Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/api/session", get(session))
        .route(
            "/api/login",
            post(login).layer(DefaultBodyLimit::max(MAX_SMALL_BODY)),
        )
        .route("/api/logout", post(logout))
        .route("/api/widget", get(widget))
        .merge(protected)
        .fallback(site)
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            allowed_host,
        ))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn(log_failures))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(app)
}

/// Why an answer is a 5xx, for the log.
#[derive(Clone)]
struct Cause(String);

/// Like [`fail`], with a cause for the log that says more than `message`.
fn fail_because(status: StatusCode, message: &str, cause: String) -> Response {
    let mut response = fail(status, message);
    response.extensions_mut().insert(Cause(cause));
    response
}

/// The log line for a 5xx answer: the request's method and path and the
/// cause, never a request's body or headers.
fn failure_line(method: &str, path: &str, status: StatusCode, cause: &str) -> Option<String> {
    status.is_server_error().then(|| {
        format!(
            "error: {method} {path} answered {}: {cause}",
            status.as_u16()
        )
    })
}

/// Writes the line of [`failure_line`] for every 5xx answer.
async fn log_failures(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    let cause = response
        .extensions()
        .get::<Cause>()
        .map_or("passed on from the worker", |c| c.0.as_str());
    if let Some(line) = failure_line(method.as_str(), &path, response.status(), cause) {
        eprintln!("{line}");
    }
    response
}

fn fail(status: StatusCode, message: &str) -> Response {
    let mut response = (status, axum::Json(json!({ "error": message }))).into_response();
    if status.is_server_error() {
        response.extensions_mut().insert(Cause(message.to_owned()));
    }
    response
}

/// A JSON request body as axum reads it: within the route's body limit
/// (checked before anything is parsed), with a JSON content type, into a
/// type that refuses fields it does not know.
type JsonBody<T> = Result<Json<T>, JsonRejection>;

fn rejected(rejection: &JsonRejection) -> Response {
    fail(
        rejection.status(),
        &format!("invalid request: {}", rejection.body_text()),
    )
}

fn ok_json(value: &impl serde::Serialize) -> Response {
    axum::Json(value).into_response()
}

fn session_id(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(auth::COOKIE)?.strip_prefix('='))
        .filter(|id| !id.is_empty())
}

/// Whether the request comes from a page of the UI itself: its `Origin`,
/// if any, is an allowed host. That is the same check as for `Host`
/// ([`allowed_host`]), and it still holds behind a reverse proxy that
/// rewrites `Host` as long as the public name is on the list.
fn same_origin(headers: &HeaderMap, hosts: &AllowedHosts) -> bool {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(site) = header("sec-fetch-site")
        && site != "same-origin"
        && site != "none"
    {
        return false;
    }
    header("origin").is_none_or(|origin| {
        origin.split_once("://").is_some_and(|(scheme, authority)| {
            matches!(scheme, "http" | "https") && hosts.allows(authority)
        })
    })
}

/// Answers only requests to an allowed host (against DNS rebinding); the
/// health check answers to any.
async fn allowed_host(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if request.uri().path() == "/healthz" {
        return next.run(request).await;
    }
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(host), None) => host.to_str().ok(),
        // HTTP/2 carries the host in the URI instead.
        (None, None) => request.uri().authority().map(Authority::as_str),
        _ => None,
    };
    if host.is_some_and(|h| app.hosts.allows(h)) {
        next.run(request).await
    } else {
        eprintln!("warning: refused a request for a host that is not allowed");
        refuse_host(request.headers())
    }
}

/// A page for a browser, JSON for everything else. It repeats nothing from
/// the request.
fn refuse_host(headers: &HeaderMap) -> Response {
    let status = StatusCode::MISDIRECTED_REQUEST;
    let wants_html = headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|range| {
            let media_type = range.split(';').next().unwrap_or_default().trim();
            media_type.eq_ignore_ascii_case("text/html")
        });
    if wants_html {
        (status, Html(HOST_NOT_ALLOWED)).into_response()
    } else {
        fail(status, "host not allowed; see --allowed-hosts")
    }
}

const HOST_NOT_ALLOWED: &str = r#"<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Host not allowed | Recupero</title>
<h1>This host name is not allowed</h1>
<p>Recupero answers only to the host names it was told about. Add the name in
your address bar to <code>RECUPERO_WEB_ALLOWED_HOSTS</code> (or
<code>--allowed-hosts</code>) and restart the web UI.</p>
"#;

/// Lets a request to the protected API through only with a session, and a
/// changing one only with the session's CSRF token from the UI's origin.
async fn guard(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let session = session_id(headers);
    if app.auth.csrf(session).is_none() {
        return fail(StatusCode::UNAUTHORIZED, "login required");
    }
    if request.method() != Method::GET {
        let token = headers.get("x-csrf-token").and_then(|v| v.to_str().ok());
        if !same_origin(headers, &app.hosts) || !app.auth.csrf_ok(session, token) {
            return fail(StatusCode::FORBIDDEN, "missing or wrong CSRF token");
        }
    }
    next.run(request).await
}

async fn security_headers(request: Request, next: Next) -> Response {
    let api = request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-security-policy", CSP),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "permissions-policy",
            "camera=(), microphone=(), geolocation=(), payment=()",
        ),
        ("cache-control", if api { "no-store" } else { "no-cache" }),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// Whether `If-None-Match` names `etag`, so that the client's copy is
/// current. The comparison is the weak one of RFC 9110, which the header
/// asks for.
fn unchanged(headers: &HeaderMap, etag: &HeaderValue) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .any(|tag| {
            tag == "*" || tag.strip_prefix("W/").unwrap_or(tag).as_bytes() == etag.as_bytes()
        })
}

async fn site(
    State(app): State<Arc<App>>,
    method: Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return fail(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    }
    let Some(file) = app.site.get(uri.path()) else {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    };
    let accepted = headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>();
    let (encoding, variant) = file.negotiate(&accepted);
    let mut response = if unchanged(&headers, &variant.etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut response = (
            [(header::CONTENT_TYPE, file.content_type)],
            Body::from(variant.bytes.clone()),
        )
            .into_response();
        if let Some(encoding) = encoding {
            response
                .headers_mut()
                .insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        }
        response
    };
    let headers = response.headers_mut();
    headers.insert(header::ETAG, variant.etag.clone());
    if file.has_encodings() {
        headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    response
}

async fn session(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let csrf = app.auth.csrf(session_id(&headers));
    ok_json(&json!({
        "auth": match app.auth.mode { Mode::Totp(_) => "totp", Mode::Open => "none" },
        "authenticated": csrf.is_some(),
        "csrf": csrf,
    }))
}

/// The address the request came from. Without connection info (a router
/// served without it) all clients share one address.
fn peer(extensions: &Extensions) -> IpAddr {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED), |c| c.0.ip())
}

/// Whether the client used HTTPS. The UI serves plain HTTP only, so that
/// is the case only behind a trusted proxy that says so in
/// `X-Forwarded-Proto`.
fn came_over_https(app: &App, peer: IpAddr, headers: &HeaderMap) -> bool {
    let proto = headers
        .get_all("x-forwarded-proto")
        .iter()
        .filter_map(|v| v.to_str().ok());
    throttle::forwarded_https(peer, proto, &app.trusted_proxies)
}

/// The client's address: the peer's, or behind a trusted proxy the one it
/// names in `X-Forwarded-For`.
fn client(app: &App, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok());
    throttle::client_addr(peer, forwarded, &app.trusted_proxies)
}

fn too_many(message: &str, wait: Duration) -> Response {
    let mut response = fail(StatusCode::TOO_MANY_REQUESTS, message);
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginRequest {
    token: String,
    code: String,
}

async fn login(
    State(app): State<Arc<App>>,
    extensions: Extensions,
    headers: HeaderMap,
    body: JsonBody<LoginRequest>,
) -> Response {
    if !same_origin(&headers, &app.hosts) {
        return fail(StatusCode::FORBIDDEN, "cross-origin login refused");
    }
    let request = match body {
        Ok(Json(request)) => request,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => return rejected(&e),
        Err(_) => return fail(StatusCode::BAD_REQUEST, "token and code expected"),
    };
    let peer = peer(&extensions);
    let client = client(&app, peer, &headers);
    // A successful login writes the used code to disk.
    let checking = Arc::clone(&app);
    let result = tokio::task::spawn_blocking(move || {
        checking
            .auth
            .login(client, &request.token, &request.code, auth::current_step())
    })
    .await;
    let Ok(result) = result else {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "the request failed");
    };
    match result {
        Ok(id) => {
            let csrf = app.auth.csrf(Some(&id));
            let mut response = ok_json(&json!({ "csrf": csrf }));
            let https = came_over_https(&app, peer, &headers);
            if !id.is_empty()
                && let Ok(cookie) = HeaderValue::from_str(&app.auth.cookie(&id, https))
            {
                response.headers_mut().insert(header::SET_COOKIE, cookie);
            }
            eprintln!("login");
            response
        }
        Err(LoginError::Wrong) => {
            eprintln!("warning: failed login");
            tokio::time::sleep(Duration::from_secs(1)).await;
            fail(StatusCode::UNAUTHORIZED, "wrong token or code")
        }
        Err(LoginError::Locked(wait)) => too_many("too many failed logins; try again later", wait),
        Err(LoginError::Unsaved) => fail_because(
            StatusCode::SERVICE_UNAVAILABLE,
            "the login cannot be saved; try again with the next code",
            "login refused: the used TOTP step cannot be saved in the state directory".to_owned(),
        ),
    }
}

async fn logout(
    State(app): State<Arc<App>>,
    extensions: Extensions,
    headers: HeaderMap,
) -> Response {
    if !same_origin(&headers, &app.hosts) {
        return fail(StatusCode::FORBIDDEN, "cross-origin logout refused");
    }
    app.auth.logout(session_id(&headers));
    let mut response = StatusCode::NO_CONTENT.into_response();
    let https = came_over_https(&app, peer(&extensions), &headers);
    if let Ok(cookie) = HeaderValue::from_str(&app.auth.cookie("", https)) {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    response
}

/// Runs `work`, which reads or writes files, off the runtime thread.
async fn blocking(app: Arc<App>, work: impl FnOnce(&App) -> Response + Send + 'static) -> Response {
    tokio::task::spawn_blocking(move || work(&app))
        .await
        .unwrap_or_else(|_| fail(StatusCode::INTERNAL_SERVER_ERROR, "the request failed"))
}

async fn get_config(State(app): State<Arc<App>>) -> Response {
    blocking(app, |app| match app.store.current() {
        Ok(current) => ok_json(&json!({
            "schema_version": recupero_config::SCHEMA_VERSION,
            "exists": current.exists,
            "hash": current.hash,
            "text": current.text,
            "instance": current.instance,
            "error": current.error,
        })),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    /// The configuration as a document (from the forms) …
    #[serde(default)]
    instance: Option<serde_json::Value>,
    /// … or as text (from the JSON page), kept as written.
    #[serde(default)]
    text: Option<String>,
    /// Hash of the file the edit started from; `None`: there was none.
    #[serde(default)]
    base_hash: Option<String>,
    /// Overwrite even if the file changed meanwhile.
    #[serde(default)]
    force: bool,
}

fn document(instance: &serde_json::Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(instance).expect("a JSON value serialises");
    bytes.push(b'\n');
    bytes
}

fn save(app: &App, bytes: &[u8], base_hash: Option<&str>, force: bool) -> Response {
    match app.store.save(bytes, base_hash, force) {
        Ok(hash) => ok_json(&json!({ "hash": hash })),
        Err(SaveError::Invalid(problem)) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            axum::Json(json!({ "error": problem.message, "path": problem.path })),
        )
            .into_response(),
        Err(SaveError::Changed(current)) => (
            StatusCode::CONFLICT,
            axum::Json(json!({
                "error": "instance.json was changed meanwhile",
                "current": current,
            })),
        )
            .into_response(),
        Err(SaveError::Io(e)) => fail(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

async fn put_config(State(app): State<Arc<App>>, body: JsonBody<SaveRequest>) -> Response {
    let request = match body {
        Ok(Json(request)) => request,
        Err(e) => return rejected(&e),
    };
    let bytes = match (&request.instance, request.text) {
        (Some(instance), None) => document(instance),
        (None, Some(text)) => text.into_bytes(),
        _ => return fail(StatusCode::BAD_REQUEST, "give either instance or text"),
    };
    blocking(app, move |app| {
        save(app, &bytes, request.base_hash.as_deref(), request.force)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidateRequest {
    instance: serde_json::Value,
}

async fn validate(body: JsonBody<ValidateRequest>) -> Response {
    let request = match body {
        Ok(Json(request)) => request,
        Err(e) => return rejected(&e),
    };
    match recupero_config::parse(&document(&request.instance)) {
        Ok(_) => ok_json(&json!({ "ok": true })),
        Err(e) => ok_json(&json!({ "ok": false, "error": e.message, "path": e.path })),
    }
}

async fn list_backups(State(app): State<Arc<App>>) -> Response {
    blocking(app, |app| match app.store.backups() {
        Ok(list) => ok_json(&list),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    })
    .await
}

async fn get_backup(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    blocking(app, move |app| match app.store.read_backup(&name) {
        Ok(Some(text)) => ok_json(&json!({ "name": name, "text": text })),
        Ok(None) => fail(StatusCode::NOT_FOUND, "no such backup"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    })
    .await
}

async fn delete_backup(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    blocking(app, move |app| match app.store.delete_backup(&name) {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => fail(StatusCode::NOT_FOUND, "no such backup"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreRequest {
    #[serde(default)]
    base_hash: Option<String>,
    #[serde(default)]
    force: bool,
}

async fn restore_backup(
    State(app): State<Arc<App>>,
    Path(name): Path<String>,
    body: JsonBody<RestoreRequest>,
) -> Response {
    let request = match body {
        Ok(Json(request)) => request,
        Err(e) => return rejected(&e),
    };
    blocking(app, move |app| match app.store.read_backup(&name) {
        Ok(Some(text)) => save(
            app,
            text.as_bytes(),
            request.base_hash.as_deref(),
            request.force,
        ),
        Ok(None) => fail(StatusCode::NOT_FOUND, "no such backup"),
        Err(e) => fail(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    })
    .await
}

/// Passes a request on to the worker and its answer back.
async fn forward(
    app: Arc<App>,
    method: &'static str,
    path: String,
    body: Option<Bytes>,
) -> Response {
    forward_if_match(app, method, path, body, None).await
}

/// Like [`forward`], with `If-Match` passed on to the worker and the
/// `ETag` of its answer back.
async fn forward_if_match(
    app: Arc<App>,
    method: &'static str,
    path: String,
    body: Option<Bytes>,
    if_match: Option<String>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        app.worker
            .call_if_match(method, &path, body.as_deref(), if_match.as_deref())
    })
    .await;
    match result {
        Ok(Ok(reply)) => {
            let mut response = (
                StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY),
                [(header::CONTENT_TYPE, "application/json")],
                reply.body,
            )
                .into_response();
            if let Some(etag) = reply.etag.and_then(|e| HeaderValue::from_str(&e).ok()) {
                response.headers_mut().insert(header::ETAG, etag);
            }
            response
        }
        Ok(Err(e)) => fail(StatusCode::BAD_GATEWAY, &e),
        Err(_) => fail(StatusCode::INTERNAL_SERVER_ERROR, "the request failed"),
    }
}

/// Longest `UID` of a to-do whose controls can be changed, and longest
/// `ETag` taken as `If-Match`.
const MAX_UID: usize = 1024;
const MAX_ETAG: usize = 256;

/// A path segment percent-encoded: everything but the unreserved
/// characters of RFC 3986, so a `UID` with `/`, `%` or spaces stays one
/// segment.
fn path_segment(s: &str) -> String {
    use std::fmt::Write as _;
    s.bytes()
        .fold(String::with_capacity(s.len()), |mut out, b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                out.push(char::from(b));
            } else {
                let _ = write!(out, "%{b:02X}");
            }
            out
        })
}

/// The open to-dos with their controls, as the worker last read them.
async fn worker_tasks(State(app): State<Arc<App>>) -> Response {
    forward(app, "GET", "/tasks".into(), None).await
}

/// Changes the controls of one to-do, on an explicit save in the task
/// area only. The worker reads the to-do fresh and writes it only if it
/// still has the `ETag` sent as `If-Match`; the request is checked here
/// and passed on as parsed.
async fn change_controls(
    State(app): State<Arc<App>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
    body: JsonBody<ControlsChange>,
) -> Response {
    let mut values = headers.get_all(header::IF_MATCH).iter();
    let if_match = match (values.next(), values.next()) {
        (Some(value), None) => value
            .to_str()
            .ok()
            .map(str::trim)
            .filter(|v| !v.is_empty() && v.len() <= MAX_ETAG),
        _ => None,
    };
    let Some(if_match) = if_match else {
        return fail(
            StatusCode::PRECONDITION_REQUIRED,
            "If-Match with the to-do's ETag is required; read the task list again",
        );
    };
    if uid.is_empty() || uid.len() > MAX_UID {
        return fail(StatusCode::NOT_FOUND, "no such open to-do");
    }
    let change = match body {
        Ok(Json(change)) => change,
        Err(e) => return rejected(&e),
    };
    let Ok(body) = serde_json::to_vec(&change) else {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "the request failed");
    };
    forward_if_match(
        app,
        "PUT",
        format!("/tasks/{}/controls", path_segment(&uid)),
        Some(Bytes::from(body)),
        Some(if_match.to_owned()),
    )
    .await
}

/// Resets one to-do, on an explicit request in the task area: the worker
/// deletes its blocks that have begun, so that it is planned anew in full.
async fn reset_task(State(app): State<Arc<App>>, Path(uid): Path<String>) -> Response {
    if uid.is_empty() || uid.len() > MAX_UID {
        return fail(StatusCode::NOT_FOUND, "no such open to-do");
    }
    forward(
        app,
        "POST",
        format!("/tasks/{}/reset", path_segment(&uid)),
        None,
    )
    .await
}

/// Reschedules one block, on an explicit request in the task area: the
/// worker deletes it from the target calendar, so its time is planned anew.
async fn reschedule_block(State(app): State<Arc<App>>, Path(uid): Path<String>) -> Response {
    if uid.is_empty() || uid.len() > MAX_UID {
        return fail(StatusCode::NOT_FOUND, "no such block");
    }
    forward(
        app,
        "DELETE",
        format!("/blocks/{}", path_segment(&uid)),
        None,
    )
    .await
}

async fn worker_status(State(app): State<Arc<App>>) -> Response {
    forward(app, "GET", "/status".into(), None).await
}

async fn worker_categories(State(app): State<Arc<App>>) -> Response {
    forward(app, "GET", "/categories".into(), None).await
}

async fn worker_plan(State(app): State<Arc<App>>) -> Response {
    forward(app, "GET", "/plan".into(), None).await
}

/// The summary for dashboard widgets, with the widget token alone (see
/// [`crate::widget`]); a session does not open it.
async fn widget(
    State(app): State<Arc<App>>,
    extensions: Extensions,
    headers: HeaderMap,
) -> Response {
    let Some(access) = app.widget.as_ref() else {
        return fail(
            StatusCode::NOT_FOUND,
            "the widget is not enabled; see --widget-token-file",
        );
    };
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let authorization = match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    };
    match access.check(client(&app, peer(&extensions), &headers), authorization) {
        Ok(()) => {}
        Err(Refusal::Wrong) => {
            eprintln!("warning: refused a widget request without the widget token");
            tokio::time::sleep(Duration::from_secs(1)).await;
            let mut response = fail(StatusCode::UNAUTHORIZED, "missing or wrong widget token");
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            return response;
        }
        Err(Refusal::Locked(wait)) => {
            return too_many("too many wrong widget tokens; try again later", wait);
        }
        Err(Refusal::Unreadable) => {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "the widget token cannot be read; see the log",
            );
        }
    }
    let titles = access.titles;
    let result = tokio::task::spawn_blocking(move || {
        let status = app.worker.call("GET", "/status", None)?;
        let plan = app.worker.call("GET", "/plan", None)?;
        Ok::<_, String>((status, plan))
    })
    .await;
    let ((status_code, status), (plan_code, plan)) = match result {
        Ok(Ok(answers)) => answers,
        Ok(Err(e)) => {
            return fail_because(StatusCode::BAD_GATEWAY, "the worker is not reachable", e);
        }
        Err(_) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "the request failed"),
    };
    // Not reported or planned yet: the summary says so with its state and
    // empty fields.
    let status = (status_code == 200)
        .then(|| serde_json::from_slice::<StatusPart>(&status).ok())
        .flatten();
    let plan = (plan_code == 200)
        .then(|| serde_json::from_slice::<PlanView>(&plan).ok())
        .flatten();
    ok_json(&summarize(
        status.as_ref(),
        plan.as_ref(),
        jiff::Timestamp::now(),
        titles,
    ))
}

/// A connection test: a saved account by id, or a new account with a
/// password typed for this test only. The request is checked here and
/// passed on as parsed; the password is neither kept nor logged.
async fn caldav_test(State(app): State<Arc<App>>, body: JsonBody<CaldavTest>) -> Response {
    // The rejection's message could quote what was sent, a password too.
    let Ok(Json(test)) = body else {
        return fail(
            StatusCode::BAD_REQUEST,
            "invalid request: send the id of a saved account, or a new account with url, username and password",
        );
    };
    if test.account.is_some() == test.new_account.is_some() {
        return fail(
            StatusCode::BAD_REQUEST,
            "send either the id of a saved account or a new account",
        );
    }
    let Ok(body) = serde_json::to_vec(&test) else {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "the request failed");
    };
    forward(app, "POST", "/caldav-test".into(), Some(Bytes::from(body))).await
}

async fn preview(State(app): State<Arc<App>>, body: Bytes) -> Response {
    forward(app, "POST", "/preview".into(), Some(body)).await
}

async fn discard_preview(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    if !id.bytes().all(|b| b.is_ascii_alphanumeric()) || id.is_empty() || id.len() > 64 {
        return fail(StatusCode::NOT_FOUND, "no such preview calendar");
    }
    forward(app, "DELETE", format!("/preview/{id}"), None).await
}

/// The versions of the UI and of the worker, the worker's asked for live with
/// the time it last confirmed its status; both null when it
/// cannot be reached or gives no version that can be shown.
async fn versions(State(app): State<Arc<App>>) -> Response {
    let worker = tokio::task::spawn_blocking(move || app.worker.version())
        .await
        .ok()
        .flatten();
    ok_json(&json!({
        "web": VERSION,
        "worker": worker.as_ref().map(|w| &w.version),
        "worker_reported_at": worker.as_ref().map(|w| &w.reported_at),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_error_makes_a_log_line() {
        let line = failure_line("GET", "/api/plan", StatusCode::BAD_GATEWAY, "no worker");
        assert_eq!(
            line.as_deref(),
            Some("error: GET /api/plan answered 502: no worker")
        );
        assert_eq!(
            failure_line("GET", "/api/plan", StatusCode::NOT_FOUND, "x"),
            None
        );
    }
}
