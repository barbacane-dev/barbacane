//! The official plugins' config schemas, read from `plugins/*/config-schema.json`.

use std::path::Path;

/// Every timeout-like property (`timeout`, `connect_timeout`, `timeout_ms`, ...)
/// with a value, at any depth.
fn timeouts(schema: &serde_json::Value, path: &str, out: &mut Vec<(String, serde_json::Value)>) {
    match schema {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                if key == "properties" {
                    if let serde_json::Value::Object(properties) = value {
                        for (name, property) in properties {
                            let here = format!("{path}.{name}");
                            if name.contains("timeout") {
                                out.push((here.clone(), property.clone()));
                            }
                            timeouts(property, &here, out);
                        }
                    }
                } else {
                    timeouts(value, path, out);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|i| timeouts(i, path, out)),
        _ => {}
    }
}

/// A timeout of 0 fails every call, so no plugin schema admits one.
#[test]
fn no_plugin_admits_a_zero_timeout() {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut checked = 0;
    for entry in std::fs::read_dir(&plugins).expect("plugins") {
        let schema_path = entry.expect("entry").path().join("config-schema.json");
        let Ok(text) = std::fs::read_to_string(&schema_path) else {
            continue;
        };
        let schema: serde_json::Value = serde_json::from_str(&text).expect("JSON");
        let mut found = Vec::new();
        timeouts(&schema, "", &mut found);
        for (path, property) in found {
            let validator = jsonschema::validator_for(&property).expect("a schema");
            assert!(
                !validator.is_valid(&serde_json::json!(0)),
                "{} {path} admits 0",
                schema_path.display()
            );
            checked += 1;
        }
    }
    assert!(checked >= 6, "the timeouts were found ({checked})");
}
