//! The UI over HTTP, in process: login, CSRF and origin checks, security
//! headers, saving with conflicts and backups, and a worker that is not
//! there.

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use recupero_web::auth::{SecureCookie, base32, current_step, random, totp};
use recupero_web::throttle::{Cidr, FIRST_LOCKOUT, FREE_FAILURES};
use recupero_web::{Options, build, serve};
use serde_json::{Value, json};
use ureq::Agent;

/// The widget token of a UI started with a worker for the widget.
const WIDGET_TOKEN: &str = "widget-token-0123456789abcdef0123456789";

/// A file of the test site; its "compressed copies" are only other bytes,
/// shorter ones.
const APP_JS: &str = "console.log(\"the file as it is\");";

struct Running {
    _dir: tempfile::TempDir,
    config: PathBuf,
    addr: SocketAddr,
    base: String,
    agent: Agent,
    /// The TOTP secret of the login, new for every run.
    secret: Vec<u8>,
}

fn start(login: bool) -> Running {
    start_with(login, &[]).unwrap()
}

fn start_with(login: bool, allowed_hosts: &[&str]) -> Result<Running, String> {
    start_full(
        login,
        allowed_hosts,
        Vec::new(),
        SecureCookie::Auto,
        None,
        false,
    )
}

/// Starts a UI on a free port of 127.0.0.1 that answers to `allowed_hosts`
/// (empty: the default), takes `X-Forwarded-For` and `X-Forwarded-Proto`
/// from `trusted_proxies`, marks its cookie as `secure_cookie` says and
/// calls the worker at `worker_url` (none: a worker that is not there).
/// With `widget`, the widget route is on with [`WIDGET_TOKEN`].
fn start_full(
    login: bool,
    allowed_hosts: &[&str],
    trusted_proxies: Vec<Cidr>,
    secure_cookie: SecureCookie,
    worker_url: Option<&str>,
    widget: bool,
) -> Result<Running, String> {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let site = dir.path().join("site");
    let state = dir.path().join("state");
    for d in [&config, &site, &state] {
        fs::create_dir(d).unwrap();
    }
    fs::write(site.join("index.html"), "<!doctype html><title>UI</title>").unwrap();
    fs::create_dir(site.join("pwa")).unwrap();
    fs::write(
        site.join("pwa/index.html"),
        "<!doctype html><title>PWA</title>",
    )
    .unwrap();
    for (name, bytes) in [
        ("app.js", APP_JS),
        ("app.js.br", "br copy"),
        ("app.js.gz", "gzip copy"),
        ("logo.png", APP_JS),
        ("logo.png.gz", "gzip copy"),
        ("font.woff2", APP_JS),
        ("font.woff2.br", "br copy"),
    ] {
        fs::write(site.join(name), bytes).unwrap();
    }
    fs::write(dir.path().join("token"), "test-token-0123456\n").unwrap();
    fs::write(dir.path().join("api-key"), "k".repeat(64)).unwrap();
    fs::write(dir.path().join("widget-token"), WIDGET_TOKEN).unwrap();
    let secret = random(20);
    fs::write(dir.path().join("totp"), base32(&secret)).unwrap();
    // Bound first, so that the default allowed hosts carry the real port.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let options = Options {
        addr,
        config_dir: config.clone(),
        state_dir: state,
        site_dir: site,
        // By default nothing listens there.
        worker_url: worker_url.unwrap_or("http://127.0.0.1:9").to_owned(),
        api_key_file: dir.path().join("api-key"),
        login: login.then(|| {
            (
                Some(dir.path().join("token")),
                Some(dir.path().join("totp")),
            )
        }),
        secure_cookie,
        allowed_hosts: allowed_hosts.iter().map(|&h| h.to_owned()).collect(),
        trusted_proxies,
        widget_token_file: widget.then(|| dir.path().join("widget-token")),
        widget_titles: true,
        backups: recupero_web::store::Retention::All,
    };
    let app = build(&options)?;
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            serve(listener, app).await.unwrap();
        });
    });
    Ok(Running {
        _dir: dir,
        config,
        addr,
        base: format!("http://{addr}"),
        agent: Agent::config_builder()
            .http_status_as_error(false)
            // A server that refuses a request without reading its body closes
            // the connection; a pooled one would fail the request after it.
            .max_idle_connections(0)
            .build()
            .new_agent(),
        secret,
    })
}

