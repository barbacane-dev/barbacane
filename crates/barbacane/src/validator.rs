//! Request validation for Barbacane gateway.
//!
//! Validates incoming requests against OpenAPI parameter and body schemas.
//! Used by the data plane to reject non-conforming requests before dispatch.

use std::collections::HashMap;

use serde_json::Value;

use crate::coercion;
use crate::params::{ParamReader, ReadError};
use thiserror::Error;

use barbacane_compiler::{Parameter, RequestBody};

/// Validation errors returned when a request doesn't conform to the spec.
#[derive(Debug, Error)]
pub enum ValidationError2 {
    #[error("missing required parameter '{name}' in {location}")]
    MissingRequiredParameter { name: String, location: String },

    #[error("invalid parameter '{name}' in {location}: {reason}")]
    InvalidParameter {
        name: String,
        location: String,
        reason: String,
    },

    #[error("missing required request body")]
    MissingRequiredBody,

    #[error("unsupported content-type: {0}")]
    UnsupportedContentType(String),

    #[error("invalid request body: {0}")]
    InvalidBody(String),

    #[error("request body too large: {size} bytes exceeds limit of {limit} bytes")]
    BodyTooLarge { size: usize, limit: usize },

    #[error("too many headers: {count} exceeds limit of {limit}")]
    TooManyHeaders { count: usize, limit: usize },

    #[error("URI too long: {length} characters exceeds limit of {limit}")]
    UriTooLong { length: usize, limit: usize },

    #[error("header '{name}' too large: {size} bytes exceeds limit of {limit} bytes")]
    HeaderTooLarge {
        name: String,
        size: usize,
        limit: usize,
    },
}

/// RFC 9457 problem details for validation errors.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub error_type: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// Extended fields for dev mode
    #[serde(flatten)]
    pub extensions: HashMap<String, Value>,
}

impl ProblemDetails {
    pub fn validation_error(errors: &[ValidationError2], dev_mode: bool) -> Self {
        let mut extensions = HashMap::new();

        if dev_mode && !errors.is_empty() {
            let error_details: Vec<Value> = errors
                .iter()
                .map(|e| {
                    let mut detail = serde_json::Map::new();
                    match e {
                        ValidationError2::MissingRequiredParameter { name, location } => {
                            detail.insert("field".into(), Value::String(name.clone()));
                            detail.insert("location".into(), Value::String(location.clone()));
                            detail.insert(
                                "reason".into(),
                                Value::String("missing required parameter".into()),
                            );
                        }
                        ValidationError2::InvalidParameter {
                            name,
                            location,
                            reason,
                        } => {
                            detail.insert("field".into(), Value::String(name.clone()));
                            detail.insert("location".into(), Value::String(location.clone()));
                            detail.insert("reason".into(), Value::String(reason.clone()));
                        }
                        ValidationError2::MissingRequiredBody => {
                            detail.insert("field".into(), Value::String("body".into()));
                            detail.insert(
                                "reason".into(),
                                Value::String("missing required request body".into()),
                            );
                        }
                        ValidationError2::UnsupportedContentType(ct) => {
                            detail.insert("field".into(), Value::String("content-type".into()));
                            detail.insert(
                                "reason".into(),
                                Value::String(format!("unsupported: {}", ct)),
                            );
                        }
                        ValidationError2::InvalidBody(reason) => {
                            detail.insert("field".into(), Value::String("body".into()));
                            detail.insert("reason".into(), Value::String(reason.clone()));
                        }
                        ValidationError2::BodyTooLarge { size, limit } => {
                            detail.insert("field".into(), Value::String("body".into()));
                            detail.insert(
                                "reason".into(),
                                Value::String(format!(
                                    "body too large: {} bytes exceeds {} byte limit",
                                    size, limit
                                )),
                            );
                        }
                        ValidationError2::TooManyHeaders { count, limit } => {
                            detail.insert("field".into(), Value::String("headers".into()));
                            detail.insert(
                                "reason".into(),
                                Value::String(format!(
                                    "too many headers: {} exceeds {} limit",
                                    count, limit
                                )),
                            );
                        }
                        ValidationError2::UriTooLong { length, limit } => {
                            detail.insert("field".into(), Value::String("uri".into()));
                            detail.insert(
                                "reason".into(),
                                Value::String(format!(
                                    "URI too long: {} chars exceeds {} char limit",
                                    length, limit
                                )),
                            );
                        }
                        ValidationError2::HeaderTooLarge { name, size, limit } => {
                            detail
                                .insert("field".into(), Value::String(format!("header:{}", name)));
                            detail.insert(
                                "reason".into(),
                                Value::String(format!(
                                    "header too large: {} bytes exceeds {} byte limit",
                                    size, limit
                                )),
                            );
                        }
                    }
                    Value::Object(detail)
                })
                .collect();
            extensions.insert("errors".into(), Value::Array(error_details));
        }

        let detail = if errors.len() == 1 {
            Some(errors[0].to_string())
        } else {
            Some(format!("{} validation errors", errors.len()))
        };

        // A target past the URI limit and a body of a media type the operation
        // does not declare have their own statuses (RFC 9110 15.5.15, 15.5.16).
        let (error_type, title, status) = match errors {
            [ValidationError2::UriTooLong { .. }] => {
                ("urn:barbacane:error:uri-too-long", "URI Too Long", 414)
            }
            [ValidationError2::UnsupportedContentType(_)] => (
                "urn:barbacane:error:unsupported-media-type",
                "Unsupported Media Type",
                415,
            ),
            _ => (
                "urn:barbacane:error:validation-failed",
                "Request validation failed",
                400,
            ),
        };

        ProblemDetails {
            error_type: error_type.into(),
            title: title.into(),
            status,
            detail,
            instance: None,
            extensions,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            r#"{"type":"urn:barbacane:error:internal-error","title":"Serialization error","status":500}"#.into()
        })
    }
}

/// Request limits configuration.
#[derive(Debug, Clone)]
pub struct RequestLimits {
    /// Maximum request body size in bytes (default: 1MB).
    pub max_body_size: usize,
    /// Maximum number of headers (default: 100).
    pub max_headers: usize,
    /// Maximum header size in bytes (default: 8KB).
    pub max_header_size: usize,
    /// Maximum URI length in characters (default: 8KB).
    pub max_uri_length: usize,
    /// Longest a request body may take to arrive in full (default: 60 s).
    /// A body still incomplete at the deadline is answered 408.
    pub body_read_timeout: std::time::Duration,
}

impl Default for RequestLimits {
    fn default() -> Self {
        Self {
            max_body_size: 1024 * 1024, // 1 MB
            max_headers: 100,
            max_header_size: 8 * 1024, // 8 KB
            max_uri_length: 8 * 1024,  // 8 KB
            body_read_timeout: std::time::Duration::from_secs(60),
        }
    }
}

impl RequestLimits {
    /// Validate URI length.
    pub fn validate_uri(&self, uri: &str) -> Result<(), ValidationError2> {
        if uri.len() > self.max_uri_length {
            return Err(ValidationError2::UriTooLong {
                length: uri.len(),
                limit: self.max_uri_length,
            });
        }
        Ok(())
    }

    /// Validate the raw header count: every header line, so repeated names
    /// count once each.
    pub fn validate_header_count(&self, count: usize) -> Result<(), ValidationError2> {
        if count > self.max_headers {
            return Err(ValidationError2::TooManyHeaders {
                count,
                limit: self.max_headers,
            });
        }
        Ok(())
    }

    /// Validate a single header line's size (name bytes + value bytes). Applied
    /// per raw header so a duplicate name's value isn't skipped.
    pub fn validate_header_size(&self, name: &str, size: usize) -> Result<(), ValidationError2> {
        if size > self.max_header_size {
            return Err(ValidationError2::HeaderTooLarge {
                name: name.to_string(),
                size,
                limit: self.max_header_size,
            });
        }
        Ok(())
    }

    /// Validate body size.
    pub fn validate_body_size(&self, body_len: usize) -> Result<(), ValidationError2> {
        if body_len > self.max_body_size {
            return Err(ValidationError2::BodyTooLarge {
                size: body_len,
                limit: self.max_body_size,
            });
        }
        Ok(())
    }
}

