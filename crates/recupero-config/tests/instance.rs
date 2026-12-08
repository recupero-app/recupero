use recupero_config::{ConfigError, Instance, diff, parse};
use serde_json::{Value, json};

const EXAMPLE: &str = include_str!("example.json");

type Change = fn(&mut Value);

fn example() -> Value {
    serde_json::from_str(EXAMPLE).unwrap()
}

fn parse_value(value: &Value) -> Result<Instance, ConfigError> {
    parse(value.to_string().as_bytes())
}

/// Parses the example after `change` has modified it and returns the error.
fn error_after(change: impl FnOnce(&mut Value)) -> ConfigError {
    let mut value = example();
    change(&mut value);
    parse_value(&value).expect_err("the modified example must be rejected")
}

#[test]
fn example_is_valid_and_round_trips() {
    let instance = parse(EXAMPLE.as_bytes()).unwrap();
    assert_eq!(instance.accounts.len(), 1);
    assert_eq!(instance.calendars.len(), 2);
    let again = parse(&serde_json::to_vec(&instance).unwrap()).unwrap();
    assert_eq!(instance, again);
}

#[test]
fn minimal_document_is_valid() {
    let instance = parse(br#"{"schema_version": 1, "timezone": "UTC"}"#).unwrap();
    assert_eq!(instance.accounts.len(), 0);
}

#[test]
fn syntax_errors_have_no_path() {
    let error = parse(b"{ not json").unwrap_err();
    assert_eq!(error.path, None);
}

#[test]
fn schema_version_is_checked_first() {
    let error = parse(br#"{"timezone": "UTC"}"#).unwrap_err();
    assert_eq!(error.path.as_deref(), Some("/schema_version"));

    // A newer document is reported as such, even if it has unknown fields.
    let error = error_after(|v| {
        v["schema_version"] = json!(2);
        v["future_field"] = json!(true);
    });
    assert_eq!(error.path.as_deref(), Some("/schema_version"));
    assert!(error.message.contains("newer"), "{error}");

    for bad in [json!(0), json!("1"), json!(1.5), json!(-1)] {
        let error = error_after(|v| v["schema_version"] = bad);
        assert_eq!(error.path.as_deref(), Some("/schema_version"));
    }
}

#[test]
fn unknown_fields_are_rejected() {
    let error = error_after(|v| v["time_zone"] = json!("UTC"));
    assert!(error.message.contains("time_zone"), "{error}");

    let error = error_after(|v| v["calendars"][1]["colour"] = json!("red"));
    assert!(error.message.contains("colour"), "{error}");

    let error = error_after(|v| v["accounts"][0]["password"]["value"] = json!("x"));
    assert!(error.message.contains("value"), "{error}");
}

#[test]
fn type_errors_point_at_the_value() {
    let error = error_after(|v| v["calendars"][1]["role"] = json!("owner"));
    assert_eq!(error.path.as_deref(), Some("/calendars/1/role"));

    let error = error_after(|v| v["accounts"][0]["type"] = json!("exchange"));
    assert!(error.message.contains("exchange"), "{error}");
}

#[test]
fn secrets_cannot_be_inlined_or_leave_the_directory() {
    let error = error_after(|v| v["accounts"][0]["password"] = json!("hunter2"));
    // Accounts are tagged by `type`, so serde reports type errors inside one
    // at the account itself.
    assert_eq!(error.path.as_deref(), Some("/accounts/0"));
    assert!(error.message.contains("hunter2"), "{error}");

    let error = error_after(|v| v["accounts"][0]["password"]["secret_file"] = json!("../pw"));
    assert_eq!(
        error.path.as_deref(),
        Some("/accounts/0/password/secret_file")
    );
}

#[test]
fn semantic_errors_point_at_the_value() {
    let cases: [(&str, Change); 10] = [
        ("/timezone", |v| {
            v["timezone"] = json!("Europe/Atlantis");
        }),
        ("/accounts/0/url", |v| {
            v["accounts"][0]["url"] = json!("ftp://x");
        }),
        ("/accounts/0/id", |v| {
            v["accounts"][0]["id"] = json!("Home");
        }),
        ("/calendars/1/id", |v| {
            v["calendars"][1]["id"] = json!("main");
        }),
        ("/task_sources/0/account", |v| {
            v["task_sources"][0]["account"] = json!("office");
        }),
        ("/calendars/0/account", |v| {
            v["calendars"][0]["account"] = json!("office");
        }),
        ("/calendars/0/collection", |v| {
            v["calendars"][0]["collection"] = json!("personal");
        }),
        ("/task_sources/0/collection", |v| {
            v["task_sources"][0]["collection"] = json!("tasks");
        }),
        ("/sync/interval_seconds", |v| {
            v["sync"]["interval_seconds"] = json!(29);
        }),
        ("/sync/interval_seconds", |v| {
            v["sync"]["interval_seconds"] = json!(86_401);
        }),
    ];
    for (path, change) in cases {
        let error = error_after(change);
        assert_eq!(error.path.as_deref(), Some(path), "{error}");
    }
}

#[test]
fn diff_reports_only_what_differs() {
    let old = parse(EXAMPLE.as_bytes()).unwrap();

    let first = diff(None, &old);
    assert_eq!(first.accounts.added, ["home"]);
    assert_eq!(first.calendars.added, ["main", "work"]);

    assert!(diff(Some(&old), &old).is_empty());

    let mut value = example();
    value["calendars"][1]["collection"] = json!("/calendars/alex/office/");
    value["calendars"].as_array_mut().unwrap().remove(0);
    value["task_sources"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "chores", "account": "home", "collection": "/c/"}));
    let new = parse_value(&value).unwrap();

    let changes = diff(Some(&old), &new);
    assert!(!changes.timezone_changed);
    assert!(changes.accounts.is_empty());
    assert_eq!(changes.task_sources.added, ["chores"]);
    assert_eq!(changes.calendars.changed, ["work"]);
    assert_eq!(changes.calendars.removed, ["main"]);
}

#[test]
fn task_source_without_collection_means_discovery() {
    let mut value = example();
    value["task_sources"][0]
        .as_object_mut()
        .unwrap()
        .remove("collection");
    let instance = parse_value(&value).unwrap();
    assert_eq!(instance.task_sources[0].collection, None);
    // An omitted collection stays omitted when written back.
    let written = serde_json::to_value(&instance).unwrap();
    assert!(written["task_sources"][0].get("collection").is_none());
}

#[test]
fn sync_interval_has_a_default_and_is_diffed() {
    let old = parse(br#"{"schema_version": 1, "timezone": "UTC"}"#).unwrap();
    assert_eq!(old.sync.interval_seconds, 300);
    let new =
        parse(br#"{"schema_version": 1, "timezone": "UTC", "sync": {"interval_seconds": 60}}"#)
            .unwrap();
    let changes = diff(Some(&old), &new);
    assert!(changes.sync_changed);
    assert!(!changes.is_empty());
    let same = parse(br#"{"schema_version": 1, "timezone": "UTC", "sync": {}}"#).unwrap();
    assert!(diff(Some(&old), &same).is_empty());
}
