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
