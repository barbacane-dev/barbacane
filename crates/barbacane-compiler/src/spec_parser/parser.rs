use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::Value;

use super::error::ParseError;
use super::model::{
    ApiSpec, ContentSchema, DispatchConfig, Message, MiddlewareConfig, Operation, Parameter,
    RequestBody, ResponseContent, SecurityRequirement, SecurityScheme, SpecFormat,
};

/// Resolve a JSON Reference like `#/components/schemas/User` from the spec root.
///
/// Only local references (`#/...`) are supported. The fragment is
/// percent-decoded, then read as a JSON Pointer (RFC 6901 section 6), so it
/// can index an array (`#/paths/~1users/get/parameters/0`). Returns `None` for
/// external refs.
fn resolve_ref<'a>(root: &'a Value, ref_path: &str) -> Option<&'a Value> {
    let fragment = ref_path.strip_prefix('#')?;
    if !fragment.starts_with('/') {
        return None;
    }
    root.pointer(&percent_decode(fragment)?)
}

/// `text` with each `%XX` escape decoded; `None` when an escape is malformed
/// or the result is not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// Definitions a schema carries for the references that cannot be inlined.
///
/// A schema travels alone in the artifact, with no document to resolve against,
/// so a reference that survives inlining has to point inside the schema itself.
#[derive(Default)]
struct SchemaDefs {
    /// Reference pointer to the `$defs` key standing in for it.
    names: BTreeMap<String, String>,
    /// `$defs` key to its body, absent while that body is still being resolved.
    bodies: BTreeMap<String, Option<Value>>,
}

impl SchemaDefs {
    /// The `$defs` key for a reference, derived from its last segment and made
    /// unique so two pointers ending in the same name stay distinct.
    fn name_for(&mut self, ref_str: &str) -> String {
        if let Some(existing) = self.names.get(ref_str) {
            return existing.clone();
        }
        let base: String = ref_str
            .rsplit('/')
            .next()
            .unwrap_or("schema")
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let base = if base.is_empty() {
            "schema".to_string()
        } else {
            base
        };
        let mut name = base.clone();
        let mut n = 2;
        while self.bodies.contains_key(&name) {
            name = format!("{base}_{n}");
            n += 1;
        }
        self.names.insert(ref_str.to_string(), name.clone());
        self.bodies.insert(name.clone(), None);
        name
    }

    /// Reserve a unique name for a definition the schema declared itself, which
    /// has no document pointer to key it by.
    fn reserve(&mut self, base: &str) -> String {
        let mut name = base.to_string();
        let mut n = 2;
        while self.bodies.contains_key(&name) {
            name = format!("{base}_{n}");
            n += 1;
        }
        self.bodies.insert(name.clone(), None);
        name
    }
}

/// Rewrite the OpenAPI 3.0 schema keywords JSON Schema 2020-12 spells
/// differently, for the validator, which compiles against 2020-12.
///
/// - `exclusiveMinimum` and `exclusiveMaximum` are booleans that qualify
///   `minimum` and `maximum` in 3.0; 2020-12 carries the bound itself.
/// - `nullable: true` adds `"null"` to the `type` of the same schema, as
///   OpenAPI 3.0.3 defines it. A schema without `type` is left as it is, and
///   an `enum` that does not list `null` still refuses it.
///
/// Only schema-valued positions are visited. `enum`, `const`, `default` and the
/// example keywords hold instance data, which may happen to look like a schema,
/// and rewriting it would change the value a request is compared against.
fn convert_openapi_30_schema(value: &mut Value) {
    let Value::Object(obj) = value else {
        return;
    };

    if obj.get("nullable") == Some(&Value::Bool(true)) {
        match obj.get_mut("type") {
            Some(Value::String(t)) if t != "null" => {
                let t = std::mem::take(t);
                obj.insert("type".into(), serde_json::json!([t, "null"]));
            }
            Some(Value::Array(types)) if !types.iter().any(|t| t == "null") => {
                types.push(Value::String("null".into()));
            }
            _ => {}
        }
    }

    for (exclusive, bound) in [
        ("exclusiveMinimum", "minimum"),
        ("exclusiveMaximum", "maximum"),
    ] {
        match obj.get(exclusive).and_then(Value::as_bool) {
            // `true` moves the bound onto the exclusive keyword.
            Some(true) => {
                if let Some(limit) = obj.get(bound).cloned() {
                    obj.insert(exclusive.to_string(), limit);
                    obj.remove(bound);
                } else {
                    // Nothing to be exclusive about.
                    obj.remove(exclusive);
                }
            }
            // `false` is the default, and the bound stays inclusive.
            Some(false) => {
                obj.remove(exclusive);
            }
            None => {}
        }
    }

    // A map of schemas keyed by name.
    for keyword in [
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
    ] {
        if let Some(Value::Object(map)) = obj.get_mut(keyword) {
            for schema in map.values_mut() {
                convert_openapi_30_schema(schema);
            }
        }
    }

    // A list of schemas.
    for keyword in ["allOf", "anyOf", "oneOf", "prefixItems"] {
        if let Some(Value::Array(list)) = obj.get_mut(keyword) {
            for schema in list {
                convert_openapi_30_schema(schema);
            }
        }
    }

    // One schema, except `items`, which 3.0 also allows as a list.
    for keyword in [
        "items",
        "additionalItems",
        "additionalProperties",
        "not",
        "if",
        "then",
        "else",
        "contains",
        "propertyNames",
        "unevaluatedItems",
        "unevaluatedProperties",
    ] {
        match obj.get_mut(keyword) {
            Some(Value::Array(list)) => {
                for schema in list {
                    convert_openapi_30_schema(schema);
                }
            }
            Some(schema @ Value::Object(_)) => convert_openapi_30_schema(schema),
            _ => {}
        }
    }
}

/// `true` when the document is OpenAPI 3.0, whose schemas use draft-4 spellings.
fn is_openapi_30(root: &Value) -> bool {
    root.get("openapi")
        .and_then(Value::as_str)
        .is_some_and(|v| v.starts_with("3.0"))
}

/// `true` when keywords beside a schema's `$ref` apply, as in JSON Schema
/// 2020-12 (OpenAPI 3.1 and later). OpenAPI 3.0 and AsyncAPI ignore them.
fn ref_siblings_apply(root: &Value) -> bool {
    root.get("openapi")
        .and_then(Value::as_str)
        .is_some_and(|v| !v.starts_with("3.0"))
}

/// Keywords whose value is instance data, never a schema.
const INSTANCE_KEYWORDS: [&str; 5] = ["const", "default", "enum", "example", "examples"];

/// Keywords whose value maps names to schemas, so its keys are not keywords.
const SCHEMA_MAP_KEYWORDS: [&str; 5] = [
    "properties",
    "patternProperties",
    "dependentSchemas",
    "dependencies",
    "definitions",
];

/// Call `f` with every `$ref` a schema holds where a schema can be. The values
/// of `const`, `default`, `enum`, `example` and `examples` are instance data,
/// so a `$ref` key inside one is part of a value, not a reference.
pub fn for_each_schema_ref(schema: &Value, f: &mut impl FnMut(&str)) {
    match schema {
        Value::Object(obj) => {
            if let Some(reference) = obj.get("$ref").and_then(Value::as_str) {
                f(reference);
            }
            for (key, value) in obj {
                let key = key.as_str();
                if INSTANCE_KEYWORDS.contains(&key) {
                    continue;
                }
                match value {
                    Value::Object(schemas)
                        if key == "$defs" || SCHEMA_MAP_KEYWORDS.contains(&key) =>
                    {
                        for schema in schemas.values() {
                            for_each_schema_ref(schema, f);
                        }
                    }
                    _ => for_each_schema_ref(value, f),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                for_each_schema_ref(item, f);
            }
        }
        _ => {}
    }
}

/// Resolve a schema's `$ref` pointers into a self-contained schema.
///
/// Every referenced definition is carried in `$defs` and pointed at, so the
/// schema resolves against itself once it is separated from the document.
fn resolve_schema(value: &Value, root: &Value, defs: &mut SchemaDefs) -> Result<Value, ParseError> {
    let siblings = ref_siblings_apply(root);
    let mut resolved = resolve_schema_refs(value, root, defs, &BTreeMap::new(), siblings)?;
    if is_openapi_30(root) {
        convert_openapi_30_schema(&mut resolved);
    }
    Ok(resolved)
}

/// The document's definition pool, as the `$defs` object every schema in it
/// points into.
///
/// One pool per document rather than one per schema. A definition reachable
/// from many operations is then held once instead of once per operation, which
/// is what a document like Stripe's does with its `error` schema: 594
/// references, one per operation, each reaching most of the schema graph.
fn finish_schema_defs(defs: SchemaDefs, root: &Value) -> Option<Value> {
    let openapi_30 = is_openapi_30(root);
    let mut map = serde_json::Map::new();
    for (name, body) in defs.bodies {
        if let Some(mut body) = body {
            if openapi_30 {
                convert_openapi_30_schema(&mut body);
            }
            map.insert(name, body);
        }
    }
    if map.is_empty() {
        None
    } else {
        Some(Value::Object(map))
    }
}

/// Recursively rewrite `$ref` pointers to point inside the schema.
///
/// Each referenced definition is resolved once into `$defs` and referred to
/// from every use site. Inlining instead would copy a definition per use, which
/// on a document that reuses its schemas heavily expands combinatorially, and
/// cannot terminate at all when a definition refers back to itself.
fn resolve_schema_refs(
    value: &Value,
    root: &Value,
    defs: &mut SchemaDefs,
    scope: &BTreeMap<String, String>,
    siblings: bool,
) -> Result<Value, ParseError> {
    match value {
        Value::Object(obj) => {
            let pointer = match obj.get("$ref").and_then(|v| v.as_str()) {
                Some(ref_str) => Some(rewrite_ref(ref_str, root, defs, scope, siblings)?),
                None => None,
            };
            if let Some(pointer) = &pointer {
                if !siblings || obj.len() == 1 {
                    return Ok(pointer_ref(pointer));
                }
            }

            // Definitions the schema declares itself are lifted to the one
            // set the schema ends up carrying, under a name reserved there,
            // so a pointer at them still resolves once the schema is
            // detached from its document.
            let mut scope = scope.clone();
            if let Some(Value::Object(local_defs)) = obj.get("$defs") {
                for name in local_defs.keys() {
                    let hoisted = defs.reserve(name);
                    scope.insert(name.clone(), hoisted);
                }
                for (name, body) in local_defs {
                    let hoisted = scope.get(name).cloned().unwrap_or_else(|| name.clone());
                    let resolved = resolve_schema_refs(body, root, defs, &scope, siblings)?;
                    defs.bodies.insert(hoisted, Some(resolved));
                }
            }

            let mut new_obj = serde_json::Map::with_capacity(obj.len());
            for (key, val) in obj {
                let resolved = match key.as_str() {
                    // Its definitions now live in the schema's own set.
                    "$defs" => continue,
                    "$ref" => match &pointer {
                        Some(pointer) => Value::String(pointer.clone()),
                        None => val.clone(),
                    },
                    k if INSTANCE_KEYWORDS.contains(&k) => val.clone(),
                    k if SCHEMA_MAP_KEYWORDS.contains(&k) => match val {
                        Value::Object(schemas) => {
                            let mut map = serde_json::Map::with_capacity(schemas.len());
                            for (name, schema) in schemas {
                                let schema =
                                    resolve_schema_refs(schema, root, defs, &scope, siblings)?;
                                map.insert(name.clone(), schema);
                            }
                            Value::Object(map)
                        }
                        other => resolve_schema_refs(other, root, defs, &scope, siblings)?,
                    },
                    _ => resolve_schema_refs(val, root, defs, &scope, siblings)?,
                };
                new_obj.insert(key.clone(), resolved);
            }
            Ok(Value::Object(new_obj))
        }
        Value::Array(arr) => {
            let items: Result<Vec<_>, _> = arr
                .iter()
                .map(|v| resolve_schema_refs(v, root, defs, scope, siblings))
                .collect();
            Ok(Value::Array(items?))
        }
        other => Ok(other.clone()),
    }
}

/// The pointer a schema's `$ref` becomes once the schema is detached from its
/// document.
fn rewrite_ref(
    ref_str: &str,
    root: &Value,
    defs: &mut SchemaDefs,
    scope: &BTreeMap<String, String>,
    siblings: bool,
) -> Result<String, ParseError> {
    // A pointer into definitions the source schema declared. Those
    // are hoisted and renamed, so it points at the new name.
    // Only the first token names the definition. Anything after it
    // addresses a place inside that definition and is carried over
    // unchanged, so a pointer such as `#/$defs/Money/properties/amount`
    // follows the definition to its new name instead of resolving
    // against whichever definition kept the old one.
    if let Some(suffix) = ref_str.strip_prefix("#/$defs/") {
        let (first, rest) = match suffix.split_once('/') {
            Some((first, rest)) => (first, Some(rest)),
            None => (suffix, None),
        };
        return Ok(match scope.get(&pointer_unescape(first)) {
            Some(hoisted) => {
                let mut pointer = format!("#/$defs/{}", pointer_escape(hoisted));
                if let Some(rest) = rest {
                    pointer.push('/');
                    pointer.push_str(rest);
                }
                pointer
            }
            None => ref_str.to_string(),
        });
    }
    // An already-known pointer needs no second resolution, which is
    // also what stops a cycle: the body is in flight above us.
    if let Some(name) = defs.names.get(ref_str).cloned() {
        return Ok(local_pointer(&name));
    }
    let name = defs.name_for(ref_str);
    let target =
        resolve_ref(root, ref_str).ok_or_else(|| ParseError::UnresolvedRef(ref_str.to_string()))?;
    let resolved = resolve_schema_refs(target, root, defs, scope, siblings)?;
    defs.bodies.insert(name.clone(), Some(resolved));
    Ok(local_pointer(&name))
}

/// A pointer to a definition carried by the schema itself.
fn local_pointer(name: &str) -> String {
    format!("#/$defs/{}", pointer_escape(name))
}

/// A `$ref` node holding `pointer`.
fn pointer_ref(pointer: &str) -> Value {
    let mut obj = serde_json::Map::with_capacity(1);
    obj.insert("$ref".to_string(), Value::String(pointer.to_string()));
    Value::Object(obj)
}

/// Escape a name for use as one JSON Pointer token (RFC 6901): `~` then `/`.
pub(crate) fn pointer_escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Decode one JSON Pointer token (RFC 6901): `~1` then `~0`.
pub(crate) fn pointer_unescape(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

/// Resolve a component entry that may be a `$ref` into the object it names.
///
/// A reference chain is followed to its end; `visited` detects a cycle. Returns
/// `None` for an entry that is not an object.
fn resolve_component_ref<'a>(
    item: &'a Value,
    root: &'a Value,
    visited: &mut HashSet<String>,
) -> Result<Option<&'a Value>, ParseError> {
    let mut current = item;
    loop {
        let Some(obj) = current.as_object() else {
            return Ok(None);
        };
        let Some(ref_str) = obj.get("$ref").and_then(|v| v.as_str()) else {
            return Ok(Some(current));
        };
        if !visited.insert(ref_str.to_string()) {
            return Err(ParseError::SchemaError(format!(
                "circular $ref detected: {}",
                ref_str
            )));
        }
        current = resolve_ref(root, ref_str)
            .ok_or_else(|| ParseError::UnresolvedRef(ref_str.to_string()))?;
    }
}

/// Merge a path item's parameters with an operation's own.
///
/// A parameter is unique by name and location, and the operation's definition
/// replaces the path item's rather than joining it. Keeping both would validate
/// a value twice, so a stale inherited schema could reject what the operation
/// accepts. Header names are compared case-insensitively, as HTTP treats them.
fn merge_parameters(path_params: &[Parameter], op_params: Vec<Parameter>) -> Vec<Parameter> {
    let overridden = |p: &Parameter| {
        op_params.iter().any(|o| {
            o.location == p.location
                && if o.location == "header" {
                    o.name.eq_ignore_ascii_case(&p.name)
                } else {
                    o.name == p.name
                }
        })
    };
    let mut merged: Vec<Parameter> = path_params
        .iter()
        .filter(|p| !overridden(p))
        .cloned()
        .collect();
    merged.extend(op_params);
    merged
}

/// Parse `components.securitySchemes`, resolving `$ref` entries.
///
/// A scheme with an unknown `type`, or missing the fields its type requires, is
/// an error: the scheme decides which credential header an operation accepts.
fn parse_security_schemes(root: &Value) -> Result<BTreeMap<String, SecurityScheme>, ParseError> {
    let Some(schemes) = root
        .get("components")
        .and_then(|c| c.get("securitySchemes"))
        .and_then(|s| s.as_object())
    else {
        return Ok(BTreeMap::new());
    };

    let mut out = BTreeMap::new();
    for (name, value) in schemes {
        let mut visited = HashSet::new();
        let Some(resolved) = resolve_component_ref(value, root, &mut visited)? else {
            continue;
        };
        out.insert(name.clone(), parse_security_scheme(name, resolved)?);
    }
    Ok(out)
}

/// Parse one security scheme object.
///
/// Shared by `components.securitySchemes` and the inline schemes an AsyncAPI
/// server may declare, so both understand the same vocabulary.
fn parse_security_scheme(name: &str, resolved: &Value) -> Result<SecurityScheme, ParseError> {
    let Some(obj) = resolved.as_object() else {
        return Err(ParseError::SchemaError(format!(
            "security scheme '{}' must be an object",
            name
        )));
    };
    let Some(kind) = obj.get("type").and_then(|v| v.as_str()) else {
        return Err(ParseError::SchemaError(format!(
            "security scheme '{}' has no 'type'",
            name
        )));
    };

    let scheme = match kind {
        // OpenAPI's `apiKey` names a request parameter. AsyncAPI reuses the
        // word for a broker credential placed in the connection's user or
        // password field, which has no `name` and reaches no request.
        "apiKey" => {
            let location = obj
                .get("in")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    ParseError::SchemaError(format!(
                        "security scheme '{}' of type apiKey has no 'in'",
                        name
                    ))
                })?
                .to_ascii_lowercase();
            match location.as_str() {
                "user" | "password" => SecurityScheme::Transport {
                    kind: kind.to_string(),
                },
                _ => {
                    let key_name = obj.get("name").and_then(|v| v.as_str()).ok_or_else(|| {
                        ParseError::SchemaError(format!(
                            "security scheme '{}' of type apiKey has no 'name'",
                            name
                        ))
                    })?;
                    SecurityScheme::ApiKey {
                        name: key_name.to_string(),
                        location,
                    }
                }
            }
        }
        "http" => {
            let http_scheme = obj.get("scheme").and_then(|v| v.as_str()).ok_or_else(|| {
                ParseError::SchemaError(format!(
                    "security scheme '{}' of type http has no 'scheme'",
                    name
                ))
            })?;
            SecurityScheme::Http {
                scheme: http_scheme.to_ascii_lowercase(),
            }
        }
        "oauth2" => SecurityScheme::OAuth2,
        "openIdConnect" => SecurityScheme::OpenIdConnect,
        "mutualTLS" => SecurityScheme::MutualTls,
        // AsyncAPI's spelling of an API key in a header, query parameter
        // or cookie. Same shape as OpenAPI's `apiKey`, different name.
        "httpApiKey" => {
            let key_name = obj.get("name").and_then(|v| v.as_str()).ok_or_else(|| {
                ParseError::SchemaError(format!(
                    "security scheme '{}' of type httpApiKey has no 'name'",
                    name
                ))
            })?;
            let location = obj.get("in").and_then(|v| v.as_str()).ok_or_else(|| {
                ParseError::SchemaError(format!(
                    "security scheme '{}' of type httpApiKey has no 'in'",
                    name
                ))
            })?;
            SecurityScheme::ApiKey {
                name: key_name.to_string(),
                location: location.to_ascii_lowercase(),
            }
        }
        // The rest of AsyncAPI's set. A credential the transport or the
        // broker carries, so none reaches a request header.
        "X509"
        | "symmetricEncryption"
        | "asymmetricEncryption"
        | "scramSha256"
        | "scramSha512"
        | "gssapi"
        | "plain"
        | "userPassword" => SecurityScheme::Transport {
            kind: kind.to_string(),
        },
        other => {
            return Err(ParseError::SchemaError(format!(
                "security scheme '{}' has unknown type '{}'",
                name, other
            )));
        }
    };
    Ok(scheme)
}

/// Parse a `security` list. `None` when the key is absent, so an operation can
/// be told apart from one declaring `security: []` to opt out of the root.
fn parse_security(obj: &serde_json::Map<String, Value>) -> Option<Vec<SecurityRequirement>> {
    let arr = obj.get("security")?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(map) = entry.as_object() else {
            continue;
        };
        let mut requirement = SecurityRequirement::new();
        for (scheme, scopes) in map {
            let scopes = scopes
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            requirement.insert(scheme.clone(), scopes);
        }
        out.push(requirement);
    }
    Some(out)
}

/// HTTP methods we recognize in OpenAPI paths.
/// Includes `query` from OpenAPI 3.2 (RFC 9110 extension).
const HTTP_METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "head", "options", "trace", "query",
];

