//! The validators that check requests against a spec's schemas.
//!
//! The compiler (E1059) and the data plane build them the same way, so a spec
//! that compiles holds only schemas the gateway can enforce. Nothing outside
//! the schema is fetched: references resolve within it, and the OpenAPI schema
//! dialects are read as JSON Schema 2020-12.

use std::collections::HashSet;

use serde_json::Value;

/// Build the validator for a request schema, with the definitions it reaches
/// from the document's pool attached. The error says why it cannot be built.
pub fn request_validator(
    schema: &Value,
    defs: Option<&Value>,
) -> Result<jsonschema::Validator, String> {
    let mut schema = crate::spec_parser::attach_reachable_defs(schema, defs);
    drop_read_only_requirements(&mut schema);
    jsonschema::options()
        .should_validate_formats(true)
        .with_retriever(LocalOnly)
        .build(&schema)
        .map_err(|e| e.to_string())
}

/// Remove from each `required` list the properties its schema marks
/// `readOnly: true`, on the property or on the definition its `$ref` names.
/// OpenAPI applies such a requirement to responses only: the server assigns
/// the value, and a request need not carry it. A property declared by an
/// `allOf` member counts for the composition and for each of its members.
fn drop_read_only_requirements(schema: &mut Value) {
    let defs = schema
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut read_only: HashSet<String> = HashSet::new();
    // A definition that only refers to a read-only one is read-only too.
    loop {
        let before = read_only.len();
        for (name, body) in &defs {
            if is_read_only(body, &read_only) {
                read_only.insert(name.clone());
            }
        }
        if read_only.len() == before {
            break;
        }
    }
    visit_schemas(schema, &mut |obj| {
        let mut dropped = HashSet::new();
        read_only_properties(obj, &defs, &read_only, &mut dropped, &mut HashSet::new());
        if dropped.is_empty() {
            return;
        }
        prune_required(obj, &dropped, &defs, &mut HashSet::new());
    });
}

/// Remove the `dropped` names from `schema`'s `required` and from those of its
/// `allOf` members. A schema that reaches by `$ref` a definition requiring one
/// of them gets a pruned copy of the definition in place of the reference, so
/// the definition stays as it is for its other uses. `seen` holds the
/// definitions copied on the way here, which a recursive one refers to again.
fn prune_required(
    schema: &mut serde_json::Map<String, Value>,
    dropped: &HashSet<String>,
    defs: &serde_json::Map<String, Value>,
    seen: &mut HashSet<String>,
) {
    if let Some(Value::Array(required)) = schema.get_mut("required") {
        required.retain(|name| name.as_str().is_none_or(|n| !dropped.contains(n)));
    }
    if let Some(Value::Array(members)) = schema.get_mut("allOf") {
        for member in members.iter_mut().filter_map(Value::as_object_mut) {
            prune_required(member, dropped, defs, seen);
        }
    }
    let Some(name) = def_name(schema.get("$ref")) else {
        return;
    };
    let Some(def) = defs.get(&name).and_then(Value::as_object) else {
        return;
    };
    if seen.contains(&name) || !requires_any(def, dropped, defs, &mut HashSet::new()) {
        return;
    }
    let mut copy = def.clone();
    seen.insert(name.clone());
    prune_required(&mut copy, dropped, defs, seen);
    seen.remove(&name);
    schema.remove("$ref");
    match schema.get_mut("allOf") {
        Some(Value::Array(members)) => members.push(Value::Object(copy)),
        _ => {
            schema.insert("allOf".to_string(), Value::Array(vec![Value::Object(copy)]));
        }
    }
}

/// Whether `schema` requires one of `names`, itself, through an `allOf`
/// member, or through the definition its `$ref` names.
fn requires_any(
    schema: &serde_json::Map<String, Value>,
    names: &HashSet<String>,
    defs: &serde_json::Map<String, Value>,
    seen: &mut HashSet<String>,
) -> bool {
    let own = schema
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| {
            required
                .iter()
                .filter_map(Value::as_str)
                .any(|name| names.contains(name))
        });
    let members = schema
        .get("allOf")
        .and_then(Value::as_array)
        .is_some_and(|members| {
            members
                .iter()
                .filter_map(Value::as_object)
                .any(|member| requires_any(member, names, defs, seen))
        });
    own || members
        || def_name(schema.get("$ref")).is_some_and(|name| {
            seen.insert(name.clone())
                && defs
                    .get(&name)
                    .and_then(Value::as_object)
                    .is_some_and(|def| requires_any(def, names, defs, seen))
        })
}