impl Running {
    /// Sends a request as written, `Host` included (none if `host` is
    /// `None`); returns the status and the body.
    fn raw(
        &self,
        method: &str,
        path: &str,
        host: Option<&str>,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(self.addr).unwrap();
        write!(stream, "{method} {path} HTTP/1.1\r\n").unwrap();
        if let Some(host) = host {
            write!(stream, "Host: {host}\r\n").unwrap();
        }
        for (k, v) in headers {
            write!(stream, "{k}: {v}\r\n").unwrap();
        }
        write!(
            stream,
            "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let status = response
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let (_, body) = response.split_once("\r\n\r\n").unwrap_or_default();
        (status, body.to_owned())
    }

    /// Sends a JSON body above a limit; returns the status of the answer.
    ///
    /// The UI answers 413 as soon as it sees the length and closes the
    /// connection without reading the body, so writing the rest may fail
    /// with a broken pipe or a reset. The answer has arrived before the
    /// close all the same: write what goes through, then read the status.
    fn send_oversized(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> u16 {
        let body = body.to_string();
        let mut request = Vec::new();
        write!(
            request,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\n",
            self.addr
        )
        .unwrap();
        for (k, v) in headers {
            write!(request, "{k}: {v}\r\n").unwrap();
        }
        write!(
            request,
            "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut stream = TcpStream::connect(self.addr).unwrap();
        if let Err(e) = stream.write_all(&request) {
            assert!(
                matches!(
                    e.kind(),
                    ErrorKind::BrokenPipe
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionAborted
                ),
                "{e}"
            );
        }
        let mut response = Vec::new();
        let mut chunk = [0; 4096];
        // A reset after the answer ends the reading like the end of stream.
        while let Ok(n @ 1..) = stream.read(&mut chunk) {
            response.extend_from_slice(&chunk[..n]);
        }
        let response = String::from_utf8_lossy(&response);
        response
            .strip_prefix("HTTP/1.1 ")
            .and_then(|s| s.get(..3))
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("no status line: {response:?}"))
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (u16, ureq::http::HeaderMap, Value) {
        let url = format!("{}{path}", self.base);
        let mut response = if let Some(body) = body {
            let mut request = match method {
                "PUT" => self.agent.put(&url),
                _ => self.agent.post(&url),
            };
            for (k, v) in headers {
                request = request.header(*k, *v);
            }
            request
                .header("Content-Type", "application/json")
                .send(body.to_string())
                .unwrap()
        } else {
            let mut request = match method {
                "DELETE" => self.agent.delete(&url).force_send_body(),
                "POST" => self.agent.post(&url),
                _ => self.agent.get(&url).force_send_body(),
            };
            for (k, v) in headers {
                request = request.header(*k, *v);
            }
            request.send("").unwrap()
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let text = response.body_mut().read_to_string().unwrap();
        (
            status,
            headers,
            serde_json::from_str(&text).unwrap_or(Value::Null),
        )
    }

    /// Logs in; returns the cookie and the CSRF token.
    fn login(&self) -> (String, String) {
        let code = format!("{:06}", totp(&self.secret, current_step()));
        let (status, headers, body) = self.send(
            "POST",
            "/api/login",
            &[("Origin", &self.base)],
            Some(json!({"token": "test-token-0123456", "code": code})),
        );
        assert_eq!(status, 200, "{body}");
        let cookie = headers["set-cookie"].to_str().unwrap();
        (
            cookie.split(';').next().unwrap().to_owned(),
            body["csrf"].as_str().unwrap().to_owned(),
        )
    }
}

#[test]
fn login_guards_the_api_and_pages_carry_security_headers() {
    let ui = start(true);
    let (status, headers, _) = ui.send("GET", "/", &[], None);
    assert_eq!(status, 200);
    let csp = headers["content-security-policy"].to_str().unwrap();
    assert!(
        csp.starts_with("default-src 'none'; script-src 'self'"),
        "{csp}"
    );
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["x-frame-options"], "DENY");
    assert_eq!(ui.send("GET", "/pages/nothing.md", &[], None).0, 404);
    assert_eq!(ui.send("GET", "/healthz", &[], None).0, 200);

    assert_eq!(ui.send("GET", "/api/config", &[], None).0, 401);
    assert_eq!(ui.send("GET", "/api/categories", &[], None).0, 401);
    assert_eq!(ui.send("GET", "/api/version", &[], None).0, 401);
    let (_, _, session) = ui.send("GET", "/api/session", &[], None);
    assert_eq!(session["authenticated"], false);

    // A wrong token and a login from another origin are refused.
    let code = format!("{:06}", totp(&ui.secret, current_step()));
    let wrong = json!({"token": "nope", "code": code});
    assert_eq!(
        ui.send("POST", "/api/login", &[("Origin", &ui.base)], Some(wrong))
            .0,
        401
    );
    let foreign = json!({"token": "test-token-0123456", "code": code});
    assert_eq!(
        ui.send(
            "POST",
            "/api/login",
            &[("Origin", "https://evil.test")],
            Some(foreign)
        )
        .0,
        403
    );

    let (cookie, csrf) = ui.login();
    let (status, headers, config) = ui.send("GET", "/api/config", &[("Cookie", &cookie)], None);
    assert_eq!(status, 200);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(config["exists"], false);

    // Changes need the CSRF token and the UI's origin.
    let body = json!({"instance": {"schema_version": 3, "timezone": "UTC"}});
    assert_eq!(
        ui.send(
            "PUT",
            "/api/config",
            &[("Cookie", &cookie)],
            Some(body.clone())
        )
        .0,
        403
    );
    assert_eq!(
        ui.send(
            "PUT",
            "/api/config",
            &[
                ("Cookie", &cookie),
                ("X-CSRF-Token", &csrf),
                ("Sec-Fetch-Site", "cross-site")
            ],
            Some(body.clone())
        )
        .0,
        403
    );
    let (status, _, saved) = ui.send(
        "PUT",
        "/api/config",
        &[
            ("Cookie", &cookie),
            ("X-CSRF-Token", &csrf),
            ("Origin", &ui.base),
        ],
        Some(body),
    );
    assert_eq!(status, 200, "{saved}");
    assert!(ui.config.join("instance.json").is_file());

    // The worker is not there: the UI says so.
    let (status, _, error) = ui.send("GET", "/api/status", &[("Cookie", &cookie)], None);
    assert_eq!(status, 502);
    assert!(error["error"].as_str().unwrap().contains("not reachable"));
    let (status, _, _) = ui.send("GET", "/api/categories", &[("Cookie", &cookie)], None);
    assert_eq!(status, 502);
    // Its version is unknown then, which is no error.
    let (status, _, versions) = ui.send("GET", "/api/version", &[("Cookie", &cookie)], None);
    assert_eq!(status, 200);
    assert_eq!(
        versions,
        json!({"web": recupero_config::VERSION, "worker": null, "worker_reported_at": null})
    );

    assert_eq!(
        ui.send("POST", "/api/logout", &[("Cookie", &cookie)], None)
            .0,
        204
    );
    assert_eq!(
        ui.send("GET", "/api/config", &[("Cookie", &cookie)], None)
            .0,
        401
    );
}

#[test]
fn connection_tests_are_checked_before_they_reach_the_worker() {
    let ui = start(true);
    let (cookie, csrf) = ui.login();
    // A connection test names a saved account or brings a new one with a
    // password; a URL next to a secret file is refused here already, and
    // nothing that was sent comes back in the error.
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
    ];
    for request in [
        json!({"account": {"type": "caldav", "id": "home", "url": "https://elsewhere.example/", "username": "u", "password": {"secret_file": "pw"}}}),
        json!({"account": "home", "url": "https://elsewhere.example/"}),
        json!({"new_account": {"url": "https://elsewhere.example/", "username": "u", "password": {"secret_file": "pw"}}}),
        json!({"account": "home", "new_account": {"url": "https://x/", "username": "u", "password": "typed-secret"}}),
        json!({}),
    ] {
        let (status, _, error) =
            ui.send("POST", "/api/caldav-test", &headers, Some(request.clone()));
        assert_eq!(status, 400, "{request}");
        assert!(
            !error.to_string().contains("elsewhere") && !error.to_string().contains("typed-secret")
        );
    }
    for request in [
        json!({"account": "home"}),
        json!({"new_account": {"url": "https://x/", "username": "u", "password": "typed-secret"}}),
    ] {
        let (status, _, error) = ui.send("POST", "/api/caldav-test", &headers, Some(request));
        assert_eq!(status, 502, "{error}");
        assert!(!error.to_string().contains("typed-secret"));
    }
}

#[test]
fn saving_handles_invalid_input_conflicts_and_backups() {
    let ui = start(false);
    let (_, _, session) = ui.send("GET", "/api/session", &[], None);
    assert_eq!(session["auth"], "none");
    let csrf = session["csrf"].as_str().unwrap().to_owned();
    let h = [("X-CSRF-Token", csrf.as_str())];

    let (status, _, error) = ui.send(
        "PUT",
        "/api/config",
        &h,
        Some(json!({"text": "{\"schema_version\": 3, \"timezone\": \"Atlantis\"}"})),
    );
    assert_eq!(status, 422);
    assert_eq!(error["path"], "/timezone");

    let text = "{ \"schema_version\": 3,\n  \"timezone\": \"UTC\" }\n";
    let (_, _, first) = ui.send("PUT", "/api/config", &h, Some(json!({"text": text})));
    let first = first["hash"].as_str().unwrap().to_owned();
    // Text is kept as written.
    assert_eq!(
        fs::read_to_string(ui.config.join("instance.json")).unwrap(),
        text
    );

    // Changed by hand meanwhile: conflict with the current file.
    fs::write(
        ui.config.join("instance.json"),
        "{\"schema_version\": 3, \"timezone\": \"Europe/Berlin\"}",
    )
    .unwrap();
    let edit =
        json!({"instance": {"schema_version": 3, "timezone": "Europe/Paris"}, "base_hash": first});
    let (status, _, conflict) = ui.send("PUT", "/api/config", &h, Some(edit.clone()));
    assert_eq!(status, 409);
    assert!(
        conflict["current"]["text"]
            .as_str()
            .unwrap()
            .contains("Berlin")
    );
    let mut forced = edit;
    forced["force"] = json!(true);
    assert_eq!(ui.send("PUT", "/api/config", &h, Some(forced)).0, 200);

    let (_, _, backups) = ui.send("GET", "/api/backups", &[], None);
    let backups = backups.as_array().unwrap();
    assert_eq!(backups.len(), 1, "the first save had nothing to back up");
    let newest = backups[0]["name"].as_str().unwrap();
    let (_, _, backup) = ui.send("GET", &format!("/api/backups/{newest}"), &[], None);
    assert!(backup["text"].as_str().unwrap().contains("Berlin"));

    // Restore the newest backup (Berlin) over the current file (Paris).
    let (_, _, current) = ui.send("GET", "/api/config", &[], None);
    let restore = json!({"base_hash": current["hash"]});
    let (status, _, _) = ui.send(
        "POST",
        &format!("/api/backups/{newest}/restore"),
        &h,
        Some(restore),
    );
    assert_eq!(status, 200);
    assert!(
        fs::read_to_string(ui.config.join("instance.json"))
            .unwrap()
            .contains("Berlin")
    );
    assert_eq!(
        ui.send("GET", "/api/backups/..%2Finstance.json", &[], None)
            .0,
        404
    );
    assert_eq!(
        ui.send("DELETE", &format!("/api/backups/{newest}"), &h, None)
            .0,
        204
    );
}

#[test]
fn every_change_needs_csrf_and_bodies_are_limited() {
    let ui = start(true);
    let (cookie, csrf) = ui.login();
    let c = [("Cookie", cookie.as_str())];
    let name = "instance.json.20261210T101500Z.backup";
    fs::write(
        ui.config.join(name),
        "{\"schema_version\": 3, \"timezone\": \"UTC\"}",
    )
    .unwrap();

    // Without the CSRF token nothing changes, whatever the route.
    for (method, path, body) in [
        ("DELETE", format!("/api/backups/{name}"), None),
        (
            "POST",
            format!("/api/backups/{name}/restore"),
            Some(json!({})),
        ),
        (
            "POST",
            "/api/validate".to_owned(),
            Some(json!({"instance": {}})),
        ),
        ("POST", "/api/caldav-test".to_owned(), Some(json!({}))),
        ("POST", "/api/preview".to_owned(), Some(json!({}))),
        ("DELETE", "/api/preview/abc".to_owned(), None),
    ] {
        assert_eq!(ui.send(method, &path, &c, body).0, 403, "{method} {path}");
    }
    assert!(ui.config.join(name).is_file());
    assert!(!ui.config.join("instance.json").exists());

    // A body above the limit is refused before it is looked at.
    let big = json!({"text": "x".repeat(1024 * 1024 + 1024)});
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
    ];
    assert_eq!(ui.send_oversized("PUT", "/api/config", &headers, &big), 413);
    assert_eq!(
        ui.send_oversized(
            "POST",
            "/api/login",
            &[],
            &json!({"token": "x".repeat(8 * 1024), "code": "000000"})
        ),
        413
    );
}

#[test]
fn only_allowed_hosts_are_answered_against_dns_rebinding() {
    for login in [false, true] {
        let ui = start(login);
        let port = ui.addr.port();
        let own = format!("127.0.0.1:{port}");
        let rebound = format!("evil.test:{port}");
        // The health check answers to any host.
        assert_eq!(ui.raw("GET", "/healthz", Some(&rebound), &[], "").0, 200);
        // Everything else only to loopback with the UI's port.
        for host in [
            own.clone(),
            format!("localhost:{port}"),
            format!("[::1]:{port}"),
        ] {
            assert_eq!(ui.raw("GET", "/", Some(&host), &[], "").0, 200, "{host}");
        }
        for host in [
            Some(rebound.as_str()),
            Some("localhost"),
            Some("127.0.0.1:1"),
            None,
        ] {
            for (method, path) in [
                ("GET", "/"),
                ("GET", "/api/session"),
                ("GET", "/api/config"),
                ("PUT", "/api/config"),
                ("POST", "/api/login"),
            ] {
                let (status, body) = ui.raw(method, path, host, &[], "{}");
                assert_eq!(status, 421, "{method} {path} {host:?}: {body}");
            }
        }
    }

    // Without login, the rebinding page could otherwise read the CSRF
    // token and change the configuration.
    let ui = start(false);
    let rebound = format!("evil.test:{}", ui.addr.port());
    let origin = format!("http://{rebound}");
    let (status, _) = ui.raw(
        "PUT",
        "/api/config",
        Some(&rebound),
        &[("Origin", &origin), ("X-CSRF-Token", "x")],
        r#"{"instance": {"schema_version": 3, "timezone": "UTC"}}"#,
    );
    assert_eq!(status, 421);
    assert!(!ui.config.join("instance.json").exists());
}

#[test]
fn a_browser_reads_why_its_host_is_refused() {
    let ui = start(false);
    let host = Some("evil.test");
    let browser = [("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")];
    let (status, body) = ui.raw("GET", "/", host, &browser, "");
    assert_eq!(status, 421);
    assert!(body.starts_with("<!doctype html>"), "{body}");
    assert!(body.contains("RECUPERO_WEB_ALLOWED_HOSTS"), "{body}");
    assert!(!body.contains("evil.test"), "{body}");

    for headers in [
        &[][..],
        &[("Accept", "application/json")],
        &[("Accept", "*/*")],
    ] {
        let (status, body) = ui.raw("GET", "/api/session", host, headers, "");
        assert_eq!(status, 421);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["error"], "host not allowed; see --allowed-hosts");
    }
}

