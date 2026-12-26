//! Drives a running UI and worker over HTTP against the sandbox
//! (github.com/schreibtischhelden/caldav-sandbox-baikal):
//! login with token and TOTP, a connection test, a preview, saving a
//! configuration, the worker taking it up and planning, a conflicting save
//! and the backups.
//!
//! Needs `RECUPERO_WEB_URL`, `RECUPERO_WEB_TOKEN`, `RECUPERO_WEB_TOTP` (base32),
//! `RECUPERO_SANDBOX_URL`, `RECUPERO_SANDBOX_USER`, the sandbox password as
//! `RECUPERO_SANDBOX_PASSWORD` (for the test of the unsaved account) and in
//! the worker's secrets directory as `RECUPERO_SANDBOX_SECRET_FILE`.
//! The configuration it saves has `writing.dry_run`, so nothing is written
//! to the sandbox.

use std::env;
use std::time::{Duration, Instant};

use recupero_web::auth::{base32_decode, current_step, totp};
use serde_json::{Value, json};
use ureq::Agent;

fn var(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

struct Ui {
    base: String,
    agent: Agent,
    cookie: String,
    csrf: String,
}

impl Ui {
    fn call(&self, method: &str, path: &str, body: Option<&Value>, csrf: bool) -> (u16, Value) {
        let url = format!("{}{path}", self.base);
        let origin = self.base.trim_end_matches('/');
        let result = match method {
            "GET" => self.agent.get(&url).header("Cookie", &self.cookie).call(),
            "DELETE" => self
                .agent
                .delete(&url)
                .header("Cookie", &self.cookie)
                .header("Origin", origin)
                .header("X-CSRF-Token", if csrf { &self.csrf } else { "" })
                .call(),
            m => {
                let request = if m == "PUT" {
                    self.agent.put(&url)
                } else {
                    self.agent.post(&url)
                };
                request
                    .header("Cookie", &self.cookie)
                    .header("Origin", origin)
                    .header("X-CSRF-Token", if csrf { &self.csrf } else { "" })
                    .header("Content-Type", "application/json")
                    .send(body.unwrap_or(&Value::Null).to_string())
            }
        };
        let mut response = result.unwrap();
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

fn wait_for(what: &str, limit: Duration, mut check: impl FnMut() -> bool) {
    let start = Instant::now();
    while !check() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_secs(2));
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario against the running services, best read in order"
)]
fn configures_and_observes_the_worker_through_the_ui() {
    let base = var("RECUPERO_WEB_URL");
    let agent: Agent = Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .new_agent();
    let mut ui = Ui {
        base: base.trim_end_matches('/').to_owned(),
        agent,
        cookie: String::new(),
        csrf: String::new(),
    };

    // Not logged in: the API refuses, the session says so.
    let (status, session) = ui.call("GET", "/api/session", None, false);
    assert_eq!(status, 200);
    assert_eq!(session["auth"], "totp");
    assert_eq!(session["authenticated"], false);
    assert_eq!(ui.call("GET", "/api/config", None, false).0, 401);

    // Wrong code, then the right one.
    let secret = base32_decode(&var("RECUPERO_WEB_TOTP")).unwrap();
    let wrong = json!({"token": var("RECUPERO_WEB_TOKEN"), "code": "000000"});
    assert_eq!(ui.call("POST", "/api/login", Some(&wrong), false).0, 401);
    let code = format!("{:06}", totp(&secret, current_step()));
    let mut response = ui
        .agent
        .post(format!("{}/api/login", ui.base))
        .header("Origin", &ui.base)
        .header("Content-Type", "application/json")
        .send(json!({"token": var("RECUPERO_WEB_TOKEN"), "code": code}).to_string())
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let set_cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    ui.cookie = set_cookie.split(';').next().unwrap().to_owned();
    let login: Value =
        serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap();
    ui.csrf = login["csrf"].as_str().unwrap().to_owned();

    // Security headers on pages and API.
    let page = ui.agent.get(format!("{}/", ui.base)).call().unwrap();
    let csp = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(csp.contains("script-src 'self'") && csp.contains("frame-ancestors 'none'"));

    // The connection test of the account before it is saved, with the
    // password typed once, lists the sandbox's calendars.
    let account = json!({
        "id": "sandbox",
        "type": "caldav",
        "url": var("RECUPERO_SANDBOX_URL"),
        "username": var("RECUPERO_SANDBOX_USER"),
        "password": {"secret_file": var("RECUPERO_SANDBOX_SECRET_FILE")},
    });
    let new_account = json!({"new_account": {
        "url": var("RECUPERO_SANDBOX_URL"),
        "username": var("RECUPERO_SANDBOX_USER"),
        "password": var("RECUPERO_SANDBOX_PASSWORD"),
    }});
    let (status, test) = ui.call("POST", "/api/caldav-test", Some(&new_account), true);
    assert_eq!(status, 200, "{test}");
    assert_eq!(test["auth_ok"], true, "{test}");
    assert!(test["error"].is_null(), "{test}");
    let collections = test["collections"].as_array().unwrap();
    let target = collections
        .iter()
        .find(|c| c["events"] == true)
        .expect("a calendar for events")["path"]
        .as_str()
        .unwrap()
        .to_owned();

    let instance = json!({
        "schema_version": 3,
        "timezone": "Europe/Berlin",
        "accounts": [account],
        "task_sources": [{"id": "todos", "account": "sandbox"}],
        "calendars": [{"id": "main", "account": "sandbox", "collection": target, "role": "target"}],
        "writing": {"dry_run": true},
    });

    // An invalid change is refused with the path of the problem.
    let mut bad = instance.clone();
    bad["timezone"] = json!("Nowhere/Town");
    let (status, error) = ui.call(
        "POST",
        "/api/validate",
        Some(&json!({"instance": bad})),
        true,
    );
    assert_eq!(status, 200);
    assert_eq!(error["ok"], false);
    assert_eq!(error["path"], "/timezone");

    // Not saved yet: neither a test by id nor a preview uses the secret.
    let by_id = json!({"account": "sandbox"});
    assert_eq!(
        ui.call("POST", "/api/caldav-test", Some(&by_id), true).0,
        422
    );
    let (status, refused) = ui.call(
        "POST",
        "/api/preview",
        Some(&json!({"instance": instance})),
        true,
    );
    assert_eq!(status, 422, "{refused}");
    assert_eq!(refused["path"], "/accounts/0");

    // Without the CSRF token nothing is saved.
    let (_, current) = ui.call("GET", "/api/config", None, false);
    let base_hash = current["hash"].clone();
    let save = json!({"instance": instance, "base_hash": base_hash});
    assert_eq!(ui.call("PUT", "/api/config", Some(&save), false).0, 403);

    let (status, saved) = ui.call("PUT", "/api/config", Some(&save), true);
    assert_eq!(status, 200, "{saved}");
    let hash = saved["hash"].as_str().unwrap().to_owned();

    // Saved, the account is tested by id with its secret file.
    let (status, test) = ui.call("POST", "/api/caldav-test", Some(&by_id), true);
    assert_eq!(status, 200, "{test}");
    assert_eq!(test["auth_ok"], true, "{test}");

    // The preview plans the sandbox's to-dos with titles.
    let (status, preview) = ui.call(
        "POST",
        "/api/preview",
        Some(&json!({"instance": instance})),
        true,
    );
    assert_eq!(status, 200, "{preview}");
    let tasks = preview["tasks"].as_array().unwrap();
    assert!(!tasks.is_empty(), "{preview}");
    assert!(
        tasks
            .iter()
            .all(|t| t["title"].as_str().is_some_and(|s| !s.is_empty()))
    );

    // The worker takes it up, reads the sources and plans.
    wait_for(
        "the worker to load the configuration",
        Duration::from_secs(90),
        || {
            let (status, s) = ui.call("GET", "/api/status", None, false);
            status == 200
                && s["config"]["active_hash"] == hash.as_str()
                && s["plan"]["planned_at"].is_string()
                && s["sync"]["last_success_at"].is_string()
        },
    );
    wait_for("the plan with titles", Duration::from_secs(30), || {
        let (status, plan) = ui.call("GET", "/api/plan", None, false);
        status == 200 && plan["tasks"].as_array().is_some_and(|t| !t.is_empty())
    });

    // A save from a stale state conflicts and shows the file as it is;
    // forced, it goes through and the old file is kept as a backup.
    let stale = json!({"instance": instance, "base_hash": base_hash});
    let (status, conflict) = ui.call("PUT", "/api/config", Some(&stale), true);
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["current"]["hash"], hash.as_str());
    // Changed, as a save that changes nothing makes no backup.
    let mut changed = instance.clone();
    changed["timezone"] = json!("Etc/GMT-1");
    let forced = json!({"instance": changed, "base_hash": base_hash, "force": true});
    assert_eq!(ui.call("PUT", "/api/config", Some(&forced), true).0, 200);
    let (_, backups) = ui.call("GET", "/api/backups", None, false);
    let name = backups[0]["name"].as_str().unwrap().to_owned();
    let (status, backup) = ui.call("GET", &format!("/api/backups/{name}"), None, false);
    assert_eq!(status, 200);
    assert!(backup["text"].as_str().unwrap().contains("dry_run"));
    assert_eq!(
        ui.call("DELETE", &format!("/api/backups/{name}"), None, true)
            .0,
        204
    );

    assert_eq!(ui.call("POST", "/api/logout", None, true).0, 204);
    assert_eq!(ui.call("GET", "/api/config", None, false).0, 401);
}