/// Parse an OpenAPI or AsyncAPI spec from a YAML/JSON string.
pub fn parse_spec(input: &str) -> Result<ApiSpec, ParseError> {
    // Parse YAML (also handles JSON since JSON is valid YAML)
    let root: Value = crate::yaml::from_str(input).map_err(ParseError::ParseError)?;

    let root_obj = root
        .as_object()
        .ok_or_else(|| ParseError::ParseError("spec root must be an object".into()))?;

    // Detect format
    let (format, version) = detect_format(root_obj)?;

    // Extract info
    let info = root_obj
        .get("info")
        .and_then(|v| v.as_object())
        .ok_or_else(|| ParseError::SchemaError("missing 'info' object".into()))?;

    let title = info
        .get("title")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ParseError::SchemaError("missing 'info.title'".into()))?
        .to_string();

    let api_version = info
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("0.0.0")
        .to_string();

    // Extract root-level x-barbacane-* extensions
    let extensions = extract_extensions(root_obj);

    // Extract global middlewares
    let global_middlewares =
        extract_middlewares(root_obj, "the document root")?.unwrap_or_default();

    // Security schemes and the root-level requirement they are referenced by
    let mut security_schemes = parse_security_schemes(&root)?;
    let security = parse_security(root_obj);

    // One definition pool for the whole document. Every schema points into it,
    // so a definition many operations reach is held once.
    let mut defs = SchemaDefs::default();

    // Parse operations based on format
    let operations = match format {
        SpecFormat::OpenApi => parse_openapi_paths(root_obj, &root, &mut defs)?,
        SpecFormat::AsyncApi => {
            // AsyncAPI puts security requirements on servers and operations;
            // an inline scheme is registered as it is read.
            let server_security = parse_server_security(root_obj, &root, &mut security_schemes)?;
            let channel_servers = parse_channel_servers(root_obj, &server_security)?;
            parse_asyncapi_channels(
                root_obj,
                &root,
                &server_security,
                &channel_servers,
                &mut security_schemes,
                &mut defs,
            )?
        }
    };

    check_extension_placement(&extensions, Place::Root, "the document root")?;
    for op in &operations {
        check_extension_placement(
            &op.extensions,
            Place::Operation,
            &format!("{} {}", op.method, op.path),
        )?;
    }
    let unknown_extensions = check_other_extensions(root_obj, &format)?;

    let schema_defs = finish_schema_defs(defs, &root);

    Ok(ApiSpec {
        filename: None,
        schema_defs,
        format,
        version,
        title,
        api_version,
        operations,
        global_middlewares,
        extensions,
        security_schemes,
        security,
        unknown_extensions,
    })
}

/// Parse a spec from a file path.
pub fn parse_spec_file(path: &std::path::Path) -> Result<ApiSpec, ParseError> {
    parse_named_spec(&read_spec_file(path)?, path)
}

/// The text of a spec file: `E1002` when it is not UTF-8.
pub fn read_spec_file(path: &std::path::Path) -> Result<String, ParseError> {
    String::from_utf8(std::fs::read(path)?)
        .map_err(|e| ParseError::ParseError(format!("the file is not UTF-8: {e}")))
}

/// Parse the text of the spec file at `path`, named after the file.
pub fn parse_named_spec(content: &str, path: &std::path::Path) -> Result<ApiSpec, ParseError> {
    let mut spec = parse_spec(content)?;
    spec.filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string());
    Ok(spec)
}

/// Detect whether this is OpenAPI or AsyncAPI and extract the version.
fn detect_format(
    root: &serde_json::Map<String, Value>,
) -> Result<(SpecFormat, String), ParseError> {
    if let Some(version) = root.get("openapi").and_then(|v| v.as_str()) {
        if !version.starts_with("3.") {
            return Err(ParseError::UnsupportedVersion(format!(
                "unsupported OpenAPI version: {} (only 3.x supported)",
                version
            )));
        }
        Ok((SpecFormat::OpenApi, version.to_string()))
    } else if let Some(version) = root.get("asyncapi").and_then(|v| v.as_str()) {
        if !version.starts_with("3.") {
            return Err(ParseError::UnsupportedVersion(format!(
                "unsupported AsyncAPI version: {} (only 3.x supported)",
                version
            )));
        }
        Ok((SpecFormat::AsyncApi, version.to_string()))
    } else {
        Err(ParseError::UnknownFormat)
    }
}

/// The `x-barbacane-*` extensions the compiler reads.
pub(crate) const KNOWN_EXTENSIONS: &[&str] = &[
    "x-barbacane-allow-encoded-slashes",
    "x-barbacane-dispatch",
    "x-barbacane-middlewares",
    "x-barbacane-waf",
];

/// The extension that lets a path parameter hold an encoded `/` or `\`.
pub const ALLOW_ENCODED_SLASHES: &str = "x-barbacane-allow-encoded-slashes";

/// The objects a known `x-barbacane-*` extension can be set on, and the
/// others (`Other`: servers, webhooks, AsyncAPI channels and messages).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Root,
    PathItem,
    Operation,
    Other,
}

/// Refuse (E1017) a known extension set where it has no effect: it would
/// compile and do nothing. An unknown `x-barbacane-*` key is the compiler's
/// E1015 error.
fn check_extension_placement(
    extensions: &BTreeMap<String, Value>,
    place: Place,
    location: &str,
) -> Result<(), ParseError> {
    for key in extensions.keys() {
        let (allowed, remedy) = match key.as_str() {
            "x-barbacane-dispatch" => (place == Place::Operation, "set it on each operation"),
            "x-barbacane-middlewares" => (
                matches!(place, Place::Root | Place::Operation),
                "set it on each operation, or at the document root for every operation",
            ),
            "x-barbacane-waf" => (place == Place::Root, "set it at the document root"),
            ALLOW_ENCODED_SLASHES => (
                matches!(place, Place::Root | Place::Operation),
                "set it on each operation, or at the document root for every operation",
            ),
            _ => continue,
        };
        if !allowed {
            return Err(ParseError::MisplacedExtension(format!(
                "{key} on {location} has no effect; {remedy}"
            )));
        }
    }
    if extensions
        .get(ALLOW_ENCODED_SLASHES)
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(ParseError::InvalidEncodedSlashes(format!(
            "{ALLOW_ENCODED_SLASHES} on {location} must be true or false"
        )));
    }
    Ok(())
}

/// Check the `x-barbacane-*` keys of the objects other than the root and the
/// operations: path items, servers, webhooks (which are not served), and
/// AsyncAPI servers, channels and messages. A known extension there that has
/// no effect fails (E1017); the unknown ones are returned with their place.
fn check_other_extensions(
    root: &serde_json::Map<String, Value>,
    format: &SpecFormat,
) -> Result<Vec<(String, String)>, ParseError> {
    let mut unknown = Vec::new();
    let mut scan = |value: &Value, place: Place, location: String| -> Result<(), ParseError> {
        let Some(obj) = value.as_object() else {
            return Ok(());
        };
        let extensions = extract_extensions(obj);
        check_extension_placement(&extensions, place, &location)?;
        unknown.extend(
            extensions
                .into_keys()
                .filter(|key| !KNOWN_EXTENSIONS.contains(&key.as_str()))
                .map(|key| (key, location.clone())),
        );
        Ok(())
    };
    // The members of a map, or of a server list keyed by their URL.
    fn entries(value: Option<&Value>) -> Vec<(&str, &Value)> {
        match value {
            Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.as_str(), v)).collect(),
            Some(Value::Array(list)) => list
                .iter()
                .map(|v| (v.get("url").and_then(Value::as_str).unwrap_or(""), v))
                .collect(),
            _ => Vec::new(),
        }
    }
    match format {
        SpecFormat::OpenApi => {
            for (url, server) in entries(root.get("servers")) {
                scan(server, Place::Other, format!("server {url}"))?;
            }
            for (path, item) in entries(root.get("paths")) {
                scan(item, Place::PathItem, format!("path {path}"))?;
                for (url, server) in entries(item.get("servers")) {
                    scan(
                        server,
                        Place::Other,
                        format!("a server of path {path} ({url})"),
                    )?;
                }
                for method in HTTP_METHODS {
                    for (url, server) in entries(item.get(*method).and_then(|op| op.get("servers")))
                    {
                        let at = format!("a server of {} {path} ({url})", method.to_uppercase());
                        scan(server, Place::Other, at)?;
                    }
                }
            }
            let components = root.get("components");
            for (name, item) in entries(components.and_then(|c| c.get("pathItems"))) {
                scan(item, Place::PathItem, format!("path item {name}"))?;
            }
            for (name, item) in entries(root.get("webhooks")) {
                scan(item, Place::Other, format!("webhook {name}"))?;
                for method in HTTP_METHODS {
                    if let Some(op) = item.get(*method) {
                        let at = format!("webhook {name} ({})", method.to_uppercase());
                        scan(op, Place::Other, at)?;
                    }
                }
            }
        }
        SpecFormat::AsyncApi => {
            let components = root.get("components");
            for (scope, servers) in [
                ("server", root.get("servers")),
                ("server", components.and_then(|c| c.get("servers"))),
            ] {
                for (name, server) in entries(servers) {
                    scan(server, Place::Other, format!("{scope} {name}"))?;
                }
            }
            for channels in [
                root.get("channels"),
                components.and_then(|c| c.get("channels")),
            ] {
                for (name, channel) in entries(channels) {
                    scan(channel, Place::Other, format!("channel {name}"))?;
                    for (message, body) in entries(channel.get("messages")) {
                        let at = format!("message {message} of channel {name}");
                        scan(body, Place::Other, at)?;
                    }
                }
            }
            for (name, message) in entries(components.and_then(|c| c.get("messages"))) {
                scan(message, Place::Other, format!("message {name}"))?;
            }
        }
    }
    Ok(unknown)
}

/// An operation's lifecycle dates: `x-sunset` as the IMF-fixdate the
/// `Sunset` header carries (RFC 8594), and `x-deprecation` as the Unix
/// seconds the `Deprecation` header carries (RFC 9745). The sunset must not
/// be earlier than the deprecation (RFC 9745 section 4). E1018 otherwise.
fn parse_lifecycle(
    op_obj: &serde_json::Map<String, Value>,
    location: &str,
) -> Result<(Option<String>, Option<i64>), ParseError> {
    let sunset = parse_lifecycle_date(op_obj, "x-sunset", location)?;
    let deprecation = parse_lifecycle_date(op_obj, "x-deprecation", location)?;
    if let (Some(sunset), Some(deprecation)) = (sunset, deprecation) {
        if sunset < deprecation {
            return Err(ParseError::InvalidLifecycleDate(format!(
                "x-sunset on {location} is earlier than its x-deprecation"
            )));
        }
    }
    Ok((
        sunset.map(|date| date.format("%a, %d %b %Y %H:%M:%S GMT").to_string()),
        deprecation.map(|date| date.and_utc().timestamp()),
    ))
}

/// The date of an operation's `key`, in UTC. An HTTP-date is read without its
/// day name; an RFC 3339 date-time, or a full date read as midnight UTC, is
/// accepted too. Anything else is E1018.
fn parse_lifecycle_date(
    op_obj: &serde_json::Map<String, Value>,
    key: &str,
    location: &str,
) -> Result<Option<chrono::NaiveDateTime>, ParseError> {
    let Some(value) = op_obj.get(key) else {
        return Ok(None);
    };
    let date = value.as_str().map(str::trim).and_then(|text| {
        let http_date = text
            .split_once(", ")
            .filter(|(day, _)| ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].contains(day))
            .and_then(|(_, rest)| {
                chrono::NaiveDateTime::parse_from_str(rest, "%d %b %Y %H:%M:%S GMT").ok()
            });
        http_date
            .or_else(|| {
                chrono::DateTime::parse_from_rfc3339(text)
                    .ok()
                    .map(|d| d.naive_utc())
            })
            .or_else(|| {
                chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
                    .ok()
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
            })
    });
    match date {
        Some(date) => Ok(Some(date)),
        None => Err(ParseError::InvalidLifecycleDate(format!(
            "{key} {value} on {location} is not a date: write an HTTP-date such as \
             \"Thu, 31 Dec 2026 23:59:59 GMT\", or an RFC 3339 date such as \"2026-12-31\""
        ))),
    }
}