#[test]
fn a_reverse_proxy_needs_its_public_name_on_the_list() {
    // The proxy passes the public name on as `Host` …
    let ui = start_with(false, &["ui.example.test"]).unwrap();
    assert_eq!(ui.raw("GET", "/", Some("ui.example.test"), &[], "").0, 200);
    assert_eq!(
        ui.raw(
            "GET",
            "/",
            Some(&format!("127.0.0.1:{}", ui.addr.port())),
            &[],
            ""
        )
        .0,
        421,
        "the list replaces the default"
    );

    // … or rewrites it to the upstream address; then both are listed, and
    // changes from the public origin still pass the origin check.
    let ui = start_with(false, &["ui.example.test", "127.0.0.1"]).unwrap();
    let upstream = format!("127.0.0.1:{}", ui.addr.port());
    let (status, session) = ui.raw("GET", "/api/session", Some(&upstream), &[], "");
    assert_eq!(status, 200);
    let session: Value = serde_json::from_str(&session).unwrap();
    let csrf = session["csrf"].as_str().unwrap();
    let body = r#"{"instance": {"schema_version": 3, "timezone": "UTC"}}"#;
    for (origin, expected) in [
        ("https://evil.test", 403),
        ("null", 403),
        ("https://ui.example.test", 200),
    ] {
        let (status, answer) = ui.raw(
            "PUT",
            "/api/config",
            Some(&upstream),
            &[("Origin", origin), ("X-CSRF-Token", csrf)],
            body,
        );
        assert_eq!(status, expected, "{origin}: {answer}");
    }
    assert!(ui.config.join("instance.json").is_file());
}

