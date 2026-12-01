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

/// Every property of a schema, at any depth.
fn properties(schema: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
    match schema {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                if key == "properties" {
                    if let serde_json::Value::Object(declared) = value {
                        for (name, property) in declared {
                            out.insert(name.clone());
                            properties(property, out);
                        }
                    }
                } else {
                    properties(value, out);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|i| properties(i, out)),
        _ => {}
    }
}

/// The sections titled `name` (`## name`, `### `name``) in the guides and
/// the references, each up to the next heading of its level or higher.
fn sections(name: &str) -> String {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
    let mut pages = Vec::new();
    for dir in [
        docs.join("guide"),
        docs.join("guide/middlewares"),
        docs.join("reference"),
    ] {
        for entry in std::fs::read_dir(dir).expect("docs") {
            let path = entry.expect("entry").path();
            if path.extension().is_some_and(|e| e == "md") {
                pages.push(std::fs::read_to_string(path).expect("a page"));
            }
        }
    }
    let mut found = String::new();
    for page in pages {
        let lines: Vec<&str> = page.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            let level = line.chars().take_while(|c| *c == '#').count();
            let title = line[level..].trim().trim_matches('`');
            if (2..=4).contains(&level) && title == name {
                for next in &lines[i + 1..] {
                    let next_level = next.chars().take_while(|c| *c == '#').count();
                    if next_level > 0 && next_level <= level {
                        break;
                    }
                    found.push_str(next);
                    found.push('\n');
                }
            }
        }
    }
    found
}

/// Every property a plugin's schema takes is documented in its section of
/// the guides or the references: in backticks, or as a key of an example.
#[test]
fn every_plugin_config_property_is_documented() {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut undocumented = Vec::new();
    for entry in std::fs::read_dir(&plugins).expect("plugins") {
        let dir = entry.expect("entry").path();
        let Ok(text) = std::fs::read_to_string(dir.join("config-schema.json")) else {
            continue;
        };
        let name = dir
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .to_string();
        let section = sections(&name);
        assert!(!section.is_empty(), "{name} has no section in the docs");
        let mut names = std::collections::BTreeSet::new();
        properties(&serde_json::from_str(&text).expect("JSON"), &mut names);
        for property in names {
            let in_backticks = section.contains(&format!("`{property}`"));
            let as_key = section.lines().any(|l| {
                l.trim_start()
                    .trim_start_matches("- ")
                    .starts_with(&format!("{property}:"))
            });
            if !in_backticks && !as_key {
                undocumented.push(format!("{name}.{property}"));
            }
        }
    }
    assert!(undocumented.is_empty(), "undocumented: {undocumented:?}");
}