/// Extract all x-barbacane-* keys from an object.
fn extract_extensions(obj: &serde_json::Map<String, Value>) -> BTreeMap<String, Value> {
    obj.iter()
        .filter(|(k, _)| k.starts_with("x-barbacane-"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The keys a middleware entry may set.
const MIDDLEWARE_ENTRY_KEYS: &[&str] = &["name", "config", "enabled"];

/// The `x-barbacane-middlewares` of an object, `None` when it has none.
/// `location` names the object in errors. A value that is not a list, or an
/// entry that is not an object of the keys above with their types, is E1011.
fn extract_middlewares(
    obj: &serde_json::Map<String, Value>,
    location: &str,
) -> Result<Option<Vec<MiddlewareConfig>>, ParseError> {
    let Some(value) = obj.get("x-barbacane-middlewares") else {
        return Ok(None);
    };
    let Value::Array(entries) = value else {
        return Err(ParseError::InvalidMiddleware(format!(
            "x-barbacane-middlewares in {location} must be a list"
        )));
    };
    entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let at = || {
                format!(
                    "entry #{} of x-barbacane-middlewares in {location}",
                    idx + 1
                )
            };
            let Value::Object(fields) = entry else {
                return Err(ParseError::InvalidMiddleware(format!(
                    "{} must be an object",
                    at()
                )));
            };
            if let Some(key) = fields
                .keys()
                .find(|k| !MIDDLEWARE_ENTRY_KEYS.contains(&k.as_str()))
            {
                return Err(ParseError::InvalidMiddleware(format!(
                    "{} sets unknown key '{key}' (expected name, config, enabled)",
                    at()
                )));
            }
            if !config_is_an_object(fields) {
                return Err(ParseError::InvalidMiddleware(format!(
                    "{}: `config` must be an object",
                    at()
                )));
            }
            serde_json::from_value(entry.clone())
                .map_err(|e| ParseError::InvalidMiddleware(format!("{}: {e}", at())))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// Whether an entry's `config`, when it sets one, is an object. A null
/// `config` is an omitted one.
fn config_is_an_object(fields: &serde_json::Map<String, Value>) -> bool {
    matches!(
        fields.get("config"),
        None | Some(Value::Null | Value::Object(_))
    )
}

/// The keys a dispatcher entry may set.
const DISPATCH_ENTRY_KEYS: &[&str] = &["name", "config"];

/// The `x-barbacane-dispatch` of an operation, `None` when it has none.
/// `location` names the operation in errors. A value that is not an object of
/// the keys above with their types is E1019.
fn extract_dispatch(
    obj: &serde_json::Map<String, Value>,
    location: &str,
) -> Result<Option<DispatchConfig>, ParseError> {
    let Some(value) = obj.get("x-barbacane-dispatch") else {
        return Ok(None);
    };
    let at = || format!("x-barbacane-dispatch in {location}");
    let Value::Object(fields) = value else {
        return Err(ParseError::InvalidDispatch(format!(
            "{} must be an object",
            at()
        )));
    };
    if let Some(key) = fields
        .keys()
        .find(|k| !DISPATCH_ENTRY_KEYS.contains(&k.as_str()))
    {
        return Err(ParseError::InvalidDispatch(format!(
            "{} sets unknown key '{key}' (expected name, config)",
            at()
        )));
    }
    if !config_is_an_object(fields) {
        return Err(ParseError::InvalidDispatch(format!(
            "{}: `config` must be an object",
            at()
        )));
    }
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|e| ParseError::InvalidDispatch(format!("{}: {e}", at())))
}

/// Parse OpenAPI 3.x paths into operations.
fn parse_openapi_paths(
    root: &serde_json::Map<String, Value>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<Vec<Operation>, ParseError> {
    let mut operations = Vec::new();
    let root_bases =
        server_base_paths(root, "the document root")?.unwrap_or_else(|| vec![String::new()]);

    let paths = match root.get("paths").and_then(|v| v.as_object()) {
        Some(p) => p,
        None => return Ok(operations), // No paths is valid (empty API)
    };

    for (path, path_item) in paths {
        // A path item may be a reference, which is how a spec reuses one across
        // paths. Reading it without resolving finds no methods, so every
        // operation it holds would be dropped without a word.
        let mut visited = HashSet::new();
        let path_item =
            resolve_component_ref(path_item, spec_root, &mut visited)?.ok_or_else(|| {
                ParseError::SchemaError(format!("path item for '{}' must be an object", path))
            })?;
        let path_obj = path_item.as_object().ok_or_else(|| {
            ParseError::SchemaError(format!("path item for '{}' must be an object", path))
        })?;

        check_extension_placement(
            &extract_extensions(path_obj),
            Place::PathItem,
            &format!("path {path}"),
        )?;

        let item_bases = server_base_paths(path_obj, &format!("path {path}"))?
            .unwrap_or_else(|| root_bases.clone());

        // Path-level parameters (inherited by all operations)
        let path_params = parse_parameters(path_obj, spec_root, defs, &format!("path {path}"))?;

        for method in HTTP_METHODS {
            if let Some(op_value) = path_obj.get(*method) {
                let op_obj = op_value.as_object().ok_or_else(|| {
                    ParseError::SchemaError(format!(
                        "operation {} {} must be an object",
                        method.to_uppercase(),
                        path
                    ))
                })?;

                let params = merge_parameters(
                    &path_params,
                    parse_parameters(
                        op_obj,
                        spec_root,
                        defs,
                        &format!("{} {}", method.to_uppercase(), path),
                    )?,
                );

                let operation_id = op_obj
                    .get("operationId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let summary = op_obj
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let description = op_obj
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let request_body = parse_request_body(
                    op_obj,
                    spec_root,
                    defs,
                    &format!("{} {}", method.to_uppercase(), path),
                )?;
                let responses = parse_responses(op_obj, spec_root, defs)?;

                let location = format!("{} {}", method.to_uppercase(), path);
                let dispatch = extract_dispatch(op_obj, &location)?;
                let middlewares = extract_middlewares(op_obj, &location)?;

                // Extract deprecated flag (standard OpenAPI field)
                let deprecated = op_obj
                    .get("deprecated")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let (sunset, deprecation) =
                    parse_lifecycle(op_obj, &format!("{} {}", method.to_uppercase(), path))?;

                let extensions = extract_extensions(op_obj);

                let base_paths = operation_base_paths(
                    op_obj,
                    &item_bases,
                    &format!("{} {}", method.to_uppercase(), path),
                )?;

                operations.push(Operation {
                    path: path.clone(),
                    base_paths,
                    method: method.to_uppercase(),
                    operation_id,
                    summary,
                    description,
                    parameters: params,
                    request_body,
                    dispatch,
                    middlewares,
                    deprecated,
                    sunset,
                    deprecation,
                    extensions,
                    messages: Vec::new(), // OpenAPI doesn't use AsyncAPI messages
                    bindings: BTreeMap::new(), // OpenAPI doesn't use protocol bindings
                    responses,
                    security: parse_security(op_obj),
                });
            }
        }

        // OpenAPI 3.2: parse additionalOperations (custom HTTP methods)
        if let Some(additional) = path_obj
            .get("additionalOperations")
            .and_then(|v| v.as_object())
        {
            for (method_name, op_value) in additional {
                let op_obj = op_value.as_object().ok_or_else(|| {
                    ParseError::SchemaError(format!(
                        "additionalOperations.{} on {} must be an object",
                        method_name, path
                    ))
                })?;

                let params = merge_parameters(
                    &path_params,
                    parse_parameters(
                        op_obj,
                        spec_root,
                        defs,
                        &format!("{} {}", method_name.to_uppercase(), path),
                    )?,
                );

                let operation_id = op_obj
                    .get("operationId")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let summary = op_obj
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let description = op_obj
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());

                let request_body = parse_request_body(
                    op_obj,
                    spec_root,
                    defs,
                    &format!("{} {}", method_name.to_uppercase(), path),
                )?;
                let responses = parse_responses(op_obj, spec_root, defs)?;
                let location = format!("{} {}", method_name.to_uppercase(), path);
                let dispatch = extract_dispatch(op_obj, &location)?;
                let middlewares = extract_middlewares(op_obj, &location)?;

                let deprecated = op_obj
                    .get("deprecated")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let (sunset, deprecation) =
                    parse_lifecycle(op_obj, &format!("{} {}", method_name.to_uppercase(), path))?;

                let extensions = extract_extensions(op_obj);

                let base_paths = operation_base_paths(
                    op_obj,
                    &item_bases,
                    &format!("{} {}", method_name.to_uppercase(), path),
                )?;

                operations.push(Operation {
                    path: path.clone(),
                    base_paths,
                    method: method_name.to_uppercase(),
                    operation_id,
                    summary,
                    description,
                    parameters: params,
                    request_body,
                    dispatch,
                    middlewares,
                    deprecated,
                    sunset,
                    deprecation,
                    extensions,
                    messages: Vec::new(),
                    bindings: BTreeMap::new(),
                    responses,
                    security: parse_security(op_obj),
                });
            }
        }
    }

    Ok(operations)
}

/// The base paths of an operation: those of its own `servers`, or else of
/// `inherited`, its path item's or the document's. Empty when the only one is
/// the root.
fn operation_base_paths(
    op_obj: &serde_json::Map<String, Value>,
    inherited: &[String],
    location: &str,
) -> Result<Vec<String>, ParseError> {
    let bases = server_base_paths(op_obj, location)?.unwrap_or_else(|| inherited.to_vec());
    Ok(if bases.iter().all(String::is_empty) {
        Vec::new()
    } else {
        bases
    })
}

/// The path prefixes an object's `servers` put before its paths, in order and
/// without repeats: the path of each server URL, its variables at their
/// defaults, without a trailing slash, so a server at the root gives `""`.
/// `None` when the object declares no servers (or an empty list), which
/// OpenAPI reads as one server at `/` on the document and as no override on a
/// path item or operation.
fn server_base_paths(
    obj: &serde_json::Map<String, Value>,
    location: &str,
) -> Result<Option<Vec<String>>, ParseError> {
    let Some(servers) = obj.get("servers") else {
        return Ok(None);
    };
    let invalid =
        |reason: String| ParseError::SchemaError(format!("servers of {location}: {reason}"));
    let servers = servers
        .as_array()
        .ok_or_else(|| invalid("must be a list".into()))?;
    if servers.is_empty() {
        return Ok(None);
    }
    let mut bases: Vec<String> = Vec::new();
    for server in servers {
        let url = server
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("a server has no 'url'".into()))?;
        let base = server_base_path(url, server.get("variables"))
            .map_err(|reason| invalid(format!("'{url}' {reason}")))?;
        if !bases.contains(&base) {
            bases.push(base);
        }
    }
    Ok(Some(bases))
}

/// The path of a server URL, its variables replaced by their defaults: what
/// follows the authority in an absolute URL (`https://host/v1`, `//host/v1`),
/// or the URL itself when it is a path (`/v1`). Empty for the root.
fn server_base_path(url: &str, variables: Option<&Value>) -> Result<String, String> {
    let mut resolved = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(open) = rest.find('{') {
        resolved.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or_else(|| "has an unclosed '{'".to_string())?;
        let name = &after[..close];
        match variables
            .and_then(|v| v.get(name))
            .and_then(|v| v.get("default"))
            .and_then(Value::as_str)
        {
            Some(default) => resolved.push_str(default),
            // Left in place: only a variable in the path matters here.
            None => resolved.push_str(&rest[open..open + close + 2]),
        }
        rest = &after[close + 1..];
    }
    resolved.push_str(rest);

    let after_authority = resolved
        .split_once("://")
        .map(|(_, rest)| rest)
        .or_else(|| resolved.strip_prefix("//"));
    let path = match after_authority {
        Some(rest) => rest.find('/').map_or("", |slash| &rest[slash..]),
        None => resolved.as_str(),
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect();
    if let Some(segment) = segments
        .iter()
        .find(|s| s.contains(['{', '}']) || **s == "..")
    {
        return Err(format!(
            "has '{segment}' in its path, which is not a path the gateway can serve \
             (a variable without a default, or '..')"
        ));
    }
    Ok(if segments.is_empty() {
        String::new()
    } else {
        format!("/{}", segments.join("/"))
    })
}

/// Parse parameters from a path item or operation object. `context` names
/// the object in errors.
///
/// A parameter is described by `schema` with an optional `style` and
/// `explode`, or by `content` naming one media type; `in: querystring`
/// (OpenAPI 3.2) takes `content` only.
fn parse_parameters(
    obj: &serde_json::Map<String, Value>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
    context: &str,
) -> Result<Vec<Parameter>, ParseError> {
    let arr = match obj.get("parameters") {
        None => return Ok(Vec::new()),
        Some(Value::Array(arr)) => arr,
        Some(_) => {
            return Err(ParseError::SchemaError(format!(
                "the 'parameters' of {context} is not a list"
            )))
        }
    };

    let mut params = Vec::with_capacity(arr.len());
    for (index, item) in arr.iter().enumerate() {
        // An entry may be a `$ref` to `#/components/parameters/...`, which carries
        // `in` and `name` on the target rather than on the entry itself.
        let mut visited = HashSet::new();
        let invalid = |reason: String| {
            ParseError::SchemaError(format!("parameter #{} of {context} {reason}", index + 1))
        };
        let param_obj = resolve_component_ref(item, spec_root, &mut visited)?
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("must be an object".into()))?;
        let name = param_obj
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| invalid("has no 'name'".into()))?;
        let invalid = |reason: &str| {
            ParseError::SchemaError(format!("parameter '{name}' of {context} {reason}"))
        };
        let location = param_obj
            .get("in")
            .and_then(|v| v.as_str())
            .ok_or_else(|| invalid("has no 'in'"))?;
        let styles: &[&str] = match location {
            "path" => &["simple", "label", "matrix"],
            "query" => &["form", "spaceDelimited", "pipeDelimited", "deepObject"],
            "header" => &["simple"],
            "cookie" => &["form", "cookie"],
            "querystring" => &[],
            other => {
                return Err(invalid(&format!(
                    "has 'in: {other}'; it must be path, query, header, cookie or querystring"
                )))
            }
        };

        let style = match param_obj.get("style") {
            None => None,
            Some(Value::String(style)) if styles.contains(&style.as_str()) => Some(style.clone()),
            Some(style) => {
                let style = style
                    .as_str()
                    .map_or_else(|| style.to_string(), str::to_string);
                return Err(invalid(&format!(
                    "has 'style: {style}'; a {location} parameter takes {}",
                    if styles.is_empty() {
                        "none".to_string()
                    } else {
                        styles.join(", ")
                    }
                )));
            }
        };
        let explode = match param_obj.get("explode") {
            None => None,
            Some(Value::Bool(explode)) => Some(*explode),
            Some(_) => return Err(invalid("has an 'explode' that is not a boolean")),
        };

        let (raw_schema, media_type) = match (param_obj.get("schema"), param_obj.get("content")) {
            (Some(_), Some(_)) => return Err(invalid("has both 'schema' and 'content'")),
            (Some(_), None) if location == "querystring" => {
                return Err(invalid(
                    "is in the querystring, so it takes 'content', not 'schema'",
                ))
            }
            (Some(schema), None) => (Some(schema.clone()), None),
            (None, Some(content)) => {
                if style.is_some() || explode.is_some() {
                    return Err(invalid(
                        "has 'content', which takes no 'style' or 'explode'",
                    ));
                }
                let (media_type, media) = content
                    .as_object()
                    .filter(|c| c.len() == 1)
                    .and_then(|c| c.iter().next())
                    .ok_or_else(|| {
                        invalid("has a 'content' that does not name exactly one media type")
                    })?;
                (
                    media.get("schema").cloned(),
                    Some(media_type.to_ascii_lowercase()),
                )
            }
            (None, None) => (None, None),
        };

        let schema = raw_schema
            .map(|s| resolve_schema(&s, spec_root, defs))
            .transpose()?;

        let required = match param_obj.get("required") {
            None => false,
            Some(Value::Bool(required)) => *required,
            Some(_) => return Err(invalid("has a 'required' that is not a boolean")),
        };

        params.push(Parameter {
            name: name.to_string(),
            location: location.to_string(),
            required,
            schema,
            style,
            explode,
            media_type,
        });
    }
    Ok(params)
}

/// Parse request body from an operation object.
fn parse_request_body(
    obj: &serde_json::Map<String, Value>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
    context: &str,
) -> Result<Option<RequestBody>, ParseError> {
    let Some(body) = obj.get("requestBody") else {
        return Ok(None);
    };
    let invalid =
        |reason: &str| ParseError::SchemaError(format!("the 'requestBody' of {context} {reason}"));
    let mut visited = HashSet::new();
    let body = resolve_component_ref(body, spec_root, &mut visited)?
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("is not an object"))?;

    let required = match body.get("required") {
        None => false,
        Some(Value::Bool(required)) => *required,
        Some(_) => return Err(invalid("has a 'required' that is not a boolean")),
    };

    let content_obj = body
        .get("content")
        .and_then(|v| v.as_object())
        .ok_or_else(|| invalid("has no 'content' map of media types"))?;

    let mut content = BTreeMap::new();
    for (media_type, media_obj) in content_obj {
        let media_obj = media_obj
            .as_object()
            .ok_or_else(|| invalid(&format!("has a '{media_type}' entry that is not an object")))?;
        let raw_schema = media_obj.get("schema").cloned();
        let schema = raw_schema
            .map(|s| resolve_schema(&s, spec_root, defs))
            .transpose()?;
        content.insert(media_type.clone(), ContentSchema { schema });
    }

    Ok(Some(RequestBody { required, content }))
}

/// Parse response definitions from an operation object.
fn parse_responses(
    obj: &serde_json::Map<String, Value>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<BTreeMap<String, ResponseContent>, ParseError> {
    let Some(responses) = obj.get("responses").and_then(|v| v.as_object()) else {
        return Ok(BTreeMap::new());
    };

    let mut result = BTreeMap::new();
    for (status_code, resp_value) in responses {
        // Resolve a `$ref` on the response object itself, without descending:
        // each content schema is resolved below, and resolving twice would meet
        // the `#/$defs/` pointers the first pass produced.
        let mut visited = HashSet::new();
        let Some(resolved) = resolve_component_ref(resp_value, spec_root, &mut visited)? else {
            continue;
        };
        let Some(resp_obj) = resolved.as_object() else {
            continue;
        };

        let Some(content_obj) = resp_obj.get("content").and_then(|v| v.as_object()) else {
            continue;
        };

        let mut content = BTreeMap::new();
        for (media_type, media_obj) in content_obj {
            let raw_schema = media_obj.as_object().and_then(|o| o.get("schema").cloned());
            let schema = raw_schema
                .map(|s| resolve_schema(&s, spec_root, defs))
                .transpose()?;
            content.insert(media_type.clone(), ContentSchema { schema });
        }

        if !content.is_empty() {
            result.insert(status_code.clone(), ResponseContent { content });
        }
    }
    Ok(result)
}

/// Parse AsyncAPI 3.x channels and operations.
///
/// AsyncAPI 3.x structure:
/// - `channels`: Map of channel names to channel definitions (address, messages)
/// - `operations`: Map of operation IDs to operation definitions (action, channel ref)
fn parse_asyncapi_channels(
    root: &serde_json::Map<String, Value>,
    spec_root: &Value,
    server_security: &BTreeMap<String, Vec<String>>,
    channel_servers: &BTreeMap<String, Vec<String>>,
    security_schemes: &mut BTreeMap<String, SecurityScheme>,
    defs: &mut SchemaDefs,
) -> Result<Vec<Operation>, ParseError> {
    let mut operations = Vec::new();

    // Parse channels first to build a lookup map
    let channels = root.get("channels").and_then(|v| v.as_object());
    let ops = root.get("operations").and_then(|v| v.as_object());

    // If no operations defined, return empty
    let ops = match ops {
        Some(o) => o,
        None => return Ok(operations),
    };

    // Build channel lookup: channel_name -> (address, messages, parameters, bindings)
    let channel_lookup = build_channel_lookup(channels, spec_root, defs)?;

    for (op_id, op_value) in ops {
        // An operation may be a reference to one under `components/operations`.
        let op_obj = resolve_component_ref(op_value, spec_root, &mut HashSet::new())?
            .and_then(Value::as_object)
            .ok_or_else(|| {
                ParseError::SchemaError(format!("operation '{}' must be an object", op_id))
            })?;

        // Extract action (send/receive)
        let action = op_obj
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ParseError::SchemaError(format!("operation '{}' missing 'action' field", op_id))
            })?;

        // Normalize action to uppercase for consistency with HTTP methods
        let method = match action {
            "send" => "SEND",
            "receive" => "RECEIVE",
            other => {
                return Err(ParseError::SchemaError(format!(
                    "operation '{}' has invalid action '{}' (must be 'send' or 'receive')",
                    op_id, other
                )))
            }
        }
        .to_string();

        // Resolve channel reference
        let (address, channel_messages, channel_params, channel_bindings) =
            resolve_channel_ref(op_obj, &channel_lookup, spec_root, defs)?;
        if address.is_empty() {
            return Err(ParseError::SchemaError(format!(
                "operation '{op_id}' is on a channel without an address; the gateway routes an \
                 operation at its channel's address"
            )));
        }

        // The operation needs a credential of the server the channel is reached
        // through and, when it declares `security`, one of its own as well.
        let reached = operation_servers(op_obj, channel_servers, server_security)?;
        let security = server_security_requirement(reached.as_deref(), server_security);
        let security = match op_obj.get("security") {
            None => security,
            Some(entries) => {
                let entries = entries.as_array().ok_or_else(|| {
                    ParseError::SchemaError(format!(
                        "operation '{op_id}' security must be a list of security schemes"
                    ))
                })?;
                let owner = format!("operation '{op_id}'");
                let names = parse_security_entries(
                    &owner,
                    &format!("operation:{op_id}"),
                    entries,
                    spec_root,
                    security_schemes,
                )?;
                operation_security_requirement(security, &names)
            }
        };

        // Parse operation-level messages (may override or filter channel messages)
        let messages = parse_operation_messages(op_obj, &channel_messages, spec_root, defs)?;

        let request_body = if method == "SEND" {
            send_request_body(&messages)
        } else {
            None
        };

        // Merge channel and operation-level bindings
        let mut bindings = channel_bindings;
        if let Some(op_bindings) = op_obj.get("bindings").and_then(|v| v.as_object()) {
            for (protocol, config) in op_bindings {
                bindings.insert(protocol.clone(), config.clone());
            }
        }

        let location = format!("operation '{op_id}'");
        let dispatch = extract_dispatch(op_obj, &location)?;
        let middlewares = extract_middlewares(op_obj, &location)?;

        // Extract deprecated and sunset
        let deprecated = op_obj
            .get("deprecated")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let (sunset, deprecation) = parse_lifecycle(op_obj, &format!("operation '{op_id}'"))?;

        let extensions = extract_extensions(op_obj);

        let summary = op_obj
            .get("summary")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let description = op_obj
            .get("description")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        operations.push(Operation {
            path: address,
            base_paths: Vec::new(),
            method,
            operation_id: Some(op_id.clone()),
            summary,
            description,
            parameters: channel_params,
            request_body,
            dispatch,
            middlewares,
            deprecated,
            sunset,
            deprecation,
            extensions,
            messages,
            bindings,
            responses: BTreeMap::new(),
            security,
        });
    }

    Ok(operations)
}

/// Channel info: (address, messages, parameters, bindings).
type ChannelInfo = (
    String,
    Vec<Message>,
    Vec<Parameter>,
    BTreeMap<String, Value>,
);

/// The security scheme names each AsyncAPI server requires: one of them
/// satisfies the connection.
fn parse_server_security(
    root: &serde_json::Map<String, Value>,
    spec_root: &Value,
    schemes: &mut BTreeMap<String, SecurityScheme>,
) -> Result<BTreeMap<String, Vec<String>>, ParseError> {
    let mut by_server = BTreeMap::new();

    let Some(servers) = root.get("servers").and_then(|v| v.as_object()) else {
        return Ok(by_server);
    };

    for (server_name, server) in servers {
        // A server declaring no security is recorded with an empty list, not
        // skipped: a channel reachable through it can be reached without a
        // credential, and that is an alternative the operation must keep.
        let Some(entries) = server.get("security").and_then(|v| v.as_array()) else {
            by_server.insert(server_name.clone(), Vec::new());
            continue;
        };
        let names = parse_security_entries(
            &format!("server '{server_name}'"),
            server_name,
            entries,
            spec_root,
            schemes,
        )?;
        by_server.insert(server_name.clone(), names);
    }

    Ok(by_server)
}

/// The names of the schemes an AsyncAPI `security` list holds, for `owner` (a
/// server or an operation). An entry is a `$ref` into
/// `components.securitySchemes`, or an inline Security Scheme Object, which
/// is registered as `{prefix}#{index}` so it reaches the header allowlist like
/// any other.
fn parse_security_entries(
    owner: &str,
    prefix: &str,
    entries: &[Value],
    spec_root: &Value,
    schemes: &mut BTreeMap<String, SecurityScheme>,
) -> Result<Vec<String>, ParseError> {
    let mut names = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        match entry.get("$ref").and_then(|v| v.as_str()) {
            Some(reference) => {
                let name = reference
                    .strip_prefix("#/components/securitySchemes/")
                    .ok_or_else(|| {
                        ParseError::SchemaError(format!(
                            "{owner} security $ref '{reference}' must point into \
                             #/components/securitySchemes"
                        ))
                    })?;
                if !schemes.contains_key(name) {
                    return Err(ParseError::SchemaError(format!(
                        "{owner} requires security scheme '{name}', which is not defined \
                         under components.securitySchemes"
                    )));
                }
                names.push(name.to_string());
            }
            None => {
                let mut visited = HashSet::new();
                let Some(resolved) = resolve_component_ref(entry, spec_root, &mut visited)? else {
                    continue;
                };
                let name = format!("{prefix}#{index}");
                let scheme = parse_security_scheme(&name, resolved)?;
                schemes.insert(name.clone(), scheme);
                names.push(name);
            }
        }
    }
    Ok(names)
}