#[test]
fn an_invalid_allowed_host_stops_the_start() {
    let error = start_with(false, &["https://ui.example.test"])
        .err()
        .unwrap();
    assert!(error.contains("--allowed-hosts"), "{error}");
}

/// Fails `FREE_FAILURES` logins as `client` (by `X-Forwarded-For`), then
/// tries the right login as `client` and as `other`.
fn lock_out(ui: &Running, client: &str, other: &str) -> (u16, ureq::http::HeaderMap, u16) {
    let code = || format!("{:06}", totp(&ui.secret, current_step()));
    let origin = ("Origin", ui.base.as_str());
    for _ in 0..FREE_FAILURES {
        let wrong = json!({"token": "nope", "code": code()});
        let headers = [origin, ("X-Forwarded-For", client)];
        assert_eq!(ui.send("POST", "/api/login", &headers, Some(wrong)).0, 401);
    }
    let right = || Some(json!({"token": "test-token-0123456", "code": code()}));
    let headers = [origin, ("X-Forwarded-For", client)];
    let (status, locked, _) = ui.send("POST", "/api/login", &headers, right());
    let headers = [origin, ("X-Forwarded-For", other)];
    (
        status,
        locked,
        ui.send("POST", "/api/login", &headers, right()).0,
    )
}

#[test]
fn a_locked_out_client_does_not_lock_out_the_owner() {
    // Behind a trusted proxy, X-Forwarded-For tells the clients apart.
    let ui = start_full(
        true,
        &["ui.example.test", "127.0.0.1"],
        vec!["127.0.0.1/32".parse().unwrap()],
        SecureCookie::Auto,
        None,
        false,
    )
    .unwrap();
    let (status, headers, owner) = lock_out(&ui, "203.0.113.7", "192.0.2.1");
    assert_eq!(status, 429);
    // Less the pause after each failure.
    let wait: u64 = headers["retry-after"].to_str().unwrap().parse().unwrap();
    assert!(wait > FIRST_LOCKOUT.as_secs() - 10 && wait <= FIRST_LOCKOUT.as_secs());
    assert_eq!(owner, 200, "the owner still gets in");

    // Without a trusted proxy the header counts for nothing: one client.
    let ui = start(true);
    let (status, _, other) = lock_out(&ui, "203.0.113.7", "192.0.2.1");
    assert_eq!((status, other), (429, 429));
}

