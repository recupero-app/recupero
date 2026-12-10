//! The UI over HTTP, in process: login, CSRF and origin checks, security
//! headers, saving with conflicts and backups, and a worker that is not
//! there.

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;

use recupero_ui::auth::{base32, current_step, random, totp};
use recupero_ui::{Options, build, serve};
use serde_json::{Value, json};
use ureq::Agent;

struct Running {
    _dir: tempfile::TempDir,
    config: PathBuf,
    base: String,
    agent: Agent,
    /// The TOTP secret of the login, new for every run.
    secret: Vec<u8>,
}

fn start(login: bool) -> Running {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    let site = dir.path().join("site");
    let state = dir.path().join("state");
    for d in [&config, &site, &state] {
        fs::create_dir(d).unwrap();
    }
    fs::write(site.join("index.html"), "<!doctype html><title>UI</title>").unwrap();
    fs::write(dir.path().join("token"), "test-token\n").unwrap();
    let secret = random(20);
    fs::write(dir.path().join("totp"), base32(&secret)).unwrap();
    let options = Options {
        addr: "127.0.0.1:0".parse().unwrap(),
        config_dir: config.clone(),
        state_dir: state,
        site_dir: site,
        // Nothing listens there.
        worker_url: "http://127.0.0.1:9".to_owned(),
        login: login.then(|| {
            (
                Some(dir.path().join("token")),
                Some(dir.path().join("totp")),
            )
        }),
        secure_cookie: false,
    };
    let app = build(&options).unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<SocketAddr>();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind(options.addr).await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            serve(listener, app).await.unwrap();
        });
    });
    let addr = rx.recv().unwrap();
    Running {
        _dir: dir,
        config,
        base: format!("http://{addr}"),
        agent: Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .new_agent(),
        secret,
    }
}

impl Running {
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
            Some(json!({"token": "test-token", "code": code})),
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
    let foreign = json!({"token": "test-token", "code": code});
    assert_eq!(
        ui.send(
            "POST",
            "/api/login",
            &[("Origin", "https://evil.example")],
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

    // A body above the limit is refused before it is looked at. The bodies
    // are only a little larger than the limits, so that the client has sent
    // them whole before the early answer closes the connection.
    let big = json!({"text": "x".repeat(1024 * 1024 + 1024)});
    let headers = [
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", csrf.as_str()),
        ("Origin", ui.base.as_str()),
    ];
    assert_eq!(ui.send("PUT", "/api/config", &headers, Some(big)).0, 413);
    assert_eq!(
        ui.send(
            "POST",
            "/api/login",
            &[],
            Some(json!({"token": "x".repeat(8 * 1024), "code": "000000"}))
        )
        .0,
        413
    );
}