/// The servers a channel is available on, by channel name.
///
/// A channel may narrow itself with `servers: [$ref]`. One that does not is
/// available on every server, which this records as an absent entry.
///
/// Every reference must resolve. One that does not narrows the channel to a
/// server that is not there, leaving the operation requiring nothing and
/// dropping the credential the document declares, so it is refused instead.
fn parse_channel_servers(
    root: &serde_json::Map<String, Value>,
    servers: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, Vec<String>>, ParseError> {
    let mut by_channel = BTreeMap::new();

    let Some(channels) = root.get("channels").and_then(|v| v.as_object()) else {
        return Ok(by_channel);
    };

    for (channel_name, channel) in channels {
        let Some(entries) = channel.get("servers").and_then(|v| v.as_array()) else {
            continue;
        };

        by_channel.insert(
            channel_name.clone(),
            channel_server_names(channel_name, entries, servers)?,
        );
    }

    Ok(by_channel)
}

/// Resolve a channel's `servers` list to server names.
///
/// Every reference must resolve. One that does not narrows the channel to a
/// server that is not there, leaving the operation requiring nothing and
/// dropping the credential the document declares, so it is refused instead.
fn channel_server_names(
    channel_name: &str,
    entries: &[Value],
    servers: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>, ParseError> {
    let mut names = Vec::new();
    for entry in entries {
        let reference = entry.get("$ref").and_then(|v| v.as_str()).ok_or_else(|| {
            ParseError::SchemaError(format!(
                "channel '{channel_name}' lists a server that is not a $ref; `servers` entries \
                 must reference #/servers/..."
            ))
        })?;
        let name = reference.strip_prefix("#/servers/").ok_or_else(|| {
            ParseError::SchemaError(format!(
                "channel '{channel_name}' server $ref '{reference}' must point into #/servers"
            ))
        })?;
        if !servers.contains_key(name) {
            return Err(ParseError::SchemaError(format!(
                "channel '{channel_name}' is declared on server '{name}', which is not defined \
                 under `servers`"
            )));
        }
        names.push(name.to_string());
    }
    Ok(names)
}

/// The servers an operation's channel is reached through.
///
/// `None` means every server, which is what a channel naming none is available
/// on. A channel referenced by name is looked up; one defined inline carries its
/// own `servers` list and is read directly, since it appears under no name.
fn operation_servers(
    op: &serde_json::Map<String, Value>,
    channel_servers: &BTreeMap<String, Vec<String>>,
    declared: &BTreeMap<String, Vec<String>>,
) -> Result<Option<Vec<String>>, ParseError> {
    let Some(channel) = op.get("channel") else {
        return Ok(None);
    };

    if let Some(reference) = channel.get("$ref").and_then(|v| v.as_str()) {
        let Some(name) = reference.strip_prefix("#/channels/") else {
            return Ok(None);
        };
        return Ok(channel_servers.get(name).cloned());
    }

    // Inline channel: its `servers` list narrows it exactly as a named one's
    // does, so ignoring it would inherit credentials from servers the channel
    // cannot be reached through.
    let Some(obj) = channel.as_object() else {
        return Ok(None);
    };
    match obj.get("servers").and_then(|v| v.as_array()) {
        Some(entries) => Ok(Some(channel_server_names("<inline>", entries, declared)?)),
        None => Ok(None),
    }
}

/// The security requirement an operation inherits from the servers it reaches.
///
/// Each scheme is its own alternative, since satisfying one authorizes the
/// connection. `None` when nothing applies, which leaves the operation as
/// unconstrained as it was.
fn server_security_requirement(
    reached_servers: Option<&[String]>,
    server_security: &BTreeMap<String, Vec<String>>,
) -> Option<Vec<SecurityRequirement>> {
    // Nothing declares a credential anywhere, so every operation stays as
    // unconstrained as it was.
    if server_security.values().all(|schemes| schemes.is_empty()) {
        return None;
    }

    // A channel naming servers reaches those; one naming none reaches all.
    let applicable: Vec<&String> = match reached_servers {
        Some(names) => names.iter().collect(),
        None => server_security.keys().collect(),
    };

    let mut schemes: BTreeSet<&String> = BTreeSet::new();
    let mut reachable_without_a_credential = false;
    for server in applicable {
        match server_security.get(server) {
            Some(names) if !names.is_empty() => schemes.extend(names.iter()),
            // Reaching the channel through a server that requires nothing is an
            // alternative of its own, so the operation is not unconditionally
            // authenticated.
            Some(_) => reachable_without_a_credential = true,
            None => {}
        }
    }

    if schemes.is_empty() {
        return None;
    }

    let mut requirements: Vec<SecurityRequirement> = schemes
        .into_iter()
        .map(|name| {
            let mut requirement = SecurityRequirement::new();
            requirement.insert(name.clone(), Vec::new());
            requirement
        })
        .collect();
    if reachable_without_a_credential {
        requirements.push(SecurityRequirement::new());
    }
    Some(requirements)
}

/// An operation's requirement when it declares `security` of its own (AsyncAPI
/// 3.0, Operation Object): one of its `schemes` and, when the server requires
/// one, a credential of the server too. Each alternative of the server's
/// requirement is paired with each of the operation's schemes. Without
/// schemes, the server's requirement stands.
fn operation_security_requirement(
    server: Option<Vec<SecurityRequirement>>,
    schemes: &[String],
) -> Option<Vec<SecurityRequirement>> {
    if schemes.is_empty() {
        return server;
    }
    let server = server.unwrap_or_else(|| vec![SecurityRequirement::new()]);
    let mut requirements: Vec<SecurityRequirement> = Vec::new();
    for alternative in &server {
        for scheme in schemes {
            let mut requirement = alternative.clone();
            requirement.insert(scheme.clone(), Vec::new());
            if !requirements.contains(&requirement) {
                requirements.push(requirement);
            }
        }
    }
    Some(requirements)
}

/// Build a lookup map of channel names to their definitions.
fn build_channel_lookup(
    channels: Option<&serde_json::Map<String, Value>>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<BTreeMap<String, ChannelInfo>, ParseError> {
    let mut lookup = BTreeMap::new();

    let channels = match channels {
        Some(c) => c,
        None => return Ok(lookup),
    };

    for (name, channel_value) in channels {
        let mut visited = HashSet::new();
        let Some(channel_obj) = resolve_component_ref(channel_value, spec_root, &mut visited)?
            .and_then(Value::as_object)
        else {
            continue;
        };

        // A channel without an address has an unknown one (AsyncAPI 3), so
        // an operation on it has no route: the empty address says so.
        let address = channel_obj
            .get("address")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_default();

        // Parse messages
        let messages = parse_channel_messages(channel_obj, spec_root, defs)?;

        // Parse parameters
        let parameters = parse_channel_parameters(channel_obj, spec_root, defs)?;

        // Parse bindings
        let bindings = channel_obj
            .get("bindings")
            .and_then(|v| v.as_object())
            .map(|b| {
                b.iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect::<BTreeMap<_, _>>()
            })
            .unwrap_or_default();

        lookup.insert(name.clone(), (address, messages, parameters, bindings));
    }

    Ok(lookup)
}

/// Parse messages from a channel definition.
fn parse_channel_messages(
    channel: &serde_json::Map<String, Value>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<Vec<Message>, ParseError> {
    let messages_obj = match channel.get("messages").and_then(|v| v.as_object()) {
        Some(m) => m,
        None => return Ok(Vec::new()),
    };

    let mut messages = Vec::with_capacity(messages_obj.len());
    for (name, msg_value) in messages_obj {
        if let Some(message) = parse_message(name.clone(), msg_value, spec_root, defs)? {
            messages.push(message);
        }
    }
    Ok(messages)
}

/// The request body of a `send` operation: a body matches when it is one of
/// the operation's messages. Per content type, the schema is the message's
/// payload, or the `anyOf` of several; a message of that type without a
/// payload the gateway applies leaves the type unconstrained. `None` when no
/// message has such a payload.
fn send_request_body(messages: &[Message]) -> Option<RequestBody> {
    if messages.iter().all(|m| m.payload.is_none()) {
        return None;
    }
    let mut by_type: BTreeMap<String, Option<Vec<Value>>> = BTreeMap::new();
    for msg in messages {
        let content_type = msg
            .content_type
            .clone()
            .unwrap_or_else(|| "application/json".to_string());
        let schemas = by_type
            .entry(content_type)
            .or_insert_with(|| Some(Vec::new()));
        match (&msg.payload, schemas.as_mut()) {
            (Some(payload), Some(list)) => list.push(payload.clone()),
            (None, _) => *schemas = None,
            (Some(_), None) => {}
        }
    }
    let content = by_type
        .into_iter()
        .map(|(content_type, schemas)| {
            let schema = schemas.map(|mut list| {
                if list.len() == 1 {
                    list.remove(0)
                } else {
                    serde_json::json!({ "anyOf": list })
                }
            });
            (content_type, ContentSchema { schema })
        })
        .collect();
    Some(RequestBody {
        required: true,
        content,
    })
}

/// Whether a Multi Format Schema Object's `schemaFormat` is JSON Schema or a
/// dialect of it: the AsyncAPI, JSON Schema and OpenAPI schema formats.
fn is_json_schema_format(format: &str) -> bool {
    let base = format
        .split(';')
        .next()
        .unwrap_or(format)
        .trim()
        .to_ascii_lowercase();
    base.starts_with("application/vnd.aai.asyncapi")
        || base.starts_with("application/schema+")
        || base.starts_with("application/vnd.oai.openapi")
}

/// Parse one message, following a Reference Object to the message it names.
/// Returns `None` for an entry that is not an object.
fn parse_message(
    name: String,
    value: &Value,
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<Option<Message>, ParseError> {
    let mut visited = HashSet::new();
    let Some(msg_obj) =
        resolve_component_ref(value, spec_root, &mut visited)?.and_then(Value::as_object)
    else {
        return Ok(None);
    };

    // A Multi Format Schema Object names its format; a JSON Schema format is
    // read as its `schema`, any other is recorded and not applied.
    let (payload, payload_schema_format) = match msg_obj.get("payload") {
        None => (None, None),
        Some(p) => match p.get("schemaFormat").and_then(Value::as_str) {
            None => (Some(resolve_schema(p, spec_root, defs)?), None),
            Some(format) => {
                let schema = p.get("schema").ok_or_else(|| {
                    ParseError::SchemaError(format!(
                        "message '{name}' has a payload with schemaFormat '{format}' and no schema"
                    ))
                })?;
                if is_json_schema_format(format) {
                    (Some(resolve_schema(schema, spec_root, defs)?), None)
                } else {
                    (None, Some(format.to_string()))
                }
            }
        },
    };

    let content_type = msg_obj
        .get("contentType")
        .or_else(|| spec_root.get("defaultContentType"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let bindings = msg_obj
        .get("bindings")
        .and_then(|v| v.as_object())
        .map(|b| {
            b.iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();

    Ok(Some(Message {
        name,
        payload,
        payload_schema_format,
        content_type,
        bindings,
    }))
}

/// Parse parameters from a channel definition (for templated addresses).
fn parse_channel_parameters(
    channel: &serde_json::Map<String, Value>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<Vec<Parameter>, ParseError> {
    let params = match channel.get("parameters").and_then(|v| v.as_object()) {
        Some(p) => p,
        None => return Ok(Vec::new()),
    };

    let mut result = Vec::with_capacity(params.len());
    for (name, param_value) in params {
        let mut visited = HashSet::new();
        let param =
            resolve_component_ref(param_value, spec_root, &mut visited)?.and_then(Value::as_object);
        // AsyncAPI 3 restricts a parameter with `enum`; 2.x gave it a `schema`.
        let schema = match param.and_then(|p| p.get("schema")) {
            Some(s) => Some(resolve_schema(s, spec_root, defs)?),
            None => param
                .and_then(|p| p.get("enum"))
                .map(|values| serde_json::json!({ "type": "string", "enum": values })),
        };

        // In AsyncAPI, channel parameters are always required
        result.push(Parameter {
            name: name.clone(),
            location: "path".to_string(),
            required: true,
            schema,
            ..Default::default()
        });
    }
    Ok(result)
}

/// Resolve a channel reference from an operation.
fn resolve_channel_ref(
    op: &serde_json::Map<String, Value>,
    lookup: &BTreeMap<String, ChannelInfo>,
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<ChannelInfo, ParseError> {
    let channel = op
        .get("channel")
        .ok_or_else(|| ParseError::SchemaError("operation missing 'channel' field".into()))?;

    // Channel can be a $ref or inline
    if let Some(channel_obj) = channel.as_object() {
        if let Some(ref_str) = channel_obj.get("$ref").and_then(|v| v.as_str()) {
            // Parse $ref like "#/channels/userSignedUp"
            let channel_name = ref_str.strip_prefix("#/channels/").ok_or_else(|| {
                ParseError::SchemaError(format!(
                    "invalid channel $ref '{}' (expected #/channels/...)",
                    ref_str
                ))
            })?;

            lookup.get(channel_name).cloned().ok_or_else(|| {
                ParseError::SchemaError(format!(
                    "channel '{}' referenced but not defined",
                    channel_name
                ))
            })
        } else {
            // Inline channel definition
            let address = channel_obj
                .get("address")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_default();

            let messages = parse_channel_messages(channel_obj, spec_root, defs)?;
            let parameters = parse_channel_parameters(channel_obj, spec_root, defs)?;
            let bindings = channel_obj
                .get("bindings")
                .and_then(|v| v.as_object())
                .map(|b| {
                    b.iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect::<BTreeMap<_, _>>()
                })
                .unwrap_or_default();

            Ok((address, messages, parameters, bindings))
        }
    } else {
        Err(ParseError::SchemaError(
            "operation 'channel' must be an object (either $ref or inline)".into(),
        ))
    }
}

/// Parse messages from an operation (may reference channel messages via $ref).
fn parse_operation_messages(
    op: &serde_json::Map<String, Value>,
    channel_messages: &[Message],
    spec_root: &Value,
    defs: &mut SchemaDefs,
) -> Result<Vec<Message>, ParseError> {
    // If operation has explicit messages array, use those
    let Some(msgs) = op.get("messages").and_then(|v| v.as_array()) else {
        // Use all channel messages (already resolved)
        return Ok(channel_messages.to_vec());
    };

    let mut result = Vec::with_capacity(msgs.len());
    for msg in msgs {
        let Some(obj) = msg.as_object() else {
            continue;
        };
        // A reference, usually `#/channels/<channel>/messages/<message>`, is
        // named after its last token; an inline message after its `name`.
        let name = match obj.get("$ref").and_then(|v| v.as_str()) {
            Some(ref_str) => pointer_unescape(ref_str.rsplit('/').next().unwrap_or_default()),
            None => obj
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string(),
        };
        if let Some(message) = parse_message(name, msg, spec_root, defs)? {
            result.push(message);
        }
    }
    Ok(result)
}

/// Follow a schema's local `$ref` to the definition the schema carries.
///
/// `root` is the schema that owns `$defs`; `node` is the value being inspected,
/// which may be `root` itself or something nested inside it.
#[cfg(test)]
fn deref_local<'a>(root: &'a Value, node: &'a Value) -> &'a Value {
    let Some(reference) = node.get("$ref").and_then(|v| v.as_str()) else {
        return node;
    };
    let name = reference
        .strip_prefix("#/$defs/")
        .unwrap_or_else(|| panic!("reference is not local: {reference}"));
    root.get("$defs")
        .and_then(|d| d.get(name))
        .unwrap_or_else(|| panic!("schema does not carry $defs/{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal_openapi() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      operationId: getHealth
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.format, SpecFormat::OpenApi);
        assert_eq!(spec.version, "3.1.0");
        assert_eq!(spec.title, "Test API");
        assert_eq!(spec.operations.len(), 1);

        let op = &spec.operations[0];
        assert_eq!(op.path, "/health");
        assert_eq!(op.method, "GET");
        assert_eq!(op.operation_id, Some("getHealth".to_string()));

        let dispatch = op.dispatch.as_ref().unwrap();
        assert_eq!(dispatch.name, "mock");
    }

    #[test]
    fn parse_path_with_parameters() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users/{id}:
    get:
      operationId: getUser
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: integer
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];
        assert_eq!(op.parameters.len(), 1);

        let param = &op.parameters[0];
        assert_eq!(param.name, "id");
        assert_eq!(param.location, "path");
        assert!(param.required);
    }

    /// A spec with a global `jwt-auth` and one operation whose
    /// `x-barbacane-middlewares` is `value`.
    fn spec_with_operation_middlewares(value: &str) -> String {
        format!(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: jwt-auth
    config:
      issuer: https://issuer.example
paths:
  /admin:
    get:
      x-barbacane-middlewares: {value}
      x-barbacane-dispatch:
        name: mock
"#
        )
    }

    #[test]
    fn a_malformed_middleware_list_is_refused() {
        for (value, expected) in [
            ("~", "must be a list"),
            ("{ name: acl }", "must be a list"),
            (
                "[ acl ]",
                "entry #1 of x-barbacane-middlewares in GET /admin must be an object",
            ),
            (
                "[ { name: acl, confg: { allow: [admins] } } ]",
                "unknown key 'confg'",
            ),
            (
                "[ { config: { allow: [admins] } } ]",
                "missing field `name`",
            ),
            (
                "[ { name: acl }, { name: cors, enabled: \"no\" } ]",
                "entry #2",
            ),
        ] {
            let err = parse_spec(&spec_with_operation_middlewares(value))
                .expect_err(value)
                .to_string();
            assert!(err.starts_with("E1011: "), "{value}: {err}");
            assert!(err.contains(expected), "{value}: {err}");
        }
    }

    #[test]
    fn a_malformed_dispatcher_entry_is_refused() {
        let openapi = |value: &str| {
            format!(
                r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /admin:
    get:
      x-barbacane-dispatch: {value}
"#
            )
        };
        let asyncapi = |value: &str| {
            format!(
                r#"
asyncapi: "3.0.0"
info:
  title: Test API
  version: "1.0.0"
channels:
  orders:
    address: orders
operations:
  publishOrder:
    action: send
    channel: {{ $ref: '#/channels/orders' }}
    x-barbacane-dispatch: {value}
"#
            )
        };
        for (value, expected) in [
            (
                "mock",
                "x-barbacane-dispatch in GET /admin must be an object",
            ),
            ("[ { name: mock } ]", "must be an object"),
            (
                "{ name: mock, confg: { status: 200 } }",
                "unknown key 'confg' (expected name, config)",
            ),
            ("{ config: { status: 200 } }", "missing field `name`"),
            ("{ name: 7 }", "invalid type"),
        ] {
            let err = parse_spec(&openapi(value)).expect_err(value).to_string();
            assert!(err.starts_with("E1019: "), "{value}: {err}");
            assert!(err.contains(expected), "{value}: {err}");
        }
        let err = parse_spec(&asyncapi("{ name: nats, confg: {} }"))
            .expect_err("asyncapi")
            .to_string();
        assert!(
            err.starts_with(
                "E1019: invalid dispatcher entry: x-barbacane-dispatch in operation 'publishOrder'"
            ),
            "{err}"
        );

        let spec = parse_spec(&openapi("{ name: mock, config: { status: 200 } }"))
            .expect("a well-formed entry");
        let dispatch = spec.operations[0].dispatch.as_ref().expect("dispatch");
        assert_eq!(dispatch.name, "mock");
        assert_eq!(dispatch.config["status"], 200);
    }

    #[test]
    fn a_malformed_global_middleware_entry_is_refused() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: jwt-auth
    confg: {}
paths: {}
"#;
        let err = parse_spec(yaml).expect_err("unknown key").to_string();
        assert!(
            err.contains("in the document root sets unknown key 'confg'"),
            "{err}"
        );
    }

    #[test]
    fn an_empty_middleware_list_opts_out_of_the_global_chain() {
        let spec = parse_spec(&spec_with_operation_middlewares("[]")).expect("parses");
        assert!(spec.operations[0]
            .middlewares
            .as_ref()
            .is_some_and(Vec::is_empty));
    }

    #[test]
    fn parse_global_middlewares() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 100
      window: 60
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.global_middlewares.len(), 1);
        assert_eq!(spec.global_middlewares[0].name, "rate-limit");
    }

    #[test]
    fn parse_operation_middlewares_override() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: global-auth
paths:
  /public:
    get:
      x-barbacane-middlewares: []
      x-barbacane-dispatch:
        name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];
        // Operation has explicit middlewares (empty array = disable all)
        assert!(op.middlewares.is_some());
        assert_eq!(op.middlewares.as_ref().unwrap().len(), 0);
    }

    #[test]
    fn reject_openapi_2() {
        let yaml = r#"
swagger: "2.0"
info:
  title: Old API
  version: "1.0.0"
paths: {}
"#;
        let result = parse_spec(yaml);
        assert!(matches!(result, Err(ParseError::UnknownFormat)));
    }

    /// A version other than 3.x is not a spec the gateway reads (E1001).
    #[test]
    fn an_unsupported_version_is_e1001() {
        for root in [
            "openapi: \"2.0\"",
            "openapi: \"4.0.0\"",
            "asyncapi: \"2.6.0\"",
        ] {
            let yaml = format!("{root}\ninfo: {{ title: T, version: \"1\" }}\npaths: {{}}\n");
            let err = parse_spec(&yaml).expect_err(root).to_string();
            assert!(err.starts_with("E1001"), "{root}: {err}");
        }
    }

    #[test]
    fn parse_multiple_methods() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
    post:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.operations.len(), 2);

        let methods: Vec<&str> = spec
            .operations
            .iter()
            .map(|op| op.method.as_str())
            .collect();
        assert!(methods.contains(&"GET"));
        assert!(methods.contains(&"POST"));
    }

    #[test]
    fn extract_barbacane_extensions() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      requests_per_second: 100
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: cache
          config:
            ttl: 60
"#;
        let spec = parse_spec(yaml).unwrap();
        assert!(spec.extensions.contains_key("x-barbacane-middlewares"));

        let op = &spec.operations[0];
        assert!(op.extensions.contains_key("x-barbacane-middlewares"));
    }

    #[test]
    fn parse_request_body() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users:
    post:
      operationId: createUser
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              required:
                - name
              properties:
                name:
                  type: string
                email:
                  type: string
                  format: email
      x-barbacane-dispatch:
        name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];

        let body = op.request_body.as_ref().expect("should have request body");
        assert!(body.required);
        assert!(body.content.contains_key("application/json"));

        let json_content = &body.content["application/json"];
        let schema = json_content.schema.as_ref().expect("should have schema");
        assert_eq!(schema.get("type").and_then(|v| v.as_str()), Some("object"));
    }

    #[test]
    fn parse_deprecated_operation() {
        let yaml = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /old-endpoint:
    get:
      deprecated: true
      x-sunset: "Wed, 31 Dec 2025 23:59:59 GMT"
      x-barbacane-dispatch:
        name: mock
  /new-endpoint:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.operations.len(), 2);

        // Check deprecated operation
        let old_op = spec
            .operations
            .iter()
            .find(|op| op.path == "/old-endpoint")
            .unwrap();
        assert!(old_op.deprecated);
        assert_eq!(
            old_op.sunset,
            Some("Wed, 31 Dec 2025 23:59:59 GMT".to_string())
        );

        // Check non-deprecated operation
        let new_op = spec
            .operations
            .iter()
            .find(|op| op.path == "/new-endpoint")
            .unwrap();
        assert!(!new_op.deprecated);
        assert!(new_op.sunset.is_none());
    }

    // ==================== AsyncAPI 3.x Tests ====================

    #[test]
    fn parse_minimal_asyncapi() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: User Events API
  version: "1.0.0"
channels:
  userSignedUp:
    address: user/signedup
    messages:
      UserSignedUpMessage:
        payload:
          type: object
          properties:
            userId:
              type: string
operations:
  processUserSignup:
    action: receive
    channel:
      $ref: '#/channels/userSignedUp'
    x-barbacane-dispatch:
      name: kafka
      config:
        topic: user-events
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.format, SpecFormat::AsyncApi);
        assert_eq!(spec.version, "3.0.0");
        assert_eq!(spec.title, "User Events API");
        assert_eq!(spec.operations.len(), 1);

        let op = &spec.operations[0];
        assert_eq!(op.path, "user/signedup");
        assert_eq!(op.method, "RECEIVE");
        assert_eq!(op.operation_id, Some("processUserSignup".to_string()));

        // Check dispatch config
        let dispatch = op.dispatch.as_ref().unwrap();
        assert_eq!(dispatch.name, "kafka");

        // Check messages
        assert_eq!(op.messages.len(), 1);
        assert_eq!(op.messages[0].name, "UserSignedUpMessage");
        assert!(op.messages[0].payload.is_some());
    }

    /// The body schema a spec gives one content type of its first operation.
    fn send_body_accepts(spec: &ApiSpec, content_type: &str, body: serde_json::Value) -> bool {
        let schema = spec.operations[0]
            .request_body
            .as_ref()
            .expect("body")
            .content[content_type]
            .schema
            .as_ref()
            .expect("schema");
        crate::request_validator(schema, spec.schema_defs.as_ref())
            .expect("validator")
            .is_valid(&body)
    }

    #[test]
    fn a_send_operation_accepts_any_of_its_messages() {
        let yaml = r#"
asyncapi: "3.0.0"
info: { title: Orders, version: "1.0.0" }
channels:
  orders:
    address: orders
    messages:
      Cancelled:
        payload: { type: object, required: [reason], properties: { reason: { type: string } } }
      Created:
        payload: { type: object, required: [sku], properties: { sku: { type: string } } }
      Raw:
        contentType: text/plain
operations:
  publish:
    action: send
    channel: { $ref: '#/channels/orders' }
    x-barbacane-dispatch: { name: nats, config: { subject: orders } }
"#;
        let spec = parse_spec(yaml).unwrap();
        assert!(send_body_accepts(
            &spec,
            "application/json",
            serde_json::json!({"reason": "late"})
        ));
        assert!(send_body_accepts(
            &spec,
            "application/json",
            serde_json::json!({"sku": "A1"})
        ));
        assert!(!send_body_accepts(
            &spec,
            "application/json",
            serde_json::json!({"other": 1})
        ));
        let body = spec.operations[0].request_body.as_ref().unwrap();
        assert!(
            body.content["text/plain"].schema.is_none(),
            "a message without a payload"
        );
    }

    /// A message without `contentType` takes the document's
    /// `defaultContentType`.
    #[test]
    fn a_message_takes_the_default_content_type() {
        let yaml = r#"
asyncapi: "3.0.0"
info: { title: Orders, version: "1.0.0" }
defaultContentType: application/cloudevents+json
channels:
  orders:
    address: orders
    messages:
      Created:
        payload: { type: object, required: [sku], properties: { sku: { type: string } } }
      Raw:
        contentType: text/plain
operations:
  publish:
    action: send
    channel: { $ref: '#/channels/orders' }
    x-barbacane-dispatch: { name: nats, config: { subject: orders } }
"#;
        let spec = parse_spec(yaml).unwrap();
        let body = spec.operations[0].request_body.as_ref().unwrap();
        let types: Vec<&str> = body.content.keys().map(String::as_str).collect();
        assert_eq!(types, ["application/cloudevents+json", "text/plain"]);
        assert!(send_body_accepts(
            &spec,
            "application/cloudevents+json",
            serde_json::json!({"sku": "A1"})
        ));
    }

    #[test]
    fn a_multi_format_payload_is_read_by_its_format() {
        let yaml = r#"
asyncapi: "3.0.0"
info: { title: Orders, version: "1.0.0" }
channels:
  orders:
    address: orders
    messages:
      Created:
        payload:
          schemaFormat: application/schema+json;version=draft-07
          schema: { type: object, required: [sku], properties: { sku: { type: string } } }
  audit:
    address: audit
    messages:
      Entry:
        contentType: application/vnd.apache.avro+json
        payload:
          schemaFormat: application/vnd.apache.avro+json;version=1.9.0
          schema: { type: record, name: Entry, fields: [ { name: id, type: string } ] }
operations:
  publish:
    action: send
    channel: { $ref: '#/channels/orders' }
    x-barbacane-dispatch: { name: nats, config: { subject: orders } }
  record:
    action: send
    channel: { $ref: '#/channels/audit' }
    x-barbacane-dispatch: { name: nats, config: { subject: audit } }
"#;
        let spec = parse_spec(yaml).unwrap();
        let publish = spec
            .operations
            .iter()
            .position(|o| o.path == "orders")
            .unwrap();
        let mut ordered = spec.clone();
        ordered.operations.swap(0, publish);
        assert!(send_body_accepts(
            &ordered,
            "application/json",
            serde_json::json!({"sku": "A1"})
        ));
        assert!(!send_body_accepts(
            &ordered,
            "application/json",
            serde_json::json!({})
        ));

        let record = spec.operations.iter().find(|o| o.path == "audit").unwrap();
        assert!(record.messages[0].payload.is_none());
        assert_eq!(
            record.messages[0].payload_schema_format.as_deref(),
            Some("application/vnd.apache.avro+json;version=1.9.0")
        );
        assert!(record.request_body.is_none());
    }

    #[test]
    fn parse_asyncapi_send_operation() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: Notification Service
  version: "1.0.0"