/// Logs in to a new UI (which trusts `trusted_proxy`, if any, and marks
/// its cookie as `secure_cookie` says) with `headers`, then logs out;
/// returns both `Set-Cookie` values. All requests come from 127.0.0.1.
fn session_cookies(
    secure_cookie: SecureCookie,
    trusted_proxy: Option<&str>,
    headers: &[(&str, &str)],
) -> (String, String) {
    let trusted = trusted_proxy.map(|p| p.parse().unwrap()).into_iter();
    let ui = start_full(true, &[], trusted.collect(), secure_cookie, None, false).unwrap();
    let mut headers = headers.to_vec();
    headers.push(("Origin", &ui.base));
    let code = format!("{:06}", totp(&ui.secret, current_step()));
    let body = json!({"token": "test-token-0123456", "code": code});
    let (status, login, _) = ui.send("POST", "/api/login", &headers, Some(body));
    assert_eq!(status, 200);
    let (status, logout, _) = ui.send("POST", "/api/logout", &headers, None);
    assert_eq!(status, 204);
    let cookie = |h: &ureq::http::HeaderMap| h["set-cookie"].to_str().unwrap().to_owned();
    (cookie(&login), cookie(&logout))
}

fn secure(cookies: &(String, String)) -> (bool, bool) {
    let secure = |c: &str| c.split(';').any(|a| a.trim() == "Secure");
    (secure(&cookies.0), secure(&cookies.1))
}

#[test]
fn the_cookie_is_secure_when_a_trusted_proxy_forwards_https() {
    const HTTPS: (&str, &str) = ("X-Forwarded-Proto", "https");
    let auto = SecureCookie::Auto;
    // Directly over HTTP: no `Secure`, with or without trusted proxies.
    assert_eq!(secure(&session_cookies(auto, None, &[])), (false, false));
    let direct = session_cookies(auto, Some("127.0.0.1"), &[]);
    assert_eq!(secure(&direct), (false, false));
    assert!(
        direct.0.contains("HttpOnly; SameSite=Strict"),
        "{}",
        direct.0
    );
    // HTTPS by a trusted proxy's word.
    let proxied = session_cookies(auto, Some("127.0.0.1"), &[HTTPS]);
    assert_eq!(secure(&proxied), (true, true));
    let http = ("X-Forwarded-Proto", "http");
    let proxied = session_cookies(auto, Some("127.0.0.1"), &[http]);
    assert_eq!(secure(&proxied), (false, false));
    // The same header from a peer that is not a trusted proxy counts for
    // nothing.
    let spoofed = session_cookies(auto, Some("192.0.2.0/24"), &[HTTPS]);
    assert_eq!(secure(&spoofed), (false, false));
    assert_eq!(
        secure(&session_cookies(auto, None, &[HTTPS])),
        (false, false)
    );
}

#[test]
fn the_secure_cookie_setting_overrides_the_request() {
    const HTTPS: (&str, &str) = ("X-Forwarded-Proto", "https");
    let always = SecureCookie::Always;
    assert_eq!(secure(&session_cookies(always, None, &[])), (true, true));
    let never = SecureCookie::Never;
    let proxied = session_cookies(never, Some("127.0.0.1"), &[HTTPS]);
    assert_eq!(secure(&proxied), (false, false));
}

#[test]
fn the_task_area_is_served_next_to_the_configuration() {
    let ui = start(true);
    let host = ui.addr.to_string();

    let (config, config_body) = ui.raw("GET", "/", Some(&host), &[], "");
    let (pwa, pwa_body) = ui.raw("GET", "/pwa/", Some(&host), &[], "");

    assert_eq!((config, pwa), (200, 200));
    assert!(config_body.contains("<title>UI</title>"), "{config_body}");
    assert!(pwa_body.contains("<title>PWA</title>"), "{pwa_body}");
}

/// What the fake worker saw of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    line: String,
    authorization: String,
    if_match: String,
    body: String,
}

