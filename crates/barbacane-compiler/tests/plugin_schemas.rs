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

/// Every property a configuration table of a plugin's section names is in the
/// plugin's schema: a table headed `Property` or `Option`, the name in
/// backticks in its first column, a nested one written `a.b` or `a[].b`.
#[test]
fn every_documented_plugin_property_is_in_its_schema() {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut unknown = Vec::new();
    let mut checked = 0;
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
        let mut names = std::collections::BTreeSet::new();
        properties(&serde_json::from_str(&text).expect("JSON"), &mut names);
        let mut header: Option<String> = None;
        for line in sections(&name).lines() {
            let Some(row) = line.trim().strip_prefix('|') else {
                header = None;
                continue;
            };
            let first = row.split('|').next().unwrap_or_default().trim();
            let Some(table) = &header else {
                header = Some(first.to_string());
                continue;
            };
            if !matches!(table.as_str(), "Property" | "Option")
                || first.chars().all(|c| matches!(c, '-' | ':' | ' '))
            {
                continue;
            }
            let Some(documented) = first
                .strip_prefix('`')
                .and_then(|rest| rest.split('`').next())
            else {
                continue;
            };
            let last = documented
                .split(['.', '[', ']'])
                .rfind(|part| !part.is_empty())
                .unwrap_or(documented);
            checked += 1;
            if !names.contains(last) {
                unknown.push(format!("{name}: {documented}"));
            }
        }
    }
    assert!(checked > 100, "only {checked} documented properties found");
    assert!(
        unknown.is_empty(),
        "documented but not in the schema: {unknown:?}"
    );
}

/// What ip-restriction's `Rule::parse` accepts: an IP address, or one with a
/// `/prefix` its family allows.
fn ip_rule_parses(entry: &str) -> bool {
    use std::net::IpAddr;
    let (network, prefix) = match entry.trim().split_once('/') {
        Some((network, prefix)) => {
            match (
                network.trim().parse::<IpAddr>(),
                prefix.trim().parse::<u8>(),
            ) {
                (Ok(network), Ok(prefix)) => (network, prefix),
                _ => return false,
            }
        }
        None => match entry.trim().parse::<IpAddr>() {
            Ok(ip) => (ip, if ip.is_ipv4() { 32 } else { 128 }),
            Err(_) => return false,
        },
    };
    prefix <= if network.is_ipv4() { 32 } else { 128 }
}

/// Every `allow` or `deny` entry ip-restriction's schema admits is one the
/// plugin parses, so a configuration that compiles never fails when the
/// plugin starts; and the usual forms are admitted.
#[test]
fn ip_restriction_admits_only_entries_it_parses() {
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../plugins/ip-restriction/config-schema.json"),
        )
        .expect("schema"),
    )
    .expect("JSON");
    let validator = jsonschema::validator_for(&schema).expect("validator");
    let admits = |entry: &str| validator.is_valid(&serde_json::json!({ "deny": [entry] }));

    for entry in [
        "10.0.0.1",
        "10.0.0.0/8",
        "::",
        "::1",
        "2001:db8::/32",
        "fe80::1/64",
        "1:2:3:4:5:6:7:8",
        "::ffff:10.0.0.0/104",
        "64:ff9b::192.0.2.1",
        " 2001:db8::1 ",
    ] {
        assert!(admits(entry) && ip_rule_parses(entry), "{entry}");
    }
    for entry in [
        "1::2::3",
        "12345::",
        "::ffff:256.1.1.1",
        "2001:db8::/129",
        "1:2:3:4:5:6:7:8:9",
    ] {
        assert!(!admits(entry), "{entry}");
    }
    // Generated entries: digits, colons, dots and slashes in every order.
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let alphabet = b"0123456789abcdef:::.//";
    for _ in 0..50_000 {
        let len = (next() % 24) as usize;
        let entry: String = (0..len)
            .map(|_| alphabet[(next() % alphabet.len() as u64) as usize] as char)
            .collect();
        if admits(&entry) {
            assert!(ip_rule_parses(&entry), "admitted but not parsed: {entry}");
        }
    }
}

/// bot-detection refuses an empty or blank pattern: in `deny` it blocks every
/// client, and in `allow`, which wins, it turns the plugin off.
#[test]
fn bot_detection_refuses_blank_patterns() {
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../plugins/bot-detection/config-schema.json"),
        )
        .expect("schema"),
    )
    .expect("JSON");
    let validator = jsonschema::validator_for(&schema).expect("validator");
    for list in ["deny", "allow"] {
        for blank in ["", "  "] {
            assert!(
                !validator.is_valid(&serde_json::json!({ list: [blank] })),
                "{list}: {blank:?}"
            );
        }
        assert!(validator.is_valid(&serde_json::json!({ list: ["Googlebot", " bot"] })));
    }
}

/// jwt-auth refuses a key missing a member its type needs, which would
/// reject every token.
#[test]
fn jwt_auth_keys_carry_the_members_their_type_needs() {
    let schema: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../plugins/jwt-auth/config-schema.json"),
        )
        .expect("schema"),
    )
    .expect("JSON");
    let validator = jsonschema::validator_for(&schema).expect("validator");
    let admits =
        |jwk: serde_json::Value| validator.is_valid(&serde_json::json!({ "public_key_jwk": jwk }));
    for complete in [
        serde_json::json!({ "kty": "RSA", "n": "AQAB", "e": "AQAB" }),
        serde_json::json!({ "kty": "EC", "crv": "P-256", "x": "AA", "y": "AA" }),
        serde_json::json!({ "kty": "AKP", "alg": "ML-DSA-65", "pub": "AA" }),
    ] {
        assert!(admits(complete.clone()), "{complete}");
    }
    for missing in [
        serde_json::json!({ "kty": "RSA", "n": "AQAB" }),
        serde_json::json!({ "kty": "EC", "crv": "P-256", "x": "AA" }),
        serde_json::json!({ "kty": "AKP", "pub": "AA" }),
        serde_json::json!({ "kty": "AKP", "alg": "ML-DSA-65" }),
    ] {
        assert!(!admits(missing.clone()), "{missing}");
    }
}