channels:
  notifications:
    address: notifications/{userId}
    parameters:
      userId:
        schema:
          type: string
    messages:
      NotificationMessage:
        contentType: application/json
        payload:
          type: object
          required:
            - title
            - body
          properties:
            title:
              type: string
            body:
              type: string
operations:
  sendNotification:
    action: send
    channel:
      $ref: '#/channels/notifications'
    x-barbacane-dispatch:
      name: nats
      config:
        subject: notifications
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];

        assert_eq!(op.method, "SEND");
        assert_eq!(op.path, "notifications/{userId}");
        assert_eq!(op.operation_id, Some("sendNotification".to_string()));

        // Check channel parameters
        assert_eq!(op.parameters.len(), 1);
        assert_eq!(op.parameters[0].name, "userId");
        assert_eq!(op.parameters[0].location, "path");
        assert!(op.parameters[0].required);

        // SEND operations should have request_body from message payload
        assert!(op.request_body.is_some());
        let body = op.request_body.as_ref().unwrap();
        assert!(body.required);
        assert!(body.content.contains_key("application/json"));

        // Check messages
        assert_eq!(op.messages.len(), 1);
        assert_eq!(
            op.messages[0].content_type,
            Some("application/json".to_string())
        );
    }

    #[test]
    fn parse_asyncapi_operation_summary_and_description() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: Notification Service
  version: "1.0.0"
channels:
  notifications:
    address: notifications
operations:
  sendNotification:
    action: send
    channel:
      $ref: '#/channels/notifications'
    summary: Send a notification
    description: Publishes a notification to the user's devices.
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];
        assert_eq!(op.summary.as_deref(), Some("Send a notification"));
        assert_eq!(
            op.description.as_deref(),
            Some("Publishes a notification to the user's devices.")
        );
    }

    #[test]
    fn parse_asyncapi_operation_summary_and_description_absent() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: Notification Service
  version: "1.0.0"
channels:
  notifications:
    address: notifications
operations:
  sendNotification:
    action: send
    channel:
      $ref: '#/channels/notifications'
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];
        assert!(op.summary.is_none());
        assert!(op.description.is_none());
    }

    #[test]
    fn parse_asyncapi_with_bindings() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: Order Events
  version: "1.0.0"
channels:
  orderCreated:
    address: orders.created
    bindings:
      kafka:
        topic: order-events
        partitions: 10
        replicas: 3
    messages:
      OrderCreatedMessage:
        bindings:
          kafka:
            key:
              type: string
        payload:
          type: object
operations:
  handleOrderCreated:
    action: receive
    channel:
      $ref: '#/channels/orderCreated'
    bindings:
      kafka:
        groupId: order-processor
    x-barbacane-dispatch:
      name: kafka
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];

        // Check operation-level bindings (merged from channel and operation)
        assert!(op.bindings.contains_key("kafka"));
        let kafka_binding = op.bindings.get("kafka").unwrap();
        // Operation binding should override channel binding
        assert!(kafka_binding.get("groupId").is_some());

        // Check message bindings
        assert!(op.messages[0].bindings.contains_key("kafka"));
    }

    #[test]
    fn parse_asyncapi_inline_channel() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: Inline Channel Test
  version: "1.0.0"
operations:
  inlineOp:
    action: receive
    channel:
      address: inline/topic
      messages:
        InlineMessage:
          payload:
            type: string
    x-barbacane-dispatch:
      name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];

        assert_eq!(op.path, "inline/topic");
        assert_eq!(op.messages.len(), 1);
        assert_eq!(op.messages[0].name, "InlineMessage");
    }

    #[test]
    fn parse_asyncapi_multiple_operations() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: Multi-Op API
  version: "1.0.0"
channels:
  events:
    address: events
    messages:
      Event:
        payload:
          type: object
operations:
  publishEvent:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: kafka
  consumeEvent:
    action: receive
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: kafka
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.operations.len(), 2);

        let send_op = spec
            .operations
            .iter()
            .find(|op| op.method == "SEND")
            .unwrap();
        let recv_op = spec
            .operations
            .iter()
            .find(|op| op.method == "RECEIVE")
            .unwrap();

        assert_eq!(send_op.operation_id, Some("publishEvent".to_string()));
        assert_eq!(recv_op.operation_id, Some("consumeEvent".to_string()));
    }

    #[test]
    fn parse_asyncapi_global_middlewares() {
        let yaml = r#"
asyncapi: "3.0.0"
info:
  title: Middleware Test
  version: "1.0.0"
x-barbacane-middlewares:
  - name: auth
    config:
      type: jwt
channels:
  events:
    address: events
    messages:
      Event:
        payload:
          type: object
operations:
  handleEvent:
    action: receive
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: kafka
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.global_middlewares.len(), 1);
        assert_eq!(spec.global_middlewares[0].name, "auth");
    }

    #[test]
    fn parse_asyncapi_3_1() {
        let yaml = r#"
asyncapi: "3.1.0"
info:
  title: User Events API
  version: "1.0.0"
channels:
  userSignedUp:
    address: user/signedup
    messages:
      UserSignedUpMessage:
        payload:
          type: object
          properties:
            userId:
              type: string
operations:
  processUserSignup:
    action: send
    channel:
      $ref: '#/channels/userSignedUp'
    x-barbacane-dispatch:
      name: kafka
      config:
        topic: user-events
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.format, SpecFormat::AsyncApi);
        assert_eq!(spec.version, "3.1.0");
        assert_eq!(spec.operations.len(), 1);
    }

    #[test]
    fn reject_asyncapi_2() {
        let yaml = r#"
asyncapi: "2.6.0"
info:
  title: Old AsyncAPI
  version: "1.0.0"
channels: {}
"#;
        let result = parse_spec(yaml);
        assert!(matches!(result, Err(ParseError::UnsupportedVersion(_))));
    }

    // ==================== OpenAPI 3.2 Tests ====================

    #[test]
    fn parse_query_method() {
        let yaml = r#"
openapi: "3.2.0"
info:
  title: Query Method API
  version: "1.0.0"
paths:
  /search:
    query:
      operationId: searchItems
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              properties:
                filter:
                  type: string
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.version, "3.2.0");
        assert_eq!(spec.operations.len(), 1);

        let op = &spec.operations[0];
        assert_eq!(op.path, "/search");
        assert_eq!(op.method, "QUERY");
        assert_eq!(op.operation_id, Some("searchItems".to_string()));
        assert!(op.request_body.is_some());
    }

    #[test]
    fn parse_additional_operations() {
        let yaml = r#"
openapi: "3.2.0"
info:
  title: Custom Methods API
  version: "1.0.0"
paths:
  /cache/{key}:
    get:
      operationId: getCache
      x-barbacane-dispatch:
        name: mock
    additionalOperations:
      purge:
        operationId: purgeCache
        parameters:
          - name: key
            in: path
            required: true
            schema:
              type: string
        x-barbacane-dispatch:
          name: mock
          config:
            status: 204
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.operations.len(), 2);

        let get_op = spec
            .operations
            .iter()
            .find(|op| op.method == "GET")
            .unwrap();
        assert_eq!(get_op.operation_id, Some("getCache".to_string()));

        let purge_op = spec
            .operations
            .iter()
            .find(|op| op.method == "PURGE")
            .unwrap();
        assert_eq!(purge_op.operation_id, Some("purgeCache".to_string()));
        assert_eq!(purge_op.parameters.len(), 1);
        assert_eq!(purge_op.parameters[0].name, "key");
    }

    #[test]
    fn parse_additional_operations_inherits_path_params() {
        let yaml = r#"
openapi: "3.2.0"
info:
  title: Path Params Inheritance
  version: "1.0.0"
paths:
  /items/{id}:
    parameters:
      - name: id
        in: path
        required: true
        schema:
          type: string
    additionalOperations:
      link:
        operationId: linkItem
        x-barbacane-dispatch:
          name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.operations.len(), 1);

        let op = &spec.operations[0];
        assert_eq!(op.method, "LINK");
        // Path-level parameters should be inherited
        assert_eq!(op.parameters.len(), 1);
        assert_eq!(op.parameters[0].name, "id");
    }

    #[test]
    fn parse_querystring_parameter() {
        let yaml = r#"
openapi: "3.2.0"
info:
  title: Querystring API
  version: "1.0.0"
paths:
  /search:
    get:
      operationId: search
      parameters:
        - name: q
          in: querystring
          required: true
          content:
            application/x-www-form-urlencoded:
              schema:
                type: string
                minLength: 1
      x-barbacane-dispatch:
        name: mock
"#;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];
        assert_eq!(op.parameters.len(), 1);

        let param = &op.parameters[0];
        assert_eq!(param.name, "q");
        assert_eq!(param.location, "querystring");
        assert!(param.required);
        // Schema should be extracted from content, not top-level schema
        assert!(param.schema.is_some());
        assert_eq!(
            param.schema.as_ref().unwrap().get("type").unwrap(),
            "string"
        );
    }

    #[test]
    fn parameter_styles_and_content_are_read() {
        let yaml = r#"
openapi: "3.1.0"
info: { title: Styles, version: "1.0.0" }
paths:
  /items:
    get:
      parameters:
        - { name: filter, in: query, style: deepObject, explode: true, schema: { type: object } }
        - { name: ids, in: query, explode: false, schema: { type: array, items: { type: integer } } }
        - name: X-Context
          in: header
          content:
            Application/JSON:
              schema: { type: object }
      x-barbacane-dispatch: { name: mock }
"#;
        let spec = parse_spec(yaml).unwrap();
        let params = &spec.operations[0].parameters;
        let read = |p: &Parameter| (p.style.clone(), p.explode, p.media_type.clone());
        assert_eq!(
            read(&params[0]),
            (Some("deepObject".into()), Some(true), None)
        );
        assert_eq!(read(&params[1]), (None, Some(false), None));
        assert_eq!(
            read(&params[2]),
            (None, None, Some("application/json".into()))
        );
        assert_eq!(
            params[2].schema,
            Some(serde_json::json!({"type": "object"}))
        );
    }

    #[test]
    fn a_parameter_the_gateway_cannot_read_is_refused() {
        let cases = [
            (
                "{ in: query, schema: { type: string } }",
                "parameter #1 of GET /items has no 'name'",
            ),
            ("{ name: p, schema: { type: string } }", "has no 'in'"),
            (
                "{ name: p, in: body, schema: { type: string } }",
                "has 'in: body'",
            ),
            (
                "{ name: p, in: Query, schema: { type: string } }",
                "has 'in: Query'",
            ),
            (
                "{ name: p, in: header, style: form, schema: { type: string } }",
                "a header parameter takes simple",
            ),
            (
                "{ name: p, in: query, style: matrix, schema: { type: string } }",
                "a query parameter takes form",
            ),
            (
                "{ name: p, in: query, explode: \"yes\", schema: { type: string } }",
                "'explode' that is not a boolean",
            ),
            (
                "{ name: p, in: query, schema: { type: string }, content: { text/plain: {} } }",
                "both 'schema' and 'content'",
            ),
            (
                "{ name: p, in: query, content: { text/plain: {}, application/json: {} } }",
                "exactly one media type",
            ),
            (
                "{ name: p, in: query, content: {} }",
                "exactly one media type",
            ),
            (
                "{ name: p, in: query, style: form, content: { application/json: {} } }",
                "takes no 'style' or 'explode'",
            ),
            (
                "{ name: p, in: querystring, schema: { type: string } }",
                "takes 'content', not 'schema'",
            ),
            (
                "{ name: p, in: querystring, style: form, content: { application/json: {} } }",
                "a querystring parameter takes none",
            ),
            (
                "not-an-object",
                "parameter #1 of GET /items must be an object",
            ),
        ];
        for (param, expected) in cases {
            let yaml = format!(
                "openapi: \"3.2.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /items:\n    get:\n      parameters:\n        - {param}\n      x-barbacane-dispatch: {{ name: mock }}\n"
            );
            let err = parse_spec(&yaml).expect_err(param).to_string();
            assert!(err.contains(expected), "{param}: {err}");
        }
    }

    /// A known extension where it has no effect fails to parse (E1017).
    #[test]
    fn a_misplaced_extension_is_refused() {
        let op = "      x-barbacane-dispatch: { name: mock }";
        let cases = [
            (format!("x-barbacane-dispatch: {{ name: mock }}\npaths:\n  /x:\n    get:\n{op}\n"), "x-barbacane-dispatch on the document root"),
            (format!("paths:\n  /x:\n    x-barbacane-middlewares: [{{ name: cors }}]\n    get:\n{op}\n"), "x-barbacane-middlewares on path /x"),
            (format!("paths:\n  /x:\n    x-barbacane-waf: {{ ruleset: r }}\n    get:\n{op}\n"), "x-barbacane-waf on path /x"),
            (format!("paths:\n  /x:\n    get:\n{op}\n      x-barbacane-waf: {{ ruleset: r }}\n"), "x-barbacane-waf on GET /x has no effect; set it at the document root"),
        ];
        for (body, expected) in cases {
            let yaml = format!("openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\n{body}");
            let err = parse_spec(&yaml).expect_err(&body).to_string();
            assert!(
                err.starts_with("E1017") && err.contains(expected),
                "{body}: {err}"
            );
        }

        let allowed = format!(
            "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\nx-barbacane-waf: {{ ruleset: r }}\nx-barbacane-middlewares: []\nx-barbacane-unknown: 1\npaths:\n  /x:\n    x-barbacane-other: 1\n    get:\n{op}\n      x-barbacane-middlewares: []\n"
        );
        assert!(parse_spec(&allowed).is_ok());
    }

    /// `x-barbacane-allow-encoded-slashes` is a boolean on the document root or
    /// an operation: elsewhere it fails with E1017, another value with E1021.
    #[test]
    fn allow_encoded_slashes_is_a_boolean_on_the_root_or_an_operation() {
        let op = "      x-barbacane-dispatch: { name: mock }";
        let spec = |body: String| {
            format!("openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\n{body}")
        };
        let cases = [
            (spec(format!("paths:\n  /x:\n    x-barbacane-allow-encoded-slashes: true\n    get:\n{op}\n")), "E1017", "x-barbacane-allow-encoded-slashes on path /x"),
            (spec(format!("paths:\n  /x:\n    get:\n{op}\n      x-barbacane-allow-encoded-slashes: \"yes\"\n")), "E1021", "x-barbacane-allow-encoded-slashes on GET /x must be true or false"),
            (spec(format!("x-barbacane-allow-encoded-slashes: 1\npaths:\n  /x:\n    get:\n{op}\n")), "E1021", "on the document root must be true or false"),
        ];
        for (yaml, code, expected) in cases {
            let err = parse_spec(&yaml).expect_err(&yaml).to_string();
            assert!(
                err.starts_with(code) && err.contains(expected),
                "{yaml}: {err}"
            );
        }

        let allowed = spec(format!(
            "x-barbacane-allow-encoded-slashes: true\npaths:\n  /x:\n    get:\n{op}\n      x-barbacane-allow-encoded-slashes: false\n"
        ));
        let parsed = parse_spec(&allowed).unwrap();
        assert!(parsed.unknown_extensions.is_empty());
    }

    /// Servers, webhooks and AsyncAPI servers, channels and messages take no
    /// extension: a known one there fails (E1017), an unknown one is kept for
    /// the compiler's E1015 error, as on a path item.
    #[test]
    fn extensions_are_checked_outside_operations() {
        let op = "      x-barbacane-dispatch: { name: mock }";
        let openapi = |body: String| {
            format!("openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\n{body}")
        };
        let asyncapi = |body: &str| {
            format!("asyncapi: \"3.0.0\"\ninfo: {{ title: T, version: \"1\" }}\n{body}")
        };
        let cases = [
            (openapi(format!("servers:\n  - url: https://a\n    x-barbacane-middlewares: []\npaths:\n  /x:\n    get:\n{op}\n")), "x-barbacane-middlewares on server https://a"),
            (openapi(format!("paths:\n  /x:\n    get:\n{op}\n      servers:\n        - url: https://b\n          x-barbacane-waf: {{ ruleset: r }}\n")), "x-barbacane-waf on a server of GET /x (https://b)"),
            (openapi(format!("paths: {{}}\nwebhooks:\n  ping:\n    post:\n{op}\n")), "x-barbacane-dispatch on webhook ping (POST)"),
            (asyncapi("channels:\n  orders:\n    address: orders\n    x-barbacane-dispatch: { name: nats }\n"), "x-barbacane-dispatch on channel orders"),
            (asyncapi("channels:\n  orders:\n    address: orders\n    messages:\n      Created:\n        x-barbacane-middlewares: []\n"), "x-barbacane-middlewares on message Created of channel orders"),
            (asyncapi("servers:\n  prod:\n    host: nats:4222\n    protocol: nats\n    x-barbacane-dispatch: { name: nats }\nchannels: {}\n"), "x-barbacane-dispatch on server prod"),
        ];
        for (yaml, expected) in cases {
            let err = parse_spec(&yaml).expect_err(&yaml).to_string();
            assert!(
                err.starts_with("E1017") && err.contains(expected),
                "{yaml}: {err}"
            );
        }

        let spec = parse_spec(&openapi(format!(
            "servers:\n  - url: https://a\n    x-barbacane-other: 1\npaths:\n  /x:\n    x-barbacane-middleware: []\n    get:\n{op}\n"
        )))
        .unwrap();
        assert_eq!(
            spec.unknown_extensions,
            [
                (
                    "x-barbacane-other".to_string(),
                    "server https://a".to_string()
                ),
                ("x-barbacane-middleware".to_string(), "path /x".to_string()),
            ]
        );
    }

    /// `x-sunset` is sent as an IMF-fixdate whose day name matches the date.
    #[test]
    fn x_sunset_is_read_as_a_date() {
        let sunset = |value: &str| {
            let yaml = format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /x:\n    get:\n      x-sunset: {value}\n      x-barbacane-dispatch: {{ name: mock }}\n"
            );
            parse_spec(&yaml).map(|spec| spec.operations[0].sunset.clone())
        };
        for (value, expected) in [
            (
                "\"Thu, 31 Dec 2026 23:59:59 GMT\"",
                "Thu, 31 Dec 2026 23:59:59 GMT",
            ),
            (
                "\"Sat, 31 Dec 2025 23:59:59 GMT\"",
                "Wed, 31 Dec 2025 23:59:59 GMT",
            ),
            ("\"2026-12-31\"", "Thu, 31 Dec 2026 00:00:00 GMT"),
            (
                "\"2026-12-31T22:00:00-02:00\"",
                "Fri, 01 Jan 2027 00:00:00 GMT",
            ),
        ] {
            assert_eq!(sunset(value).unwrap().as_deref(), Some(expected), "{value}");
        }
        for value in [
            "\"next year\"",
            "\"31 Dec 2026\"",
            "\"Thu, 31 Dec 2026 23:59:59 CET\"",
            "\"Xyz, 31 Dec 2026 23:59:59 GMT\"",
            "20261231",
            "true",
        ] {
            let err = sunset(value).expect_err(value).to_string();
            assert!(err.starts_with("E1018"), "{value}: {err}");
        }
    }

    /// `x-deprecation` is the Unix seconds of its date, read as `x-sunset` is.
    #[test]
    fn x_deprecation_is_read_as_a_date() {
        let deprecation = |value: &str| {
            let yaml = format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /x:\n    get:\n      x-deprecation: {value}\n      x-barbacane-dispatch: {{ name: mock }}\n"
            );
            parse_spec(&yaml).map(|spec| spec.operations[0].deprecation)
        };
        for (value, expected) in [
            ("\"Tue, 31 Dec 2024 23:59:59 GMT\"", 1_735_689_599),
            ("\"2025-06-30\"", 1_751_241_600),
            ("\"2029-01-01T12:00:00+02:00\"", 1_861_956_000),
        ] {
            assert_eq!(deprecation(value).unwrap(), Some(expected), "{value}");
        }
        for value in ["true", "\"soon\"", "1751241600"] {
            let err = deprecation(value).expect_err(value).to_string();
            assert!(err.starts_with("E1018"), "{value}: {err}");
        }
    }

    /// A sunset earlier than the deprecation is E1018 (RFC 9745 section 4);
    /// the same date is accepted.
    #[test]
    fn x_sunset_is_not_earlier_than_x_deprecation() {
        let parse = |deprecation: &str, sunset: &str| {
            parse_spec(&format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /x:\n    get:\n      x-deprecation: \"{deprecation}\"\n      x-sunset: \"{sunset}\"\n      x-barbacane-dispatch: {{ name: mock }}\n"
            ))
        };
        let err = parse("2026-06-30", "2026-01-01").unwrap_err().to_string();
        assert!(err.starts_with("E1018"), "{err}");
        assert!(parse("2026-06-30", "2026-06-30").is_ok());
        assert!(parse("2026-06-30", "2026-12-31").is_ok());
    }

    /// A server URL's path is the prefix its operations are served under.
    #[test]
    fn a_server_url_gives_its_path() {
        let vars = serde_json::json!({
            "env": {"default": "eu"},
            "version": {"default": "v2", "enum": ["v1", "v2"]}
        });
        for (url, expected) in [
            ("https://api.example.com/v1", "/v1"),
            ("https://api.example.com/v1/", "/v1"),
            ("https://api.example.com", ""),
            ("https://api.example.com/", ""),
            ("http://localhost:8080", ""),
            ("/api/v3", "/api/v3"),
            ("/", ""),
            ("", ""),
            ("v1", "/v1"),
            ("./v1", "/v1"),
            ("//api.example.com/v1", "/v1"),
            ("https://api.example.com/v1?x=1#y", "/v1"),
            ("https://{env}.example.com/{version}/api", "/v2/api"),
            ("https://{region}.example.com/v1", "/v1"),
        ] {
            assert_eq!(
                server_base_path(url, Some(&vars)).as_deref(),
                Ok(expected),
                "{url}"
            );
        }
        assert!(server_base_path("https://api.example.com/{undeclared}", Some(&vars)).is_err());
        assert!(server_base_path("../v1", None).is_err());
        assert!(server_base_path("https://api.example.com/{open", None).is_err());
    }

    /// An operation's `servers`, or else its path item's, or else the
    /// document's, give the prefixes it is served under.
    #[test]
    fn operations_take_the_base_paths_of_their_servers() {
        let yaml = r#"
openapi: "3.1.0"
info: { title: T, version: "1" }
servers:
  - url: https://api.example.com/v1
  - url: https://staging.example.com/v1/
  - url: /v2
paths:
  /users:
    get: { x-barbacane-dispatch: { name: mock } }
    post:
      servers: [{ url: https://api.example.com }]
      x-barbacane-dispatch: { name: mock }
  /admin:
    servers: [{ url: /internal }]
    get: { x-barbacane-dispatch: { name: mock } }
    delete:
      servers: []
      x-barbacane-dispatch: { name: mock }
"#;
        let spec = parse_spec(yaml).unwrap();
        let bases = |method: &str, path: &str| {
            spec.operations
                .iter()
                .find(|o| o.method == method && o.path == path)
                .map(|o| o.base_paths.clone())
                .unwrap()
        };
        assert_eq!(bases("GET", "/users"), vec!["/v1", "/v2"]);
        assert!(bases("POST", "/users").is_empty());
        assert_eq!(bases("GET", "/admin"), vec!["/internal"]);
        // An empty list overrides nothing.
        assert_eq!(bases("DELETE", "/admin"), vec!["/internal"]);

        let no_servers = parse_spec(
            "openapi: \"3.1.0\"\ninfo: { title: T, version: \"1\" }\npaths:\n  /x:\n    get: { x-barbacane-dispatch: { name: mock } }\n",
        )
        .unwrap();
        assert!(no_servers.operations[0].base_paths.is_empty());

        let err = parse_spec(
            "openapi: \"3.1.0\"\ninfo: { title: T, version: \"1\" }\nservers: [{ url: \"https://x/{v}\" }]\npaths: {}\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.starts_with("E1004") && err.contains("servers of the document root"),
            "{err}"
        );
    }

    /// A parameter list, a `required` flag or a request body of the wrong
    /// shape is E1004: read leniently, it would leave the operation without
    /// the check it declares.
    #[test]
    fn malformed_parameters_and_bodies_are_e1004() {
        let spec = |operation: &str| {
            format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /x/{{id}}:\n    post:\n      x-barbacane-dispatch: {{ name: mock }}\n{operation}"
            )
        };
        for (operation, expected) in [
            (
                "      parameters:\n        name: id\n        in: path\n",
                "'parameters' of POST /x/{id} is not a list",
            ),
            (
                "      parameters:\n        - { name: id, in: path, required: yes, schema: { type: string } }\n",
                "has a 'required' that is not a boolean",
            ),
            (
                "      requestBody:\n        required: true\n",
                "has no 'content' map of media types",
            ),
            ("      requestBody: [a]\n", "'requestBody' of POST /x/{id} is not an object"),
            (
                "      requestBody:\n        required: \"true\"\n        content: {}\n",
                "has a 'required' that is not a boolean",
            ),
            (
                "      requestBody:\n        content:\n          application/json: 42\n",
                "has a 'application/json' entry that is not an object",
            ),
        ] {
            let err = parse_spec(&spec(operation)).unwrap_err().to_string();
            assert!(
                err.starts_with("E1004") && err.contains(expected),
                "{operation}: {err}"
            );
        }
    }

    /// A middleware or dispatcher `config` that is not an object is E1011 or
    /// E1019; a null one is an omitted one.
    #[test]
    fn a_config_that_is_not_an_object_is_refused() {
        let spec = |extensions: &str| {
            format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /x:\n    get:\n{extensions}"
            )
        };
        for (extensions, code) in [
            (
                "      x-barbacane-dispatch: { name: mock, config: 42 }\n",
                "E1019",
            ),
            (
                "      x-barbacane-dispatch: { name: mock, config: \"x\" }\n",
                "E1019",
            ),
            (
                "      x-barbacane-dispatch: { name: mock }\n      x-barbacane-middlewares: [{ name: cors, config: [1] }]\n",
                "E1011",
            ),
        ] {
            let err = parse_spec(&spec(extensions)).unwrap_err().to_string();
            assert!(
                err.starts_with(code) && err.contains("`config` must be an object"),
                "{extensions}: {err}"
            );
        }
        parse_spec(&spec(
            "      x-barbacane-dispatch: { name: mock, config: ~ }\n      x-barbacane-middlewares: [{ name: cors, config: ~ }]\n",
        ))
        .expect("a null config is an omitted one");
    }

    /// An AsyncAPI operation on a channel without an address has no route:
    /// E1004, never the channel's key or `/`.
    #[test]
    fn an_operation_on_a_channel_without_an_address_is_refused() {
        for channels in [
            "channels:\n  orders:\n    messages: {}\noperations:\n  send:\n    action: send\n    channel: { $ref: '#/channels/orders' }\n    x-barbacane-dispatch: { name: mock }\n",
            "channels: {}\noperations:\n  send:\n    action: send\n    channel: { messages: {} }\n    x-barbacane-dispatch: { name: mock }\n",
        ] {
            let err = parse_spec(&format!(
                "asyncapi: \"3.0.0\"\ninfo: {{ title: T, version: \"1\" }}\n{channels}"
            ))
            .unwrap_err()
            .to_string();
            assert!(
                err.starts_with("E1004") && err.contains("channel without an address"),
                "{channels}: {err}"
            );
        }
    }

    /// An AsyncAPI operation may be a reference to one under
    /// `components/operations`; it reads as the operation it names.
    #[test]
    fn an_asyncapi_operation_may_be_a_reference() {
        let spec = parse_spec(
            r##"
asyncapi: "3.0.0"
info: { title: T, version: "1" }
channels:
  orders:
    address: orders
    messages: {}
operations:
  sendOrder:
    $ref: "#/components/operations/sendOrder"
components:
  operations:
    sendOrder:
      action: send
      channel: { $ref: "#/channels/orders" }
      x-barbacane-dispatch: { name: mock }
"##,
        )
        .unwrap();
        assert_eq!(spec.operations.len(), 1);
        assert_eq!(spec.operations[0].method, "SEND");
        assert_eq!(spec.operations[0].path, "orders");
        assert_eq!(
            spec.operations[0]
                .dispatch
                .as_ref()
                .map(|d| d.name.as_str()),
            Some("mock")
        );
    }

    // ── $ref resolution tests ────────────────────────────────────────────

    #[test]
    fn resolve_ref_in_parameter_schema() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    UserId:
      type: integer
      format: int64