/// A worker that answers every request with the next of `answers` (status,
/// body, `ETag` or none) and keeps what it saw of each.
fn fake_worker(
    answers: Vec<(u16, &'static str, Option<&'static str>)>,
) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut answers = answers.into_iter();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let (mut authorization, mut if_match, mut length) = (String::new(), String::new(), 0);
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let Some((name, value)) = header.trim_end().split_once(':') else {
                    break;
                };
                let value = value.trim().to_owned();
                match name.to_ascii_lowercase().as_str() {
                    "authorization" => authorization = value,
                    "if-match" => if_match = value,
                    "content-length" => length = value.parse().unwrap(),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            log.lock().unwrap().push(Seen {
                line: line.trim_end().to_owned(),
                authorization,
                if_match,
                body: String::from_utf8(body).unwrap(),
            });
            let (status, body, etag) = answers.next().unwrap_or((500, "{}", None));
            let etag = etag.map_or_default(|e| format!("ETag: {e}\r\n"));
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{etag}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    (url, seen)
}

fn start_with_worker(
    answers: Vec<(u16, &'static str, Option<&'static str>)>,
) -> (Running, Arc<Mutex<Vec<Seen>>>) {
    let (url, seen) = fake_worker(answers);
    (
        start_full(true, &[], Vec::new(), SecureCookie::Auto, Some(&url), false).unwrap(),
        seen,
    )
}

const TASKS: &str = r#"{"tasks":[{"uid":"t@1","source":"todos","title":"Write","etag":"\"v1\"","categories":[],"controls":{"split":true},"effective":{"excluded":false,"context":"work","split":true,"travel_before_minutes":0,"travel_after_minutes":0},"warnings":[]}]}"#;
const ENTRY: &str = r#"{"uid":"t@1","source":"todos","title":"Write","etag":"\"v2\"","categories":[],"controls":{"split":false},"effective":{"excluded":false,"context":"work","split":false,"travel_before_minutes":0,"travel_after_minutes":0},"warnings":[]}"#;

#[test]
fn the_task_list_comes_from_the_worker_with_its_key() {
    // Arrange
    let (ui, seen) = start_with_worker(vec![(200, TASKS, None)]);
    let (cookie, _) = ui.login();

    // Act
    let (status, headers, body) = ui.send("GET", "/api/tasks", &[("Cookie", &cookie)], None);

    // Assert
    assert_eq!(status, 200);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(body, serde_json::from_str::<Value>(TASKS).unwrap());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].line, "GET /v1/tasks HTTP/1.1");
    assert_eq!(seen[0].authorization, format!("Bearer {}", "k".repeat(64)));
}

#[test]
fn a_change_of_controls_goes_to_the_worker_with_if_match() {
    // Arrange
    let (ui, seen) = start_with_worker(vec![(200, ENTRY, Some("\"w2\""))]);
    let (cookie, csrf) = ui.login();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
        ("If-Match", "\"v1\""),
    ];

    // Act: a UID with characters that must stay in one path segment.
    let (status, answer_headers, body) = ui.send(
        "PUT",
        "/api/tasks/t%401%2F%20x/controls",
        &headers,
        Some(json!({"split": "always", "day": null})),
    );

    // Assert
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["etag"], "\"v2\"");
    assert_eq!(answer_headers["etag"], "\"w2\"");
    let seen = seen.lock().unwrap();
    assert_eq!(
        *seen,
        vec![Seen {
            line: "PUT /v1/tasks/t%401%2F%20x/controls HTTP/1.1".to_owned(),
            authorization: format!("Bearer {}", "k".repeat(64)),
            if_match: "\"v1\"".to_owned(),
            body: r#"{"split":"always","day":null}"#.to_owned(),
        }]
    );
}

#[test]
fn the_workers_refusals_of_a_change_are_passed_on() {
    // Arrange: a stale ETag, too many changes, an unknown context.
    let (ui, seen) = start_with_worker(vec![
        (
            409,
            r#"{"error":"the to-do was changed meanwhile; read it again"}"#,
            None,
        ),
        (
            429,
            r#"{"error":"too many changes; try again in a minute"}"#,
            None,
        ),
        (
            400,
            r#"{"error":"no such context","path":"/context"}"#,
            None,
        ),
    ]);
    let (cookie, csrf) = ui.login();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
        ("If-Match", "\"v0\""),
    ];
    let put = || {
        ui.send(
            "PUT",
            "/api/tasks/t%401/controls",
            &headers,
            Some(json!({"context": "x"})),
        )
    };

    // Act
    let answers = [put(), put(), put()];

    // Assert
    let got: Vec<(u16, Value)> = answers
        .into_iter()
        .map(|(s, _, b)| (s, b["error"].clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            (409, json!("the to-do was changed meanwhile; read it again")),
            (429, json!("too many changes; try again in a minute")),
            (400, json!("no such context")),
        ]
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn a_change_of_controls_is_checked_before_it_reaches_the_worker() {
    // Arrange
    let (ui, seen) = start_with_worker(Vec::new());
    let (cookie, csrf) = ui.login();
    let path = "/api/tasks/t%401/controls";
    let all = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
        ("If-Match", "\"v1\""),
    ];
    let without = |name: &str| {
        all.iter()
            .copied()
            .filter(|(k, _)| *k != name)
            .collect::<Vec<_>>()
    };
    let ok = json!({"split": true});

    // Act and assert
    assert_eq!(
        ui.send("PUT", path, &without("Cookie"), Some(ok.clone())).0,
        401
    );
    assert_eq!(
        ui.send("PUT", path, &without("X-CSRF-Token"), Some(ok.clone()))
            .0,
        403
    );
    let foreign = [("Origin", "http://evil.test"), all[0], all[1], all[3]];
    assert_eq!(ui.send("PUT", path, &foreign, Some(ok.clone())).0, 403);
    let (status, _, body) = ui.send("PUT", path, &without("If-Match"), Some(ok.clone()));
    assert_eq!(
        (status, body["error"].as_str().unwrap().contains("If-Match")),
        (428, true)
    );
    let twice = [all[0], all[1], all[2], all[3], ("If-Match", "\"v2\"")];
    assert_eq!(ui.send("PUT", path, &twice, Some(ok.clone())).0, 428);
    assert_eq!(
        ui.send("PUT", path, &all, Some(json!({"colour": "red"}))).0,
        422
    );
    assert_eq!(
        ui.send("PUT", path, &all, Some(json!({"split": "yes"}))).0,
        422
    );
    let long = format!("/api/tasks/{}/controls", "u".repeat(2000));
    assert_eq!(ui.send("PUT", &long, &all, Some(ok.clone())).0, 404);
    assert_eq!(ui.send("POST", path, &all, Some(ok.clone())).0, 405);
    let big = json!({"context": "x".repeat(8 * 1024)});
    assert_eq!(ui.send_oversized("PUT", path, &all, &big), 413);
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing reached the worker"
    );
}