/// The `$defs` entry a `$ref` names, unescaped (RFC 6901).
fn def_name(reference: Option<&Value>) -> Option<String> {
    reference
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/$defs/"))
        .map(|name| name.replace("~1", "/").replace("~0", "~"))
}

/// Add to `out` the names of the properties `schema` declares read-only: its
/// own, those of its `allOf` members, and those of the definitions its `$ref`s
/// name. `seen` holds the definitions already followed.
fn read_only_properties(
    schema: &serde_json::Map<String, Value>,
    defs: &serde_json::Map<String, Value>,
    read_only: &HashSet<String>,
    out: &mut HashSet<String>,
    seen: &mut HashSet<String>,
) {
    if let Some(Value::Object(properties)) = schema.get("properties") {
        for (name, property) in properties {
            if is_read_only(property, read_only) {
                out.insert(name.clone());
            }
        }
    }
    if let Some(name) = def_name(schema.get("$ref")) {
        if let Some(def) = defs.get(&name).and_then(Value::as_object) {
            if seen.insert(name) {
                read_only_properties(def, defs, read_only, out, seen);
            }
        }
    }
    if let Some(Value::Array(members)) = schema.get("allOf") {
        for member in members.iter().filter_map(Value::as_object) {
            read_only_properties(member, defs, read_only, out, seen);
        }
    }
}

/// Whether `schema` is marked `readOnly: true`, or is a `$ref` to one of the
/// `read_only` definitions.
fn is_read_only(schema: &Value, read_only: &HashSet<String>) -> bool {
    schema.get("readOnly") == Some(&Value::Bool(true))
        || def_name(schema.get("$ref")).is_some_and(|name| read_only.contains(&name))
}

/// Call `f` on every schema object in `value`: the value itself and each
/// subschema, by the keywords that hold schemas. Instance data (`enum`,
/// `const`, `default`, examples) is not visited.
fn visit_schemas(value: &mut Value, f: &mut impl FnMut(&mut serde_json::Map<String, Value>)) {
    let Value::Object(obj) = value else {
        return;
    };
    f(obj);
    for (keyword, child) in obj.iter_mut() {
        match keyword.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                if let Value::Object(map) = child {
                    for schema in map.values_mut() {
                        visit_schemas(schema, f);
                    }
                }
            }
            "allOf"
            | "anyOf"
            | "oneOf"
            | "prefixItems"
            | "items"
            | "additionalItems"
            | "additionalProperties"
            | "not"
            | "if"
            | "then"
            | "else"
            | "contains"
            | "propertyNames"
            | "unevaluatedItems"
            | "unevaluatedProperties" => match child {
                Value::Array(list) => {
                    for schema in list {
                        visit_schemas(schema, f);
                    }
                }
                schema => visit_schemas(schema, f),
            },
            _ => {}
        }
    }
}

/// Prefix of the OpenAPI 3.1 and 3.2 schema dialect URIs. Both add
/// annotations to JSON Schema 2020-12 and validate as it does.
const OPENAPI_DIALECT_PREFIX: &str = "https://spec.openapis.org/oas/3.";

/// Answers draft detection for the OpenAPI dialects and refuses every other
/// external resource.
struct LocalOnly;

