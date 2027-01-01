use recupero_config::{BusyMode, ConfigError, Instance, Planning, diff, parse};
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
    assert_eq!(instance.calendars.len(), 4);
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
        v["schema_version"] = json!(5);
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
    let error = error_after(|v| v["accounts"][0]["password"] = json!("zq7-test-secret"));
    // Accounts are tagged by `type`, so serde reports type errors inside one
    // at the account itself.
    assert_eq!(error.path.as_deref(), Some("/accounts/0"));
    assert!(error.message.contains("zq7-test-secret"), "{error}");

    let error = error_after(|v| v["accounts"][0]["password"]["secret_file"] = json!("../pw"));
    assert_eq!(
        error.path.as_deref(),
        Some("/accounts/0/password/secret_file")
    );
}

#[test]
fn semantic_errors_point_at_the_value() {
    let cases: [(&str, Change); 14] = [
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
            v["sync"]["interval_seconds"] = json!(9);
        }),
        ("/sync/interval_seconds", |v| {
            v["sync"]["interval_seconds"] = json!(86_401);
        }),
        ("/sync/quiet_interval_seconds", |v| {
            v["sync"] = json!({"interval_seconds": 60, "quiet_interval_seconds": 30});
        }),
        ("/sync/debounce_seconds", |v| {
            v["sync"]["debounce_seconds"] = json!(301);
        }),
        ("/planning/freeze_minutes", |v| {
            v["planning"]["freeze_minutes"] = json!(241);
        }),
        ("/calendars/1/role", |v| {
            v["calendars"][1]["role"] = json!("target");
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
    assert_eq!(
        first.calendars.added,
        ["main", "work", "birthdays", "holidays"]
    );
    assert!(first.planning_changed);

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
    assert_eq!(
        (
            old.sync.interval_seconds,
            old.sync.quiet_interval_seconds,
            old.sync.debounce_seconds
        ),
        (30, 300, 10)
    );
    assert!(!old.writing.dry_run);
    assert_eq!(old.planning.freeze_minutes, 30);
    assert!(old.planning.rebook_unfinished);
    assert_eq!(old.target(), None);
    let new =
        parse(br#"{"schema_version": 1, "timezone": "UTC", "sync": {"interval_seconds": 60}}"#)
            .unwrap();
    let changes = diff(Some(&old), &new);
    assert!(changes.sync_changed);
    assert!(!changes.is_empty());
    let same = parse(br#"{"schema_version": 1, "timezone": "UTC", "sync": {}}"#).unwrap();
    assert!(diff(Some(&old), &same).is_empty());
    let dry = parse(br#"{"schema_version": 1, "timezone": "UTC", "writing": {"dry_run": true}}"#)
        .unwrap();
    let changes = diff(Some(&old), &dry);
    assert!(changes.writing_changed && !changes.sync_changed);
}

#[test]
fn planning_has_defaults_when_missing() {
    let instance = parse(br#"{"schema_version": 1, "timezone": "UTC"}"#).unwrap();
    let planning = &instance.planning;
    assert_eq!(*planning, Planning::default());
    assert_eq!(planning.horizon_days, 14);
    assert_eq!(planning.default_duration_minutes, 30);
    assert_eq!(planning.min_block_minutes, 15);
    assert_eq!(planning.buffer_minutes, 10);
    assert!(planning.split.enabled);
    assert_eq!(planning.split.min_part_minutes, 30);
    assert_eq!(planning.contexts.len(), 0);
    assert_eq!(planning.categories.len(), 0);

    // Missing fields inside a present block get their defaults too.
    let partial = parse(
        br#"{"schema_version": 1, "timezone": "UTC", "planning": {"split": {"enabled": false}}}"#,
    )
    .unwrap();
    assert!(!partial.planning.split.enabled);
    assert_eq!(partial.planning.split.min_part_minutes, 30);
    assert_eq!(partial.planning.horizon_days, 14);
}

#[test]
fn example_planning_is_read() {
    let instance = parse(EXAMPLE.as_bytes()).unwrap();
    let busy: Vec<BusyMode> = instance.calendars.iter().map(|c| c.busy).collect();
    assert_eq!(
        busy,
        [
            BusyMode::Auto,
            BusyMode::Auto,
            BusyMode::Never,
            BusyMode::Always
        ]
    );

    let planning = &instance.planning;
    assert_eq!(planning.contexts.len(), 2);
    let work = &planning.contexts[0];
    assert_eq!(work.id.as_str(), "work");
    assert!(work.default);
    let monday = work.hours.day(0).unwrap();
    assert_eq!(monday.max_minutes, Some(510));
    assert_eq!(
        monday.windows[0].start.to_civil(),
        jiff::civil::time(8, 0, 0, 0)
    );
    assert!(work.hours.day(5).is_none());
    assert!(work.hours.day(7).is_none());
    assert_eq!(work.calendars[0].as_str(), "work");

    let private = &planning.contexts[1];
    assert!(!private.default);
    assert_eq!(
        private.hours.day(5).unwrap().windows[0].end.to_civil(),
        jiff::civil::time(16, 0, 0, 0)
    );
    assert!(private.hours.day(6).is_none());

    assert_eq!(planning.categories[0].name, "Call");
    assert_eq!(planning.categories[0].split, Some(false));
    assert_eq!(planning.categories[1].priority, Some(3));
}

#[test]
fn clock_time_24_00_is_end_of_day() {
    let mut value = example();
    value["planning"]["contexts"][1]["hours"]["sun"] =
        json!({"windows": [{"start": "00:00", "end": "24:00"}]});
    let instance = parse_value(&value).unwrap();
    let sunday = instance.planning.contexts[1].hours.day(6).unwrap();
    assert_eq!(sunday.windows[0].start.to_civil(), jiff::civil::Time::MIN);
    assert_eq!(sunday.windows[0].end.to_civil(), jiff::civil::Time::MAX);
}

#[test]
fn planning_round_trips_without_spurious_fields() {
    let instance = parse(EXAMPLE.as_bytes()).unwrap();
    let written = serde_json::to_value(&instance).unwrap();
    // Omitted optional values stay omitted.
    assert!(
        written["planning"]["contexts"][1]["hours"]
            .get("sun")
            .is_none()
    );
    assert!(
        written["planning"]["contexts"][1]["hours"]["mon"]
            .get("max_minutes")
            .is_none()
    );
    assert!(
        written["planning"]["categories"][0]
            .get("priority")
            .is_none()
    );
    let again = parse_value(&written).unwrap();
    assert_eq!(instance, again);
}

#[test]
fn planning_settings_errors_point_at_the_value() {
    let cases: [(&str, Change); 12] = [
        ("/planning/horizon_days", |v| {
            v["planning"]["horizon_days"] = json!(0);
        }),
        ("/planning/horizon_days", |v| {
            v["planning"]["horizon_days"] = json!(91);
        }),
        ("/planning/default_duration_minutes", |v| {
            v["planning"]["default_duration_minutes"] = json!(0);
        }),
        ("/planning/default_duration_minutes", |v| {
            v["planning"]["default_duration_minutes"] = json!(1441);
        }),
        ("/planning/min_block_minutes", |v| {
            v["planning"]["min_block_minutes"] = json!(4);
        }),
        ("/planning/min_block_minutes", |v| {
            v["planning"]["min_block_minutes"] = json!(481);
        }),
        ("/planning/buffer_minutes", |v| {
            v["planning"]["buffer_minutes"] = json!(241);
        }),
        ("/planning/split/min_part_minutes", |v| {
            v["planning"]["split"]["min_part_minutes"] = json!(4);
        }),
        ("/planning/split/min_part_minutes", |v| {
            v["planning"]["split"]["min_part_minutes"] = json!(1441);
        }),
        ("/planning/contexts/1/id", |v| {
            v["planning"]["contexts"][1]["id"] = json!("work");
        }),
        ("/planning/contexts/1/id", |v| {
            v["planning"]["contexts"][1]["id"] = json!("Private");
        }),
        ("/planning/contexts/1/default", |v| {
            v["planning"]["contexts"][1]["default"] = json!(true);
        }),
    ];
    for (path, change) in cases {
        let error = error_after(change);
        assert_eq!(error.path.as_deref(), Some(path), "{error}");
    }
}

#[test]
fn planning_hours_and_rules_errors_point_at_the_value() {
    let cases: [(&str, Change); 22] = [
        ("/planning/contexts/0/hours/mon/windows/0/start", |v| {
            v["planning"]["contexts"][0]["hours"]["mon"]["windows"][0]["start"] = json!("8:00");
        }),
        ("/planning/contexts/0/hours/mon/windows/0/end", |v| {
            v["planning"]["contexts"][0]["hours"]["mon"]["windows"][0]["end"] = json!("24:01");
        }),
        ("/planning/contexts/0/hours/tue/windows/0/end", |v| {
            v["planning"]["contexts"][0]["hours"]["tue"]["windows"][0]["end"] = json!("25:00");
        }),
        ("/planning/contexts/0/hours/wed/windows/0/start", |v| {
            v["planning"]["contexts"][0]["hours"]["wed"]["windows"][0]["start"] = json!("08:60");
        }),
        ("/planning/contexts/0/hours/mon/windows/1/end", |v| {
            v["planning"]["contexts"][0]["hours"]["mon"]["windows"] = json!([
                {"start": "08:00", "end": "12:00"},
                {"start": "13:00", "end": "13:00"}
            ]);
        }),
        ("/planning/contexts/0/hours/fri/windows/0/end", |v| {
            v["planning"]["contexts"][0]["hours"]["fri"]["windows"][0]["end"] = json!("07:00");
        }),
        ("/planning/contexts/1/hours/sat/windows/1/start", |v| {
            v["planning"]["contexts"][1]["hours"]["sat"]["windows"] = json!([
                {"start": "10:00", "end": "12:00"},
                {"start": "11:00", "end": "16:00"}
            ]);
        }),
        ("/planning/contexts/1/hours/sat/windows/1/start", |v| {
            v["planning"]["contexts"][1]["hours"]["sat"]["windows"] = json!([
                {"start": "14:00", "end": "16:00"},
                {"start": "10:00", "end": "12:00"}
            ]);
        }),
        ("/planning/contexts/0/hours/thu/max_minutes", |v| {
            v["planning"]["contexts"][0]["hours"]["thu"]["max_minutes"] = json!(0);
        }),
        ("/planning/contexts/0/hours/thu/max_minutes", |v| {
            v["planning"]["contexts"][0]["hours"]["thu"]["max_minutes"] = json!(1441);
        }),
        ("/planning/contexts/0/calendars/0", |v| {
            v["planning"]["contexts"][0]["calendars"] = json!(["office"]);
        }),
        ("/planning/contexts/1/task_sources/1", |v| {
            v["planning"]["contexts"][1]["task_sources"] = json!(["todos", "chores"]);
        }),
        ("/planning/contexts/0/event_categories/0", |v| {
            v["planning"]["contexts"][0]["event_categories"] = json!(["  "]);
        }),
        ("/planning/contexts/1/task_categories/1", |v| {
            v["planning"]["contexts"][1]["task_categories"] = json!(["Private", ""]);
        }),
        ("/planning/categories/0/name", |v| {
            v["planning"]["categories"][0]["name"] = json!(" ");
        }),
        ("/planning/categories/1/name", |v| {
            v["planning"]["categories"][1]["name"] = json!("call ");
        }),
        ("/planning/categories/1/name", |v| {
            v["planning"]["categories"][0]["name"] = json!("Geschäft");
            v["planning"]["categories"][1]["name"] = json!("GESCHÄFT");
        }),
        ("/planning/categories/0/duration_minutes", |v| {
            v["planning"]["categories"][0]["duration_minutes"] = json!(0);
        }),
        ("/planning/categories/0/duration_minutes", |v| {
            v["planning"]["categories"][0]["duration_minutes"] = json!(1441);
        }),
        ("/planning/categories/1/priority", |v| {
            v["planning"]["categories"][1]["priority"] = json!(0);
        }),
        ("/planning/categories/1/priority", |v| {
            v["planning"]["categories"][1]["priority"] = json!(10);
        }),
        ("/calendars/2/busy", |v| {
            v["calendars"][2]["busy"] = json!("sometimes");
        }),
    ];
    for (path, change) in cases {
        let error = error_after(change);
        assert_eq!(error.path.as_deref(), Some(path), "{error}");
    }
}

#[test]
fn planning_unknown_fields_are_rejected() {
    let error = error_after(|v| v["planning"]["horizon"] = json!(7));
    assert!(error.message.contains("horizon"), "{error}");
    let error = error_after(|v| v["planning"]["contexts"][0]["hours"]["monday"] = json!({}));
    assert!(error.message.contains("monday"), "{error}");
    let error = error_after(|v| v["planning"]["categories"][0]["colour"] = json!("red"));
    assert!(error.message.contains("colour"), "{error}");
}

#[test]
fn planning_and_busy_changes_are_diffed() {
    let old = parse(EXAMPLE.as_bytes()).unwrap();

    let mut value = example();
    value["planning"]["buffer_minutes"] = json!(5);
    let changes = diff(Some(&old), &parse_value(&value).unwrap());
    assert!(changes.planning_changed);
    assert!(!changes.is_empty());
    assert!(changes.calendars.is_empty());

    let mut value = example();
    value["calendars"][1]["busy"] = json!("always");
    let changes = diff(Some(&old), &parse_value(&value).unwrap());
    assert!(!changes.planning_changed);
    assert_eq!(changes.calendars.changed, ["work"]);

    // Writing out the default explicitly changes nothing.
    let mut value = example();
    value["calendars"][0]["busy"] = json!("auto");
    assert!(diff(Some(&old), &parse_value(&value).unwrap()).is_empty());
}

#[test]
fn rhythms_are_read_and_referenced() {
    let instance = parse(EXAMPLE.as_bytes()).unwrap();
    let planning = &instance.planning;
    let pomodoro = &planning.rhythms[0];
    assert_eq!(pomodoro.id.as_str(), "pomodoro");
    assert_eq!(
        (
            pomodoro.work_minutes,
            pomodoro.break_minutes,
            pomodoro.long_break_minutes,
            pomodoro.long_break_after
        ),
        (25, 5, Some(15), Some(4))
    );
    assert_eq!(planning.rhythms[1].long_break_after, None);
    assert_eq!(planning.contexts[0].rhythm, None);
    assert_eq!(
        planning.contexts[1]
            .rhythm
            .as_ref()
            .map(recupero_config::Id::as_str),
        Some("deep-work")
    );
    assert_eq!(
        planning.categories[1]
            .rhythm
            .as_ref()
            .map(recupero_config::Id::as_str),
        Some("pomodoro")
    );
    assert!(!instance.writing.delete_past_blocks);
    // Version 1 documents are still read.
    let old = parse(br#"{"schema_version": 1, "timezone": "UTC"}"#).unwrap();
    assert_eq!(old.planning.rhythms.len(), 0);
}

#[test]
fn rhythm_errors_point_at_the_value() {
    let cases: [(&str, Change); 8] = [
        ("/planning/rhythms/1/id", |v| {
            v["planning"]["rhythms"][1]["id"] = json!("pomodoro");
        }),
        ("/planning/rhythms/0/id", |v| {
            v["planning"]["rhythms"][0]["id"] = json!("Pomodoro");
        }),
        ("/planning/rhythms/0/work_minutes", |v| {
            v["planning"]["rhythms"][0]["work_minutes"] = json!(4);
        }),
        ("/planning/rhythms/0/break_minutes", |v| {
            v["planning"]["rhythms"][0]["break_minutes"] = json!(241);
        }),
        ("/planning/rhythms/0/long_break_after", |v| {
            v["planning"]["rhythms"][0]["long_break_after"] = json!(0);
        }),
        ("/planning/rhythms/1/long_break_after", |v| {
            v["planning"]["rhythms"][1]["long_break_minutes"] = json!(30);
        }),
        ("/planning/contexts/1/rhythm", |v| {
            v["planning"]["contexts"][1]["rhythm"] = json!("unknown");
        }),
        ("/planning/categories/1/rhythm", |v| {
            v["planning"]["categories"][1]["rhythm"] = json!("unknown");
        }),
    ];
    for (path, change) in cases {
        let error = error_after(change);
        assert_eq!(error.path.as_deref(), Some(path), "{error}");
    }
    let error = error_after(|v| v["planning"]["rhythms"][0]["pause"] = json!(5));
    assert_eq!(
        error.path.as_deref(),
        Some("/planning/rhythms/0/pause"),
        "{error}"
    );
}

#[test]
fn travel_is_read_with_defaults() {
    let instance = parse(EXAMPLE.as_bytes()).unwrap();
    let travel = &instance.planning.travel;
    assert!(travel.enabled);
    assert_eq!(travel.default_minutes, 20);
    assert!(travel.outbound && travel.return_trip);
    assert_eq!(travel.places[0].location, "Musterstraße 1");
    assert_eq!(travel.places[1].minutes, 0);
    // `return` is spelled as in the document when written.
    let written = serde_json::to_value(&instance).unwrap();
    assert_eq!(written["planning"]["travel"]["return"], json!(true));
    assert!(written["planning"]["travel"].get("return_trip").is_none());

    // Off by default; when enabled, both ways and 15 minutes.
    let old = parse(br#"{"schema_version": 2, "timezone": "UTC"}"#).unwrap();
    assert!(!old.planning.travel.enabled);
    let on = parse(
        br#"{"schema_version": 3, "timezone": "UTC", "planning": {"travel": {"enabled": true}}}"#,
    )
    .unwrap();
    let travel = &on.planning.travel;
    assert_eq!(
        (travel.default_minutes, travel.outbound, travel.return_trip),
        (15, true, true)
    );
    assert_eq!(travel.places, []);
}

#[test]
fn travel_errors_point_at_the_value() {
    let cases: [(&str, Change); 7] = [
        ("/planning/travel/default_minutes", |v| {
            v["planning"]["travel"]["default_minutes"] = json!(0);
        }),
        ("/planning/travel/default_minutes", |v| {
            v["planning"]["travel"]["default_minutes"] = json!(481);
        }),
        ("/planning/travel/places/1/location", |v| {
            v["planning"]["travel"]["places"][1]["location"] = json!(" ");
        }),
        ("/planning/travel/places/1/location", |v| {
            v["planning"]["travel"]["places"][1]["location"] = json!("MUSTERstraße  1");
        }),
        ("/planning/travel/places/1/location", |v| {
            v["planning"]["travel"]["places"][1]["location"] =
                json!("<https://meet.example.test/x>");
        }),
        ("/planning/travel/places/0/minutes", |v| {
            v["planning"]["travel"]["places"][0]["minutes"] = json!(481);
        }),
        ("/planning/travel/inbound", |v| {
            v["planning"]["travel"]["inbound"] = json!(true);
        }),
    ];
    for (path, change) in cases {
        let error = error_after(change);
        assert_eq!(error.path.as_deref(), Some(path), "{error}");
    }
}

#[test]
fn the_target_collection_is_found_under_any_id_and_account() {
    // Arrange
    let instance = parse(
        br#"{
        "schema_version": 1, "timezone": "UTC",
        "accounts": [
            {"id": "home", "type": "caldav", "url": "https://dav.example.test/dav.php/",
             "username": "alex", "password": {"secret_file": "pw"}},
            {"id": "again", "type": "caldav", "url": "https://Dav.Example.test",
             "username": "alex", "password": {"secret_file": "pw"}},
            {"id": "elsewhere", "type": "caldav", "url": "https://dav.other.test/",
             "username": "alex", "password": {"secret_file": "pw"}}
        ],
        "calendars": [
            {"id": "main", "account": "home", "collection": "/c/main/", "role": "target"},
            {"id": "same-account", "account": "home", "collection": "/c/main", "role": "busy"},
            {"id": "same-server", "account": "again", "collection": "/c/main/", "role": "busy"},
            {"id": "other-server", "account": "elsewhere", "collection": "/c/main/", "role": "busy"},
            {"id": "other-path", "account": "home", "collection": "/c/main/sub/", "role": "busy"}
        ]
    }"#,
    )
    .unwrap();

    // Act
    let found: Vec<&str> = instance
        .calendars
        .iter()
        .filter(|c| instance.is_target_collection(c))
        .map(|c| c.id.as_str())
        .collect();

    // Assert
    assert_eq!(found, ["main", "same-account", "same-server"]);
}

#[test]
fn notifications_are_off_unless_enabled() {
    let instance = parse(EXAMPLE.as_bytes()).unwrap();
    let ntfy = instance.notifications.ntfy.as_ref().unwrap();
    assert!(!ntfy.enabled);
    assert_eq!(instance.notifications.active_ntfy(), None);
    assert!(instance.secrets().all(|s| s.secret_file != "ntfy-token"));

    let mut value = example();
    value["notifications"]["ntfy"]["enabled"] = json!(true);
    let instance = parse_value(&value).unwrap();
    assert!(instance.notifications.active_ntfy().is_some());
    assert!(instance.secrets().any(|s| s.secret_file == "ntfy-token"));

    let minimal = parse(br#"{"schema_version": 4, "timezone": "UTC"}"#).unwrap();
    assert!(minimal.notifications.is_empty());
    let written = serde_json::to_value(&minimal).unwrap();
    assert_eq!(written.get("notifications"), None);
}

#[test]
fn ntfy_defaults_tell_only_problems_with_titles() {
    let instance = parse(
        br#"{"schema_version": 4, "timezone": "UTC",
             "notifications": {"ntfy": {"url": "https://ntfy.test", "topic": "t"}}}"#,
    )
    .unwrap();
    let ntfy = instance.notifications.ntfy.unwrap();
    let e = &ntfy.events;
    assert!(!ntfy.enabled && ntfy.include_titles && ntfy.token.is_none());
    assert_eq!(ntfy.priority.level(), 3);
    assert!(e.no_time && e.late && e.errors);
    assert!(!e.deferred && !e.other_conflicts && !e.block_soon);
    assert_eq!(e.block_soon_minutes, 5);
}

#[test]
fn notification_errors_point_at_the_value() {
    let cases: [(&str, Change); 9] = [
        ("/notifications/ntfy/url", |v| {
            v["notifications"]["ntfy"]["url"] = json!("ntfy:80");
        }),
        ("/notifications/ntfy/url", |v| {
            v["notifications"]["ntfy"]["url"] = json!("https://user:pw@ntfy.test");
        }),
        ("/notifications/ntfy/url", |v| {
            v["notifications"]["ntfy"]["url"] = json!("https://ntfy.test/?auth=x");
        }),
        ("/notifications/ntfy/url", |v| {
            v["notifications"]["ntfy"]["url"] = json!("https:///topic");
        }),
        ("/notifications/ntfy/topic", |v| {
            v["notifications"]["ntfy"]["topic"] = json!("a/b");
        }),
        ("/notifications/ntfy/topic", |v| {
            v["notifications"]["ntfy"]["topic"] = json!("");
        }),
        ("/notifications/ntfy/token/secret_file", |v| {
            v["notifications"]["ntfy"]["token"]["secret_file"] = json!("../token");
        }),
        ("/notifications/ntfy/events/block_soon_minutes", |v| {
            v["notifications"]["ntfy"]["events"]["block_soon_minutes"] = json!(0);
        }),
        ("/notifications/ntfy/priority", |v| {
            v["notifications"]["ntfy"]["priority"] = json!("max");
        }),
    ];
    for (path, change) in cases {
        let error = error_after(change);
        assert_eq!(error.path.as_deref(), Some(path), "{error}");
    }
}