#[test]
fn resetting_a_to_do_and_rescheduling_a_block_go_to_the_worker() {
    // Arrange
    let (ui, seen) = start_with_worker(vec![(200, r#"{"deleted":2}"#, None), (204, "", None)]);
    let (cookie, csrf) = ui.login();
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
    ];

    // Act: UIDs with characters that must stay in one path segment.
    let (reset, _, body) = ui.send("POST", "/api/tasks/t%401%2F%20x/reset", &headers, None);
    let (deleted, _, _) = ui.send("DELETE", "/api/blocks/recupero-ab%2Fc-1", &headers, None);

    // Assert
    assert_eq!((reset, deleted), (200, 204));
    assert_eq!(body["deleted"], 2);
    let lines: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|s| s.line.clone())
        .collect();
    assert_eq!(
        lines,
        [
            "POST /v1/tasks/t%401%2F%20x/reset HTTP/1.1",
            "DELETE /v1/blocks/recupero-ab%2Fc-1 HTTP/1.1",
        ]
    );
}

#[test]
fn a_reset_or_reschedule_is_checked_before_it_reaches_the_worker() {
    // Arrange
    let (ui, seen) = start_with_worker(Vec::new());
    let (cookie, csrf) = ui.login();
    let all = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
    ];
    let foreign = [all[0], all[1], ("Origin", "http://evil.test")];
    let long = "u".repeat(2000);

    for (method, path) in [
        ("POST", "/api/tasks/t%401/reset".to_owned()),
        ("DELETE", "/api/blocks/recupero-1".to_owned()),
    ] {
        // Act and assert
        assert_eq!(ui.send(method, &path, &all[1..], None).0, 401, "{path}");
        assert_eq!(
            ui.send(method, &path, &[all[0], all[2]], None).0,
            403,
            "{path}"
        );
        assert_eq!(ui.send(method, &path, &foreign, None).0, 403, "{path}");
        assert_eq!(ui.send("GET", &path, &all, None).0, 405, "{path}");
    }
    let long_reset = format!("/api/tasks/{long}/reset");
    let long_block = format!("/api/blocks/{long}");
    assert_eq!(ui.send("POST", &long_reset, &all, None).0, 404);
    assert_eq!(ui.send("DELETE", &long_block, &all, None).0, 404);
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing reached the worker"
    );
}