/// Compile a schema that points into the artifact's shared definition pool.
///
/// The compiler holds each definition once for the whole artifact, so a schema
/// arrives carrying `#/$defs/...` pointers and no definitions of its own. The
/// pool is attached for this compilation only, so the pointers resolve. Formats
/// are validated.
fn compile_schema_with_defs(
    schema: &Value,
    defs: Option<&Value>,
    location: &str,
) -> Result<jsonschema::Validator, String> {
    barbacane_compiler::request_validator(schema, defs)
        .map_err(|e| format!("{location} schema cannot be enforced: {e}"))
}

/// Compiled validator for an operation.
pub struct OperationValidator {
    /// Path parameters with their compiled schemas.
    path_params: Vec<CompiledParam>,
    /// Query parameters with their compiled schemas.
    query_params: Vec<CompiledParam>,
    /// Header parameters with their compiled schemas.
    header_params: Vec<CompiledParam>,
    /// Cookie parameters with their compiled schemas.
    cookie_params: Vec<CompiledParam>,
    /// OpenAPI 3.2: querystring parameter (entire query string as single value).
    querystring_param: Option<CompiledParam>,
    /// Request body configuration.
    request_body: Option<CompiledRequestBody>,
}

struct CompiledParam {
    name: String,
    required: bool,
    schema: Option<jsonschema::Validator>,
    /// How the parameter's value is read from the request.
    reader: ParamReader,
}

struct CompiledRequestBody {
    required: bool,
    /// Content type -> compiled schema
    content: HashMap<String, Option<CompiledBodySchema>>,
}

struct CompiledBodySchema {
    validator: jsonschema::Validator,
    /// How each form field becomes the value its property's schema checks.
    fields: HashMap<String, coercion::Coercion>,
}

/// Refuse a pair whose key is a bracketed spelling of a declared parameter's
/// key (`role[]=admin` beside `role`): the raw query or `Cookie` header reaches
/// the dispatcher as sent, and a parser that merges brackets (qs, PHP, Rack)
/// would read into the parameter a value this check never saw.
fn refuse_bracketed_aliases(
    params: &[CompiledParam],
    pairs: &[(String, String)],
    location: &str,
) -> Vec<ValidationError2> {
    let mut errors = Vec::new();
    for (key, _) in pairs {
        if params.iter().any(|param| &param.name == key) {
            continue;
        }
        if let Some(param) = params
            .iter()
            .find(|param| param.reader.is_bracketed_alias(&param.name, key))
        {
            errors.push(ValidationError2::InvalidParameter {
                name: param.name.clone(),
                location: location.into(),
                reason: format!(
                    "`{key}` is not allowed: query parsers such as qs, PHP and Rack read it \
                     into this parameter"
                ),
            });
        }
    }
    errors
}