paths:
  /users/{id}:
    get:
      parameters:
        - name: id
          in: path
          required: true
          schema:
            $ref: "#/components/schemas/UserId"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let param = &spec.operations[0].parameters[0];
        let schema = param.schema.as_ref().unwrap();
        // The reference resolves against the document's definition pool, which
        // is where the target is held.
        let resolved = spec.self_contained(schema);
        let target = deref_local(&resolved, schema);
        assert_eq!(target.get("type").unwrap(), "integer");
        assert_eq!(target.get("format").unwrap(), "int64");
    }

    #[test]
    fn resolve_ref_to_components_parameters() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  parameters:
    TenantHeader:
      name: X-Tenant-Id
      in: header
      required: true
      schema:
        type: string
    TraceCookie:
      name: trace
      in: cookie
      schema:
        type: string
paths:
  /orders:
    parameters:
      - $ref: "#/components/parameters/TraceCookie"
    get:
      parameters:
        - $ref: "#/components/parameters/TenantHeader"
        - name: limit
          in: query
          schema:
            type: integer
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let params = &spec.operations[0].parameters;
        assert_eq!(params.len(), 3, "path-item and operation refs both resolve");

        let cookie = params.iter().find(|p| p.name == "trace").expect("cookie");
        assert_eq!(cookie.location, "cookie");

        let tenant = params
            .iter()
            .find(|p| p.name == "X-Tenant-Id")
            .expect("header parameter resolved from components");
        assert_eq!(tenant.location, "header");
        assert!(tenant.required);
        assert_eq!(
            tenant.schema.as_ref().unwrap().get("type").unwrap(),
            "string"
        );
    }

    /// A reference is a JSON Pointer in a URI fragment: it may index an array
    /// and be percent-encoded.
    #[test]
    fn a_ref_may_index_an_array_and_be_percent_encoded() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Order Id:
      type: string
      minLength: 3
paths:
  /orders:
    get:
      parameters:
        - name: tenant
          in: header
          required: true
          schema:
            $ref: "#/components/schemas/Order%20Id"
      x-barbacane-dispatch:
        name: mock
  /invoices:
    get:
      parameters:
        - $ref: "#/paths/~1orders/get/parameters/0"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.operations.len(), 2);
        for op in &spec.operations {
            let tenant = op
                .parameters
                .iter()
                .find(|p| p.name == "tenant")
                .unwrap_or_else(|| panic!("{}: {:?}", op.path, op.parameters));
            assert_eq!(tenant.location, "header", "{}", op.path);
            assert!(tenant.required, "{}", op.path);
        }
        assert!(matches!(
            parse_spec(&yaml.replace("Order%20Id", "Order%2")),
            Err(ParseError::UnresolvedRef(_))
        ));
    }

    #[test]
    fn resolve_chained_ref_to_components_parameters() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  parameters:
    Canonical:
      name: X-Tenant-Id
      in: header
      schema:
        type: string
    Alias:
      $ref: "#/components/parameters/Canonical"
paths:
  /orders:
    get:
      parameters:
        - $ref: "#/components/parameters/Alias"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let params = &spec.operations[0].parameters;
        assert_eq!(params.len(), 1);
        assert_eq!(params[0].name, "X-Tenant-Id");
        assert_eq!(params[0].location, "header");
    }

    #[test]
    fn operation_parameter_overrides_the_path_item_one() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /orders/{id}:
    parameters:
      - name: id
        in: path
        required: true
        schema:
          type: string
      - name: limit
        in: query
        required: true
        schema:
          type: string
      - name: X-Tenant-Id
        in: header
        schema:
          type: string
          maxLength: 3
    get:
      parameters:
        - name: limit
          in: query
          required: false
          schema:
            type: integer
        - name: x-tenant-id
          in: header
          schema:
            type: string
            maxLength: 64
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let params = &spec.operations[0].parameters;

        // One entry per (name, location): the path item's `limit` is replaced,
        // not kept alongside the operation's.
        let limits: Vec<_> = params.iter().filter(|p| p.name == "limit").collect();
        assert_eq!(limits.len(), 1, "operation parameter must replace, not add");
        assert!(!limits[0].required, "the operation definition wins");
        assert_eq!(
            limits[0].schema.as_ref().unwrap().get("type").unwrap(),
            "integer"
        );

        // Header names are case-insensitive, so this is the same parameter.
        let tenants: Vec<_> = params
            .iter()
            .filter(|p| p.name.eq_ignore_ascii_case("x-tenant-id"))
            .collect();
        assert_eq!(tenants.len(), 1, "header override is case-insensitive");
        assert_eq!(
            tenants[0]
                .schema
                .as_ref()
                .unwrap()
                .get("maxLength")
                .unwrap(),
            64
        );

        // A path-item parameter the operation does not redefine is inherited.
        let ids: Vec<_> = params.iter().filter(|p| p.name == "id").collect();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].location, "path");

        assert_eq!(params.len(), 3);
    }

    #[test]
    fn unresolvable_parameter_ref_is_an_error() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /orders:
    get:
      parameters:
        - $ref: "#/components/parameters/Missing"
      x-barbacane-dispatch:
        name: mock
"##;
        let err = parse_spec(yaml).expect_err("a dangling parameter ref must not be ignored");
        assert!(
            matches!(err, ParseError::UnresolvedRef(ref r) if r.contains("Missing")),
            "expected UnresolvedRef, got: {err:?}"
        );
    }

    #[test]
    fn circular_parameter_ref_is_an_error() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  parameters:
    Loop:
      $ref: "#/components/parameters/Loop"
paths:
  /orders:
    get:
      parameters:
        - $ref: "#/components/parameters/Loop"
      x-barbacane-dispatch:
        name: mock
"##;
        let err = parse_spec(yaml).expect_err("a circular parameter ref must not hang");
        assert!(
            matches!(err, ParseError::SchemaError(ref m) if m.contains("circular")),
            "expected a circular-ref error, got: {err:?}"
        );
    }

    #[test]
    fn parses_every_security_scheme_type() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  securitySchemes:
    KeyHeader:
      type: apiKey
      name: X-API-Key
      in: header
    KeyCookie:
      type: apiKey
      name: session
      in: cookie
    Basic:
      type: http
      scheme: Basic
    Bearer:
      type: http
      scheme: bearer
      bearerFormat: JWT
    Oidc:
      type: openIdConnect
      openIdConnectUrl: https://idp.example.com/.well-known/openid-configuration
    Flows:
      type: oauth2
      flows: {}
    Mtls:
      type: mutualTLS
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let s = &spec.security_schemes;
        assert_eq!(s.len(), 7);
        assert_eq!(
            s["KeyHeader"],
            SecurityScheme::ApiKey {
                name: "X-API-Key".to_string(),
                location: "header".to_string(),
            }
        );
        assert_eq!(
            s["KeyCookie"],
            SecurityScheme::ApiKey {
                name: "session".to_string(),
                location: "cookie".to_string(),
            }
        );
        // `scheme` is matched case-insensitively, so it is stored lowercased.
        assert_eq!(
            s["Basic"],
            SecurityScheme::Http {
                scheme: "basic".to_string()
            }
        );
        assert_eq!(
            s["Bearer"],
            SecurityScheme::Http {
                scheme: "bearer".to_string()
            }
        );
        assert_eq!(s["Oidc"], SecurityScheme::OpenIdConnect);
        assert_eq!(s["Flows"], SecurityScheme::OAuth2);
        assert_eq!(s["Mtls"], SecurityScheme::MutualTls);
    }

    /// AsyncAPI has its own security scheme vocabulary. A document using it
    /// must parse whole: an unknown type fails the entire spec, not the scheme.
    #[test]
    fn parses_every_asyncapi_security_scheme_type() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
components:
  securitySchemes:
    Certs:
      type: X509
    SaslScram:
      type: scramSha256
    SaslScram512:
      type: scramSha512
    Symmetric:
      type: symmetricEncryption
    Asymmetric:
      type: asymmetricEncryption
    Kerberos:
      type: gssapi
    SaslPlain:
      type: plain
    UserPassword:
      type: userPassword
    BrokerUser:
      type: apiKey
      in: user
    BrokerPassword:
      type: apiKey
      in: password
    KeyHeader:
      type: httpApiKey
      name: X-API-Key
      in: header
    Bearer:
      type: http
      scheme: bearer
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let s = &spec.security_schemes;
        assert_eq!(s.len(), 12);

        for (name, kind) in [
            ("Certs", "X509"),
            ("SaslScram", "scramSha256"),
            ("SaslScram512", "scramSha512"),
            ("Symmetric", "symmetricEncryption"),
            ("Asymmetric", "asymmetricEncryption"),
            ("Kerberos", "gssapi"),
            ("SaslPlain", "plain"),
            ("UserPassword", "userPassword"),
            // AsyncAPI's `apiKey` places the credential in the connection's
            // user or password field and carries no `name`.
            ("BrokerUser", "apiKey"),
            ("BrokerPassword", "apiKey"),
        ] {
            assert_eq!(
                s[name],
                SecurityScheme::Transport {
                    kind: kind.to_string()
                },
                "{name} is a transport credential"
            );
        }

        // `httpApiKey` is AsyncAPI's spelling of a request parameter.
        assert_eq!(
            s["KeyHeader"],
            SecurityScheme::ApiKey {
                name: "X-API-Key".to_string(),
                location: "header".to_string(),
            }
        );
        assert_eq!(
            s["Bearer"],
            SecurityScheme::Http {
                scheme: "bearer".to_string()
            }
        );
    }

    /// AsyncAPI declares the credential on the server, so an operation inherits
    /// it from the servers its channel is reached through. Without this the
    /// operation reads as anonymous and the credential header is dropped at
    /// ingress, though the document declares it.
    #[test]
    fn asyncapi_operations_inherit_their_server_security() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  gateway:
    host: broker.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/apiKeyHeader'
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    apiKeyHeader:
      type: httpApiKey
      name: X-API-Key
      in: header
"##;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];
        let requirement = op.security.as_ref().expect("the server requires a key");
        assert_eq!(requirement.len(), 1);
        assert!(
            requirement[0].contains_key("apiKeyHeader"),
            "{requirement:?}"
        );
    }

    /// An AsyncAPI document with servers `servers` (YAML), and one operation
    /// `publish` declaring `security` (YAML, or nothing when empty).
    fn asyncapi_with_security(servers: &str, security: &str) -> String {
        let security = if security.is_empty() {
            String::new()
        } else {
            format!("    security: {security}\n")
        };
        format!(
            r##"
asyncapi: "3.0.0"
info: {{ title: Broker API, version: "1.0.0" }}
servers:
{servers}
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
{security}    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    ServerKey: {{ type: httpApiKey, name: X-Server-Key, in: header }}
    OtherServerKey: {{ type: httpApiKey, name: X-Other-Key, in: header }}
    OperationKey: {{ type: httpApiKey, name: X-Operation-Key, in: header }}
    OperationToken: {{ type: http, scheme: bearer }}
"##
        )
    }

    /// The requirement of the document's one operation, each alternative as
    /// its sorted scheme names.
    fn alternatives(yaml: &str) -> Option<Vec<Vec<String>>> {
        let spec = parse_spec(yaml).unwrap();
        spec.operations[0].security.as_ref().map(|requirement| {
            requirement
                .iter()
                .map(|alternative| alternative.keys().cloned().collect())
                .collect()
        })
    }

    /// An operation's own `security` applies on top of its server's (AsyncAPI
    /// 3.0, Operation Object): one of the operation's schemes, and one of the
    /// server's when the server requires one.
    #[test]
    fn an_asyncapi_operation_s_security_adds_to_its_server_s() {
        let open = "  open: { host: broker.example.com, protocol: ws }";
        let keyed = "  keyed:\n    host: broker.example.com\n    protocol: ws\n    security:\n      - $ref: '#/components/securitySchemes/ServerKey'";
        let doubly_keyed = "  keyed:\n    host: broker.example.com\n    protocol: ws\n    security:\n      - $ref: '#/components/securitySchemes/ServerKey'\n      - $ref: '#/components/securitySchemes/OtherServerKey'";
        let op_key = "[{ $ref: '#/components/securitySchemes/OperationKey' }]";
        let op_either = "[{ $ref: '#/components/securitySchemes/OperationKey' }, { $ref: '#/components/securitySchemes/OperationToken' }]";
        let names = |list: &[&[&str]]| -> Option<Vec<Vec<String>>> {
            Some(
                list.iter()
                    .map(|a| a.iter().map(|n| n.to_string()).collect())
                    .collect(),
            )
        };

        assert_eq!(alternatives(&asyncapi_with_security(open, "")), None);
        assert_eq!(
            alternatives(&asyncapi_with_security(open, op_key)),
            names(&[&["OperationKey"]])
        );
        assert_eq!(
            alternatives(&asyncapi_with_security(keyed, op_key)),
            names(&[&["OperationKey", "ServerKey"]])
        );
        assert_eq!(
            alternatives(&asyncapi_with_security(doubly_keyed, op_either)),
            names(&[
                &["OperationKey", "OtherServerKey"],
                &["OperationToken", "OtherServerKey"],
                &["OperationKey", "ServerKey"],
                &["OperationToken", "ServerKey"],
            ])
        );
        // A server that requires nothing leaves the operation's scheme alone
        // as an alternative.
        let mixed = format!("{keyed}\n{open}");
        assert_eq!(
            alternatives(&asyncapi_with_security(&mixed, op_key)),
            names(&[&["OperationKey", "ServerKey"], &["OperationKey"]])
        );
        // An empty list adds nothing.
        assert_eq!(
            alternatives(&asyncapi_with_security(keyed, "[]")),
            names(&[&["ServerKey"]])
        );
    }

    /// An inline scheme in an operation's `security` is registered under a
    /// name of its own; a `$ref` to a scheme that is not defined names the
    /// operation.
    #[test]
    fn an_asyncapi_operation_s_inline_or_undefined_scheme() {
        let open = "  open: { host: broker.example.com, protocol: ws }";
        let inline =
            asyncapi_with_security(open, "[{ type: httpApiKey, name: X-Inline, in: header }]");
        assert_eq!(
            alternatives(&inline),
            Some(vec![vec!["operation:publish#0".to_string()]])
        );
        let spec = parse_spec(&inline).unwrap();
        assert!(spec.security_schemes.contains_key("operation:publish#0"));

        let undefined =
            asyncapi_with_security(open, "[{ $ref: '#/components/securitySchemes/Missing' }]");
        let error = parse_spec(&undefined).unwrap_err().to_string();
        assert!(
            error.contains("operation 'publish'") && error.contains("Missing"),
            "{error}"
        );
    }

    /// A channel may narrow itself to particular servers, and then only those
    /// servers' credentials apply to operations on it.
    #[test]
    fn a_channel_inherits_only_from_the_servers_it_names() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  public:
    host: public.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/PublicKey'
  internal:
    host: internal.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/InternalKey'
