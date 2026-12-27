//! The checked-in schema files are the contract between UI and worker. They
//! must match the types. To regenerate them after a deliberate change, run
//! `UPDATE_SCHEMA=1 cargo test -p recupero-config --test schema`.

use std::fs;
use std::path::PathBuf;

use recupero_config::{instance_schema, status_schema};

fn check(file: &str, generated: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema")
        .join(file);
    if std::env::var_os("UPDATE_SCHEMA").is_some() {
        fs::write(&path, generated).unwrap();
        return;
    }
    let checked_in = fs::read_to_string(&path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        checked_in == generated,
        "schema/{file} does not match the types; regenerate it with UPDATE_SCHEMA=1"
    );
}

#[test]
fn instance_schema_file_is_current() {
    check("instance.schema.json", &instance_schema());
}

#[test]
fn status_schema_file_is_current() {
    check("status.schema.json", &status_schema());
}

/// The schema versions that have been released. Add a version when it is
/// released, together with its copy in `schema/released/`.
const RELEASED: [(&str, u32); 3] = [("instance", 3), ("instance", 4), ("status", 2)];

#[test]
fn every_released_version_has_its_frozen_schema() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/released");

    let missing: Vec<String> = RELEASED
        .iter()
        .map(|(kind, version)| format!("{kind}-v{version}.schema.json"))
        .filter(|file| !dir.join(file).is_file())
        .collect();

    assert!(missing.is_empty(), "not in schema/released: {missing:?}");
}

/// A released schema version is frozen: `schema/released/` keeps a copy of
/// each, and while the code still claims that version, its schema must not
/// change. Both files reject unknown keys, so even an added optional key
/// would make a document of the new shape invalid for a released worker or
/// consumer: such a change needs the next version. A version without a
/// copy there is unreleased and may still change; at its release, copy the
/// schema there.
fn check_frozen(kind: &str, version: u32, generated: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema/released")
        .join(format!("{kind}-v{version}.schema.json"));
    let Ok(released) = fs::read_to_string(&path) else {
        assert!(
            !RELEASED.contains(&(kind, version)),
            "schema/released/{kind}-v{version}.schema.json is missing, though that version is released"
        );
        return;
    };
    assert!(
        released.replace("\r\n", "\n") == generated,
        "the {kind} schema differs from released version {version} \
         (schema/released/{kind}-v{version}.schema.json): a released version \
         must not change; raise its version instead"
    );
}

#[test]
fn released_instance_schema_is_unchanged() {
    check_frozen(
        "instance",
        recupero_config::SCHEMA_VERSION,
        &instance_schema(),
    );
}

#[test]
fn released_status_schema_is_unchanged() {
    check_frozen(
        "status",
        recupero_config::STATUS_SCHEMA_VERSION,
        &status_schema(),
    );
}

#[test]
fn released_schemas_are_valid_json() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/released");
    let mut count = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        serde_json::from_str::<serde_json::Value>(&text)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        count += 1;
    }
    assert!(count >= 2, "schema/released holds the released schemas");
}

#[test]
fn example_matches_documented_shape() {
    // The example is also shipped in `deploy/`; keep the two identical.
    let deployed =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/instance.example.json");
    let deployed = fs::read_to_string(deployed).unwrap().replace("\r\n", "\n");
    assert_eq!(deployed, include_str!("example.json").replace("\r\n", "\n"));
}

#[test]
fn schema_allows_versions_up_to_the_current_one() {
    let schema: serde_json::Value = serde_json::from_str(&instance_schema()).unwrap();
    let version = &schema["properties"]["schema_version"];
    assert_eq!(version["minimum"], 1);
    assert_eq!(version["maximum"], recupero_config::SCHEMA_VERSION);
}