/// A worker that answers `/v1/status` and `/v1/plan` with one block that
/// starts in ten minutes, to requests with its key; returns its URL.
fn widget_worker() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let now = jiff::Timestamp::now();
    let at = |minutes: i64| {
        (now + jiff::SignedDuration::from_mins(minutes))
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    };
    let status = json!({
        "schema_version": 2,
        "updated_at": at(0),
        "worker": {"version": "9.9.9", "started_at": at(-60)},
        "config": {"state": "ok", "missing_secrets": []},
        "sync": {"last_sync_at": at(-1), "task_count": 5, "open_task_count": 4, "sources": []},
        "plan": {"planned_at": at(-1), "horizon_end": at(600), "scheduled_task_count": 3,
                 "conflict_count": 1, "deferred_task_count": 2, "overdue_task_count": 0,
                 "calendars": [], "conflicts": []}
    })
    .to_string();
    let plan = json!({
        "planned_at": at(-1), "horizon_end": at(600), "timezone": "UTC",
        "blocks": [{"task": "t1", "title": "Write report", "context": "work",
                    "start": at(10), "end": at(40)}],
        "busy": [], "tasks": []
    })
    .to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut head = Vec::new();
            let mut byte = [0; 1];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).to_lowercase();
            let (code, body) = if !head.contains(&format!("bearer {}", "k".repeat(64))) {
                (401, "{}")
            } else if head.starts_with("get /v1/status ") {
                (200, status.as_str())
            } else if head.starts_with("get /v1/plan ") {
                (200, plan.as_str())
            } else {
                (404, "{}")
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

#[test]
fn the_widget_summary_needs_its_own_token_and_nothing_else() {
    // Arrange
    let worker = widget_worker();
    let ui = start_full(
        true,
        &[],
        Vec::new(),
        SecureCookie::Auto,
        Some(&worker),
        true,
    )
    .unwrap();
    let bearer = format!("Bearer {WIDGET_TOKEN}");
    let (cookie, _) = ui.login();

    // Act
    let (without, without_headers, _) = ui.send("GET", "/api/widget", &[], None);
    let (session, _, _) = ui.send("GET", "/api/widget", &[("Cookie", &cookie)], None);
    let (wrong, _, _) = ui.send(
        "GET",
        "/api/widget",
        &[("Authorization", "Bearer widget-token-but-not-the-right-one")],
        None,
    );
    let (ok, headers, body) = ui.send("GET", "/api/widget", &[("Authorization", &bearer)], None);
    let (elsewhere, _, _) = ui.send("GET", "/api/config", &[("Authorization", &bearer)], None);
    let (post, _, _) = ui.send(
        "POST",
        "/api/widget",
        &[("Authorization", &bearer)],
        Some(json!({})),
    );

    // Assert
    assert_eq!((without, session, wrong), (401, 401, 401));
    assert_eq!(without_headers["www-authenticate"], "Bearer");
    assert_eq!(ok, 200, "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(body["state"], "ok");
    assert_eq!(body["version"], "9.9.9");
    assert_eq!(body["next_block"]["title"], "Write report");
    assert_eq!(body["open_tasks"], 4);
    assert_eq!(body["deferred_tasks"], 2);
    assert_eq!(body["conflicts"], 1);
    assert_eq!(elsewhere, 401, "the widget token opens nothing else");
    assert_eq!(post, 405);
}

#[test]
fn the_widget_summary_is_off_without_a_token_file() {
    let ui = start(false);

    let (status, _, _) = ui.send(
        "GET",
        "/api/widget",
        &[("Authorization", &format!("Bearer {WIDGET_TOKEN}"))],
        None,
    );

    assert_eq!(status, 404);
}

#[test]
fn the_widget_summary_says_when_the_worker_is_not_there() {
    // Nothing listens on port 9.
    let ui = start_full(true, &[], Vec::new(), SecureCookie::Auto, None, true).unwrap();

    let (status, _, body) = ui.send(
        "GET",
        "/api/widget",
        &[("Authorization", &format!("Bearer {WIDGET_TOKEN}"))],
        None,
    );

    assert_eq!(status, 502);
    assert_eq!(body["error"], "the worker is not reachable");
}

/// A file of the site as it travels: status, headers and the bytes, which
/// the client does not decode.
fn fetch(
    ui: &Running,
    path: &str,
    headers: &[(&str, &str)],
) -> (u16, ureq::http::HeaderMap, String) {
    let mut request = ui.agent.get(format!("{}{path}", ui.base));
    for (k, v) in headers {
        request = request.header(*k, *v);
    }
    let mut response = request.call().unwrap();
    let body = response.body_mut().read_to_string().unwrap();
    (response.status().as_u16(), response.headers().clone(), body)
}

#[test]
fn the_copy_of_a_file_follows_accept_encoding() {
    let ui = start(false);

    for (accept, encoding, bytes) in [
        ("gzip, deflate, br, zstd", Some("br"), "br copy"),
        ("br;q=0.5, gzip", Some("gzip"), "gzip copy"),
        ("GZIP", Some("gzip"), "gzip copy"),
        ("*", Some("br"), "br copy"),
        ("br;q=0, *", Some("gzip"), "gzip copy"),
        ("br;q=0, gzip;q=0", None, APP_JS),
        ("zstd, identity", None, APP_JS),
    ] {
        let (status, headers, body) = fetch(&ui, "/app.js", &[("Accept-Encoding", accept)]);

        assert_eq!((status, body.as_str()), (200, bytes), "{accept}");
        let sent = headers.get("content-encoding").map(|v| v.to_str().unwrap());
        assert_eq!(sent, encoding, "{accept}");
        assert_eq!(headers["vary"], "Accept-Encoding");
        assert_eq!(headers["cache-control"], "no-cache");
        assert_eq!(headers["content-type"], "text/javascript; charset=utf-8");
    }
    let (_, headers, body) = fetch(&ui, "/app.js", &[]);
    assert_eq!(body, APP_JS);
    assert!(!headers.contains_key("content-encoding"));
}

#[test]
fn images_and_fonts_have_no_compressed_variant() {
    let ui = start(false);

    for path in ["/logo.png", "/font.woff2"] {
        let (status, headers, body) = fetch(&ui, path, &[("Accept-Encoding", "br, gzip")]);

        assert_eq!((status, body.as_str()), (200, APP_JS), "{path}");
        assert!(!headers.contains_key("content-encoding"), "{path}");
        assert!(!headers.contains_key("vary"), "{path}");
        assert!(headers.contains_key("etag"), "{path}");
    }
    // The copies themselves are not files of the site.
    assert_eq!(fetch(&ui, "/app.js.gz", &[]).0, 404);
    assert_eq!(fetch(&ui, "/app.js.br", &[]).0, 404);
}

#[test]
fn a_matching_if_none_match_is_answered_with_304_and_no_body() {
    let ui = start(false);
    let etag = |accept: &str| {
        let (_, headers, _) = fetch(&ui, "/app.js", &[("Accept-Encoding", accept)]);
        headers["etag"].to_str().unwrap().to_owned()
    };
    let (plain, brotli) = (etag("identity"), etag("br"));
    // Each representation has its own strong tag.
    assert_ne!(plain, brotli);

    for tags in [
        brotli.clone(),
        format!("W/{brotli}"),
        format!("\"other\", {brotli}"),
        "*".to_owned(),
    ] {
        let (status, headers, body) = fetch(
            &ui,
            "/app.js",
            &[("Accept-Encoding", "br"), ("If-None-Match", &tags)],
        );

        assert_eq!((status, body.as_str()), (304, ""), "{tags}");
        assert_eq!(headers["etag"], brotli.as_str(), "{tags}");
        assert_eq!(headers["vary"], "Accept-Encoding", "{tags}");
        assert_eq!(headers["cache-control"], "no-cache", "{tags}");
    }
    // The tag of another representation does not match.
    let (status, _, body) = fetch(
        &ui,
        "/app.js",
        &[("Accept-Encoding", "br"), ("If-None-Match", &plain)],
    );
    assert_eq!((status, body.as_str()), (200, "br copy"));
}