channels:
  restricted:
    address: /restricted
    servers:
      - $ref: '#/servers/internal'
  open:
    address: /open
operations:
  onRestricted:
    action: send
    channel:
      $ref: '#/channels/restricted'
    x-barbacane-dispatch:
      name: mock
  onOpen:
    action: send
    channel:
      $ref: '#/channels/open'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    PublicKey:
      type: httpApiKey
      name: X-Public-Key
      in: header
    InternalKey:
      type: httpApiKey
      name: X-Internal-Key
      in: header
"##;
        let spec = parse_spec(yaml).unwrap();

        let restricted = spec
            .operations
            .iter()
            .find(|o| o.path == "/restricted")
            .expect("restricted");
        let names: Vec<&String> = restricted
            .security
            .as_ref()
            .expect("required")
            .iter()
            .flat_map(|r| r.keys())
            .collect();
        assert_eq!(names, vec!["InternalKey"], "only the server it names");

        // A channel naming no servers is available on every one, so every
        // server's credential applies as an alternative.
        let open = spec
            .operations
            .iter()
            .find(|o| o.path == "/open")
            .expect("open");
        let mut names: Vec<&String> = open
            .security
            .as_ref()
            .expect("required")
            .iter()
            .flat_map(|r| r.keys())
            .collect();
        names.sort();
        assert_eq!(names, vec!["InternalKey", "PublicKey"]);
    }

    /// Each scheme is its own alternative: satisfying one authorizes the
    /// connection, which is AsyncAPI's rule for a server's security list.
    #[test]
    fn server_schemes_are_alternatives() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  gateway:
    host: broker.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/KeyA'
      - $ref: '#/components/securitySchemes/KeyB'
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    KeyA:
      type: httpApiKey
      name: X-Key-A
      in: header
    KeyB:
      type: httpApiKey
      name: X-Key-B
      in: header
"##;
        let spec = parse_spec(yaml).unwrap();
        let requirement = spec.operations[0].security.as_ref().expect("required");
        assert_eq!(requirement.len(), 2, "two alternatives, not one AND");
        assert!(requirement.iter().all(|r| r.len() == 1));
    }

    /// A server may declare a scheme inline rather than referencing one. It has
    /// no name of its own, so it gets one: the allowlist is keyed on names and
    /// an unnamed scheme would silently contribute nothing.
    #[test]
    fn an_inline_server_scheme_is_registered() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  gateway:
    host: broker.example.com
    protocol: ws
    security:
      - type: httpApiKey
        name: X-Inline-Key
        in: header
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let requirement = spec.operations[0].security.as_ref().expect("required");
        let name = requirement[0].keys().next().expect("a name");
        assert_eq!(
            spec.security_schemes.get(name),
            Some(&SecurityScheme::ApiKey {
                name: "X-Inline-Key".to_string(),
                location: "header".to_string(),
            }),
            "the inline scheme is registered under its synthesized name"
        );
    }

    /// A server with no security leaves its operations as they were, rather
    /// than declaring them anonymous.
    #[test]
    fn a_server_without_security_requires_nothing() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  gateway:
    host: broker.example.com
    protocol: ws
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        assert!(spec.operations[0].security.is_none());
    }

    /// A requirement naming a scheme the document does not define resolves to
    /// nothing, so it is refused rather than silently admitting no header.
    #[test]
    fn a_server_referencing_an_undefined_scheme_is_an_error() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  gateway:
    host: broker.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/Nowhere'
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
"##;
        let err = parse_spec(yaml).expect_err("the scheme is not defined");
        assert!(
            matches!(err, ParseError::SchemaError(ref m) if m.contains("Nowhere")),
            "{err:?}"
        );
    }

    /// A channel reachable through a secured server and an unsecured one can be
    /// reached without a credential, so anonymous stays an alternative. Dropping
    /// it would describe the operation as authenticated on every route to it.
    #[test]
    fn a_channel_on_a_secured_and_an_unsecured_server_keeps_the_anonymous_route() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  secured:
    host: secure.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/Key'
  open:
    host: open.example.com
    protocol: ws
channels:
  events:
    address: /events
  securedOnly:
    address: /secured
    servers:
      - $ref: '#/servers/secured'
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
  publishSecured:
    action: send
    channel:
      $ref: '#/channels/securedOnly'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    Key:
      type: httpApiKey
      name: X-Key
      in: header
"##;
        let spec = parse_spec(yaml).unwrap();

        let open = spec
            .operations
            .iter()
            .find(|o| o.path == "/events")
            .expect("events");
        let requirement = open.security.as_ref().expect("the secured server applies");
        assert_eq!(requirement.len(), 2, "the key, or nothing: {requirement:?}");
        assert!(
            requirement.iter().any(|r| r.is_empty()),
            "an unsecured server is an anonymous alternative: {requirement:?}"
        );
        assert!(requirement.iter().any(|r| r.contains_key("Key")));

        // A channel narrowed to the secured server has no anonymous route.
        let secured = spec
            .operations
            .iter()
            .find(|o| o.path == "/secured")
            .expect("secured");
        let requirement = secured.security.as_ref().expect("required");
        assert_eq!(requirement.len(), 1, "{requirement:?}");
        assert!(requirement[0].contains_key("Key"));
    }

    /// A channel narrowed to a server that is not defined would leave the
    /// operation requiring nothing, dropping the credential the document
    /// declares. A typo must not do that quietly.
    #[test]
    fn a_channel_on_an_undefined_server_is_an_error() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Broker API
  version: "1.0.0"
servers:
  internal:
    host: internal.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/Key'
channels:
  events:
    address: /events
    servers:
      - $ref: '#/servers/interal'
operations:
  publish:
    action: send
    channel:
      $ref: '#/channels/events'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    Key:
      type: httpApiKey
      name: X-Key
      in: header
"##;
        let err = parse_spec(yaml).expect_err("the server is not defined");
        assert!(
            matches!(err, ParseError::SchemaError(ref m) if m.contains("interal")),
            "{err:?}"
        );
    }

    /// A channel defined inline on the operation carries its own `servers` list.
    /// Ignoring it inherits credentials from servers the channel cannot be
    /// reached through, admitting a header the document does not offer there.
    #[test]
    fn an_inline_channel_honours_its_own_servers_list() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Inline
  version: "1.0.0"
servers:
  gateway:
    host: a.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/GatewayKey'
  internal:
    host: b.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/InternalKey'
operations:
  publish:
    action: send
    channel:
      address: /events
      servers:
        - $ref: '#/servers/gateway'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    GatewayKey:
      type: httpApiKey
      name: X-Gateway-Key
      in: header
    InternalKey:
      type: httpApiKey
      name: X-Internal-Key
      in: header
"##;
        let spec = parse_spec(yaml).unwrap();
        let names: Vec<&String> = spec.operations[0]
            .security
            .as_ref()
            .expect("the gateway server requires a key")
            .iter()
            .flat_map(|r| r.keys())
            .collect();
        assert_eq!(names, vec!["GatewayKey"], "only the server it names");
    }

    /// The same validation applies inline: a reference to a server that is not
    /// defined is refused rather than silently widening the channel.
    #[test]
    fn an_inline_channel_on_an_undefined_server_is_an_error() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Inline
  version: "1.0.0"
servers:
  gateway:
    host: a.example.com
    protocol: ws
    security:
      - $ref: '#/components/securitySchemes/GatewayKey'
operations:
  publish:
    action: send
    channel:
      address: /events
      servers:
        - $ref: '#/servers/getway'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    GatewayKey:
      type: httpApiKey
      name: X-Gateway-Key
      in: header
"##;
        let err = parse_spec(yaml).expect_err("the server is not defined");
        assert!(
            matches!(err, ParseError::SchemaError(ref m) if m.contains("getway")),
            "{err:?}"
        );
    }

    #[test]
    fn security_scheme_ref_resolves() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  securitySchemes:
    Alias:
      $ref: "#/components/securitySchemes/Canonical"
    Canonical:
      type: apiKey
      name: X-API-Key
      in: header
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(
            spec.security_schemes["Alias"],
            spec.security_schemes["Canonical"]
        );
    }

    #[test]
    fn malformed_security_schemes_are_errors() {
        let head = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  securitySchemes:
"##;
        let tail = r##"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"##;
        // apiKey without `name`, apiKey without `in`, http without `scheme`,
        // and a type OpenAPI does not define.
        for (scheme, needle) in [
            (
                "    Bad:\n      type: apiKey\n      in: header\n",
                "no 'name'",
            ),
            (
                "    Bad:\n      type: apiKey\n      name: X-Key\n",
                "no 'in'",
            ),
            ("    Bad:\n      type: http\n", "no 'scheme'"),
            ("    Bad:\n      type: magic\n", "unknown type"),
            ("    Bad:\n      name: X-Key\n", "no 'type'"),
        ] {
            let err = parse_spec(&format!("{head}{scheme}{tail}"))
                .expect_err("malformed security scheme must not be accepted");
            assert!(
                err.to_string().contains(needle),
                "expected {needle:?} in: {err}"
            );
        }
    }

    #[test]
    fn security_requirements_distinguish_absent_from_empty() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
security:
  - Bearer: []
components:
  securitySchemes:
    Bearer:
      type: http
      scheme: bearer
paths:
  /inherits:
    get:
      x-barbacane-dispatch:
        name: mock
  /anonymous:
    get:
      security: []
      x-barbacane-dispatch:
        name: mock
  /scoped:
    get:
      security:
        - Bearer: [read, write]
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let root = spec.security.as_ref().expect("root security");
        assert_eq!(root.len(), 1);
        assert_eq!(root[0]["Bearer"], Vec::<String>::new());

        let op = |path: &str| {
            spec.operations
                .iter()
                .find(|o| o.path == path)
                .unwrap_or_else(|| panic!("{path} missing"))
                .security
                .clone()
        };

        // Absent stays None so the root requirement applies.
        assert!(op("/inherits").is_none());
        // `security: []` is present and empty: the operation is anonymous.
        assert_eq!(op("/anonymous"), Some(vec![]));
        // Scopes are kept.
        let scoped = op("/scoped").expect("operation security");
        assert_eq!(scoped[0]["Bearer"], vec!["read", "write"]);
    }

    #[test]
    fn resolve_ref_in_request_body() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    CreateUser:
      type: object
      required: [name]
      properties:
        name:
          type: string
paths:
  /users:
    post:
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/CreateUser"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let body = spec.operations[0].request_body.as_ref().unwrap();
        let schema = body.content["application/json"].schema.as_ref().unwrap();
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let target = deref_local(schema, schema);
        assert_eq!(target.get("type").unwrap(), "object");
        assert!(target.get("properties").is_some());
    }

    #[test]
    fn resolve_nested_ref() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Address:
      type: object
      properties:
        street:
          type: string
    User:
      type: object
      properties:
        address:
          $ref: "#/components/schemas/Address"
paths:
  /users:
    post:
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/User"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let body = spec.operations[0].request_body.as_ref().unwrap();
        let schema = body.content["application/json"].schema.as_ref().unwrap();
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let user = deref_local(schema, schema);
        // The nested reference inside User.properties.address resolves through
        // the same definitions, however deep it sits.
        let address = deref_local(
            schema,
            user.get("properties").unwrap().get("address").unwrap(),
        );
        assert_eq!(address.get("type").unwrap(), "object");
    }

    #[test]
    fn unresolved_ref_returns_error() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users:
    get:
      parameters:
        - name: id
          in: query
          schema:
            $ref: "#/components/schemas/DoesNotExist"
      x-barbacane-dispatch:
        name: mock
"##;
        let err = parse_spec(yaml).unwrap_err();
        assert!(
            matches!(err, ParseError::UnresolvedRef(ref s) if s.contains("DoesNotExist")),
            "expected UnresolvedRef, got: {:?}",
            err
        );
    }

    /// A schema that refers to itself is valid JSON Schema. The cycle is kept as
    /// a definition the schema points at, since inlining it does not terminate.
    #[test]
    fn circular_ref_becomes_a_local_definition() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Node:
      type: object
      properties:
        child:
          $ref: "#/components/schemas/Node"
paths:
  /nodes:
    get:
      parameters:
        - name: root
          in: query
          schema:
            $ref: "#/components/schemas/Node"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("a self-referential schema is valid");
        let schema = spec.operations[0].parameters[0]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let text = serde_json::to_string(&schema).expect("serialize");
        assert!(
            !text.contains("#/components/"),
            "no reference may escape the schema: {text}"
        );
        assert!(text.contains("#/$defs/Node"), "cycle kept as a ref: {text}");
        assert!(schema.get("$defs").is_some(), "definitions travel with it");
    }

    #[test]
    fn asyncapi_message_payload_ref() {
        let yaml = r##"
asyncapi: "3.0.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    UserEvent:
      type: object
      properties:
        userId:
          type: string
channels:
  userSignedUp:
    address: user/signedup
    messages:
      userSignedUp:
        payload:
          $ref: "#/components/schemas/UserEvent"
operations:
  onUserSignedUp:
    action: receive
    channel:
      $ref: "#/channels/userSignedUp"
"##;
        let spec = parse_spec(yaml).unwrap();
        let op = &spec.operations[0];
        let msg = &op.messages[0];
        let payload = msg.payload.as_ref().unwrap();
        let payload = spec.self_contained(payload);
        let payload = &payload;
        let target = deref_local(payload, payload);
        assert_eq!(target.get("type").unwrap(), "object");
    }

    #[test]
    fn parse_summary_and_description() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test
  version: "1.0.0"
paths:
  /orders:
    post:
      operationId: createOrder
      summary: Create a new order
      description: Creates an order with items and shipping address
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"##;
        let spec = parse_spec(yaml).expect("should parse");
        let op = &spec.operations[0];
        assert_eq!(op.summary.as_deref(), Some("Create a new order"));
        assert_eq!(
            op.description.as_deref(),
            Some("Creates an order with items and shipping address")
        );
    }

    #[test]
    fn parse_summary_and_description_absent() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"##;
        let spec = parse_spec(yaml).expect("should parse");
        let op = &spec.operations[0];
        assert!(op.summary.is_none());
        assert!(op.description.is_none());
    }

    #[test]
    fn parse_responses_with_schema() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test
  version: "1.0.0"
paths:
  /orders:
    post:
      operationId: createOrder
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
      responses:
        "200":
          content:
            application/json:
              schema:
                type: object
                properties:
                  order_id:
                    type: string
        "404":
          content:
            application/json:
              schema:
                type: object
                properties:
                  error:
                    type: string
"##;
        let spec = parse_spec(yaml).expect("should parse");
        let op = &spec.operations[0];
        assert_eq!(op.responses.len(), 2);
        assert!(op.responses.contains_key("200"));
        assert!(op.responses.contains_key("404"));
        let resp_200 = &op.responses["200"];
        let schema = resp_200.content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        assert!(schema["properties"]["order_id"].is_object());
    }

    #[test]
    fn parse_responses_with_ref() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test
  version: "1.0.0"
components:
  schemas:
    Order:
      type: object
      properties:
        id:
          type: string
paths:
  /orders:
    post:
      operationId: createOrder
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
      responses:
        "200":
          content:
            application/json:
              schema:
                $ref: '#/components/schemas/Order'
"##;
        let spec = parse_spec(yaml).expect("should parse");
        let op = &spec.operations[0];
        let schema = op.responses["200"].content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        // $ref should be resolved inline
        let target = deref_local(schema, schema);
        assert!(target["properties"]["id"].is_object());
    }

    #[test]
    fn parse_responses_empty_when_no_content() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 204
      responses:
        "204":
          description: No content
"##;
        let spec = parse_spec(yaml).expect("should parse");
        let op = &spec.operations[0];
        assert!(op.responses.is_empty());
    }
}

/// Conformance checks against constructs that real-world specs rely on.
///
/// These mirror an assessment run over published documents (GitHub, Box, Asana,
/// Stripe, Petstore), keeping the cases that a spec is likely to contain and
/// that a gateway has to get right, in a form that needs no network.
#[cfg(test)]
mod conformance {
    use super::*;

    /// A schema that refers to itself is ordinary JSON Schema: anything with a
    /// tree shape has one. Stripe's published document contains 38 such schemas
    /// among its first 400, so rejecting them rejects the whole spec.
    ///
    #[test]
    fn recursive_schema_is_accepted() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Comment:
      type: object
      properties:
        body:
          type: string
        replies:
          type: array
          items:
            $ref: "#/components/schemas/Comment"
paths:
  /comments:
    post:
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Comment"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("a self-referential schema is valid JSON Schema");
        assert_eq!(spec.operations.len(), 1);
        assert!(spec.operations[0].request_body.is_some());
    }

    /// Two schemas that refer to each other are the same problem one step out,
    /// and are what Stripe actually trips on (`file` -> `file_link` -> `file`).
    #[test]
    fn mutually_recursive_schemas_are_accepted() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    File:
      type: object
      properties:
        link:
          $ref: "#/components/schemas/FileLink"
    FileLink:
      type: object
      properties:
        file:
          $ref: "#/components/schemas/File"
paths:
  /files:
    get:
      parameters:
        - name: filter
          in: query
          schema:
            $ref: "#/components/schemas/File"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("mutually recursive schemas are valid");
        assert_eq!(spec.operations.len(), 1);
    }

    /// A recursive schema stays resolvable: the cycle is carried as a `$defs`
    /// entry the schema points at, rather than inlined into itself.
    #[test]
    fn recursive_schema_keeps_the_cycle_as_a_local_ref() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Comment:
      type: object
      properties:
        body:
          type: string
        replies:
          type: array
          items:
            $ref: "#/components/schemas/Comment"
paths:
  /comments:
    post:
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Comment"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("a self-referential schema is valid JSON Schema");
        let body = spec.operations[0].request_body.as_ref().expect("body");
        let schema = body.content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;

        // Nothing may still point outside this schema: the artifact carries the
        // schema alone, with no document to resolve against.
        let text = serde_json::to_string(schema).expect("serialize");
        assert!(
            !text.contains("#/components/"),
            "no reference may escape the schema: {text}"
        );
        // The cycle survives as a local reference.
        assert!(
            text.contains("#/$defs/"),
            "cycle should become a $defs ref: {text}"
        );
        assert!(
            schema.get("$defs").and_then(|d| d.as_object()).is_some(),
            "the definitions it points at must travel with it"
        );
    }

    /// The data plane builds a `jsonschema::Validator` from exactly this value,
    /// so it has to compile and judge nested data correctly.
    #[test]
    fn recursive_schema_compiles_and_validates_nested_data() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Comment:
      type: object
      required: [body]
      properties:
        body:
          type: string
        replies:
          type: array
          items:
            $ref: "#/components/schemas/Comment"
paths:
  /comments:
    post:
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Comment"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let schema = spec.operations[0].request_body.as_ref().unwrap().content["application/json"]
            .schema
            .clone()
            .expect("schema");
        let schema = spec.self_contained(&schema);

        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&schema)
            .expect("the schema must compile");

        // Three levels deep, all valid.
        let good = serde_json::json!({
            "body": "top",
            "replies": [
                {"body": "middle", "replies": [{"body": "leaf"}]}
            ]
        });
        assert!(validator.is_valid(&good), "nested comments should validate");

        // A violation nested inside the recursion must still be caught, which
        // is the point of keeping the reference resolvable.
        let bad = serde_json::json!({
            "body": "top",
            "replies": [
                {"body": "middle", "replies": [{"replies": []}]}
            ]
        });
        assert!(
            !validator.is_valid(&bad),
            "a missing required field three levels down must fail"
        );
    }

    /// A schema may carry its own `$defs`, since OpenAPI 3.1 schemas are full
    /// JSON Schema. Those definitions must survive alongside the ones added for
    /// component references, or the pointers into them dangle.
    #[test]
    fn existing_defs_are_kept() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Order:
      type: object
      $defs:
        Money:
          type: object
          properties:
            amount:
              type: integer
      properties:
        total:
          $ref: "#/$defs/Money"
paths:
  /orders:
    post:
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Order"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("parse");
        let schema = spec.operations[0].request_body.as_ref().unwrap().content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let defs = schema
            .get("$defs")
            .and_then(|d| d.as_object())
            .expect("$defs");
        assert!(
            defs.contains_key("Money"),
            "the schema's own definition must survive: {:?}",
            defs.keys().collect::<Vec<_>>()
        );
        // And it must still compile, which it cannot with a dangling pointer.
        jsonschema::options()
            .build(schema)
            .expect("schema with its own $defs must compile");
    }

    /// A pointer may address a place inside a definition, not just the
    /// definition itself. Hoisting renames the definition, so only the first
    /// token may be rewritten and the rest has to survive untouched.
    #[test]
    fn descendant_pointer_follows_the_renamed_definition() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Order:
      type: object
      $defs:
        Money:
          type: string
      properties:
        outer:
          $ref: "#/$defs/Money"
        line:
          $ref: "#/components/schemas/Line"
    Line:
      type: object
      $defs:
        Money:
          type: object
          properties:
            amount:
              type: integer
      properties:
        paid:
          $ref: "#/$defs/Money/properties/amount"
        total:
          $ref: "#/$defs/Money"