impl jsonschema::Retrieve for LocalOnly {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<&str>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let uri = uri.as_str();
        if uri.starts_with(OPENAPI_DIALECT_PREFIX) && uri.contains("/dialect/") {
            return Ok(serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema"
            }));
        }
        Err(format!("'{uri}' is not retrieved: a schema resolves within the spec").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A property the server assigns may be required in the schema a response
    /// and a request share; a request without it is valid.
    #[test]
    fn a_read_only_property_is_not_required_of_a_request() {
        let schema = json!({"$ref": "#/$defs/Pet"});
        let pool = json!({
            "Pet": {
                "type": "object",
                "required": ["id", "name", "created", "owner"],
                "properties": {
                    "id": {"type": "integer", "readOnly": true},
                    "name": {"type": "string"},
                    "created": {"$ref": "#/$defs/Timestamp"},
                    "owner": {"$ref": "#/$defs/OwnerRef"},
                    "tags": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["slug"],
                            "properties": {"slug": {"type": "string", "readOnly": true}}
                        }
                    }
                }
            },
            "Timestamp": {"type": "string", "readOnly": true},
            "OwnerRef": {"$ref": "#/$defs/Owner"},
            "Owner": {"type": "string", "readOnly": true}
        });
        let validator = request_validator(&schema, Some(&pool)).expect("builds");
        assert!(validator.is_valid(&json!({"name": "Rex", "tags": [{}]})));
        assert!(
            !validator.is_valid(&json!({"id": 1})),
            "name is still required"
        );
        assert!(
            validator.is_valid(&json!({"id": 1, "name": "Rex"})),
            "a read-only value a client sends is not refused"
        );
        assert!(!validator.is_valid(&json!({"id": "one", "name": "Rex"})));
    }

    /// A composition requires a property one of its members declares
    /// read-only, from another member or from the composition itself.
    #[test]
    fn a_read_only_property_of_an_all_of_member_is_not_required() {
        let pool = json!({
            "Base": {
                "type": "object",
                "properties": {
                    "id": {"type": "integer", "readOnly": true},
                    "name": {"type": "string"}
                }
            }
        });
        for schema in [
            json!({"allOf": [{"$ref": "#/$defs/Base"}, {"required": ["id", "name"]}]}),
            json!({"allOf": [{"$ref": "#/$defs/Base"}], "required": ["id", "name"]}),
            json!({"allOf": [
                {"allOf": [{"$ref": "#/$defs/Base"}]},
                {"type": "object", "required": ["id", "name"]}
            ]}),
        ] {
            let validator = request_validator(&schema, Some(&pool)).expect("builds");
            assert!(validator.is_valid(&json!({"name": "Rex"})), "{schema}");
            assert!(
                !validator.is_valid(&json!({})),
                "name is still required: {schema}"
            );
        }
    }

    /// A composition whose `required` sits in a shared definition it reaches by
    /// `$ref` drops a property another member declares read-only, for that
    /// composition only: the definition used on its own still requires it.
    #[test]
    fn a_read_only_property_required_by_a_shared_definition_is_not_required() {
        let pool = json!({
            "Named": {
                "type": "object",
                "required": ["id", "name"],
                "properties": {"name": {"type": "string"}}
            },
            "NamedAlias": {"$ref": "#/$defs/Named"},
            "Tree": {
                "type": "object",
                "required": ["id"],
                "properties": {"children": {"type": "array", "items": {"$ref": "#/$defs/Tree"}}}
            }
        });
        let read_only_id = json!({"properties": {"id": {"type": "integer", "readOnly": true}}});
        for shared in ["#/$defs/Named", "#/$defs/NamedAlias"] {
            let schema = json!({"allOf": [{"$ref": shared}, read_only_id]});
            let validator = request_validator(&schema, Some(&pool)).expect("builds");
            assert!(validator.is_valid(&json!({"name": "Rex"})), "{shared}");
            assert!(
                !validator.is_valid(&json!({"id": 1})),
                "name is still required: {shared}"
            );
        }

        // The shared definition on its own keeps its requirement.
        let alone =
            request_validator(&json!({"$ref": "#/$defs/Named"}), Some(&pool)).expect("builds");
        assert!(!alone.is_valid(&json!({"name": "Rex"})));

        // A recursive definition is copied once, its own references kept.
        let tree = json!({"allOf": [{"$ref": "#/$defs/Tree"}, read_only_id]});
        let validator = request_validator(&tree, Some(&pool)).expect("builds");
        assert!(validator.is_valid(&json!({"children": [{"id": 2}]})));
        assert!(
            !validator.is_valid(&json!({"children": [{}]})),
            "a child, a Tree on its own, still requires id"
        );
    }

    /// `required` inside instance data is not a schema keyword.
    #[test]
    fn instance_data_is_left_alone() {
        let mut schema = json!({
            "properties": {"id": {"readOnly": true}},
            "required": ["id"],
            "default": {"properties": {"id": {"readOnly": true}}, "required": ["id"]}
        });
        drop_read_only_requirements(&mut schema);
        assert_eq!(schema["required"], json!([]));
        assert_eq!(schema["default"]["required"], json!(["id"]));
    }
}
