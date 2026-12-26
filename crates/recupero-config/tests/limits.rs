//! The numeric limits are written twice: in the JSON schema, which the UI
//! shows and checks, and in the validation of the worker. This walks every
//! limit of the schema and checks that the validation draws it at the same
//! place.

use std::collections::BTreeMap;

use recupero_config::{instance_schema, parse};
use serde_json::{Value, json};

/// A valid configuration that holds every limited field.
fn document() -> Value {
    let mut document: Value = serde_json::from_str(include_str!("example.json")).unwrap();
    // Room for either check interval to take any allowed value.
    document["sync"]["interval_seconds"] = json!(10);
    document["sync"]["quiet_interval_seconds"] = json!(86_400);
    document["notifications"]["ntfy"]["enabled"] = json!(true);
    let day = json!({"windows": [{"start": "08:00", "end": "18:00"}], "max_minutes": 60});
    for name in ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] {
        document["planning"]["contexts"][0]["hours"][name] = day.clone();
    }
    document
}

/// Every field of `schema` with a `minimum` and a `maximum` that `value`
/// holds, as JSON pointers into `value`; `seen` counts the limited fields
/// of the schema, by their path in it.
fn limits(
    root: &Value,
    schema: &Value,
    value: Option<&Value>,
    at: &str,
    path: &str,
    seen: &mut BTreeMap<String, Option<(String, i64, i64)>>,
) {
    if let Some(reference) = schema["$ref"].as_str() {
        let target = root.pointer(reference.trim_start_matches('#')).unwrap();
        limits(root, target, value, at, path, seen);
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        for option in schema[key].as_array().into_iter().flatten() {
            limits(root, option, value, at, path, seen);
        }
    }
    if let (Some(min), Some(max)) = (schema["minimum"].as_i64(), schema["maximum"].as_i64()) {
        let entry = seen.entry(path.to_owned()).or_default();
        if value.is_some_and(Value::is_number) {
            *entry = Some((at.to_owned(), min, max));
        }
    }
    for (name, property) in schema["properties"].as_object().into_iter().flatten() {
        limits(
            root,
            property,
            value.and_then(|v| v.get(name)),
            &format!("{at}/{name}"),
            &format!("{path}/{name}"),
            seen,
        );
    }
    if schema["items"].is_object() {
        let items = value.and_then(Value::as_array);
        for (i, item) in items.into_iter().flatten().enumerate() {
            limits(
                root,
                &schema["items"],
                Some(item),
                &format!("{at}/{i}"),
                &format!("{path}/*"),
                seen,
            );
        }
        if items.is_none_or(Vec::is_empty) {
            limits(root, &schema["items"], None, at, &format!("{path}/*"), seen);
        }
    }
}

fn fields() -> Vec<(String, i64, i64)> {
    let schema: Value = serde_json::from_str(&instance_schema()).unwrap();
    let document = document();
    let mut seen = BTreeMap::new();
    limits(&schema, &schema, Some(&document), "", "", &mut seen);
    let missing: Vec<&String> = seen
        .iter()
        .filter(|(_, field)| field.is_none())
        .map(|(path, _)| path)
        .collect();
    assert!(
        missing.is_empty(),
        "add these limited fields to the document of this test: {missing:?}"
    );
    assert!(seen.len() >= 20, "found only {} limited fields", seen.len());
    seen.into_values().flatten().collect()
}

/// The path at which `document` with `value` at `pointer` is refused.
fn refused_at(pointer: &str, value: i64) -> Option<String> {
    let mut document = document();
    *document.pointer_mut(pointer).unwrap() = json!(value);
    parse(document.to_string().as_bytes())
        .err()
        .map(|e| e.path.unwrap_or_default())
}

#[test]
fn the_validation_accepts_every_limit_of_the_schema() {
    let refused: Vec<String> = fields()
        .iter()
        .flat_map(|(at, min, max)| [(at, *min), (at, *max)])
        .filter_map(|(at, value)| {
            refused_at(at, value).map(|path| format!("{at}={value} (at {path})"))
        })
        .collect();

    assert!(
        refused.is_empty(),
        "within the schema's limits: {refused:?}"
    );
}

#[test]
fn the_validation_refuses_what_lies_beyond_the_schema() {
    let accepted: Vec<String> = fields()
        .iter()
        .flat_map(|(at, min, max)| [(at, *min - 1), (at, *max + 1)])
        // Below zero is no value of the unsigned types at all.
        .filter(|(_, value)| *value >= 0)
        // Refused for this very field, not for something else.
        .filter(|(at, value)| refused_at(at, *value).as_deref() != Some(at.as_str()))
        .map(|(at, value)| format!("{at}={value}"))
        .collect();

    assert!(
        accepted.is_empty(),
        "beyond the schema's limits: {accepted:?}"
    );
}