paths:
  /orders:
    post:
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Order"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("parse");
        let schema = spec.operations[0].request_body.as_ref().unwrap().content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let defs = schema
            .get("$defs")
            .and_then(|d| d.as_object())
            .expect("$defs");
        let order = deref_local(schema, schema);
        let order_props = order
            .get("properties")
            .and_then(|p| p.as_object())
            .expect("properties");
        let line = deref_local(schema, &order_props["line"]);
        let line_props = line
            .get("properties")
            .and_then(|p| p.as_object())
            .expect("properties");

        // Both schemas declare a definition called Money, so the second is
        // renamed. Every pointer at it, whole or descendant, has to follow it
        // rather than resolve against the one that kept the name.
        let whole = line_props["total"]["$ref"].as_str().expect("total ref");
        let part = line_props["paid"]["$ref"].as_str().expect("paid ref");
        let named = whole.strip_prefix("#/$defs/").expect("local pointer");
        assert_eq!(
            part,
            format!("#/$defs/{named}/properties/amount"),
            "the descendant pointer must name the same definition as the whole one"
        );

        // It addresses the object definition, not the string one that shares
        // its declared name.
        assert_eq!(defs[named]["type"], "object");
        assert!(
            defs[named]["properties"]["amount"].is_object(),
            "the descendant it names must exist"
        );

        // The other schema's Money is a different definition and still a string.
        let outer = order_props["outer"]["$ref"].as_str().expect("outer ref");
        let outer_named = outer.strip_prefix("#/$defs/").expect("local pointer");
        assert_ne!(outer_named, named, "the two are distinct definitions");
        assert_eq!(defs[outer_named]["type"], "string");
    }

    /// A definition name may contain characters a JSON Pointer escapes, so the
    /// token has to be decoded before it is matched and escaped when emitted.
    #[test]
    fn pointer_escaped_definition_name_resolves() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    Order:
      type: object
      $defs:
        "a/b":
          type: integer
      properties:
        value:
          $ref: "#/$defs/a~1b"
paths:
  /orders:
    post:
      requestBody:
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/Order"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("parse");
        let schema = spec.operations[0].request_body.as_ref().unwrap().content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let order = deref_local(schema, schema);
        let reference = order["properties"]["value"]["$ref"].as_str().expect("ref");
        let name = reference.strip_prefix("#/$defs/").expect("local pointer");
        // Whatever the escaping, the pointer must name a definition that exists
        // and holds the declared body.
        let decoded = name.replace("~1", "/").replace("~0", "~");
        let defs = schema
            .get("$defs")
            .and_then(|d| d.as_object())
            .expect("$defs");
        assert_eq!(
            defs[&decoded]["type"], "integer",
            "the escaped name must resolve to its definition"
        );
    }

    /// A path item may be a reference, which is how a spec reuses one. Reading
    /// it without resolving finds no methods, so every operation it holds would
    /// be dropped, and the route would simply not exist.
    #[test]
    fn operations_behind_a_path_item_ref_are_kept() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  pathItems:
    BookingResource:
      parameters:
        - name: bookingId
          in: path
          required: true
          schema:
            type: string
      get:
        x-barbacane-dispatch:
          name: mock
      delete:
        x-barbacane-dispatch:
          name: mock
paths:
  /bookings/{bookingId}:
    $ref: "#/components/pathItems/BookingResource"
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("parse");
        assert_eq!(
            spec.operations.len(),
            3,
            "both referenced operations survive"
        );

        let mut methods: Vec<&str> = spec
            .operations
            .iter()
            .filter(|o| o.path == "/bookings/{bookingId}")
            .map(|o| o.method.as_str())
            .collect();
        methods.sort_unstable();
        assert_eq!(methods, vec!["DELETE", "GET"]);

        // The parameters the referenced item declares reach its operations.
        let get = spec
            .operations
            .iter()
            .find(|o| o.path == "/bookings/{bookingId}" && o.method == "GET")
            .expect("GET");
        assert_eq!(get.parameters.len(), 1);
        assert_eq!(get.parameters[0].name, "bookingId");
        assert_eq!(get.parameters[0].location, "path");
    }

    /// OpenAPI 3.0 spells an exclusive bound as a boolean qualifying `minimum`.
    /// Left alone it makes the schema fail to build, and a schema that fails to
    /// build is not validated at all, so the constraint would vanish silently.
    #[test]
    fn draft4_exclusive_bounds_become_the_2020_form() {
        let yaml = r##"
openapi: "3.0.3"
info:
  title: Test API
  version: "1.0.0"
paths:
  /prices:
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                amount:
                  type: number
                  minimum: 0
                  exclusiveMinimum: true
                discount:
                  type: number
                  maximum: 100
                  exclusiveMaximum: false
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("parse");
        let schema = spec.operations[0].request_body.as_ref().unwrap().content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let props = &schema["properties"];

        // `true` moves the bound onto the exclusive keyword.
        assert_eq!(props["amount"]["exclusiveMinimum"], 0);
        assert!(
            props["amount"].get("minimum").is_none(),
            "the inclusive bound it qualified is gone"
        );
        // `false` is the default, so the bound stays inclusive.
        assert_eq!(props["discount"]["maximum"], 100);
        assert!(props["discount"].get("exclusiveMaximum").is_none());

        // And the result is something the validator can build and enforce.
        let validator = jsonschema::options().build(schema).expect("compiles");
        assert!(
            !validator.is_valid(&serde_json::json!({"amount": 0})),
            "0 is excluded"
        );
        assert!(validator.is_valid(&serde_json::json!({"amount": 0.5})));
        assert!(
            validator.is_valid(&serde_json::json!({"discount": 100})),
            "100 is included"
        );
    }

    /// OpenAPI 3.0's `nullable: true` admits `null` where the schema names a
    /// `type`, in operation schemas and in the definitions they reference. An
    /// `enum` without `null` still refuses it, as OpenAPI 3.0.3 defines.
    #[test]
    fn openapi_30_nullable_admits_null() {
        let spec_for = |version: &str| {
            format!(
                r##"
openapi: "{version}"
info: {{ title: T, version: "1" }}
paths:
  /pets:
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                name: {{ type: string, nullable: true }}
                tags: {{ type: array, items: {{ type: string }}, nullable: true }}
                status: {{ type: string, enum: [a, b], nullable: true }}
                owner: {{ $ref: "#/components/schemas/Owner" }}
                notes: {{ nullable: true }}
      x-barbacane-dispatch: {{ name: mock }}
components:
  schemas:
    Owner: {{ type: object, nullable: true }}
"##
            )
        };
        let validator = |version: &str| {
            let spec = parse_spec(&spec_for(version)).expect("parse");
            let schema = spec.operations[0].request_body.as_ref().unwrap().content
                ["application/json"]
                .schema
                .clone()
                .expect("schema");
            crate::request_validator(&schema, spec.schema_defs.as_ref()).expect("compiles")
        };

        let v30 = validator("3.0.3");
        for valid in [
            serde_json::json!({"name": null}),
            serde_json::json!({"tags": null}),
            serde_json::json!({"owner": null}),
            serde_json::json!({"name": "Rex", "notes": null}),
        ] {
            assert!(v30.is_valid(&valid), "{valid}");
        }
        assert!(!v30.is_valid(&serde_json::json!({"status": null})));
        assert!(!v30.is_valid(&serde_json::json!({"name": 3})));

        // OpenAPI 3.1 has no `nullable`; `type: [string, "null"]` says it.
        let v31 = validator("3.1.0");
        assert!(!v31.is_valid(&serde_json::json!({"name": null})));
        assert!(!v31.is_valid(&serde_json::json!({"owner": null})));
    }

    /// `enum`, `const`, `default` and the example keywords hold instance data,
    /// not schemas. Rewriting a value there would change what a request is
    /// compared against, so the conversion must not reach into them.
    #[test]
    fn draft4_conversion_leaves_instance_data_alone() {
        let yaml = r##"
openapi: "3.0.3"
info:
  title: Test API
  version: "1.0.0"
paths:
  /rules:
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                rule:
                  type: object
                  default:
                    minimum: 0
                    exclusiveMinimum: true
                  enum:
                    - minimum: 0
                      exclusiveMinimum: true
                nested:
                  type: object
                  properties:
                    depth:
                      type: integer
                      minimum: 1
                      exclusiveMinimum: true
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("parse");
        let schema = spec.operations[0].request_body.as_ref().unwrap().content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let rule = &schema["properties"]["rule"];

        // The default is a value a request may carry, not a constraint.
        assert_eq!(
            rule["default"]["exclusiveMinimum"], true,
            "instance data under `default` must be untouched"
        );
        assert_eq!(rule["default"]["minimum"], 0);

        // The same for an enum entry: it is the value compared against.
        assert_eq!(rule["enum"][0]["exclusiveMinimum"], true);
        assert_eq!(rule["enum"][0]["minimum"], 0);

        // A real schema nested below is still converted.
        let depth = &schema["properties"]["nested"]["properties"]["depth"];
        assert_eq!(depth["exclusiveMinimum"], 1);
        assert!(depth.get("minimum").is_none());
    }

    /// A 3.1 document already carries the numeric form, which must be left as it
    /// is: a number there is the bound, not a flag.
    #[test]
    fn numeric_exclusive_bounds_are_untouched() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /prices:
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                amount:
                  type: number
                  exclusiveMinimum: 5
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).expect("parse");
        let schema = spec.operations[0].request_body.as_ref().unwrap().content["application/json"]
            .schema
            .as_ref()
            .expect("schema");
        let schema = spec.self_contained(schema);
        let schema = &schema;
        assert_eq!(schema["properties"]["amount"]["exclusiveMinimum"], 5);
    }

    /// A schema is self-contained: every reference points at a definition it
    /// carries, so nothing has to be resolved against the document it came from.
    #[test]
    fn schema_is_self_contained() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  schemas:
    UserId:
      type: integer
      format: int64
paths:
  /users/{id}:
    get:
      parameters:
        - name: id
          in: path
          required: true
          schema:
            $ref: "#/components/schemas/UserId"
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        let schema = spec.operations[0].parameters[0].schema.as_ref().unwrap();
        let schema = spec.self_contained(schema);
        let schema = &schema;
        let text = serde_json::to_string(schema).expect("serialize");
        assert!(
            !text.contains("#/components/"),
            "no reference may escape the schema: {text}"
        );
        let target = deref_local(schema, schema);
        assert_eq!(target.get("type").unwrap(), "integer");
        assert_eq!(target.get("format").unwrap(), "int64");
    }

    /// Every operation is extracted once, with its parameters attributed to the
    /// right location. Drift here means routes go missing or a value stops
    /// being validated, which is what the corpus run checks at scale.
    #[test]
    fn extraction_is_exact_across_methods_and_levels() {
        let yaml = r##"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /orders/{id}:
    parameters:
      - name: id
        in: path
        required: true
        schema:
          type: string
      - name: X-Trace
        in: header
        schema:
          type: string
    get:
      parameters:
        - name: expand
          in: query
          schema:
            type: string
      x-barbacane-dispatch:
        name: mock
    delete:
      x-barbacane-dispatch:
        name: mock
  /orders:
    post:
      parameters:
        - name: session
          in: cookie
          schema:
            type: string
      x-barbacane-dispatch:
        name: mock
"##;
        let spec = parse_spec(yaml).unwrap();
        assert_eq!(spec.operations.len(), 3, "one entry per path and method");

        let by = |path: &str, method: &str| {
            spec.operations
                .iter()
                .find(|o| o.path == path && o.method == method)
                .unwrap_or_else(|| panic!("{method} {path} missing"))
        };

        // Path-item parameters reach every operation under that path.
        let get = by("/orders/{id}", "GET");
        let loc = |o: &Operation, l: &str| o.parameters.iter().filter(|p| p.location == l).count();
        assert_eq!(loc(get, "path"), 1);
        assert_eq!(loc(get, "header"), 1);
        assert_eq!(loc(get, "query"), 1);

        // Including one that declares none of its own.
        let del = by("/orders/{id}", "DELETE");
        assert_eq!(del.parameters.len(), 2);

        // A cookie parameter is kept with its location intact, which the
        // header allowlist depends on.
        let post = by("/orders", "POST");
        assert_eq!(loc(post, "cookie"), 1);
    }
}

/// A Reference Object stands for the object it names: the policy that object
/// declares is enforced as if it were written inline.
#[cfg(test)]
mod reference_objects {
    use super::*;
    use serde_json::json;

    /// Whether the request-body schema of the operation at `path` accepts `body`.
    fn body_accepts(spec: &ApiSpec, path: &str, body: Value) -> bool {
        let op = spec
            .operations
            .iter()
            .find(|op| op.path == path)
            .unwrap_or_else(|| panic!("an operation at {path}"));
        let request_body = op.request_body.as_ref().expect("a request body");
        let (_, content) = request_body.content.iter().next().expect("a media type");
        let schema = spec.self_contained(content.schema.as_ref().expect("a schema"));
        jsonschema::options()
            .build(&schema)
            .expect("the schema compiles")
            .is_valid(&body)
    }

    fn openapi_with_status_beside_ref(version: &str) -> String {
        format!(
            r##"
openapi: "{version}"
info: {{ title: Test, version: "1.0.0" }}
components:
  schemas:
    Status: {{ type: string }}
paths:
  /orders:
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                status:
                  $ref: "#/components/schemas/Status"
                  enum: [open, closed]
      x-barbacane-dispatch: {{ name: mock }}
      responses:
        "200": {{ description: ok }}
"##
        )
    }

    #[test]
    fn a_keyword_beside_a_ref_applies_in_openapi_31() {
        for version in ["3.1.0", "3.2.0"] {
            let spec = parse_spec(&openapi_with_status_beside_ref(version)).expect("parses");
            assert!(body_accepts(&spec, "/orders", json!({ "status": "open" })));
            assert!(
                !body_accepts(&spec, "/orders", json!({ "status": "deleted" })),
                "{version}: the enum beside the $ref is enforced"
            );
            assert!(!body_accepts(&spec, "/orders", json!({ "status": 1 })));
        }
    }

    /// OpenAPI 3.0 says a Reference Object's other properties are ignored.
    #[test]
    fn a_keyword_beside_a_ref_is_ignored_in_openapi_30() {
        let spec = parse_spec(&openapi_with_status_beside_ref("3.0.3")).expect("parses");
        assert!(body_accepts(
            &spec,
            "/orders",
            json!({ "status": "deleted" })
        ));
        assert!(!body_accepts(&spec, "/orders", json!({ "status": 1 })));
    }

    #[test]
    fn instance_data_holding_a_ref_key_is_not_resolved() {
        let yaml = r##"
openapi: "3.1.0"
info: { title: Test, version: "1.0.0" }
paths:
  /pointers:
    post:
      requestBody:
        content:
          application/json:
            schema:
              const: { $ref: "#/components/schemas/Missing" }
              default: { $ref: "#/nowhere" }
              examples: [{ $ref: "#/nowhere" }]
      x-barbacane-dispatch: { name: mock }
      responses:
        "200": { description: ok }
"##;
        let spec = parse_spec(yaml).expect("instance data is not a schema");
        assert!(body_accepts(
            &spec,
            "/pointers",
            json!({ "$ref": "#/components/schemas/Missing" })
        ));
        assert!(!body_accepts(
            &spec,
            "/pointers",
            json!({ "$ref": "#/$defs/Missing" })
        ));
    }

    #[test]
    fn a_ref_inside_instance_data_is_not_a_reference() {
        let schema = json!({
            "type": "object",
            "example": { "$ref": "#/components/examples/sample" },
            "examples": [{ "$ref": "#/nowhere" }],
            "properties": {
                "example": { "$ref": "#/$defs/A" },
                "items": { "type": "array", "items": { "$ref": "#/$defs/B" } }
            },
            "$defs": { "examples": { "$ref": "#/$defs/C" } }
        });
        let mut found = Vec::new();
        for_each_schema_ref(&schema, &mut |r| found.push(r.to_string()));
        found.sort();
        assert_eq!(found, ["#/$defs/A", "#/$defs/B", "#/$defs/C"]);
    }

    #[test]
    fn a_property_named_like_a_keyword_is_still_a_schema() {
        let yaml = r##"
openapi: "3.1.0"
info: { title: Test, version: "1.0.0" }
components:
  schemas:
    Choice: { type: string, maxLength: 3 }
paths:
  /forms:
    post:
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                enum: { $ref: "#/components/schemas/Choice" }
                default: { $ref: "#/components/schemas/Choice" }
      x-barbacane-dispatch: { name: mock }
      responses:
        "200": { description: ok }
"##;
        let spec = parse_spec(yaml).expect("parses");
        assert!(body_accepts(
            &spec,
            "/forms",
            json!({ "enum": "a", "default": "b" })
        ));
        assert!(!body_accepts(&spec, "/forms", json!({ "enum": "toolong" })));
        assert!(!body_accepts(
            &spec,
            "/forms",
            json!({ "default": "toolong" })
        ));
    }

    #[test]
    fn a_request_body_ref_is_resolved() {
        let yaml = r##"
openapi: "3.1.0"
info: { title: Test, version: "1.0.0" }
components:
  requestBodies:
    CreateUser:
      $ref: "#/components/requestBodies/CreateUserBody"
    CreateUserBody:
      required: true
      content:
        application/json:
          schema:
            type: object
            required: [name]
            properties: { name: { type: string } }
paths:
  /users:
    post:
      requestBody:
        $ref: "#/components/requestBodies/CreateUser"
      x-barbacane-dispatch: { name: mock }
      responses:
        "200": { description: ok }
"##;
        let spec = parse_spec(yaml).expect("parses");
        let body = spec.operations[0]
            .request_body
            .as_ref()
            .expect("a request body");
        assert!(body.required);
        assert!(body_accepts(&spec, "/users", json!({ "name": "ada" })));
        assert!(!body_accepts(&spec, "/users", json!({})));
    }

    #[test]
    fn a_request_body_ref_that_does_not_resolve_is_an_error() {
        let yaml = r##"
openapi: "3.1.0"
info: { title: Test, version: "1.0.0" }
paths:
  /users:
    post:
      requestBody:
        $ref: "#/components/requestBodies/Missing"
      x-barbacane-dispatch: { name: mock }
      responses:
        "200": { description: ok }
"##;
        assert!(matches!(
            parse_spec(yaml),
            Err(ParseError::UnresolvedRef(_))
        ));
    }

    const ASYNCAPI_COMPONENTS: &str = r##"
components:
  channels:
    signups:
      address: user/signedup
      messages:
        UserSignedUp:
          $ref: "#/components/messages/UserSignedUp"
  messages:
    UserSignedUp:
      contentType: application/json
      payload:
        type: object
        required: [userId]
        properties: { userId: { type: string } }
"##;

    fn asyncapi(channels_and_operations: &str) -> ApiSpec {
        let yaml = format!(
            "asyncapi: \"3.0.0\"\ninfo: {{ title: Test, version: \"1.0.0\" }}\n{ASYNCAPI_COMPONENTS}{channels_and_operations}"
        );
        parse_spec(&yaml).expect("parses")
    }

    #[test]
    fn a_channel_message_ref_is_resolved() {
        let spec = asyncapi(
            r##"
channels:
  signups:
    address: user/signedup
    messages:
      UserSignedUp:
        $ref: "#/components/messages/UserSignedUp"
operations:
  publishSignup:
    action: send
    channel: { $ref: "#/channels/signups" }
"##,
        );
        assert!(body_accepts(
            &spec,
            "user/signedup",
            json!({ "userId": "u1" })
        ));
        assert!(!body_accepts(&spec, "user/signedup", json!({})));
    }

    #[test]
    fn a_channel_ref_is_resolved() {
        let spec = asyncapi(
            r##"
channels:
  signups:
    $ref: "#/components/channels/signups"
operations:
  publishSignup:
    action: send
    channel: { $ref: "#/channels/signups" }
"##,
        );
        assert!(!body_accepts(&spec, "user/signedup", json!({})));
    }

    #[test]
    fn an_operation_message_ref_is_resolved_through_the_channel() {
        let spec = asyncapi(
            r##"
channels:
  signups:
    address: user/signedup
    messages:
      UserSignedUp:
        $ref: "#/components/messages/UserSignedUp"
operations:
  publishSignup:
    action: send
    channel: { $ref: "#/channels/signups" }
    messages:
      - $ref: "#/channels/signups/messages/UserSignedUp"
"##,
        );
        assert!(!body_accepts(&spec, "user/signedup", json!({})));
    }

    #[test]
    fn an_operation_message_ref_that_does_not_resolve_is_an_error() {
        let yaml = format!(
            "asyncapi: \"3.0.0\"\ninfo: {{ title: Test, version: \"1.0.0\" }}\n{ASYNCAPI_COMPONENTS}{}",
            r##"
channels:
  signups:
    address: user/signedup
operations:
  publishSignup:
    action: send
    channel: { $ref: "#/channels/signups" }
    messages:
      - $ref: "#/channels/signups/messages/Missing"
"##
        );
        assert!(matches!(
            parse_spec(&yaml),
            Err(ParseError::UnresolvedRef(_))
        ));
    }

    #[test]
    fn a_channel_parameter_ref_and_its_enum_are_enforced() {
        let yaml = format!(
            "asyncapi: \"3.0.0\"\ninfo: {{ title: Test, version: \"1.0.0\" }}\n{ASYNCAPI_COMPONENTS}{}",
            r##"  parameters:
    region:
      enum: [eu, us]
channels:
  regional:
    address: "events/{region}"
    parameters:
      region:
        $ref: "#/components/parameters/region"
operations:
  publishRegional:
    action: send
    channel: { $ref: "#/channels/regional" }
"##
        );
        let spec = parse_spec(&yaml).expect("parses");
        let param = &spec.operations[0].parameters[0];
        assert_eq!(param.name, "region");
        let schema = jsonschema::options()
            .build(param.schema.as_ref().expect("a schema from the enum"))
            .expect("compiles");
        assert!(schema.is_valid(&json!("eu")));
        assert!(!schema.is_valid(&json!("mars")));
    }
}