/// Refuse a form field whose name is a property's name followed by `[`
/// (`role[]=admin` beside `role`): the body reaches the dispatcher as sent, and
/// a parser that merges brackets (qs, PHP, Rack) would read into the property
/// a value the schema never saw.
fn refuse_bracketed_fields(
    pairs: &[(String, String)],
    fields: &HashMap<String, coercion::Coercion>,
) -> Result<(), Vec<ValidationError2>> {
    let errors: Vec<ValidationError2> = pairs
        .iter()
        .filter(|(key, _)| !fields.contains_key(key))
        .filter(|(key, _)| {
            key.split_once('[')
                .is_some_and(|(name, _)| fields.contains_key(name))
        })
        .map(|(key, _)| {
            ValidationError2::InvalidBody(format!(
                "form field `{key}` is not allowed: form parsers such as qs, PHP and Rack read \
                 it into a property"
            ))
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// `errors` followed by those of `result`.
fn joined(
    mut errors: Vec<ValidationError2>,
    result: Result<(), Vec<ValidationError2>>,
) -> Result<(), Vec<ValidationError2>> {
    if let Err(more) = result {
        errors.extend(more);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Validate a set of compiled parameters, each read from the request by
/// `read` (`None` when the request does not give it).
fn validate_params(
    params: &[CompiledParam],
    read: impl Fn(&CompiledParam) -> Option<Result<Value, ReadError>>,
    location: &str,
) -> Result<(), Vec<ValidationError2>> {
    let mut errors = Vec::new();

    for param in params {
        let invalid = |reason: String| ValidationError2::InvalidParameter {
            name: param.name.clone(),
            location: location.into(),
            reason,
        };
        match read(param) {
            Some(Ok(value)) => {
                if let Some(schema) = &param.schema {
                    let reasons: Vec<String> =
                        schema.iter_errors(&value).map(|e| e.to_string()).collect();
                    if !reasons.is_empty() {
                        errors.push(invalid(reasons.join("; ")));
                    }
                }
            }
            Some(Err(ReadError::Repeated)) => errors.push(invalid(match location {
                "cookie" => "duplicate cookie is not allowed".into(),
                _ => format!("duplicate {location} parameter is not allowed"),
            })),
            Some(Err(ReadError::Malformed(reason))) => {
                errors.push(invalid(format!("value {reason}")))
            }
            None if param.required => {
                errors.push(ValidationError2::MissingRequiredParameter {
                    name: param.name.clone(),
                    location: location.into(),
                });
            }
            None => {}
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

impl OperationValidator {
    /// Create a new validator from parsed operation metadata.
    pub fn new(
        parameters: &[Parameter],
        request_body: Option<&RequestBody>,
    ) -> Result<Self, String> {
        Self::with_defs(parameters, request_body, None)
    }

    /// Build against the artifact's shared definition pool. A schema that
    /// cannot be compiled is an error, never a check left out.
    pub fn with_defs(
        parameters: &[Parameter],
        request_body: Option<&RequestBody>,
        schema_defs: Option<&Value>,
    ) -> Result<Self, String> {
        let mut path_params = Vec::new();
        let mut query_params = Vec::new();
        let mut header_params = Vec::new();
        let mut cookie_params = Vec::new();
        let mut querystring_param = None;

        for param in parameters {
            let compiled = CompiledParam {
                name: param.name.clone(),
                required: param.required || param.location == "path", // Path params always required
                schema: param
                    .schema
                    .as_ref()
                    .map(|s| {
                        compile_schema_with_defs(
                            s,
                            schema_defs,
                            &format!("parameter '{}'", param.name),
                        )
                    })
                    .transpose()?,
                reader: ParamReader::new(param, schema_defs),
            };

            match param.location.as_str() {
                "path" => path_params.push(compiled),
                "query" => query_params.push(compiled),
                "header" => header_params.push(compiled),
                "cookie" => cookie_params.push(compiled),
                "querystring" => querystring_param = Some(compiled),
                other => return Err(format!("parameter '{}' is in '{other}'", param.name)),
            }
        }

        let compiled_body = match request_body {
            Some(rb) => {
                let mut content = HashMap::new();
                for (media_type, content_schema) in &rb.content {
                    let schema = content_schema
                        .schema
                        .as_ref()
                        .map(|s| {
                            Ok::<_, String>(CompiledBodySchema {
                                validator: compile_schema_with_defs(
                                    s,
                                    schema_defs,
                                    &format!("request body ({media_type})"),
                                )?,
                                fields: coercion::form_fields(s, schema_defs),
                            })
                        })
                        .transpose()?;
                    content.entry(base_media_type(media_type)).or_insert(schema);
                }
                Some(CompiledRequestBody {
                    required: rb.required,
                    content,
                })
            }
            None => None,
        };

        Ok(Self {
            path_params,
            query_params,
            header_params,
            cookie_params,
            querystring_param,
            request_body: compiled_body,
        })
    }

    /// Validate path parameters extracted by the router.
    pub fn validate_path_params(
        &self,
        params: &[(String, String)],
    ) -> Result<(), Vec<ValidationError2>> {
        let param_map: HashMap<_, _> = params.iter().cloned().collect();
        validate_params(
            &self.path_params,
            |p| {
                param_map
                    .get(&p.name)
                    .map(|value| p.reader.from_text(&p.name, value))
            },
            "path",
        )
    }

    /// Validate query parameters.
    pub fn validate_query_params(
        &self,
        query_string: Option<&str>,
    ) -> Result<(), Vec<ValidationError2>> {
        // The raw query string reaches the dispatcher as sent, so a declared
        // parameter given twice where its style takes it once is refused: the
        // upstream could read the value this check did not.
        let pairs: Vec<(String, String)> = query_string
            .unwrap_or("")
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (percent_decode(key), percent_decode(value))
            })
            .collect();

        let aliases = refuse_bracketed_aliases(&self.query_params, &pairs, "query");
        joined(
            aliases,
            validate_params(
                &self.query_params,
                |p| p.reader.from_pairs(&p.name, &pairs),
                "query",
            ),
        )
    }

    /// OpenAPI 3.2: validate the entire query string as a single value.
    pub fn validate_querystring(
        &self,
        query_string: Option<&str>,
    ) -> Result<(), Vec<ValidationError2>> {
        let Some(param) = &self.querystring_param else {
            return Ok(());
        };

        let qs = query_string.unwrap_or("");

        if qs.is_empty() && param.required {
            return Err(vec![ValidationError2::MissingRequiredParameter {
                name: param.name.clone(),
                location: "querystring".into(),
            }]);
        }

        if !qs.is_empty() {
            if let Some(schema) = &param.schema {
                let invalid = |reason: String| {
                    vec![ValidationError2::InvalidParameter {
                        name: param.name.clone(),
                        location: "querystring".into(),
                        reason,
                    }]
                };
                let value = match param.reader.from_query_string(qs) {
                    Ok(value) => value,
                    Err(ReadError::Malformed(reason)) => {
                        return Err(invalid(format!("value {reason}")))
                    }
                    Err(ReadError::Repeated) => {
                        return Err(invalid("duplicate querystring is not allowed".into()))
                    }
                };
                let reasons: Vec<String> =
                    schema.iter_errors(&value).map(|e| e.to_string()).collect();
                if !reasons.is_empty() {
                    return Err(invalid(reasons.join("; ")));
                }
            }
        }

        Ok(())
    }

    /// Validate request headers (case-insensitive matching).
    pub fn validate_headers(
        &self,
        headers: &HashMap<String, String>,
    ) -> Result<(), Vec<ValidationError2>> {
        let headers_lower: HashMap<String, String> = headers
            .iter()
            .map(|(k, v)| (k.to_lowercase(), v.clone()))
            .collect();

        validate_params(
            &self.header_params,
            |p| {
                headers_lower
                    .get(&p.name.to_lowercase())
                    .map(|value| p.reader.from_text(&p.name, value))
            },
            "header",
        )
    }

    /// Validate cookie parameters, read from the `Cookie` header. A declared
    /// cookie sent twice is refused, as a repeated query parameter is.
    pub fn validate_cookies(
        &self,
        headers: &HashMap<String, String>,
    ) -> Result<(), Vec<ValidationError2>> {
        if self.cookie_params.is_empty() {
            return Ok(());
        }
        let pairs: Vec<(String, String)> = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("cookie"))
            .flat_map(|(_, value)| coercion::cookie_pairs(value))
            .collect();

        let aliases = refuse_bracketed_aliases(&self.cookie_params, &pairs, "cookie");
        joined(
            aliases,
            validate_params(
                &self.cookie_params,
                |p| p.reader.from_pairs(&p.name, &pairs),
                "cookie",
            ),
        )
    }

    /// Validate request body.
    pub fn validate_body(
        &self,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<(), Vec<ValidationError2>> {
        let Some(body_spec) = &self.request_body else {
            // No body spec, nothing to validate
            return Ok(());
        };

        // Check if body is required but missing
        if body_spec.required && body.is_empty() {
            return Err(vec![ValidationError2::MissingRequiredBody]);
        }

        // If body is empty and not required, skip validation
        if body.is_empty() {
            return Ok(());
        }

        // Check content type
        let ct = content_type.unwrap_or("application/octet-stream");
        let base_ct = base_media_type(ct);
        let base_ct = base_ct.as_str();

        // The most specific key wins: the exact type, its range, then `*/*`.
        let range = base_ct.split_once('/').map(|(kind, _)| format!("{kind}/*"));
        let Some(schema) = body_spec
            .content
            .get(base_ct)
            .or_else(|| range.as_ref().and_then(|r| body_spec.content.get(r)))
            .or_else(|| body_spec.content.get("*/*"))
        else {
            return Err(vec![ValidationError2::UnsupportedContentType(
                base_ct.to_string(),
            )]);
        };

        // JSON bodies are checked as they are, form bodies as the object their
        // fields make. A schema on another content type is not applied; the
        // compiler warns of it.
        let Some(schema) = schema else {
            return Ok(());
        };
        let value: Value = if base_ct.contains("json") {
            match parse_json(body) {
                Ok(v) => v,
                Err(e) => {
                    return Err(vec![ValidationError2::InvalidBody(format!(
                        "invalid JSON: {}",
                        e
                    ))]);
                }
            }
        } else if base_ct.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
            let pairs = coercion::urlencoded_pairs(body);
            refuse_bracketed_fields(&pairs, &schema.fields)?;
            coercion::form_object(pairs, &schema.fields)
        } else if base_ct.eq_ignore_ascii_case("multipart/form-data") {
            match coercion::multipart_pairs(ct, body) {
                Ok(pairs) => {
                    refuse_bracketed_fields(&pairs, &schema.fields)?;
                    coercion::form_object(pairs, &schema.fields)
                }
                Err(e) => {
                    return Err(vec![ValidationError2::InvalidBody(format!(
                        "invalid multipart body: {e}"
                    ))]);
                }
            }
        } else {
            return Ok(());
        };

        let validation_errors: Vec<_> = schema.validator.iter_errors(&value).collect();
        if !validation_errors.is_empty() {
            let reasons: Vec<String> = validation_errors.iter().map(|e| e.to_string()).collect();
            return Err(vec![ValidationError2::InvalidBody(reasons.join("; "))]);
        }

        Ok(())
    }

    /// Validate entire request (fail-fast: stops at first error category).
    pub fn validate_request(
        &self,
        path_params: &[(String, String)],
        query_string: Option<&str>,
        headers: &HashMap<String, String>,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<(), Vec<ValidationError2>> {
        // Validate in order: path -> query -> querystring -> headers -> body
        self.validate_path_params(path_params)?;
        self.validate_query_params(query_string)?;
        self.validate_querystring(query_string)?;
        self.validate_headers(headers)?;
        self.validate_cookies(headers)?;
        self.validate_body(content_type, body)?;
        Ok(())
    }
}

/// A JSON document, refused when an object names a member twice (after its
/// escapes are decoded). RFC 8259 leaves the meaning of such an object to the
/// parser, and parsers disagree: serde_json and Go's encoding/json keep the
/// last member, buger/jsonparser and valyala/fastjson the first, so the schema
/// would check another value than some upstreams read.
fn parse_json(body: &[u8]) -> Result<Value, serde_json::Error> {
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    let UniqueMembers(value) = serde::Deserialize::deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(value)
}

/// A JSON value whose objects name each member once.
struct UniqueMembers(Value);

impl<'de> serde::Deserialize<'de> for UniqueMembers {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer
            .deserialize_any(UniqueMembersVisitor)
            .map(UniqueMembers)
    }
}

struct UniqueMembersVisitor;

impl<'de> serde::de::Visitor<'de> for UniqueMembersVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(UniqueMembers(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut members = serde_json::Map::new();
        while let Some(name) = map.next_key::<String>()? {
            if members.contains_key(&name) {
                return Err(serde::de::Error::custom(format_args!(
                    "member {name:?} appears twice"
                )));
            }
            let UniqueMembers(value) = map.next_value()?;
            members.insert(name, value);
        }
        Ok(Value::Object(members))
    }
}

/// The lower-case media type of a content type or a `content` key, without
/// its parameters: `Application/JSON; charset=utf-8` is `application/json`.
fn base_media_type(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim()
        .to_ascii_lowercase()
}

/// Whether `path`, once percent-decoded, holds a `.` or `..` segment between
/// `/` or `\` separators. A URL parser resolves such a segment against the ones
/// before it, so a path that holds one can name another path than the one it
/// was routed by.
pub fn has_dot_segment(path: &str) -> bool {
    percent_decode(path).split(['/', '\\']).any(|segment| {
        // Before any `;` path parameters, which a servlet container strips
        // before it resolves the path (`..;` is `..` to Tomcat and Jetty).
        let name = segment.split(';').next().unwrap_or(segment);
        name == "." || name == ".."
    })
}

/// Percent-decoding of a query component: `%XX` escapes, and `+` as a space
/// (`application/x-www-form-urlencoded`).
///
/// Decodes into a byte buffer and interprets the result as UTF-8, so multi-byte
/// sequences like `%C3%A9` decode to `é`.
pub fn percent_decode(input: &str) -> String {
    decode(input, true)
}

/// Percent-decoding of a path segment: `%XX` escapes only, so `+` stays `+`
/// (RFC 3986).
pub fn percent_decode_path(input: &str) -> String {
    decode(input, false)
}

/// The form of a request path the gateway routes, and hands to plugins and the
/// upstream: no empty segment, no trailing `/`, and each escape of a character
/// a segment may hold unescaped (RFC 3986 `pchar`), `;` excepted, decoded.
/// Other escapes stay, in upper-case hex: `%2F` stays inside its segment, and
/// `%3B` stays distinct from a `;` parameter. A raw byte a segment may not hold
/// unescaped is escaped, `;` excepted: a raw `\`, which a URL parser reads as
/// `/`, is `%5C` like its escape, and a `%` that starts no escape is `%25`, so
/// decoding the escapes after it cannot assemble a new one (`%2%65` is
/// `%252e`, not `%2e`). The form is idempotent.
pub fn canonical_path(path: &str) -> String {
    let mut out = Vec::with_capacity(path.len() + 1);
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        out.push(b'/');
        let bytes = segment.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let escape = (bytes[i] == b'%')
                .then(|| Some((hex_val(*bytes.get(i + 1)?)?, hex_val(*bytes.get(i + 2)?)?)))
                .flatten();
            match escape {
                Some((high, low)) => {
                    let byte = (high << 4) | low;
                    if stands_for_itself(byte) {
                        out.push(byte);
                    } else {
                        out.extend_from_slice(&[b'%', HEX[high as usize], HEX[low as usize]]);
                    }
                    i += 3;
                }
                None => {
                    let byte = bytes[i];
                    if stands_for_itself(byte) || byte == b';' {
                        out.push(byte);
                    } else {
                        out.extend_from_slice(&[
                            b'%',
                            HEX[usize::from(byte >> 4)],
                            HEX[usize::from(byte & 0x0f)],
                        ]);
                    }
                    i += 1;
                }
            }
        }
    }
    if out.is_empty() {
        out.push(b'/');
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A literal segment of a path template in [`canonical_path`]'s form: each
/// byte a segment may not hold unescaped is escaped.
pub fn canonical_literal(literal: &str) -> String {
    let mut out = String::with_capacity(literal.len());
    for byte in literal.bytes() {
        if stands_for_itself(byte) || byte == b';' {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

/// Whether `byte` may stand unescaped in a path segment (RFC 3986 `pchar`:
/// unreserved characters, sub-delimiters, `:` and `@`), `;` excepted.
fn stands_for_itself(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b'='
                | b':'
                | b'@'
        )
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn decode(input: &str, plus_is_space: bool) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h << 4) | l);
                    i += 3;
                }
                _ => {
                    out.push(b'%');
                    i += 1;
                }
            },
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a single ASCII hex digit into its 0..=15 value.
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_has_one_canonical_form() {
        for (path, canonical) in [
            ("/orders/export", "/orders/export"),
            ("/orders/%65xport", "/orders/export"),
            ("/%61dmin/users", "/admin/users"),
            ("//admin//users/", "/admin/users"),
            ("/", "/"),
            ("", "/"),
            ("//", "/"),
            ("/v1/x%3acancel", "/v1/x:cancel"),
            ("/a%7Eb%2Dc", "/a~b-c"),
            ("/a%2fb", "/a%2Fb"),
            ("/a%3bx=1", "/a%3Bx=1"),
            ("/a;x=1", "/a;x=1"),
            ("/a%20b", "/a%20b"),
            ("/caf%c3%a9", "/caf%C3%A9"),
            ("/a%25b", "/a%25b"),
            ("/a%zzb", "/a%25zzb"),
            ("/a%4", "/a%254"),
            ("/a%", "/a%25"),
            // A `%` that starts no escape stays data: the escapes after it
            // never join it into a new one.
            ("/orders/%6%35xport", "/orders/%2565xport"),
            ("/orders/%%36%35xport", "/orders/%2565xport"),
            ("/public/%2%65%2%65/admin", "/public/%252e%252e/admin"),
            ("/public/.%2%65/admin", "/public/.%252e/admin"),
            ("/public/%%32%65%%32%65/admin", "/public/%252e%252e/admin"),
            ("/a\\b", "/a%5Cb"),
            ("/a%5cb", "/a%5Cb"),
            ("/caf\u{e9}", "/caf%C3%A9"),
            ("/a\"<>|", "/a%22%3C%3E%7C"),
            ("/a^`{}", "/a%5E%60%7B%7D"),
        ] {
            assert_eq!(canonical_path(path), canonical, "{path}");
        }
    }

    /// Canonicalising twice gives the canonical form, and no path whose raw
    /// spelling holds no dot segment gains one in its canonical form.
    #[test]
    fn the_canonical_form_is_a_fixed_point_and_adds_no_dot_segment() {
        let pieces = [
            "%", "%%", "%2", "%2%65", "%%32%65", "%6%35", "%5", "%c", "%2e", "%2E", "%25", "%2F",
            "%5c", ".", "..", "e", "x", ";", "\\", "a", "/", "//",
        ];
        let mut paths = Vec::new();
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    paths.push(format!("/{a}{b}{c}/x"));
                    paths.push(format!("/p/{a}{b}/{c}"));
                }
            }
        }
        for path in paths {
            let canonical = canonical_path(&path);
            assert_eq!(canonical_path(&canonical), canonical, "{path}");
            if !has_dot_segment(&path) {
                assert!(
                    !has_dot_segment(&canonical),
                    "{path} has no dot segment, its canonical form {canonical} has one"
                );
            }
        }
    }

    #[test]
    fn a_template_literal_takes_the_form_of_a_canonical_path() {
        for (literal, canonical) in [
            ("export", "export"),
            ("a:b", "a:b"),
            ("a;b", "a;b"),
            ("café", "caf%C3%A9"),
            ("a b", "a%20b"),
            ("50%", "50%25"),
        ] {
            assert_eq!(canonical_literal(literal), canonical, "{literal}");
        }
        assert_eq!(
            canonical_path(&format!("/{}", canonical_literal("café"))),
            "/caf%C3%A9"
        );
    }

    #[test]
    fn a_schema_that_cannot_be_compiled_is_an_error() {
        let params = vec![make_param(
            "q",
            "query",
            false,
            Some(serde_json::json!({ "$schema": "https://example.com/my-dialect" })),
        )];
        let error = OperationValidator::new(&params, None)
            .err()
            .expect("an error rather than a parameter left unchecked");
        assert!(error.contains("parameter 'q'"), "{error}");
    }

    fn make_param(name: &str, location: &str, required: bool, schema: Option<Value>) -> Parameter {
        Parameter {
            name: name.to_string(),
            location: location.to_string(),
            required,
            schema,
            ..Default::default()
        }
    }

    #[test]
    fn validate_required_path_param() {
        let params = vec![make_param("id", "path", true, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Missing required param
        let result = validator.validate_path_params(&[]);
        assert!(result.is_err());

        // Present param
        let result = validator.validate_path_params(&[("id".into(), "123".into())]);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_path_param_schema() {
        // Path parameters are always strings. Use a pattern to validate format.
        let schema = serde_json::json!({
            "type": "string",
            "pattern": "^[0-9]+$"
        });
        let params = vec![make_param("id", "path", true, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Valid: numeric string
        let result = validator.validate_path_params(&[("id".into(), "123".into())]);
        assert!(result.is_ok());

        // Invalid: not matching the numeric pattern
        let result = validator.validate_path_params(&[("id".into(), "abc".into())]);
        assert!(result.is_err());
    }

    #[test]
    fn validate_required_query_param() {
        let params = vec![make_param("page", "query", true, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Missing required
        let result = validator.validate_query_params(Some(""));
        assert!(result.is_err());

        // Present
        let result = validator.validate_query_params(Some("page=1"));
        assert!(result.is_ok());
    }

    #[test]
    fn validate_optional_query_param() {
        let params = vec![make_param("limit", "query", false, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Missing optional is OK
        let result = validator.validate_query_params(Some(""));
        assert!(result.is_ok());
    }

    #[test]
    fn duplicate_declared_query_param_is_rejected() {
        // HTTP parameter pollution: a declared param with an enum constraint is
        // sent twice. The validator collapses to last-wins ("user", which passes)
        // while the raw query forwarded to the upstream still carries "admin".
        // Reject the ambiguity rather than validate a value the upstream may not
        // use.
        let schema = serde_json::json!({"type": "string", "enum": ["user"]});
        let params = vec![make_param("role", "query", false, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        let result = validator.validate_query_params(Some("role=admin&role=user"));
        assert!(result.is_err(), "duplicate declared param must be rejected");

        // A single occurrence still validates normally.
        assert!(validator.validate_query_params(Some("role=user")).is_ok());

        // A duplicated *undeclared* param does not trip the guard (only declared
        // params carry constraints the divergence could bypass).
        assert!(validator
            .validate_query_params(Some("other=1&other=2&role=user"))
            .is_ok());
    }

    /// qs (Express), PHP and Rack read `role[]`, `role[0]` and `role[x]` into
    /// `role`, so a bracketed key beside a declared parameter would carry a
    /// value its schema never checked.
    #[test]
    fn a_bracketed_spelling_of_a_declared_query_param_is_rejected() {
        let schema = serde_json::json!({"type": "string", "enum": ["user"]});
        let params = vec![make_param("role", "query", false, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        for query in [
            "role=user&role[]=admin",
            "role=user&role[0]=admin",
            "role=user&role[x]=admin",
            "role[]=admin",
            "role=user&role%5B%5D=admin",
        ] {
            assert!(
                validator.validate_query_params(Some(query)).is_err(),
                "{query}"
            );
        }
        assert!(validator
            .validate_query_params(Some("role=user&other[]=1&roles[]=x"))
            .is_ok());
    }

    #[test]
    fn a_parameter_named_with_brackets_reads_its_own_key() {
        let schema = serde_json::json!({"type": "array", "items": {"type": "integer"}});
        let params = vec![make_param("ids[]", "query", false, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        assert!(validator
            .validate_query_params(Some("ids[]=1&ids[]=2"))
            .is_ok());
    }

    #[test]
    fn a_deep_object_parameter_reads_its_bracketed_keys() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"color": {"type": "string", "enum": ["red"]}},
            "additionalProperties": false
        });
        let params = vec![Parameter {
            style: Some("deepObject".into()),
            explode: Some(true),
            ..make_param("filter", "query", false, Some(schema))
        }];
        let validator = OperationValidator::new(&params, None).unwrap();

        assert!(validator
            .validate_query_params(Some("filter[color]=red"))
            .is_ok());
        assert!(validator
            .validate_query_params(Some("filter[color]=blue"))
            .is_err());
    }

    /// An exploded form object reads each property as a key of its own, so a
    /// bracketed spelling of a property is refused as one of the parameter.
    #[test]
    fn a_bracketed_spelling_of_an_exploded_object_property_is_rejected() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"role": {"type": "string", "enum": ["user"]}}
        });
        let params = vec![make_param("who", "query", false, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        assert!(validator.validate_query_params(Some("role=user")).is_ok());
        assert!(validator
            .validate_query_params(Some("role=user&role[]=admin"))
            .is_err());
    }

    #[test]
    fn a_bracketed_spelling_of_a_declared_cookie_is_rejected() {
        let schema = serde_json::json!({"type": "string", "enum": ["user"]});
        let params = vec![make_param("role", "cookie", false, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();
        let cookie = |v: &str| HashMap::from([("cookie".to_string(), v.to_string())]);

        assert!(validator.validate_cookies(&cookie("role=user")).is_ok());
        assert!(validator
            .validate_cookies(&cookie("role=user; role[]=admin"))
            .is_err());
    }

    /// A segment whose part before a `;` is `.` or `..` is a dot segment: a
    /// servlet container (Tomcat, Jetty) strips the `;` parameters before it
    /// resolves the path.
    #[test]
    fn a_dot_segment_with_path_parameters_is_one() {
        for path in [
            "/public/..;/admin",
            "/public/..;x=1/admin",
            "/a/.;/b",
            "/a/..%3B/b",
            "/a/%2e%2e;/b",
        ] {
            assert!(has_dot_segment(path), "{path}");
        }
        for path in ["/a/b;c=1", "/a/...;/b", "/a/..b;/c", "/a;/b"] {
            assert!(!has_dot_segment(path), "{path}");
        }
    }

    #[test]
    fn validate_required_body() {
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let mut content = BTreeMap::new();
        content.insert(
            "application/json".to_string(),
            ContentSchema { schema: None },
        );

        let request_body = RequestBody {
            required: true,
            content,
        };

        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        // Missing required body
        let result = validator.validate_body(Some("application/json"), &[]);
        assert!(result.is_err());

        // Present body
        let result = validator.validate_body(Some("application/json"), b"{}");
        assert!(result.is_ok());
    }

    /// A media-type key matches whatever its parameters and case, and a range
    /// key (`text/*`) matches the types it covers, the exact key first.
    #[test]
    fn a_body_media_type_key_matches_by_its_base_type_and_range() {
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let object = serde_json::json!({"type": "object", "required": ["name"]});
        let mut content = BTreeMap::new();
        content.insert(
            "Application/JSON; charset=utf-8".to_string(),
            ContentSchema {
                schema: Some(object),
            },
        );
        content.insert("text/*".to_string(), ContentSchema { schema: None });
        content.insert(
            "text/csv".to_string(),
            ContentSchema {
                schema: Some(serde_json::json!({"type": "string"})),
            },
        );
        let request_body = RequestBody {
            required: true,
            content,
        };
        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        for ct in [
            "application/json",
            "application/json; charset=utf-8",
            "APPLICATION/Json",
        ] {
            assert!(
                validator
                    .validate_body(Some(ct), br#"{"name":"a"}"#)
                    .is_ok(),
                "{ct}"
            );
            let errors = validator.validate_body(Some(ct), b"{}").unwrap_err();
            assert!(
                matches!(errors.as_slice(), [ValidationError2::InvalidBody(_)]),
                "{ct} is checked against its schema"
            );
        }
        assert!(validator.validate_body(Some("text/plain"), b"hi").is_ok());
        assert!(validator.validate_body(Some("text/csv"), b"a,b").is_ok());
        let errors = validator
            .validate_body(Some("image/png"), b"x")
            .unwrap_err();
        assert!(matches!(
            errors.as_slice(),
            [ValidationError2::UnsupportedContentType(_)]
        ));
    }

    #[test]
    fn a_typed_parameter_is_checked_as_its_type() {
        let params = vec![
            make_param(
                "limit",
                "query",
                false,
                Some(serde_json::json!({"type": "integer", "maximum": 100})),
            ),
            make_param(
                "id",
                "path",
                true,
                Some(serde_json::json!({"type": "integer"})),
            ),
            make_param(
                "x-dry-run",
                "header",
                false,
                Some(serde_json::json!({"type": "boolean"})),
            ),
        ];
        let validator = OperationValidator::new(&params, None).unwrap();

        assert!(validator.validate_query_params(Some("limit=10")).is_ok());
        assert!(validator.validate_query_params(Some("limit=ten")).is_err());
        assert!(validator.validate_query_params(Some("limit=101")).is_err());
        assert!(validator
            .validate_path_params(&[("id".into(), "42".into())])
            .is_ok());
        assert!(validator
            .validate_path_params(&[("id".into(), "4x".into())])
            .is_err());
        let header = |v: &str| HashMap::from([("X-Dry-Run".to_string(), v.to_string())]);
        assert!(validator.validate_headers(&header("true")).is_ok());
        assert!(validator.validate_headers(&header("yes")).is_err());
    }

    #[test]
    fn cookie_parameters_are_validated() {
        let params = vec![
            make_param(
                "session",
                "cookie",
                true,
                Some(serde_json::json!({"type": "string", "pattern": "^[a-f0-9]{8}$"})),
            ),
            make_param(
                "page",
                "cookie",
                false,
                Some(serde_json::json!({"type": "integer"})),
            ),
        ];
        let validator = OperationValidator::new(&params, None).unwrap();
        let cookie = |v: &str| HashMap::from([("cookie".to_string(), v.to_string())]);

        assert!(validator
            .validate_cookies(&cookie("session=0123abcd; page=2"))
            .is_ok());
        assert!(
            validator.validate_cookies(&HashMap::new()).is_err(),
            "required cookie missing"
        );
        assert!(validator.validate_cookies(&cookie("session=nope")).is_err());
        assert!(validator
            .validate_cookies(&cookie("session=0123abcd; page=two"))
            .is_err());
        assert!(
            validator
                .validate_cookies(&cookie("session=0123abcd; session=ffffffff"))
                .is_err(),
            "a declared cookie sent twice"
        );
        assert!(validator
            .validate_request(&[], None, &cookie("page=2"), None, &[])
            .is_err());
    }

    #[test]
    fn form_bodies_are_validated_against_their_schema() {
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let schema = serde_json::json!({
            "type": "object",
            "required": ["name", "age"],
            "properties": {
                "name": { "type": "string", "maxLength": 8 },
                "age": { "type": "integer", "minimum": 0 }
            }
        });
        let mut content = BTreeMap::new();
        for media_type in [
            "application/x-www-form-urlencoded",
            "multipart/form-data",
            "application/xml",
        ] {
            content.insert(
                media_type.to_string(),
                ContentSchema {
                    schema: Some(schema.clone()),
                },
            );
        }
        let request_body = RequestBody {
            required: true,
            content,
        };
        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        let form = Some("application/x-www-form-urlencoded");
        assert!(validator.validate_body(form, b"name=Ada&age=36").is_ok());
        assert!(
            validator.validate_body(form, b"name=Ada").is_err(),
            "missing field"
        );
        assert!(validator.validate_body(form, b"name=Ada&age=old").is_err());
        assert!(validator.validate_body(form, b"name=Ada&age=-1").is_err());
        assert!(
            validator
                .validate_body(form, b"name=Ada&age=36&age=37")
                .is_err(),
            "repeated field"
        );

        let multipart = Some("multipart/form-data; boundary=b0undary");
        let part = |name: &str, value: &str| {
            format!(
                "--b0undary\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
        };
        let body = |parts: &[(&str, &str)]| {
            let mut b: String = parts.iter().map(|(n, v)| part(n, v)).collect();
            b.push_str("--b0undary--\r\n");
            b.into_bytes()
        };
        assert!(validator
            .validate_body(multipart, &body(&[("name", "Ada"), ("age", "36")]))
            .is_ok());
        assert!(validator
            .validate_body(multipart, &body(&[("name", "Ada Lovelace"), ("age", "36")]))
            .is_err());
        assert!(validator
            .validate_body(multipart, &body(&[("name", "Ada")]))
            .is_err());
        assert!(validator
            .validate_body(multipart, b"--b0undary\r\nbroken")
            .is_err());

        // Not applied to other content types; the compiler warns of such a schema.
        assert!(validator
            .validate_body(Some("application/xml"), b"<a/>")
            .is_ok());
    }

    /// RFC 8259 leaves the meaning of a member named twice to the parser, and
    /// parsers disagree: serde_json and Go's encoding/json keep the last,
    /// buger/jsonparser and valyala/fastjson the first.
    #[test]
    fn a_json_body_naming_a_member_twice_is_refused() {
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let schema = serde_json::json!({
            "type": "object",
            "required": ["role"],
            "properties": { "role": { "enum": ["user"] } }
        });
        let mut content = BTreeMap::new();
        content.insert(
            "application/json".to_string(),
            ContentSchema {
                schema: Some(schema),
            },
        );
        let request_body = RequestBody {
            required: true,
            content,
        };
        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        for body in [
            &br#"{"role":"admin","role":"user"}"#[..],
            br#"{"role":"admin","r\u006fle":"user"}"#,
            br#"{"role":"user","x":{"a":1,"a":2}}"#,
            br#"{"role":"user","x":[{"a":1,"a":2}]}"#,
        ] {
            let result = validator.validate_body(Some("application/json"), body);
            assert!(
                result.is_err(),
                "{} was admitted",
                String::from_utf8_lossy(body)
            );
        }
        for body in [
            &br#"{"role":"user"}"#[..],
            br#"{"role":"user","x":{"role":"user"},"y":[{"a":1},{"a":2}]}"#,
        ] {
            let result = validator.validate_body(Some("application/json"), body);
            assert!(
                result.is_ok(),
                "{} was refused: {result:?}",
                String::from_utf8_lossy(body)
            );
        }
    }

    /// qs (Express's extended parser), PHP and Rack read `role[]`, `role[0]`
    /// and `role[x]` into `role`, as they do in a query.
    #[test]
    fn a_form_field_spelled_as_a_bracketed_property_is_refused() {
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let schema = serde_json::json!({
            "type": "object",
            "required": ["role"],
            "properties": { "role": { "enum": ["user"] }, "name": { "type": "string" } }
        });
        let mut content = BTreeMap::new();
        for media_type in ["application/x-www-form-urlencoded", "multipart/form-data"] {
            content.insert(
                media_type.to_string(),
                ContentSchema {
                    schema: Some(schema.clone()),
                },
            );
        }
        let request_body = RequestBody {
            required: true,
            content,
        };
        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();
        let form = Some("application/x-www-form-urlencoded");

        for body in [
            &b"role=user&role[]=admin"[..],
            b"role=user&role[0]=admin",
            b"role=user&role[x]=admin",
            b"role=user&role%5B%5D=admin",
        ] {
            let result = validator.validate_body(form, body);
            assert!(
                result.is_err(),
                "{} was admitted",
                String::from_utf8_lossy(body)
            );
        }
        let multipart = b"--b\r\nContent-Disposition: form-data; name=\"role\"\r\n\r\nuser\r\n\
--b\r\nContent-Disposition: form-data; name=\"role[]\"\r\n\r\nadmin\r\n--b--\r\n";
        let result = validator.validate_body(Some("multipart/form-data; boundary=b"), multipart);
        assert!(result.is_err(), "a multipart role[] was admitted");

        for body in [
            &b"role=user"[..],
            b"role=user&name=n",
            b"role=user&other[]=x",
        ] {
            let result = validator.validate_body(form, body);
            assert!(
                result.is_ok(),
                "{} was refused: {result:?}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn validate_body_schema() {
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let schema = serde_json::json!({
            "type": "object",
            "required": ["name"],
            "properties": {
                "name": { "type": "string" }
            }
        });

        let mut content = BTreeMap::new();
        content.insert(
            "application/json".to_string(),
            ContentSchema {
                schema: Some(schema),
            },
        );

        let request_body = RequestBody {
            required: true,
            content,
        };

        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        // Valid body
        let result = validator.validate_body(Some("application/json"), br#"{"name":"test"}"#);
        assert!(result.is_ok());

        // Invalid: missing required field
        let result = validator.validate_body(Some("application/json"), b"{}");
        assert!(result.is_err());
    }

    #[test]
    fn validate_unsupported_content_type() {
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let mut content = BTreeMap::new();
        content.insert(
            "application/json".to_string(),
            ContentSchema { schema: None },
        );

        let request_body = RequestBody {
            required: true,
            content,
        };

        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        let result = validator.validate_body(Some("text/plain"), b"hello");
        assert!(result.is_err());

        if let Err(errors) = result {
            assert!(matches!(
                errors[0],
                ValidationError2::UnsupportedContentType(_)
            ));
        }
    }

    #[test]
    fn problem_details_format() {
        let errors = vec![ValidationError2::MissingRequiredParameter {
            name: "id".into(),
            location: "path".into(),
        }];

        let problem = ProblemDetails::validation_error(&errors, false);
        assert_eq!(problem.status, 400);
        assert_eq!(problem.error_type, "urn:barbacane:error:validation-failed");

        let json = problem.to_json();
        assert!(json.contains("validation-failed"));
    }

    #[test]
    fn problem_details_dev_mode() {
        let errors = vec![ValidationError2::MissingRequiredParameter {
            name: "id".into(),
            location: "path".into(),
        }];

        let problem = ProblemDetails::validation_error(&errors, true);
        let json = problem.to_json();

        // Dev mode should include error details
        assert!(json.contains("errors"));
        assert!(json.contains("field"));
    }

    #[test]
    fn dev_mode_formats_every_validation_error_variant() {
        // One request can accumulate any mix of these, and dev mode renders a
        // detail object per variant. Exercise all of them, plus the
        // multiple-errors summary branch.
        let errors = vec![
            ValidationError2::MissingRequiredParameter {
                name: "id".into(),
                location: "path".into(),
            },
            ValidationError2::InvalidParameter {
                name: "page".into(),
                location: "query".into(),
                reason: "expected integer".into(),
            },
            ValidationError2::MissingRequiredBody,
            ValidationError2::UnsupportedContentType("text/xml".into()),
            ValidationError2::InvalidBody("does not match schema".into()),
            ValidationError2::BodyTooLarge {
                size: 2048,
                limit: 1024,
            },
            ValidationError2::TooManyHeaders {
                count: 120,
                limit: 100,
            },
            ValidationError2::UriTooLong {
                length: 9000,
                limit: 8192,
            },
            ValidationError2::HeaderTooLarge {
                name: "X-Big".into(),
                size: 40000,
                limit: 8192,
            },
        ];

        let problem = ProblemDetails::validation_error(&errors, true);
        assert_eq!(problem.status, 400);
        // More than one error collapses to a count summary.
        assert_eq!(problem.detail.as_deref(), Some("9 validation errors"));

        let details = match problem.extensions.get("errors") {
            Some(Value::Array(a)) => a,
            other => panic!("expected an errors array in dev mode, got {other:?}"),
        };
        assert_eq!(details.len(), 9);

        let reasons: Vec<&str> = details
            .iter()
            .filter_map(|d| d.get("reason").and_then(Value::as_str))
            .collect();
        assert!(reasons.iter().any(|r| r.contains("unsupported: text/xml")));
        assert!(reasons
            .iter()
            .any(|r| r.contains("body too large: 2048 bytes")));
        assert!(reasons.iter().any(|r| r.contains("too many headers: 120")));
        assert!(reasons
            .iter()
            .any(|r| r.contains("URI too long: 9000 chars")));
        assert!(reasons
            .iter()
            .any(|r| r.contains("header too large: 40000 bytes")));
        assert!(reasons.contains(&"does not match schema"));
        // The header field carries the header name.
        assert!(details
            .iter()
            .any(|d| d.get("field").and_then(Value::as_str) == Some("header:X-Big")));
    }

    #[test]
    fn non_dev_mode_omits_error_details() {
        let errors = vec![ValidationError2::MissingRequiredBody];
        let problem = ProblemDetails::validation_error(&errors, false);
        assert!(!problem.extensions.contains_key("errors"));
        // A single error keeps its own message as the detail.
        assert_eq!(
            problem.detail.as_deref(),
            Some(errors[0].to_string().as_str())
        );
    }

    // ========================
    // Request Limits Tests
    // ========================

    /// The limits the gateway applies to each header line: the count of
    /// lines, repeated names included, and each line's name and value.
    #[test]
    fn header_lines_are_counted_and_measured_one_by_one() {
        let limits = RequestLimits {
            max_headers: 2,
            max_header_size: 10,
            ..RequestLimits::default()
        };
        assert!(limits.validate_header_count(2).is_ok());
        assert!(matches!(
            limits.validate_header_count(3),
            Err(ValidationError2::TooManyHeaders { count: 3, limit: 2 })
        ));
        assert!(limits.validate_header_size("x-a", 10).is_ok());
        assert!(matches!(
            limits.validate_header_size("x-a", 11),
            Err(ValidationError2::HeaderTooLarge {
                size: 11,
                limit: 10,
                ..
            })
        ));
    }

    #[test]
    fn validate_uri_length_ok() {
        let limits = RequestLimits::default();
        let uri = "/api/users/123";
        assert!(limits.validate_uri(uri).is_ok());
    }

    #[test]
    fn validate_uri_length_too_long() {
        let limits = RequestLimits {
            max_uri_length: 10,
            ..Default::default()
        };
        let uri = "/api/users/123456789";
        let result = limits.validate_uri(uri);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ValidationError2::UriTooLong { .. }
        ));
    }

    #[test]
    fn validate_body_size_ok() {
        let limits = RequestLimits::default();
        assert!(limits.validate_body_size(1000).is_ok());
    }

    #[test]
    fn validate_body_size_too_large() {
        let limits = RequestLimits {
            max_body_size: 100,
            ..Default::default()
        };
        let result = limits.validate_body_size(1000);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            ValidationError2::BodyTooLarge { .. }
        ));
    }

    // ========================
    // Format Validation Tests
    // ========================

    #[test]
    fn format_validation_email() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "email": { "type": "string", "format": "email" }
            }
        });
        let validator = barbacane_compiler::request_validator(&schema, None).unwrap();

        // Valid email
        let valid = serde_json::json!({"email": "user@example.com"});
        assert!(validator.is_valid(&valid));

        // Invalid email
        let invalid = serde_json::json!({"email": "not-an-email"});
        assert!(!validator.is_valid(&invalid));
    }

    #[test]
    fn format_validation_uuid() {
        let schema = serde_json::json!({
            "type": "string",
            "format": "uuid"
        });
        let validator = barbacane_compiler::request_validator(&schema, None).unwrap();

        // Valid UUID
        let valid = serde_json::json!("550e8400-e29b-41d4-a716-446655440000");
        assert!(validator.is_valid(&valid));

        // Invalid UUID
        let invalid = serde_json::json!("not-a-uuid");
        assert!(!validator.is_valid(&invalid));
    }

    #[test]
    fn format_validation_date_time() {
        let schema = serde_json::json!({
            "type": "string",
            "format": "date-time"
        });
        let validator = barbacane_compiler::request_validator(&schema, None).unwrap();

        // Valid date-time (RFC 3339)
        let valid = serde_json::json!("2024-01-29T12:30:00Z");
        assert!(validator.is_valid(&valid));

        // Invalid date-time
        let invalid = serde_json::json!("not-a-date");
        assert!(!validator.is_valid(&invalid));
    }

    #[test]
    fn format_validation_uri() {
        let schema = serde_json::json!({
            "type": "string",
            "format": "uri"
        });
        let validator = barbacane_compiler::request_validator(&schema, None).unwrap();

        // Valid URI
        let valid = serde_json::json!("https://example.com/path?query=1");
        assert!(validator.is_valid(&valid));

        // Invalid URI (relative path)
        let invalid = serde_json::json!("not a uri");
        assert!(!validator.is_valid(&invalid));
    }

    #[test]
    fn format_validation_ipv4() {
        let schema = serde_json::json!({
            "type": "string",
            "format": "ipv4"
        });
        let validator = barbacane_compiler::request_validator(&schema, None).unwrap();

        // Valid IPv4
        let valid = serde_json::json!("192.168.1.1");
        assert!(validator.is_valid(&valid));

        // Invalid IPv4
        let invalid = serde_json::json!("999.999.999.999");
        assert!(!validator.is_valid(&invalid));
    }

    #[test]
    fn format_validation_ipv6() {
        let schema = serde_json::json!({
            "type": "string",
            "format": "ipv6"
        });
        let validator = barbacane_compiler::request_validator(&schema, None).unwrap();

        // Valid IPv6
        let valid = serde_json::json!("2001:0db8:85a3:0000:0000:8a2e:0370:7334");
        assert!(validator.is_valid(&valid));

        // Invalid IPv6
        let invalid = serde_json::json!("not-ipv6");
        assert!(!validator.is_valid(&invalid));
    }

    // ========================
    // Request Limits Tests
    // ========================

    // ========================
    // AsyncAPI Message Validation Tests
    // ========================

    #[test]
    fn validate_asyncapi_message_payload() {
        // Simulates how the parser creates request_body from AsyncAPI message payload
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        // Message schema with required fields (typical event payload)
        let message_schema = serde_json::json!({
            "type": "object",
            "required": ["eventId", "userId", "timestamp"],
            "properties": {
                "eventId": { "type": "string", "format": "uuid" },
                "userId": { "type": "string" },
                "timestamp": { "type": "string", "format": "date-time" },
                "metadata": {
                    "type": "object",
                    "additionalProperties": true
                }
            }
        });

        let mut content = BTreeMap::new();
        content.insert(
            "application/json".to_string(),
            ContentSchema {
                schema: Some(message_schema),
            },
        );

        let request_body = RequestBody {
            required: true,
            content,
        };

        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        // Valid message payload
        let valid_payload = br#"{
            "eventId": "550e8400-e29b-41d4-a716-446655440000",
            "userId": "user-123",
            "timestamp": "2024-01-29T12:30:00Z"
        }"#;
        let result = validator.validate_body(Some("application/json"), valid_payload);
        assert!(result.is_ok(), "Valid message should pass: {:?}", result);

        // Invalid: missing required field
        let missing_field = br#"{
            "eventId": "550e8400-e29b-41d4-a716-446655440000",
            "userId": "user-123"
        }"#;
        let result = validator.validate_body(Some("application/json"), missing_field);
        assert!(result.is_err(), "Missing timestamp should fail");

        // Invalid: wrong format for eventId
        let wrong_format = br#"{
            "eventId": "not-a-uuid",
            "userId": "user-123",
            "timestamp": "2024-01-29T12:30:00Z"
        }"#;
        let result = validator.validate_body(Some("application/json"), wrong_format);
        assert!(result.is_err(), "Invalid UUID format should fail");
    }

    #[test]
    fn validate_asyncapi_message_with_avro_content_type() {
        // AsyncAPI can use different content types (avro, protobuf, etc.)
        use barbacane_compiler::ContentSchema;
        use std::collections::BTreeMap;

        let message_schema = serde_json::json!({
            "type": "object",
            "required": ["key"],
            "properties": {
                "key": { "type": "string" }
            }
        });

        let mut content = BTreeMap::new();
        content.insert(
            "application/vnd.apache.avro+json".to_string(),
            ContentSchema {
                schema: Some(message_schema),
            },
        );

        let request_body = RequestBody {
            required: true,
            content,
        };

        let validator = OperationValidator::new(&[], Some(&request_body)).unwrap();

        // JSON-encoded Avro message
        let result = validator.validate_body(
            Some("application/vnd.apache.avro+json"),
            br#"{"key": "value"}"#,
        );
        assert!(result.is_ok());

        // Unsupported content type should fail
        let result =
            validator.validate_body(Some("application/octet-stream"), br#"{"key": "value"}"#);
        assert!(result.is_err());
    }

    // ========================
    // Header Validation Tests
    // ========================

    #[test]
    fn a_parameter_in_an_unknown_location_is_an_error() {
        let params = vec![make_param("p", "body", false, None)];
        assert!(OperationValidator::new(&params, None).is_err());
    }

    #[test]
    fn validate_required_header_param() {
        let params = vec![make_param("X-Request-Id", "header", true, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Missing required header
        let headers = HashMap::new();
        let result = validator.validate_headers(&headers);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(matches!(
            &errors[0],
            ValidationError2::MissingRequiredParameter { name, location }
            if name == "X-Request-Id" && location == "header"
        ));

        // Present header
        let mut headers = HashMap::new();
        headers.insert("X-Request-Id".to_string(), "abc-123".to_string());
        let result = validator.validate_headers(&headers);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_optional_header_param() {
        let params = vec![make_param("X-Trace-Id", "header", false, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Missing optional header is OK
        let headers = HashMap::new();
        let result = validator.validate_headers(&headers);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_header_param_schema() {
        let schema = serde_json::json!({
            "type": "string",
            "pattern": "^Bearer .+$"
        });
        let params = vec![make_param("Authorization", "header", true, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Valid: matches pattern
        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), "Bearer token123".to_string());
        let result = validator.validate_headers(&headers);
        assert!(result.is_ok());

        // Invalid: doesn't match pattern
        headers.insert(
            "Authorization".to_string(),
            "Basic dXNlcjpwYXNz".to_string(),
        );
        let result = validator.validate_headers(&headers);
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(matches!(
            &errors[0],
            ValidationError2::InvalidParameter { name, location, .. }
            if name == "Authorization" && location == "header"
        ));
    }

    #[test]
    fn validate_header_param_case_insensitive() {
        let params = vec![make_param("X-Request-Id", "header", true, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Header provided with different casing should match
        let mut headers = HashMap::new();
        headers.insert("x-request-id".to_string(), "abc-123".to_string());
        let result = validator.validate_headers(&headers);
        assert!(result.is_ok());

        // Uppercase variant
        let mut headers = HashMap::new();
        headers.insert("X-REQUEST-ID".to_string(), "abc-123".to_string());
        let result = validator.validate_headers(&headers);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_asyncapi_channel_parameter() {
        // Channel parameters (e.g., notifications/{userId}) are path params
        let schema = serde_json::json!({
            "type": "string",
            "pattern": "^user-[a-z0-9]+$"
        });

        let params = vec![make_param("userId", "path", true, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Valid parameter matching pattern
        let result = validator.validate_path_params(&[("userId".into(), "user-abc123".into())]);
        assert!(result.is_ok());

        // Invalid parameter not matching pattern
        let result = validator.validate_path_params(&[("userId".into(), "invalid".into())]);
        assert!(result.is_err());
    }

    // ========================
    // OpenAPI 3.2 Querystring Tests
    // ========================

    #[test]
    fn validate_querystring_param_present() {
        let schema = serde_json::json!({
            "type": "string",
            "minLength": 1
        });
        let params = vec![make_param("q", "querystring", true, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Valid: non-empty query string
        let result = validator.validate_querystring(Some("filter=active&sort=name"));
        assert!(result.is_ok());
    }

    #[test]
    fn validate_querystring_param_missing_required() {
        let params = vec![make_param("q", "querystring", true, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Missing required querystring
        let result = validator.validate_querystring(Some(""));
        assert!(result.is_err());
        let errors = result.unwrap_err();
        assert!(matches!(
            &errors[0],
            ValidationError2::MissingRequiredParameter { location, .. }
            if location == "querystring"
        ));
    }

    #[test]
    fn validate_querystring_param_schema() {
        let schema = serde_json::json!({
            "type": "string",
            "pattern": "^[a-z]+=\\w+$"
        });
        let params = vec![make_param("q", "querystring", false, Some(schema))];
        let validator = OperationValidator::new(&params, None).unwrap();

        // Valid: matches pattern
        let result = validator.validate_querystring(Some("key=value"));
        assert!(result.is_ok());

        // Invalid: doesn't match pattern
        let result = validator.validate_querystring(Some("KEY=value&other=123"));
        assert!(result.is_err());
    }

    #[test]
    fn validate_querystring_not_set() {
        // No querystring parameter defined — should pass through
        let params = vec![make_param("name", "query", false, None)];
        let validator = OperationValidator::new(&params, None).unwrap();

        let result = validator.validate_querystring(Some("anything"));
        assert!(result.is_ok());
    }

    #[test]
    fn percent_decode_handles_multibyte_utf8() {
        // %C3%A9 is UTF-8 for é; the old per-byte `as char` cast corrupted this.
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        // %E2%82%AC is the euro sign €.
        assert_eq!(percent_decode("%E2%82%AC"), "€");
        // ASCII, plus-as-space, and passthrough.
        assert_eq!(percent_decode("a%20b+c"), "a b c");
        // In a path, `+` is itself.
        assert_eq!(percent_decode_path("a%20b+c%2B"), "a b+c+");
        // A malformed escape is left intact rather than dropped.
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn dot_segments_are_found_in_every_spelling() {
        for path in [
            "/a/../b",
            "/a/./b",
            "/a/..",
            "/a/%2e%2e/b",
            "/a/%2E%2e/b",
            "/a/.%2e/b",
            "/orders/..%2F..%2Fadmin/pay",
            "/a/..%5Cadmin",
            "/a\\..\\b",
        ] {
            assert!(has_dot_segment(path), "{path}");
        }
        for path in [
            "/",
            "/a/b",
            "/files/report.v2.pdf",
            "/a/.../b",
            "/a/..b/c",
            "/.well-known/x",
            "/a/%252e%252e/b",
        ] {
            assert!(!has_dot_segment(path), "{path}");
        }
    }

    #[test]
    fn header_count_counts_duplicates() {
        let limits = RequestLimits {
            max_headers: 2,
            ..Default::default()
        };
        // A map collapses duplicate names, but the raw count is what matters.
        assert!(limits.validate_header_count(2).is_ok());
        assert!(limits.validate_header_count(3).is_err());
    }

    #[test]
    fn header_size_is_checked_per_entry() {
        let limits = RequestLimits {
            max_header_size: 10,
            ..Default::default()
        };
        assert!(limits.validate_header_size("x", 10).is_ok());
        assert!(limits.validate_header_size("x-big", 11).is_err());
    }
}
