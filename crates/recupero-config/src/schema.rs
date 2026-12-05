use schemars::{JsonSchema, schema_for};

use crate::{Instance, Status};

fn render<T: JsonSchema>() -> String {
    let schema = schema_for!(T);
    let mut out = serde_json::to_string_pretty(&schema).expect("a schema serialises to JSON");
    out.push('\n');
    out
}

/// JSON Schema of `instance.json`, as checked in under `schema/`.
#[must_use]
pub fn instance_schema() -> String {
    render::<Instance>()
}

/// JSON Schema of `status.json`, as checked in under `schema/`.
#[must_use]
pub fn status_schema() -> String {
    render::<Status>()
}
