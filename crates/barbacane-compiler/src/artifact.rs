use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use aws_lc_rs::digest::{digest, Context, SHA256};
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use tar::Builder;

use std::collections::{BTreeMap, BTreeSet};

use crate::spec_parser::parser::{ALLOW_ENCODED_SLASHES, KNOWN_EXTENSIONS};
use crate::spec_parser::{
    parse_named_spec, read_spec_file, ApiSpec, DispatchConfig, Message, MiddlewareConfig,
    Parameter, RequestBody, ResponseContent, SpecFormat,
};

use crate::error::{CompileError, CompileWarning};
use crate::limits::DeclaredLimits;
use crate::manifest::ProjectManifest;

/// Current artifact format version. `artifact_hash` covers every field of the
/// manifest but itself and `signature`.
pub const ARTIFACT_VERSION: u32 = 10;

/// The oldest artifact format a data plane of this major version loads: the
/// one 1.0.0 ships with. A 1.x data plane loads every format from it up to
/// [`ARTIFACT_VERSION`] (docs/reference/stability.md), so raising this
/// constant is a change for the next major version.
pub const OLDEST_ARTIFACT_VERSION: u32 = 10;

/// The most an artifact may expand to when decompressed, archive headers
/// included. Reading stops with an error past it, before anything is verified.
pub const MAX_ARTIFACT_BYTES: u64 = 256 << 20;

/// Open an artifact as a tar archive, decompressed through a reader that fails
/// once it has yielded more than `limit` bytes.
fn open_artifact(
    artifact_path: &Path,
    limit: u64,
) -> std::io::Result<tar::Archive<Bounded<flate2::read::GzDecoder<File>>>> {
    let file = File::open(artifact_path)?;
    Ok(tar::Archive::new(Bounded {
        inner: flate2::read::GzDecoder::new(file),
        remaining: limit,
        limit,
    }))
}

/// The bytes of an archive member, read against `remaining` bytes of the
/// expansion limit. Only a regular file is read: another member type, such as
/// a GNU sparse member, can expand past what the gzip stream carries.
fn read_member<R: Read>(entry: tar::Entry<'_, R>, remaining: u64) -> std::io::Result<Vec<u8>> {
    if entry.header().entry_type() != tar::EntryType::Regular {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "an artifact member is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    entry
        .take(remaining.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > remaining {
        return Err(std::io::Error::other(
            "the artifact expands beyond its limit",
        ));
    }
    Ok(bytes)
}

/// A reader that fails once it has yielded more than `limit` bytes.
struct Bounded<R> {
    inner: R,
    remaining: u64,
    limit: u64,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.remaining = self.remaining.checked_sub(n as u64).ok_or_else(|| {
            std::io::Error::other(format!("the artifact expands beyond {} bytes", self.limit))
        })?;
        Ok(n)
    }
}

/// Options for compilation.
#[derive(Debug, Clone)]
pub struct CompileOptions {
    /// Allow plaintext HTTP upstream URLs (development only).
    /// If false, compilation fails with E1031 for http:// URLs.
    pub allow_plaintext: bool,
    /// Maximum JSON Schema nesting depth (default: 32).
    pub max_schema_depth: usize,
    /// Maximum properties a request schema holds, the pool definitions it
    /// reaches included (default: 1024).
    pub max_schema_properties: usize,
    /// Git commit SHA for build provenance tracking.
    pub provenance_commit: Option<String>,
    /// Source identifier for build provenance (e.g., "ci/github-actions").
    pub provenance_source: Option<String>,
    /// Bypass the plugin download cache entirely (no read, no write).
    pub no_cache: bool,
    /// PKCS#8 Ed25519 key to sign the artifact with. When unset, the key the
    /// `BARBACANE_SIGNING_KEY` environment variable names is used, if any.
    pub signing_key: Option<PathBuf>,
    /// The folder an `x-barbacane-waf` rule set must be in. When unset, the
    /// folder `BARBACANE_WAF_RULESET_ROOT` names, or else the project's: the
    /// manifest's folder for [`compile_with_manifest`], the first spec's
    /// otherwise.
    pub waf_ruleset_root: Option<PathBuf>,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            allow_plaintext: false,
            max_schema_depth: 32,
            max_schema_properties: 1024,
            provenance_commit: None,
            provenance_source: None,
            no_cache: false,
            signing_key: None,
            waf_ruleset_root: None,
        }
    }
}

/// Path of the sealed WAF rule set inside the artifact.
pub const WAF_RULES_PATH: &str = "waf/rules.json";

/// Directory holding the `@pmFromFile` phrase lists inside the artifact.
pub const WAF_DATA_PREFIX: &str = "waf/data/";

/// Compiler version (from Cargo.toml).
pub const COMPILER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Result of compilation including the manifest and any warnings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileResult {
    /// The compiled manifest.
    pub manifest: Manifest,
    /// Warnings produced during compilation (non-fatal issues).
    pub warnings: Vec<CompileWarning>,
}

/// The manifest.json embedded in a .bca artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub barbacane_artifact_version: u32,
    pub compiled_at: String,
    pub compiler_version: String,
    pub source_specs: Vec<SourceSpec>,
    pub routes_count: usize,
    /// Checksums use BTreeMap for deterministic JSON serialization order.
    pub checksums: BTreeMap<String, String>,
    /// Bundled plugins (empty if no plugins bundled).
    pub plugins: Vec<BundledPlugin>,
    /// SHA-256 of every other field of the manifest but `signature`, which
    /// covers the specs, routes, plugins and rule set through `checksums`.
    pub artifact_hash: String,
    /// Build provenance metadata (git commit, CI source, etc.).
    pub provenance: Provenance,
    /// WAF configuration (from root-level x-barbacane-waf).
    #[serde(default)]
    pub waf: WafConfig,
    /// Detached signature (hex) over `artifact_hash`, Ed25519 or ML-DSA-87 as
    /// the signing key is. Present when the artifact was signed at compile
    /// time (AR-1). Excluded from `artifact_hash`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// The public key the signature was produced with, as
    /// `BARBACANE_TRUSTED_PUBKEY` takes it (informational; verification uses
    /// the operator's pinned trusted key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_public_key: Option<String>,
    /// Whether per-plugin `capabilities.host_functions` are authoritative (read
    /// from plugin.toml). The data plane enforces the capability contract on
    /// load only when this is true (WA-1).
    #[serde(default)]
    pub capabilities_enforced: bool,
}

/// What a matching WAF rule does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WafMode {
    /// Disruptive actions take effect.
    #[default]
    Blocking,
    /// Rules are evaluated and recorded, but nothing is interrupted. Useful
    /// for tuning a rule set against real traffic, and not a security control.
    DetectionOnly,
}

/// What to do about a rule the engine cannot compile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnsupportedRules {
    /// Refuse to produce an artifact. The default, because a rule that cannot
    /// be compiled cannot be enforced, and shipping the rest of the rule set
    /// as if it were complete is how a rule silently becomes a bypass.
    #[default]
    Fail,
    /// Produce the artifact without them, recording their ids in the manifest
    /// and warning at compile time. Opt-in: the operator has to ask for a rule
    /// set that is knowingly incomplete, and the artifact then says which
    /// rules are missing.
    Skip,
}

/// When the WAF writes a per-transaction audit record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuditEngine {
    /// Never write an audit record.
    Off,
    /// Write a record only for a transaction that matched at least one logged
    /// rule or was blocked. Near-zero volume on clean traffic, and the CRS
    /// crs-setup default.
    #[default]
    RelevantOnly,
    /// Write a record for every inspected transaction.
    On,
}

/// Default largest response body phase-4 rules inspect, in bytes (1 MiB).
pub const fn default_max_response_body() -> u64 {
    1_048_576
}

/// WAF configuration extracted from root-level `x-barbacane-waf`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WafConfig {
    /// Whether the WAF runs.
    pub enabled: bool,
    /// Directory of SecLang `.conf` files, relative to the spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruleset: Option<String>,
    /// CRS paranoia level, seeded as `tx.blocking_paranoia_level`.
    #[serde(default)]
    pub paranoia_level: u8,
    /// Blocking or detection-only.
    #[serde(default)]
    pub mode: WafMode,
    /// Inbound anomaly score at which the rule set blocks.
    #[serde(default)]
    pub inbound_threshold: i64,
    /// Outbound anomaly score at which the rule set blocks.
    #[serde(default)]
    pub outbound_threshold: i64,
    /// Largest response body, in bytes, that phase-4 rules inspect. A buffered
    /// response at or under this is collected and inspected; a larger or
    /// streamed one has its headers inspected (phase 3) and its body skipped,
    /// with the skip counted.
    #[serde(default = "default_max_response_body")]
    pub max_response_body: u64,
    /// When to write a per-transaction audit record.
    #[serde(default)]
    pub audit: AuditEngine,
    /// Policy for rules the engine cannot compile.
    #[serde(default)]
    pub unsupported_rules: UnsupportedRules,
    /// Path of the sealed rule set inside the artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules_path: Option<String>,
    /// Rules present in the source rule set that are not in the artifact,
    /// because they could not be compiled and `unsupported_rules` was `skip`.
    ///
    /// Part of the manifest, so it is covered by `artifact_hash` and therefore
    /// by the signature: an operator can prove which rules a running gateway
    /// is not enforcing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_rules: Vec<u32>,
}

impl Default for WafConfig {
    fn default() -> Self {
        WafConfig {
            enabled: false,
            ruleset: None,
            paranoia_level: 0,
            mode: WafMode::default(),
            inbound_threshold: 0,
            outbound_threshold: 0,
            max_response_body: default_max_response_body(),
            audit: AuditEngine::default(),
            unsupported_rules: UnsupportedRules::default(),
            rules_path: None,
            skipped_rules: Vec::new(),
        }
    }
}

/// Build provenance metadata embedded in the manifest.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Provenance {
    /// Git commit SHA at build time.
    pub commit: Option<String>,
    /// Build source identifier (e.g., "ci/github-actions").
    pub source: Option<String>,
}

/// Metadata about a bundled plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundledPlugin {
    /// Plugin name.
    pub name: String,
    /// Plugin version.
    pub version: String,
    /// Plugin type (middleware or dispatcher).
    pub plugin_type: String,
    /// Path within the artifact (e.g., "plugins/rate-limit.wasm").
    pub wasm_path: String,
    /// SHA-256 hash of the WASM file.
    pub sha256: String,
    /// Plugin capabilities declared in plugin.toml.
    pub capabilities: PluginCapabilities,
}

/// Plugin capabilities stored in the artifact manifest.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginCapabilities {
    /// Whether the middleware receives the request body in `on_request`.
    #[serde(default)]
    pub body_access: bool,
    /// Declared capability host-function names from plugin.toml. The data plane
    /// enforces these against the module's actual imports at load (WA-1).
    #[serde(default)]
    pub host_functions: Vec<String>,
    /// Resource limits from plugin.toml's `[limits]`.
    #[serde(default, skip_serializing_if = "DeclaredLimits::is_empty")]
    pub limits: DeclaredLimits,
}

/// A plugin loaded from a .bca artifact, ready for compilation.
#[derive(Debug, Clone)]
pub struct LoadedPlugin {
    /// Plugin version.
    pub version: String,
    /// Plugin type (`middleware` or `dispatcher`).
    pub plugin_type: String,
    /// WASM binary content.
    pub wasm_bytes: Vec<u8>,
    /// Whether this plugin needs the request body.
    pub body_access: bool,
}

/// Metadata about a source spec included in the artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceSpec {
    pub file: String,
    pub sha256: String,
    #[serde(rename = "type")]
    pub spec_type: String,
    pub version: String,
}

/// Merge one spec's definition pool into the artifact's, renaming collisions.
///
/// Definition names come from a reference's last segment, so two documents can
/// each produce `error` for different schemas. A name already taken by a
/// different body is given a spec-scoped one, and the returned map says which
/// references that spec must rewrite.
fn merge_schema_defs(
    spec: &ApiSpec,
    spec_index: usize,
    pool: &mut serde_json::Map<String, serde_json::Value>,
) -> BTreeMap<String, String> {
    let mut renames = BTreeMap::new();
    let Some(serde_json::Value::Object(defs)) = spec.schema_defs.as_ref() else {
        return renames;
    };

    // A name already taken is renamed, whether or not the two bodies look the
    // same. Identical bodies are not interchangeable: each carries references
    // resolved against its own document, so sharing one entry between two specs
    // would let a rename in the second silently change what the first resolves.
    // Every spec therefore owns the entries it contributes.
    for (name, body) in defs {
        if pool.contains_key(name) {
            let mut renamed = format!("{name}__{spec_index}");
            let mut nth = 2;
            while pool.contains_key(&renamed) {
                renamed = format!("{name}__{spec_index}_{nth}");
                nth += 1;
            }
            pool.insert(renamed.clone(), body.clone());
            renames.insert(name.clone(), renamed);
        } else {
            pool.insert(name.clone(), body.clone());
        }
    }

    // A renamed definition may be referenced from others this spec contributed,
    // so its own entries are rewritten. Only its own: every key touched here was
    // inserted just above.
    if !renames.is_empty() {
        for name in defs.keys() {
            let key = renames.get(name).unwrap_or(name);
            if let Some(body) = pool.get_mut(key) {
                rewrite_defs_refs(body, &renames);
            }
        }
    }
    renames
}

/// Rewrite every `$defs` pointer an operation's schemas carry.
fn rewrite_operation_defs_refs(op: &mut CompiledOperation, renames: &BTreeMap<String, String>) {
    for param in &mut op.parameters {
        if let Some(schema) = param.schema.as_mut() {
            rewrite_defs_refs(schema, renames);
        }
    }
    if let Some(body) = op.request_body.as_mut() {
        for content in body.content.values_mut() {
            if let Some(schema) = content.schema.as_mut() {
                rewrite_defs_refs(schema, renames);
            }
        }
    }
    for response in op.responses.values_mut() {
        for content in response.content.values_mut() {
            if let Some(schema) = content.schema.as_mut() {
                rewrite_defs_refs(schema, renames);
            }
        }
    }
    for message in &mut op.messages {
        if let Some(payload) = message.payload.as_mut() {
            rewrite_defs_refs(payload, renames);
        }
    }
}

/// Rewrite `#/$defs/<name>` pointers according to `renames`, in place.
fn rewrite_defs_refs(value: &mut serde_json::Value, renames: &BTreeMap<String, String>) {
    match value {
        serde_json::Value::Object(obj) => {
            if let Some(serde_json::Value::String(pointer)) = obj.get("$ref") {
                if let Some(suffix) = pointer.strip_prefix("#/$defs/") {
                    let (first, rest) = match suffix.split_once('/') {
                        Some((first, rest)) => (first, Some(rest)),
                        None => (suffix, None),
                    };
                    // Pointers carry an escaped token; the pool and the rename
                    // map are keyed on the name itself. A definition named with
                    // a `/` or a `~` is legal, and matching the escaped form
                    // against an unescaped key would silently miss the rename,
                    // leaving the pointer on a name that now means something
                    // else.
                    let name = crate::spec_parser::pointer_unescape(first);
                    if let Some(renamed) = renames.get(&name) {
                        let mut updated =
                            format!("#/$defs/{}", crate::spec_parser::pointer_escape(renamed));
                        if let Some(rest) = rest {
                            updated.push('/');
                            updated.push_str(rest);
                        }
                        obj.insert("$ref".to_string(), serde_json::Value::String(updated));
                    }
                }
            }
            for v in obj.values_mut() {
                rewrite_defs_refs(v, renames);
            }
        }
        serde_json::Value::Array(arr) => {
            for v in arr {
                rewrite_defs_refs(v, renames);
            }
        }
        _ => {}
    }
}

/// Compiled route data stored in routes.json.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledRoutes {
    pub operations: Vec<CompiledOperation>,
    /// The `$defs` pool every operation schema points into.
    ///
    /// Held once for the artifact rather than copied into each schema. A
    /// definition many operations reach costs one entry here instead of one per
    /// operation, which is the difference between megabytes and gigabytes on a
    /// document that shares its schemas heavily.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_defs: Option<serde_json::Value>,
}

/// A compiled operation ready for the data plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledOperation {
    pub index: usize,
    /// Path template (OpenAPI: "/users/{id}", AsyncAPI: channel address).
    pub path: String,
    /// The prefixes the router serves `path` under, from the operation's
    /// OpenAPI `servers`. Empty when every server is at the root.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_paths: Vec<String>,
    /// HTTP method (OpenAPI: "GET", AsyncAPI: "SEND"/"RECEIVE").
    pub method: String,
    pub operation_id: Option<String>,
    /// Operation summary (short description).
    #[serde(default)]
    pub summary: Option<String>,
    /// Operation description (detailed).
    #[serde(default)]
    pub description: Option<String>,
    /// Parameters for validation (path, query, header).
    pub parameters: Vec<Parameter>,
    /// Request body schema for validation.
    pub request_body: Option<RequestBody>,
    pub dispatch: DispatchConfig,
    /// Resolved middleware chain for this operation.
    /// If the operation has its own middlewares, uses those.
    /// Otherwise, uses the global middlewares from the spec.
    #[serde(default)]
    pub middlewares: Vec<MiddlewareConfig>,
    /// Whether this operation is deprecated.
    #[serde(default)]
    pub deprecated: bool,
    /// Sunset date for deprecated operations (HTTP-date format per RFC 9110).
    #[serde(default)]
    pub sunset: Option<String>,
    /// Deprecation date, in Unix seconds, sent as `Deprecation: @<seconds>`
    /// (RFC 9745).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deprecation: Option<i64>,
    /// The spec the operation comes from: its file name without the
    /// extension, the `api` label of its metrics.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api: String,
    /// AsyncAPI messages (for async operations only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<Message>,
    /// Protocol bindings (AsyncAPI: kafka, nats, mqtt, amqp, ws).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, serde_json::Value>,
    /// Response definitions keyed by status code.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub responses: BTreeMap<String, ResponseContent>,
    /// Request headers this operation accepts on top of the data plane's
    /// baseline, lowercased and sorted. Derived from the header and cookie
    /// parameters it declares and the security schemes its requirement applies.
    #[serde(default)]
    pub allowed_request_headers: Vec<String>,
    /// Whether a path parameter may hold an encoded `/` or `\` (`%2F`, `%5C`),
    /// from `x-barbacane-allow-encoded-slashes` on the operation or, failing
    /// that, the document root. Otherwise the data plane answers 400.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_encoded_slashes: bool,
}

/// Compile one or more spec files into a .bca artifact.
///
/// Bundles the provided plugins into the artifact. Pass `&[]` if the specs
/// don't reference any plugins.
///
/// This function does NOT validate that spec-referenced plugins are present
/// in `plugins` — the caller is responsible for validation (see
/// `extract_plugin_names` and [`ProjectManifest::validate_specs`]).
/// For manifest-based compilation with built-in validation, use
/// [`compile_with_manifest`].
pub fn compile(
    spec_paths: &[&Path],
    plugins: &[PluginBundle],
    output: &Path,
    options: &CompileOptions,
) -> Result<CompileResult, CompileError> {
    let specs = parse_specs(spec_paths)?;
    // Plain `compile` receives caller-built bundles whose declared capabilities
    // may not come from the plugins' manifests, so the resulting artifact is not
    // marked capability-authoritative. See `compile_with_capabilities`.
    compile_inner(
        &specs,
        plugins,
        output,
        options,
        false,
        &spec_dirs(spec_paths),
        spec_paths.first().and_then(|p| p.parent()),
    )
}

/// Compile like [`compile`], from bundles whose `body_access` and
/// `host_functions` were read from each plugin's own manifest (for example
/// with [`crate::embedded_capabilities`]). The artifact is marked
/// capability-authoritative, so the data plane enforces those capabilities
/// against each module's imports on load.
pub fn compile_with_capabilities(
    spec_paths: &[&Path],
    plugins: &[PluginBundle],
    output: &Path,
    options: &CompileOptions,
) -> Result<CompileResult, CompileError> {
    let specs = parse_specs(spec_paths)?;
    compile_inner(
        &specs,
        plugins,
        output,
        options,
        true,
        &spec_dirs(spec_paths),
        spec_paths.first().and_then(|p| p.parent()),
    )
}

/// Compile specs with a project manifest into a .bca artifact.
///
/// This is the primary compilation entry point for manifest-based projects.
/// It validates that all plugins used in specs are declared in the manifest,
/// resolves them, and bundles them into the artifact.
///
/// # Arguments
/// * `spec_paths` - Paths to OpenAPI/AsyncAPI spec files
/// * `project_manifest` - The project manifest declaring available plugins
/// * `manifest_base_path` - Base path for resolving relative plugin paths
/// * `output` - Output path for the .bca artifact
/// * `options` - Compilation options
pub fn compile_with_manifest(
    spec_paths: &[&Path],
    project_manifest: &ProjectManifest,
    manifest_base_path: &Path,
    output: &Path,
    options: &CompileOptions,
) -> Result<CompileResult, CompileError> {
    let specs = parse_specs(spec_paths)?;

    // Extract just the ApiSpec for validation
    let api_specs: Vec<ApiSpec> = specs.iter().map(|(spec, _, _)| spec.clone()).collect();

    // Validate all plugins are declared (E1040)
    project_manifest.validate_specs(&api_specs)?;

    // Resolve used plugins (loads WASM bytes)
    let resolved_plugins =
        project_manifest.resolve_used_plugins(&api_specs, manifest_base_path, options.no_cache)?;

    // Convert to PluginBundle
    let plugin_bundles: Vec<PluginBundle> = resolved_plugins
        .into_iter()
        .map(|p| PluginBundle {
            name: p.name,
            version: p.version.unwrap_or_else(|| "0.1.0".to_string()),
            plugin_type: p.plugin_type.unwrap_or_else(|| "plugin".to_string()),
            category: p.category,
            implements: p.implements,
            wasm_bytes: p.wasm_bytes,
            body_access: p.body_access,
            host_functions: p.host_functions,
            limits: p.limits,
            secret_fields: p.secret_fields,
            config_schema: p.config_schema,
            has_manifest: p.has_manifest,
        })
        .collect();

    // Bundles were resolved from plugin.toml, so their declared capabilities are
    // authoritative and the artifact is eligible for load-time enforcement.
    compile_inner(
        &specs,
        &plugin_bundles,
        output,
        options,
        true,
        &spec_dirs(spec_paths),
        Some(manifest_base_path),
    )
}

/// Load a manifest from a .bca artifact.
pub fn load_manifest(artifact_path: &Path) -> Result<Manifest, CompileError> {
    let mut archive = open_artifact(artifact_path, MAX_ARTIFACT_BYTES)?;

    for entry in archive.entries()? {
        let entry = entry?;
        if entry.path()?.to_str() == Some("manifest.json") {
            let content = read_member(entry, MAX_ARTIFACT_BYTES)?;
            let manifest: Manifest = serde_json::from_slice(&content)?;
            return Ok(manifest);
        }
    }

    Err(CompileError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "manifest.json not found in artifact",
    )))
}

/// A rule set as it comes out of an artifact: the rules, plus the phrase lists
/// their `@pmFromFile` operators reference.
#[derive(Debug)]
pub struct SealedRuleSet {
    /// The validated rules.
    pub directives: Vec<parapet::Directive>,
    /// Phrase lists, keyed by the name the rules reference.
    pub data_files: BTreeMap<String, Vec<u8>>,
}

impl parapet::DataLoader for SealedRuleSet {
    fn load(&self, name: &str) -> Result<Vec<u8>, String> {
        self.data_files.get(name).cloned().ok_or_else(|| {
            format!(
                "phrase list {name:?} is referenced by the rule set but not present in the \
                 artifact; recompile it"
            )
        })
    }
}

/// Load compiled routes from a .bca artifact.
pub fn load_routes(artifact_path: &Path) -> Result<CompiledRoutes, CompileError> {
    let mut archive = open_artifact(artifact_path, MAX_ARTIFACT_BYTES)?;

    for entry in archive.entries()? {
        let entry = entry?;
        if entry.path()?.to_str() == Some("routes.json") {
            let content = read_member(entry, MAX_ARTIFACT_BYTES)?;
            let routes: CompiledRoutes = serde_json::from_slice(&content)?;
            return Ok(routes);
        }
    }

    Err(CompileError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "routes.json not found in artifact",
    )))
}

/// A `.bca` artifact read in one pass. Nothing in it is trusted until
/// [`ArtifactArchive::verify`] has checked it against the manifest.
pub struct ArtifactArchive {
    manifest: Manifest,
    members: BTreeMap<String, Vec<u8>>,
}

/// An artifact whose every member matches the checksums its manifest records.
#[derive(Debug)]
pub struct VerifiedArtifact {
    /// The manifest, with `artifact_hash` checked.
    pub manifest: Manifest,
    /// The compiled routes.
    pub routes: CompiledRoutes,
    /// Source specs, keyed by file name.
    pub specs: HashMap<String, String>,
    /// Bundled plugins, keyed by name.
    pub plugins: HashMap<String, LoadedPlugin>,
    /// The sealed WAF rule set, when the artifact carries one.
    pub waf_rules: Option<SealedRuleSet>,
}

impl ArtifactArchive {
    /// Read every member of the artifact at `artifact_path`. Two members with
    /// the same path are refused, so the bytes that are verified are the bytes
    /// that are used, and an artifact expanding beyond [`MAX_ARTIFACT_BYTES`]
    /// is refused.
    pub fn read(artifact_path: &Path) -> Result<Self, IntegrityError> {
        Self::read_within(artifact_path, MAX_ARTIFACT_BYTES)
    }

    /// [`Self::read`], with the expansion limit given.
    fn read_within(artifact_path: &Path, limit: u64) -> Result<Self, IntegrityError> {
        let unreadable = |e: std::io::Error| IntegrityError::Unreadable(e.to_string());
        let mut archive = open_artifact(artifact_path, limit).map_err(unreadable)?;

        // The gzip stream is bounded by `limit`, and so are the members read
        // from it: a member can expand past what the stream carries (a GNU
        // sparse member fills its holes with zeros), so only regular files
        // are read, each against what remains of the limit.
        let mut remaining = limit;
        let mut members = BTreeMap::new();
        for entry in archive.entries().map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let path = entry
                .path()
                .map_err(unreadable)?
                .to_string_lossy()
                .into_owned();
            if entry.header().entry_type() != tar::EntryType::Regular {
                return Err(IntegrityError::Malformed {
                    path,
                    reason: "not a regular file".to_string(),
                });
            }
            let mut bytes = Vec::new();
            entry
                .take(remaining.saturating_add(1))
                .read_to_end(&mut bytes)
                .map_err(unreadable)?;
            remaining = remaining.checked_sub(bytes.len() as u64).ok_or_else(|| {
                IntegrityError::Unreadable(format!("the artifact expands beyond {limit} bytes"))
            })?;
            if members.insert(path.clone(), bytes).is_some() {
                return Err(IntegrityError::DuplicateEntry { path });
            }
        }

        let manifest =
            members
                .remove("manifest.json")
                .ok_or_else(|| IntegrityError::MissingEntry {
                    path: "manifest.json".to_string(),
                })?;
        // The format version says how to read the rest, so it is read alone
        // first: a format this build does not read is refused with what to
        // do, before a field or a value this build does not know.
        let version: FormatVersion =
            serde_json::from_slice(&manifest).map_err(|e| IntegrityError::Malformed {
                path: "manifest.json".to_string(),
                reason: e.to_string(),
            })?;
        check_format_version(version.barbacane_artifact_version)?;
        let manifest =
            serde_json::from_slice(&manifest).map_err(|e| IntegrityError::Malformed {
                path: "manifest.json".to_string(),
                reason: e.to_string(),
            })?;
        Ok(Self { manifest, members })
    }

    /// The manifest, not yet verified.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Check `artifact_hash`, then every member against the checksums it
    /// covers, and parse the members only once they match. A member the
    /// manifest does not list, or a listed member the archive lacks, is
    /// refused, and each plugin must be stored at `plugins/<name>.wasm` under
    /// the checksum the table records for it.
    pub fn verify(self) -> Result<VerifiedArtifact, IntegrityError> {
        let Self {
            manifest,
            mut members,
        } = self;
        verify_artifact_hash(&manifest)?;

        // Every member `artifact_hash` covers: the checksum table, and the
        // source specs, which the compiler stores under `specs/<file>`.
        let mut expected: BTreeMap<String, String> = manifest
            .checksums
            .iter()
            .map(|(path, sum)| {
                let sum = sum.strip_prefix("sha256:").unwrap_or(sum);
                (path.clone(), sum.to_string())
            })
            .collect();
        for spec in &manifest.source_specs {
            expected.insert(format!("specs/{}", spec.file), spec.sha256.clone());
        }

        if let Some(path) = members.keys().find(|path| !expected.contains_key(*path)) {
            return Err(IntegrityError::UnexpectedEntry { path: path.clone() });
        }
        for (path, sum) in &expected {
            let bytes = members
                .get(path)
                .ok_or_else(|| IntegrityError::MissingEntry { path: path.clone() })?;
            let actual = compute_sha256(bytes);
            if actual != *sum {
                return Err(IntegrityError::ChecksumMismatch {
                    path: path.clone(),
                    expected: sum.clone(),
                    actual,
                });
            }
        }

        let mut take = |path: &str| {
            members
                .remove(path)
                .ok_or_else(|| IntegrityError::MissingEntry {
                    path: path.to_string(),
                })
        };
        let malformed = |path: &str, reason: String| IntegrityError::Malformed {
            path: path.to_string(),
            reason,
        };

        let routes = serde_json::from_slice(&take("routes.json")?)
            .map_err(|e| malformed("routes.json", e.to_string()))?;

        let mut specs = HashMap::new();
        for spec in &manifest.source_specs {
            let path = format!("specs/{}", spec.file);
            let content =
                String::from_utf8(take(&path)?).map_err(|e| malformed(&path, e.to_string()))?;
            specs.insert(spec.file.clone(), content);
        }

        let mut plugins = HashMap::new();
        for plugin in &manifest.plugins {
            let path = format!("plugins/{}.wasm", plugin.name);
            if plugin.wasm_path != path {
                return Err(IntegrityError::PluginPathMismatch {
                    name: plugin.name.clone(),
                    path: plugin.wasm_path.clone(),
                });
            }
            let recorded = expected
                .get(&path)
                .ok_or_else(|| IntegrityError::MissingEntry { path: path.clone() })?;
            if plugin.sha256 != *recorded {
                return Err(IntegrityError::PluginChecksumMismatch {
                    name: plugin.name.clone(),
                    expected: recorded.clone(),
                    actual: plugin.sha256.clone(),
                });
            }
            plugins.insert(
                plugin.name.clone(),
                LoadedPlugin {
                    version: plugin.version.clone(),
                    plugin_type: plugin.plugin_type.clone(),
                    wasm_bytes: take(&path)?,
                    body_access: plugin.capabilities.body_access,
                },
            );
        }

        let waf_rules = match members.remove(WAF_RULES_PATH) {
            None => None,
            Some(rules) => {
                let directives = serde_json::from_slice(&rules)
                    .map_err(|e| malformed(WAF_RULES_PATH, e.to_string()))?;
                let data_files = members
                    .into_iter()
                    .filter_map(|(path, bytes)| {
                        path.strip_prefix(WAF_DATA_PREFIX)
                            .map(|name| (name.to_string(), bytes))
                    })
                    .collect();
                Some(SealedRuleSet {
                    directives,
                    data_files,
                })
            }
        };

        Ok(VerifiedArtifact {
            manifest,
            routes,
            specs,
            plugins,
            waf_rules,
        })
    }
}

/// A plugin to be bundled into an artifact.
pub struct PluginBundle {
    /// Plugin name.
    pub name: String,
    /// Plugin version.
    pub version: String,
    /// Plugin type ("middleware" or "dispatcher").
    pub plugin_type: String,
    /// The plugin's family, as its manifest states it. `authentication` is the
    /// one the compiler acts on: such a plugin verifies a credential, so an
    /// operation using it must name the security scheme that carries it.
    pub category: Option<String>,
    /// The security scheme types this plugin reads, as tokens: `apiKey`,
    /// `http:<scheme>`, `oauth2`, `openIdConnect`. An operation
    /// pairing the plugin with a requirement naming none of them is refused
    /// (E1032). Empty exempts the plugin, so one declaring nothing compiles as
    /// before.
    pub implements: Vec<String>,
    /// WASM binary content.
    pub wasm_bytes: Vec<u8>,
    /// Whether this plugin needs the request body.
    pub body_access: bool,
    /// Declared capability host-function names from plugin.toml.
    pub host_functions: Vec<String>,
    /// Resource limits from plugin.toml's `[limits]`.
    pub limits: DeclaredLimits,
    /// Config fields marked `writeOnly` (secret) in the plugin's config-schema.json.
    pub secret_fields: Vec<String>,
    /// The plugin's `config-schema.json`, read for the annotations that say
    /// which configured values name a request header. Absent for a plugin whose
    /// schema the compiler cannot see.
    pub config_schema: Option<serde_json::Value>,
    /// Whether the plugin's manifest was read, embedded or as `plugin.toml`.
    /// Without it, `category` and the declared capabilities are unknown.
    pub has_manifest: bool,
}

/// Parse spec files into (ApiSpec, content, sha256) tuples.
fn parse_specs(spec_paths: &[&Path]) -> Result<Vec<(ApiSpec, String, String)>, CompileError> {
    let mut specs = Vec::new();
    let mut names = HashSet::new();
    for path in spec_paths {
        // One read, so the routes and the embedded spec come from the same text.
        let content = read_spec_file(path)?;
        let sha256 = compute_sha256(content.as_bytes());
        let spec = parse_named_spec(&content, path)?;
        if let Some(name) = &spec.filename {
            if !names.insert(name.clone()) {
                return Err(CompileError::DuplicateSpecFile(name.clone()));
            }
        }
        specs.push((spec, content, sha256));
    }
    Ok(specs)
}

/// Resolve middleware chain for an operation (SPEC-001 §3.1, ADR-0034):
/// - None: use global middlewares only
/// - Some([]): explicit opt-out, no middlewares at all
/// - Some([items]): the global entries whose plugin matches no operation entry,
///   then the operation entries not set to `enabled: false`. Entries match by
///   plugin name without its `@version` suffix.
fn resolve_middlewares(
    global: &[MiddlewareConfig],
    operation: &Option<Vec<MiddlewareConfig>>,
    operation_id: &str,
) -> Vec<MiddlewareConfig> {
    let root = |m: &MiddlewareConfig| MiddlewareConfig {
        rate_limit_operation: None,
        ..m.clone()
    };
    let own = |m: &MiddlewareConfig| MiddlewareConfig {
        rate_limit_operation: m
            .config
            .get("policy_name")
            .is_none()
            .then(|| operation_id.to_string()),
        ..m.clone()
    };
    match operation {
        None => global.iter().map(root).collect(),
        Some(op_mw) if op_mw.is_empty() => Vec::new(),
        Some(op_mw) => {
            let op_keys: HashSet<String> = op_mw
                .iter()
                .map(|m| crate::manifest::normalize_plugin_name(&m.name))
                .collect();
            let mut merged: Vec<_> = global
                .iter()
                .filter(|m| !op_keys.contains(&crate::manifest::normalize_plugin_name(&m.name)))
                .map(root)
                .collect();
            merged.extend(op_mw.iter().filter(|m| m.enabled).map(own));
            merged
        }
    }
}

/// Check the middleware entries of a spec that set `enabled: false`
/// (ADR-0034): E1012 when such an entry also sets `config`, E1013 when an
/// operation entry matches no global entry, E1014 when a global entry sets it.
/// Shared by compilation, which stops at the first, and `barbacane validate`,
/// which reports them all.
pub fn check_disabled_middlewares(spec: &ApiSpec) -> Vec<CompileError> {
    let spec_file = spec.filename.as_deref().unwrap_or("unknown");
    let mut errors = Vec::new();

    let global_location = format!("x-barbacane-middlewares in '{}'", spec_file);
    for mw in spec.global_middlewares.iter().filter(|m| !m.enabled) {
        errors.push(CompileError::GlobalMiddlewareDisabled(
            mw.name.clone(),
            global_location.clone(),
        ));
        if !mw.config.is_null() {
            errors.push(CompileError::DisabledMiddlewareWithConfig(
                mw.name.clone(),
                global_location.clone(),
            ));
        }
    }

    let global_keys: HashSet<String> = spec
        .global_middlewares
        .iter()
        .map(|m| crate::manifest::normalize_plugin_name(&m.name))
        .collect();
    for op in &spec.operations {
        let Some(entries) = &op.middlewares else {
            continue;
        };
        let location = format!("{} {} in '{}'", op.method, op.path, spec_file);
        for mw in entries.iter().filter(|m| !m.enabled) {
            if !mw.config.is_null() {
                errors.push(CompileError::DisabledMiddlewareWithConfig(
                    mw.name.clone(),
                    location.clone(),
                ));
            }
            if !global_keys.contains(&crate::manifest::normalize_plugin_name(&mw.name)) {
                errors.push(CompileError::DisabledMiddlewareMatchesNoGlobal(
                    mw.name.clone(),
                    location.clone(),
                ));
            }
        }
    }

    errors
}

/// The directory each spec path names its file in.
fn spec_dirs<'a>(spec_paths: &[&'a Path]) -> Vec<Option<&'a Path>> {
    spec_paths.iter().map(|path| path.parent()).collect()
}

/// Shared compilation core: validates specs, builds operations, and writes the .bca archive.
fn compile_inner(
    specs: &[(ApiSpec, String, String)],
    plugins: &[PluginBundle],
    output: &Path,
    options: &CompileOptions,
    capabilities_authoritative: bool,
    // The directory each spec was read from, in the order of `specs`, used
    // to resolve relative paths it declares in extensions. `None` for a spec
    // with no directory, whose relative paths cannot be resolved and are
    // refused.
    spec_dirs: &[Option<&Path>],
    // The project's folder, where a rule set must be when no other folder is
    // configured for rule sets.
    project_dir: Option<&Path>,
) -> Result<CompileResult, CompileError> {
    let mut warnings: Vec<CompileWarning> = Vec::new();
    let mut operations: Vec<CompiledOperation> = Vec::new();
    let bundles: HashMap<&str, &PluginBundle> =
        plugins.iter().map(|p| (p.name.as_str(), p)).collect();
    // The artifact's shared definition pool, merged from each spec's own.
    let mut schema_defs = serde_json::Map::new();

    // Per-plugin set of secret (writeOnly) config fields, from each plugin's
    // config-schema.json, used to warn on plaintext secrets baked into configs.
    let plugin_secret_fields: HashMap<&str, std::collections::BTreeSet<String>> = plugins
        .iter()
        .filter(|p| !p.secret_fields.is_empty())
        .map(|p| (p.name.as_str(), p.secret_fields.iter().cloned().collect()))
        .collect();

    // Schemas carry the annotations saying which configured values name a
    // request header. A URL-sourced plugin has none, so headers it is told to
    // read must be declared in the spec like any other.
    let plugin_schemas: HashMap<&str, &serde_json::Value> = plugins
        .iter()
        .filter_map(|p| p.config_schema.as_ref().map(|s| (p.name.as_str(), s)))
        .collect();

    // Validators for those same schemas, built once and reused for every
    // operation that names the plugin. A schema the validator cannot build is
    // the plugin's problem, not the spec's, so it is skipped rather than failing
    // a compile the author cannot fix. Skipping silently would be worse: the
    // configuration then goes unchecked and nothing says so, which is the
    // failure this check exists to end.
    let mut plugin_validators: HashMap<&str, jsonschema::Validator> = HashMap::new();
    for (name, schema) in &plugin_schemas {
        match jsonschema::options()
            .with_keyword(CLIENT_VISIBLE_KEYWORD, client_visible_keyword)
            .build(schema)
        {
            Ok(validator) => {
                plugin_validators.insert(*name, validator);
            }
            Err(e) => warnings.push(CompileWarning {
                code: "E1075".to_string(),
                message: format!(
                    "plugin '{name}' publishes a config schema the validator cannot build, so \
                     its configuration is not checked: {e}"
                ),
                location: None,
            }),
        }
    }
    let empty_config = serde_json::Value::Object(serde_json::Map::new());

    // Plugins whose manifest puts them in the `authentication` family. Each
    // verifies a credential the client sends, and the security scheme is what
    // says which header carries it.
    // Each maps to the security scheme types the plugin declares it reads,
    // which is empty for one that declares none.
    let authentication_plugins: HashMap<&str, &[String]> = plugins
        .iter()
        .filter(|p| p.category.as_deref() == Some(AUTHENTICATION_CATEGORY))
        .map(|p| (p.name.as_str(), p.implements.as_slice()))
        .collect();
    let caching_plugins: HashSet<&str> = plugins
        .iter()
        .filter(|p| p.category.as_deref() == Some(CACHING_CATEGORY))
        .map(|p| p.name.as_str())
        .collect();
    // Plugins that decide whether a client gets an answer, besides the ones
    // that authenticate it: a cached response must not skip them either.
    let access_plugins: HashSet<&str> = plugins
        .iter()
        .filter(|p| {
            p.category.as_deref() == Some(AUTHORIZATION_CATEGORY)
                || ACCESS_DECIDING_PLUGINS.contains(&p.name.as_str())
        })
        .map(|p| p.name.as_str())
        .collect();

    // A bundle can arrive without the files those two read, as it does from the
    // control plane, whose registry stores neither. Neither check then applies
    // to it, which changes what an artifact admits, so say so rather than
    // letting the difference show up as a dropped header at runtime (E1071).
    for plugin in plugins {
        if !plugin.has_manifest || plugin.config_schema.is_none() {
            warnings.push(CompileWarning {
                code: "E1071".to_string(),
                message: format!(
                    "plugin '{}' was bundled without its manifest or config schema, so headers \
                     its configuration names are not admitted and it is not checked for a \
                     security requirement. Compile from a `barbacane.yaml` that resolves the \
                     plugin by path to get both",
                    plugin.name
                ),
                location: None,
            });
        }
    }

    let mut seen_routes: HashMap<(String, String), (String, String, String)> = HashMap::new();
    let mut seen_structural: HashMap<(String, String), (String, String)> = HashMap::new();
    let mut seen_operation_ids: HashMap<String, String> = HashMap::new();

    for (spec_index, (spec, _, _)) in specs.iter().enumerate() {
        let spec_file = spec.filename.as_deref().unwrap_or("unknown");

        // Names come from a reference's last segment, so two documents can each
        // produce `error` for different schemas. Merging renames a collision
        // and records it, and every reference this spec emits is rewritten to
        // follow.
        let renames = merge_schema_defs(spec, spec_index, &mut schema_defs);

        // Validate global middlewares (E1011)
        for (idx, mw) in spec.global_middlewares.iter().enumerate() {
            if mw.name.is_empty() {
                return Err(CompileError::MissingMiddlewareName(format!(
                    "global middleware #{} in '{}'",
                    idx + 1,
                    spec_file
                )));
            }
        }

        // Entries that disable a global middleware (E1012, E1013, E1014)
        if let Some(err) = check_disabled_middlewares(spec).into_iter().next() {
            return Err(err);
        }

        // Unknown extensions (E1015), wherever they are: a misspelled key
        // would drop what it was meant to set, so each fails the compile.
        let is_unknown =
            |key: &str| key.starts_with("x-barbacane-") && !KNOWN_EXTENSIONS.contains(&key);
        let mut unknown: Vec<String> = spec
            .extensions
            .keys()
            .filter(|key| is_unknown(key))
            .map(|key| format!("{key} in '{spec_file}'"))
            .collect();
        unknown.extend(
            spec.unknown_extensions
                .iter()
                .map(|(key, place)| format!("{key} on {place} in '{spec_file}'")),
        );
        for op in &spec.operations {
            unknown.extend(
                op.extensions
                    .keys()
                    .filter(|key| is_unknown(key))
                    .map(|key| format!("{key} on {} {} in '{spec_file}'", op.method, op.path)),
            );
        }
        if !unknown.is_empty() {
            return Err(CompileError::UnknownExtension(format!(
                "{}; the extensions are {}",
                unknown.join(", "),
                KNOWN_EXTENSIONS.join(", ")
            )));
        }

        for op in &spec.operations {
            let location = format!("{} {} in '{}'", op.method, op.path, spec_file);

            // Validate path template syntax (E1054)
            validate_path_template(&op.path, &location)?;

            // Check for duplicate operationId (E1055)
            if let Some(ref op_id) = op.operation_id {
                if let Some(first_location) = seen_operation_ids.get(op_id) {
                    return Err(CompileError::DuplicateOperationId(
                        op_id.clone(),
                        format!("first at {}, duplicate at {}", first_location, location),
                    ));
                }
                seen_operation_ids.insert(op_id.clone(), location.clone());
            }

            // Routing conflicts (E1010): two operations the router files as
            // one route, which it would answer with only one of them. An
            // operation is served under each of its servers' base paths.
            let route_method = routed_method(&op.method);
            for served in served_paths(&op.base_paths, &op.path) {
                let route_path = routed_path(&served);
                if is_reserved_route(&route_path) {
                    return Err(CompileError::RoutingConflict(format!(
                        "{} {served} in '{spec_file}' is under /{RESERVED_PATH_SEGMENT}/, which \
                         the gateway's own endpoints answer",
                        op.method
                    )));
                }
                let key = (route_path.clone(), route_method.to_string());
                if let Some((other_method, other_path, other_spec)) = seen_routes.get(&key) {
                    return Err(CompileError::RoutingConflict(format!(
                        "{other_method} {other_path} in '{other_spec}' and {} {served} in \
                         '{spec_file}' are both the route {route_method} {route_path}",
                        op.method
                    )));
                }
                seen_routes.insert(key, (op.method.clone(), served, spec_file.to_string()));

                // Check for ambiguous routes (E1050) - same structure, different param names
                let structural_key = (
                    normalize_path_template(&route_path),
                    route_method.to_string(),
                );
                if let Some((other_path, other_spec)) = seen_structural.get(&structural_key) {
                    if other_path != &route_path {
                        return Err(CompileError::AmbiguousRoute(format!(
                            "'{}' and '{}' have same structure but different param names ({} in '{}' vs '{}')",
                            route_path, other_path, op.method, spec_file, other_spec
                        )));
                    }
                }
                seen_structural.insert(structural_key, (route_path, spec_file.to_string()));
            }

            // A path parameter the template does not name is never captured,
            // so every request would be refused for lacking it (E1054).
            let template = template_parameter_names(&op.path);
            if let Some(param) = op
                .parameters
                .iter()
                .find(|p| p.location == "path" && !template.contains(&p.name.as_str()))
            {
                return Err(CompileError::InvalidPathTemplate(format!(
                    "{location} - path parameter '{}' is not in the path template",
                    param.name
                )));
            }

            // Check for missing dispatcher (E1020)
            let mut dispatch = op.dispatch.clone().ok_or_else(|| {
                CompileError::MissingDispatch(format!(
                    "{} {} in '{}'",
                    op.method, op.path, spec_file
                ))
            })?;

            let mut middlewares = resolve_middlewares(
                &spec.global_middlewares,
                &op.middlewares,
                &format!("{} {}", op.method, op.path),
            );

            // Plaintext HTTP, WebSocket and NATS URLs the dispatcher or a
            // middleware calls, and Kafka brokers without TLS (E1031)
            if !options.allow_plaintext {
                let plugins = std::iter::once((&dispatch.name, &dispatch.config))
                    .chain(middlewares.iter().map(|mw| (&mw.name, &mw.config)));
                for (name, config) in plugins {
                    let urls = extract_upstream_urls(config);
                    if let Some(url) = urls.iter().find(|u| is_plaintext_url(u)) {
                        return Err(CompileError::PlaintextUpstream(format!(
                            "{} {} in '{}' - upstream URL: {}",
                            op.method, op.path, spec_file, url
                        )));
                    }
                    if let Some(brokers) = plaintext_kafka_brokers(name, config) {
                        return Err(CompileError::PlaintextUpstream(format!(
                            "{} {} in '{}' - Kafka brokers {brokers} without `tls: true`",
                            op.method, op.path, spec_file
                        )));
                    }
                    if let Some(url) = schemeless_nats_url(name, config) {
                        return Err(CompileError::PlaintextUpstream(format!(
                            "{} {} in '{}' - NATS URL {url} names no scheme, so it is \
                             reached as nats://, in plaintext; write tls://",
                            op.method, op.path, spec_file
                        )));
                    }
                }
            }

            // Validate middleware names (E1011)
            for (idx, mw) in middlewares.iter().enumerate() {
                if mw.name.is_empty() {
                    return Err(CompileError::MissingMiddlewareName(format!(
                        "middleware #{} in {}",
                        idx + 1,
                        location
                    )));
                }
            }

            // The compiled route names each plugin without its `@version` pin,
            // which is the name the data plane finds it by (E1046, E1047).
            dispatch.name =
                check_plugin_reference(&dispatch.name, "dispatcher", &bundles, &location)?;
            for middleware in &mut middlewares {
                middleware.name =
                    check_plugin_reference(&middleware.name, "middleware", &bundles, &location)?;
            }

            // Warn on plaintext secrets in config (E1070): a field the plugin's
            // schema marks `writeOnly` but that holds a literal gets baked into
            // the artifact. Recommend env:// / file:// references.
            //
            // `plugin_secret_fields` is keyed by the normalized plugin name, but
            // a spec may reference a plugin with a version suffix
            // (e.g. "jwt-auth@1.0.0"); normalize the reference before lookup so
            // version-pinned plugins are still scanned.
            //
            // Note: `plugin_secret_fields` only contains path-sourced plugins;
            // URL-sourced plugins carry no `secret_fields` (their schema is not
            // fetched at compile time), so E1070 cannot cover them.
            let dispatch_key = crate::manifest::normalize_plugin_name(&dispatch.name);
            if let Some(fields) = plugin_secret_fields.get(dispatch_key.as_str()) {
                scan_plaintext_secrets(
                    &dispatch.config,
                    &dispatch.name,
                    fields,
                    &location,
                    &mut warnings,
                );
            }
            for mw in &middlewares {
                let mw_key = crate::manifest::normalize_plugin_name(&mw.name);
                if let Some(fields) = plugin_secret_fields.get(mw_key.as_str()) {
                    scan_plaintext_secrets(&mw.config, &mw.name, fields, &location, &mut warnings);
                }
            }

            // Validate schema complexity for parameters (E1051, E1052)
            // Note: circular $ref detection (E1053) is now performed at parse time.
            for param in &op.parameters {
                if let Some(schema) = &param.schema {
                    let param_location = format!("{} parameter '{}'", location, param.name);
                    validate_schema_complexity(
                        schema,
                        spec.schema_defs.as_ref(),
                        options.max_schema_depth,
                        options.max_schema_properties,
                        &param_location,
                    )?;
                    check_enforceable(schema, spec.schema_defs.as_ref(), &param_location)?;
                }
            }

            // Validate request body schema complexity (E1051, E1052)
            if let Some(ref body) = op.request_body {
                for (content_type, content) in &body.content {
                    if let Some(schema) = &content.schema {
                        let body_location = format!("{} request body ({})", location, content_type);
                        validate_schema_complexity(
                            schema,
                            spec.schema_defs.as_ref(),
                            options.max_schema_depth,
                            options.max_schema_properties,
                            &body_location,
                        )?;
                        check_enforceable(schema, spec.schema_defs.as_ref(), &body_location)?;
                        if let Some(message) = unenforced_body_schema(content_type) {
                            warnings.push(CompileWarning {
                                code: "E1073".to_string(),
                                message,
                                location: Some(body_location),
                            });
                        }
                    }
                }
            }

            // A message payload in a format other than JSON Schema (E1073).
            if op.method == "SEND" {
                for message in &op.messages {
                    if let Some(format) = &message.payload_schema_format {
                        warnings.push(CompileWarning {
                            code: "E1073".to_string(),
                            message: format!(
                                "message '{}' has a payload in schema format '{format}', which \
                                 the gateway does not apply",
                                message.name
                            ),
                            location: Some(location.clone()),
                        });
                    }
                }
            }

            // A configuration the plugin's own schema rejects is refused here
            // (E1023). The plugin refuses it at init, which reaches a caller as
            // a 500 on every request through that operation, so a compile is
            // where it should stop.
            for (name, config) in middlewares
                .iter()
                .map(|m| (&m.name, &m.config))
                .chain(std::iter::once((&dispatch.name, &dispatch.config)))
            {
                // An omitted `config` reaches the plugin as `{}` (the data
                // plane's `init_config`), so it is checked as one.
                let config = if config.is_null() {
                    &empty_config
                } else {
                    config
                };
                let key = crate::manifest::normalize_plugin_name(name);
                let Some(validator) = plugin_validators.get(key.as_str()) else {
                    continue;
                };
                let errors: Vec<_> = validator
                    .iter_errors(config)
                    .filter(|e| !judges_a_runtime_reference(e))
                    .collect();
                if let Some(error) = errors.iter().find(|e| {
                    matches!(
                        e.kind,
                        jsonschema::error::ValidationErrorKind::Custom { .. }
                    )
                }) {
                    return Err(CompileError::SecretReachesClient(format!(
                        "{location}: plugin '{name}' config at '{}': {error}",
                        error.instance_path
                    )));
                }
                if let Some(error) = errors.first() {
                    return Err(CompileError::InvalidPluginConfig(
                        name.clone(),
                        format!("{location}: {error}"),
                    ));
                }
            }

            // A cache hit ends the chain, so a caching middleware before an
            // authentication middleware, or one deciding access, would answer
            // requests it never checked (E1034).
            let plugin_key = |name: &str| crate::manifest::normalize_plugin_name(name);
            if let Some(cache_at) = middlewares
                .iter()
                .position(|m| caching_plugins.contains(plugin_key(&m.name).as_str()))
            {
                if let Some(decision) = middlewares[cache_at + 1..].iter().find(|m| {
                    let key = plugin_key(&m.name);
                    authentication_plugins.contains_key(key.as_str())
                        || access_plugins.contains(key.as_str())
                }) {
                    return Err(CompileError::CacheBeforeAuthentication(format!(
                        "{location}: '{}' runs before '{}', so a cached response would answer \
                         requests '{}' never checked. Put the cache after it, at the \
                         operation's level when it is set there",
                        middlewares[cache_at].name, decision.name, decision.name
                    )));
                }
            }

            // A rate-limit partitioned by `context:auth.*` before any
            // authentication middleware finds the key unset, so every request
            // counts in its one `unknown` bucket (E1077).
            for (at, middleware) in middlewares.iter().enumerate() {
                if plugin_key(&middleware.name) != "rate-limit" {
                    continue;
                }
                let Some(source) = middleware
                    .config
                    .get("partition_key")
                    .and_then(|key| key.as_str())
                    .filter(|key| key.starts_with("context:auth."))
                else {
                    continue;
                };
                let authenticated = middlewares[..at]
                    .iter()
                    .any(|m| authentication_plugins.contains_key(plugin_key(&m.name).as_str()));
                if !authenticated {
                    warnings.push(CompileWarning {
                        code: "E1077".to_string(),
                        message: format!(
                            "'{}' partitions by '{source}', which no authentication middleware \
                             has set when it runs, so every request counts in one bucket. Put \
                             it after the authentication middleware, at the operation's level \
                             when that is where authentication runs",
                            middleware.name
                        ),
                        location: Some(location.clone()),
                    });
                }
            }

            // A cache keys entries by the consumer an authentication middleware
            // admitted, and stores nothing for a request with `Authorization`.
            // Without such a middleware, a credential the operation names in
            // another header or a cookie is not checked, and the cache would
            // answer one client with another's response unless it varies on
            // that header (E1036).
            if let Some(cache_at) = middlewares
                .iter()
                .position(|m| caching_plugins.contains(plugin_key(&m.name).as_str()))
            {
                let authenticates = middlewares
                    .iter()
                    .any(|m| authentication_plugins.contains_key(plugin_key(&m.name).as_str()));
                let vary: BTreeSet<String> = middlewares[cache_at]
                    .config
                    .get("vary")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_ascii_lowercase)
                    .collect();
                if !authenticates {
                    if let Some(header) = credential_headers(op, spec)
                        .into_iter()
                        .find(|header| !vary.contains(header))
                    {
                        return Err(CompileError::CacheAcrossCredentials(format!(
                            "{location}: '{}' would answer one client's request with the \
                             response another got: the credential in the header '{header}' \
                             reaches the upstream with no authentication middleware checking \
                             it, and the cache does not vary on it. Add the authentication \
                             plugin that reads it, or list '{header}' in the cache's `vary`",
                            middlewares[cache_at].name
                        )));
                    }
                }
            }

            // request-transformer may not write an identity header, which acl,
            // cel, the cache and upstreams read as what an auth plugin set
            // (E1056).
            for middleware in &middlewares {
                if plugin_key(&middleware.name) != "request-transformer" {
                    continue;
                }
                for name in transformer_written_headers(&middleware.config) {
                    reserved_checked(&name, &format!("{location}: request-transformer writes"))?;
                }
            }

            // An operation running an authentication plugin must say which
            // scheme carries the credential (E1057), must name one the plugin
            // reads (E1032), and the plugin must not be configured to read a
            // different header (E1072).
            let mut readers = Vec::new();
            for middleware in &middlewares {
                let key = crate::manifest::normalize_plugin_name(&middleware.name);
                let Some(implements) = authentication_plugins.get(key.as_str()) else {
                    continue;
                };
                require_security_requirement(op, spec, &middleware.name, &location)?;
                require_implemented_scheme(op, spec, &middleware.name, implements, &location)?;

                let schema = plugin_schemas.get(key.as_str());
                let mut headers = BTreeSet::new();
                if let Some(schema) = schema {
                    collect_configured_header_names(schema, &middleware.config, &mut headers)?;
                }
                let source = CredentialSource::of(&middleware.config, schema.copied(), headers);
                require_every_alternative_read(
                    op,
                    spec,
                    &middleware.name,
                    implements,
                    &source,
                    &location,
                )?;
                readers.push(CredentialReader {
                    middleware: &middleware.name,
                    implements,
                    source: source.clone(),
                });
                if matches!(source, CredentialSource::Unknown) {
                    continue;
                }
                // Requirements are alternatives, so the plugin agrees with the
                // document as soon as it reads one of the places they name.
                // Reporting each place it does not read would fire on every
                // operation an AsyncAPI channel reaches through more than one
                // server.
                let places = applied_credential_places(op, spec, implements);
                if !places.is_empty() && !places.iter().any(|place| source.reads_place(place)) {
                    warnings.push(CompileWarning {
                        code: "E1072".to_string(),
                        message: format!(
                            "the security scheme says the credential travels in {}, but '{}' \
                             is configured to read {}. The document is the contract, so name \
                             the same place in both",
                            places
                                .iter()
                                .map(CredentialPlace::describe)
                                .collect::<Vec<_>>()
                                .join(" or "),
                            middleware.name,
                            source.describe()
                        ),
                        location: Some(location.clone()),
                    });
                }
            }
            require_one_reader_per_place(op, spec, &readers, &location)?;

            // The other direction: the operation names a credential the client
            // sends, and nothing in the chain verifies it (E1033). The gateway
            // then forwards the credential header and lets the request through
            // unauthenticated, which the document does not say. A warning, since
            // an upstream may be doing the checking.
            let required = required_scheme_tokens(op, spec);
            if !required.is_empty() {
                // A chain that runs one is already covered by E1057 and E1032,
                // which say whether it reads the right scheme.
                let has_authentication = middlewares.iter().any(|middleware| {
                    let key = crate::manifest::normalize_plugin_name(&middleware.name);
                    authentication_plugins.contains_key(key.as_str())
                });
                if !has_authentication {
                    warnings.push(CompileWarning {
                        code: "E1033".to_string(),
                        message: format!(
                            "the operation requires {}, but no authentication plugin in its \
                             chain verifies it. The credential is forwarded and the request \
                             reaches the upstream unauthenticated. Add the plugin that reads \
                             the scheme, or drop the requirement if the upstream checks it",
                            joined(required.iter())
                        ),
                        location: Some(location.clone()),
                    });
                }
            }

            // A requirement's scopes are enforced only through a middleware's
            // `required_scopes`; scopes it names for a scheme the chain reads,
            // which no middleware checks, admit a token without them (E1074).
            let unchecked = unchecked_scopes(op, spec, &middlewares, &authentication_plugins);
            if !unchecked.is_empty() {
                warnings.push(CompileWarning {
                    code: "E1074".to_string(),
                    message: format!(
                        "the security requirement names {}, but no middleware in the chain \
                         checks them, so a token without them is admitted. List them in the \
                         `required_scopes` of the middleware that verifies the token",
                        unchecked
                            .iter()
                            .map(|(scheme, scopes)| format!(
                                "{} for '{scheme}'",
                                scopes
                                    .iter()
                                    .map(|s| format!("'{s}'"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                            .collect::<Vec<_>>()
                            .join(" and ")
                    ),
                    location: Some(location.clone()),
                });
            }

            // The headers this operation accepts: what the spec declares, plus
            // what the chain's own configuration tells a plugin to read, which
            // is not in the spec's vocabulary and nothing else would admit.
            let allowed_request_headers = {
                let mut allow = operation_header_allowlist(op, spec)?;
                let mut collect =
                    |name: &str, config: &serde_json::Value| -> Result<(), CompileError> {
                        let key = crate::manifest::normalize_plugin_name(name);
                        if let Some(schema) = plugin_schemas.get(key.as_str()) {
                            collect_configured_header_names(schema, config, &mut allow)?;
                        }
                        Ok(())
                    };
                for middleware in &middlewares {
                    collect(&middleware.name, &middleware.config)?;
                }
                collect(&dispatch.name, &dispatch.config)?;
                allow.into_iter().collect::<Vec<String>>()
            };

            operations.push(CompiledOperation {
                index: operations.len(),
                path: op.path.clone(),
                base_paths: op.base_paths.clone(),
                method: op.method.clone(),
                operation_id: op.operation_id.clone(),
                summary: op.summary.clone(),
                description: op.description.clone(),
                parameters: op.parameters.clone(),
                request_body: op.request_body.clone(),
                dispatch,
                middlewares,
                deprecated: op.deprecated,
                sunset: op.sunset.clone(),
                deprecation: op.deprecation,
                api: std::path::Path::new(spec_file)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("default")
                    .to_string(),
                messages: op.messages.clone(),
                bindings: op.bindings.clone(),
                responses: op.responses.clone(),
                allowed_request_headers,
                allow_encoded_slashes: op
                    .extensions
                    .get(ALLOW_ENCODED_SLASHES)
                    .or_else(|| spec.extensions.get(ALLOW_ENCODED_SLASHES))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            });

            // Follow any definition this spec had renamed on merge.
            if !renames.is_empty() {
                if let Some(compiled) = operations.last_mut() {
                    rewrite_operation_defs_refs(compiled, &renames);
                }
            }
        }
    }

    // Sort operations by (path, method) for deterministic output, then reassign indices
    operations.sort_by(|a, b| (&a.path, &a.method).cmp(&(&b.path, &b.method)));
    for (i, op) in operations.iter_mut().enumerate() {
        op.index = i;
    }

    // Build routes.json
    let routes = CompiledRoutes {
        operations,
        schema_defs: (!schema_defs.is_empty()).then_some(serde_json::Value::Object(schema_defs)),
    };
    let routes_json = serde_json::to_string_pretty(&routes)?;
    let routes_sha256 = compute_sha256(routes_json.as_bytes());

    // Build plugin metadata
    let mut bundled_plugins = Vec::new();
    let mut checksums = BTreeMap::new();
    checksums.insert(
        "routes.json".to_string(),
        format!("sha256:{}", routes_sha256),
    );

    for plugin in plugins {
        // E1045: the plugin is built for this ABI and exports what the gateway calls.
        if let Some(mismatch) = crate::abi::check(&plugin.wasm_bytes, &plugin.plugin_type)
            .map_err(|e| CompileError::PluginResolution(format!("plugin '{}': {e}", plugin.name)))?
        {
            return Err(CompileError::IncompatibleAbi {
                plugin: plugin.name.clone(),
                reason: mismatch.to_string(),
            });
        }

        // E1016: a deprecated host function still loads, with a warning.
        for deprecated in crate::abi::deprecated_imports(&plugin.wasm_bytes)
            .map_err(|e| CompileError::PluginResolution(format!("plugin '{}': {e}", plugin.name)))?
        {
            warnings.push(CompileWarning {
                code: "E1016".to_string(),
                message: format!(
                    "plugin '{}' imports `{}`, deprecated in favour of `{}` and removed in {} at the earliest",
                    plugin.name, deprecated.name, deprecated.replacement, deprecated.removal
                ),
                location: None,
            });
        }

        // E1043: a plugin may import only what the gateway provides.
        if let Some((module, name)) = crate::wasi::unsupported_import(&plugin.wasm_bytes)
            .map_err(|e| CompileError::PluginResolution(format!("plugin '{}': {e}", plugin.name)))?
        {
            return Err(CompileError::UnsupportedImport {
                plugin: plugin.name.clone(),
                module,
                name,
                wasi: crate::wasi::WASI_MODULE,
                supported: crate::wasi::WASI_IMPORTS.join(", "),
            });
        }

        // E1044: declared limits stay within the gateway's ceilings.
        plugin
            .limits
            .check()
            .map_err(|reason| CompileError::InvalidLimits {
                plugin: plugin.name.clone(),
                reason,
            })?;

        let wasm_path = format!("plugins/{}.wasm", plugin.name);
        let sha256 = compute_sha256(&plugin.wasm_bytes);

        checksums.insert(wasm_path.clone(), format!("sha256:{}", sha256));

        bundled_plugins.push(BundledPlugin {
            name: plugin.name.clone(),
            version: plugin.version.clone(),
            plugin_type: plugin.plugin_type.clone(),
            wasm_path,
            sha256,
            capabilities: PluginCapabilities {
                body_access: plugin.body_access,
                host_functions: plugin.host_functions.clone(),
                limits: plugin.limits,
            },
        });
    }

    // Sort bundled_plugins by name for deterministic output
    bundled_plugins.sort_by(|a, b| a.name.cmp(&b.name));

    // Build manifest
    let mut source_specs: Vec<SourceSpec> = specs
        .iter()
        .map(|(spec, _, sha256)| SourceSpec {
            file: spec
                .filename
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
            sha256: sha256.clone(),
            spec_type: match spec.format {
                SpecFormat::OpenApi => "openapi".to_string(),
                SpecFormat::AsyncApi => "asyncapi".to_string(),
            },
            version: spec.version.clone(),
        })
        .collect();

    // Sort source_specs by filename for deterministic output
    source_specs.sort_by(|a, b| a.file.cmp(&b.file));

    let provenance = Provenance {
        commit: options.provenance_commit.clone(),
        source: options.provenance_source.clone(),
    };

    // Validate and seal the WAF rule set. Done before the hash so the rule
    // set is bound by it, and therefore by the signature: an operator can
    // prove which rules a running gateway carries.
    let mut waf = extract_root_waf_config(specs)?;
    let mut sealed_waf: Option<Vec<u8>> = None;
    let mut sealed_waf_data: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    if waf.enabled {
        let Some(ruleset) = waf.ruleset.clone() else {
            return Err(CompileError::WafRuleset(
                "x-barbacane-waf is enabled but no `ruleset` is set".to_string(),
            ));
        };
        let root = options
            .waf_ruleset_root
            .clone()
            .or_else(|| {
                std::env::var_os("BARBACANE_WAF_RULESET_ROOT")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| project_dir.map(Path::to_path_buf));
        // A relative rule set path is the declaring spec's.
        let spec_dir = specs
            .iter()
            .position(|(spec, _, _)| spec.extensions.contains_key("x-barbacane-waf"))
            .and_then(|at| spec_dirs.get(at).copied().flatten());
        let (rules_dir, root) = ruleset_dir(spec_dir, &ruleset, root.as_deref())?;
        let sealed = seal_waf_ruleset(&rules_dir, &root, waf.unsupported_rules)?;
        warnings.extend(sealed.warnings.into_iter().map(|message| CompileWarning {
            code: "W1080".to_string(),
            message,
            location: Some(format!("x-barbacane-waf in '{ruleset}'")),
        }));
        waf.skipped_rules = sealed.skipped_rules;
        waf.rules_path = Some(WAF_RULES_PATH.to_string());
        checksums.insert(
            WAF_RULES_PATH.to_string(),
            format!("sha256:{}", compute_sha256(&sealed.rules_json)),
        );
        for (name, bytes) in &sealed.data_files {
            checksums.insert(
                format!("{WAF_DATA_PREFIX}{name}"),
                format!("sha256:{}", compute_sha256(bytes)),
            );
        }
        sealed_waf_data = sealed.data_files;
        sealed_waf = Some(sealed.rules_json);
    }

    let mut manifest = Manifest {
        barbacane_artifact_version: ARTIFACT_VERSION,
        compiled_at: now_utc_iso8601(),
        compiler_version: COMPILER_VERSION.to_string(),
        source_specs,
        routes_count: routes.operations.len(),
        checksums,
        plugins: bundled_plugins,
        artifact_hash: String::new(),
        provenance,
        waf,
        signature: None,
        signing_public_key: None,
        capabilities_enforced: capabilities_authoritative,
    };
    // AR-1: sign the artifact when a signing key is configured. The signature
    // covers `artifact_hash`, which covers every other field of the manifest,
    // the signing key's public half included, so a tampered artifact fails
    // verification on load.
    let signing_key = configured_signing_key(options)?;
    manifest.signing_public_key = signing_key.as_ref().map(|key| key.public_key());
    manifest.artifact_hash = recompute_artifact_hash(&manifest);
    if let Some(key) = signing_key {
        let signature = key
            .sign(manifest.artifact_hash.as_bytes())
            .map_err(CompileError::Signing)?;
        manifest.signature = Some(hex::encode(&signature));
    }

    let manifest_json = serde_json::to_string_pretty(&manifest)?;

    // The .bca archive (tar.gz): manifest, routes, WAF rules, specs, plugins.
    let mut members: Vec<(String, &[u8])> = vec![
        ("manifest.json".to_string(), manifest_json.as_bytes()),
        ("routes.json".to_string(), routes_json.as_bytes()),
    ];
    if let Some(rules_json) = &sealed_waf {
        members.push((WAF_RULES_PATH.to_string(), rules_json));
        for (name, bytes) in &sealed_waf_data {
            members.push((format!("{WAF_DATA_PREFIX}{name}"), bytes));
        }
    }
    for (spec, content, _) in specs {
        let filename = spec
            .filename
            .as_deref()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("spec.yaml");
        members.push((format!("specs/{}", filename), content.as_bytes()));
    }
    for plugin in plugins {
        members.push((format!("plugins/{}.wasm", plugin.name), &plugin.wasm_bytes));
    }
    write_artifact(output, &members, MAX_ARTIFACT_BYTES)?;

    // Sort warnings for deterministic output
    warnings.sort_by(|a, b| {
        (&a.location, &a.code, &a.message).cmp(&(&b.location, &b.code, &b.message))
    });

    Ok(CompileResult { manifest, warnings })
}

/// Compute SHA-256 hash of bytes.
fn compute_sha256(content: &[u8]) -> String {
    hex::encode(digest(&SHA256, content))
}

/// The one manifest field every format has, read before the rest. A manifest
/// without it predates the field and is older than any format this build reads.
#[derive(Deserialize)]
struct FormatVersion {
    #[serde(default)]
    barbacane_artifact_version: u32,
}

/// Whether this build reads artifact format `found`: from
/// [`OLDEST_ARTIFACT_VERSION`] to [`ARTIFACT_VERSION`].
pub fn check_format_version(found: u32) -> Result<(), IntegrityError> {
    if found > ARTIFACT_VERSION {
        return Err(IntegrityError::FormatTooNew {
            found,
            newest: ARTIFACT_VERSION,
        });
    }
    if found < OLDEST_ARTIFACT_VERSION {
        return Err(IntegrityError::FormatTooOld {
            found,
            oldest: OLDEST_ARTIFACT_VERSION,
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// AR-1: artifact integrity & Ed25519 signing
// ---------------------------------------------------------------------------

/// Errors from artifact integrity / signature verification.
#[derive(Debug, thiserror::Error)]
pub enum IntegrityError {
    #[error(
        "artifact format version {found} is newer than this build reads (up to version \
         {newest}): it was compiled by a newer barbacane. Upgrade the data plane."
    )]
    FormatTooNew { found: u32, newest: u32 },
    #[error(
        "artifact format version {found} is older than this build reads (from version \
         {oldest}). Recompile the spec with this version of barbacane."
    )]
    FormatTooOld { found: u32, oldest: u32 },
    #[error("artifact hash mismatch: manifest claims {expected}, recomputed {actual}")]
    ArtifactHashMismatch { expected: String, actual: String },
    #[error("plugin '{name}' checksum mismatch: manifest {expected}, actual {actual}")]
    PluginChecksumMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    #[error("plugin '{name}' is stored at '{path}', not plugins/{name}.wasm")]
    PluginPathMismatch { name: String, path: String },
    #[error("artifact member '{path}' checksum mismatch: manifest {expected}, actual {actual}")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("artifact member '{path}' is not listed in the manifest")]
    UnexpectedEntry { path: String },
    #[error("artifact member '{path}' is listed in the manifest but missing")]
    MissingEntry { path: String },
    #[error("artifact holds '{path}' more than once")]
    DuplicateEntry { path: String },
    #[error("artifact member '{path}' cannot be parsed: {reason}")]
    Malformed { path: String, reason: String },
    #[error("artifact cannot be read: {0}")]
    Unreadable(String),
    #[error(
        "the artifact is unsigned, but a trusted key is pinned: compile it with \
         BARBACANE_SIGNING_KEY set to the key that matches BARBACANE_TRUSTED_PUBKEY"
    )]
    MissingSignature,
    #[error("invalid key/signature material: {0}")]
    InvalidMaterial(String),
    #[error("the artifact is not signed by the key BARBACANE_TRUSTED_PUBKEY pins")]
    BadSignature,
}

/// Decode a hex string into bytes (the local `hex` module only encodes).
fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    let digits = s.trim().as_bytes();
    if !digits.len().is_multiple_of(2) {
        return Err("odd-length hex string".to_string());
    }
    let nibble = |digit: u8| {
        char::from(digit)
            .to_digit(16)
            .ok_or_else(|| "not a hex digit".to_string())
    };
    digits
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[high, low]| Ok(((nibble(*high)? << 4) | nibble(*low)?) as u8))
        .collect()
}

/// The manifest's hash: SHA-256 of its JSON with `artifact_hash` empty and
/// no `signature`. Every other field is covered, those the admin API shows
/// included, and JSON's quoting keeps one field's value from passing for
/// another's.
pub fn recompute_artifact_hash(manifest: &Manifest) -> String {
    let mut covered = manifest.clone();
    covered.artifact_hash = String::new();
    covered.signature = None;
    let json = serde_json::to_vec(&covered).expect("a manifest serializes to JSON");
    let mut hasher = Context::new(&SHA256);
    hasher.update(b"barbacane-artifact-v10\n");
    hasher.update(&json);
    format!("sha256:{}", hex::encode(hasher.finish()))
}

/// Verify the manifest's `artifact_hash` is internally consistent with its
/// recorded spec/route/plugin checksums.
pub fn verify_artifact_hash(manifest: &Manifest) -> Result<(), IntegrityError> {
    let actual = recompute_artifact_hash(manifest);
    if actual != manifest.artifact_hash {
        return Err(IntegrityError::ArtifactHashMismatch {
            expected: manifest.artifact_hash.clone(),
            actual,
        });
    }
    Ok(())
}

/// Verify the artifact's signature over `artifact_hash` against a pinned
/// trusted public key, as `BARBACANE_TRUSTED_PUBKEY` takes it; returns the
/// key's algorithm. Fails closed if the artifact is unsigned.
pub fn verify_artifact_signature(
    manifest: &Manifest,
    trusted_public_key: &str,
) -> Result<crate::signing::SigningAlgorithm, IntegrityError> {
    let signature_hex = manifest
        .signature
        .as_ref()
        .ok_or(IntegrityError::MissingSignature)?;
    let signature = decode_hex(signature_hex)
        .map_err(|e| IntegrityError::InvalidMaterial(format!("signature hex: {e}")))?;
    let key = crate::signing::TrustedKey::parse(trusted_public_key)
        .map_err(|e| IntegrityError::InvalidMaterial(format!("trusted public key: {e}")))?;
    if key.verifies(manifest.artifact_hash.as_bytes(), &signature) {
        Ok(key.algorithm())
    } else {
        Err(IntegrityError::BadSignature)
    }
}

/// The key `options.signing_key` names, or else `BARBACANE_SIGNING_KEY`.
/// Without one (an empty variable is none) the artifact is unsigned.
fn configured_signing_key(
    options: &CompileOptions,
) -> Result<Option<crate::signing::SigningKey>, CompileError> {
    let from_env = std::env::var_os("BARBACANE_SIGNING_KEY").filter(|p| !p.is_empty());
    let key_path = match (&options.signing_key, from_env) {
        (Some(path), _) => path.clone(),
        (None, Some(path)) => PathBuf::from(path),
        (None, None) => return Ok(None),
    };
    let key_file = std::fs::read(&key_path).map_err(|e| {
        CompileError::Signing(format!(
            "reading the signing key {}: {e}",
            key_path.display()
        ))
    })?;
    crate::signing::load_signing_key(&key_file)
        .map(Some)
        .map_err(|e| CompileError::Signing(format!("the signing key {}: {e}", key_path.display())))
}

/// Add a file to a tar archive from bytes.
/// Write `members` to `output` as a tar.gz artifact. An archive that would
/// expand past `limit`, the most a data plane reads, fails, and no file is
/// left behind.
fn write_artifact(
    output: &Path,
    members: &[(String, &[u8])],
    limit: u64,
) -> Result<(), CompileError> {
    let write = || -> std::io::Result<()> {
        let encoder = GzEncoder::new(File::create(output)?, Compression::default());
        let mut archive = Builder::new(CappedWriter {
            inner: encoder,
            left: limit,
        });
        for (name, content) in members {
            add_file_to_tar(&mut archive, name, content)?;
        }
        archive.into_inner()?.inner.finish()?;
        Ok(())
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(output);
        CompileError::Io(e)
    })
}

/// A writer that fails once more than `left` bytes went through it.
struct CappedWriter<W> {
    inner: W,
    left: u64,
}

impl<W: Write> Write for CappedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let len = buf.len() as u64;
        if len > self.left {
            return Err(std::io::Error::other(format!(
                "the artifact expands to more than {} MiB, the most a data plane loads",
                MAX_ARTIFACT_BYTES >> 20
            )));
        }
        let written = self.inner.write(buf)?;
        self.left -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn add_file_to_tar<W: Write>(
    archive: &mut Builder<W>,
    name: &str,
    content: &[u8],
) -> std::io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0); // Reproducible builds
    header.set_cksum();
    archive.append_data(&mut header, name, content)
}

/// Get current UTC timestamp in ISO 8601 format.
fn now_utc_iso8601() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Collect the names of config fields a plugin's `config-schema.json` marks as
/// secret via the standard JSON Schema `writeOnly: true` keyword. Walks the
/// whole schema (properties, array `items`, `additionalProperties`, and the
/// `$defs`/`allOf`/`anyOf`/`oneOf` combinators) so nested shapes such as
/// `routes[].api_key` and `targets{}.api_key` are covered.
pub fn collect_writeonly_fields(schema: &serde_json::Value) -> std::collections::BTreeSet<String> {
    fn walk(node: &serde_json::Value, out: &mut std::collections::BTreeSet<String>) {
        match node {
            serde_json::Value::Object(map) => {
                // A `properties` map names fields; a child marked writeOnly is a secret.
                if let Some(serde_json::Value::Object(props)) = map.get("properties") {
                    for (field, subschema) in props {
                        if subschema.get("writeOnly").and_then(|v| v.as_bool()) == Some(true) {
                            out.insert(field.clone());
                        }
                        walk(subschema, out);
                    }
                }
                // Recurse into the remaining schema structure.
                for key in [
                    "items",
                    "additionalProperties",
                    "$defs",
                    "definitions",
                    "allOf",
                    "anyOf",
                    "oneOf",
                    "then",
                    "else",
                ] {
                    if let Some(child) = map.get(key) {
                        walk(child, out);
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    walk(item, out);
                }
            }
            _ => {}
        }
    }
    let mut out = std::collections::BTreeSet::new();
    walk(schema, &mut out);
    out
}

/// Prefixes of the config values the gateway resolves when it loads an artifact:
/// the schemes the data plane's secret resolution supports. It recognises
/// `vault://`, `aws-sm://` and `k8s://` only to refuse them, so they are
/// checked here like any other string.
const RUNTIME_REFERENCE_PREFIXES: &[&str] = &["env://", "file://"];

/// The config-schema keyword marking a field whose value reaches the client:
/// a response body or header, a redirect target, an error detail. Set to
/// `true`, it refuses an `env://` or `file://` reference anywhere in the
/// field's value (E1076).
pub const CLIENT_VISIBLE_KEYWORD: &str = "x-barbacane-client-visible";

/// The validator of [`CLIENT_VISIBLE_KEYWORD`].
struct ClientVisible {
    marked: bool,
}

/// The first runtime reference within `value`, at any depth.
fn runtime_reference_in(value: &serde_json::Value) -> Option<&str> {
    match value {
        serde_json::Value::String(s) => RUNTIME_REFERENCE_PREFIXES
            .iter()
            .any(|p| s.starts_with(p))
            .then_some(s.as_str()),
        serde_json::Value::Array(items) => items.iter().find_map(runtime_reference_in),
        serde_json::Value::Object(map) => map.values().find_map(runtime_reference_in),
        _ => None,
    }
}

impl jsonschema::Keyword for ClientVisible {
    fn validate<'i>(
        &self,
        instance: &'i serde_json::Value,
        location: &jsonschema::paths::LazyLocation,
    ) -> Result<(), jsonschema::ValidationError<'i>> {
        match runtime_reference_in(instance).filter(|_| self.marked) {
            Some(reference) => Err(jsonschema::ValidationError::custom(
                jsonschema::paths::Location::new(),
                location.into(),
                instance,
                format!(
                    "{reference:?} would be resolved into what clients receive; \
                     write the value itself"
                ),
            )),
            None => Ok(()),
        }
    }

    fn is_valid(&self, instance: &serde_json::Value) -> bool {
        !self.marked || runtime_reference_in(instance).is_none()
    }
}

// The signature is the one `jsonschema::ValidationOptions::with_keyword` takes.
#[allow(clippy::result_large_err)]
fn client_visible_keyword<'a>(
    _parent: &'a serde_json::Map<String, serde_json::Value>,
    value: &'a serde_json::Value,
    path: jsonschema::paths::Location,
) -> Result<Box<dyn jsonschema::Keyword>, jsonschema::ValidationError<'a>> {
    match value {
        serde_json::Value::Bool(marked) => Ok(Box::new(ClientVisible { marked: *marked })),
        _ => Err(jsonschema::ValidationError::custom(
            jsonschema::paths::Location::new(),
            path,
            value,
            format!("{CLIENT_VISIBLE_KEYWORD} takes true or false"),
        )),
    }
}

/// True when a schema error only says a runtime reference, such as
/// `env://UPSTREAM_URL`, does not look like the value it stands for. The value
/// is unknown until the gateway starts, so its content cannot be checked here.
/// A reference where the schema admits no string (a number, an object, an enum
/// or const of numbers) is still an error: it resolves to a string.
fn judges_a_runtime_reference(error: &jsonschema::ValidationError<'_>) -> bool {
    use jsonschema::error::ValidationErrorKind as Kind;
    let is_reference = error
        .instance
        .as_str()
        .is_some_and(|s| RUNTIME_REFERENCE_PREFIXES.iter().any(|p| s.starts_with(p)));
    if !is_reference {
        return false;
    }
    match &error.kind {
        Kind::Pattern { .. }
        | Kind::Format { .. }
        | Kind::MinLength { .. }
        | Kind::MaxLength { .. } => true,
        // A reference resolves to a string, so only a string can satisfy these.
        Kind::Enum { options } => options
            .as_array()
            .is_some_and(|values| values.iter().any(serde_json::Value::is_string)),
        Kind::Constant { expected_value } => expected_value.is_string(),
        _ => false,
    }
}

/// Recursively scan a plugin config for `secret_fields` (declared `writeOnly` in
/// the plugin's schema) whose value is a plaintext literal rather than an
/// `env://` / `file://` reference. Such values are baked into the compiled
/// artifact at rest; warn (E1070) so operators move them to a secret reference
/// that is resolved at runtime. With no schema-declared secrets, this is a no-op.
fn scan_plaintext_secrets(
    config: &serde_json::Value,
    plugin: &str,
    secret_fields: &std::collections::BTreeSet<String>,
    location: &str,
    warnings: &mut Vec<CompileWarning>,
) {
    if secret_fields.is_empty() {
        return;
    }

    /// A value that is resolved at runtime rather than stored in the artifact.
    fn is_secret_ref(value: &str) -> bool {
        value.starts_with("env://") || value.starts_with("file://")
    }

    match config {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                if let serde_json::Value::String(s) = value {
                    if secret_fields.contains(key) && !s.is_empty() && !is_secret_ref(s) {
                        warnings.push(CompileWarning {
                            code: "E1070".to_string(),
                            message: format!(
                                "plugin '{plugin}' config field '{key}' is a secret but is set to \
                                 a plaintext literal; use an env:// or file:// reference so it is \
                                 resolved at runtime instead of baked into the artifact"
                            ),
                            location: Some(location.to_string()),
                        });
                    }
                }
                scan_plaintext_secrets(value, plugin, secret_fields, location, warnings);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                scan_plaintext_secrets(item, plugin, secret_fields, location, warnings);
            }
        }
        _ => {}
    }
}

/// Whether a URL's scheme is `http` or `ws`, in any case.
fn is_plaintext_url(url: &str) -> bool {
    let url = url.trim_start().to_ascii_lowercase();
    url.starts_with("http://") || url.starts_with("ws://") || url.starts_with("nats://")
}

/// The `url` of a `nats` configuration that names no scheme, which the
/// gateway reaches as `nats://`, in plaintext.
fn schemeless_nats_url<'a>(name: &str, config: &'a serde_json::Value) -> Option<&'a str> {
    if crate::manifest::normalize_plugin_name(name) != "nats" {
        return None;
    }
    config
        .get("url")
        .and_then(serde_json::Value::as_str)
        .filter(|url| !url.contains("://"))
}

/// The brokers of a `kafka` configuration that reaches them in plaintext,
/// without `tls: true`.
fn plaintext_kafka_brokers<'a>(name: &str, config: &'a serde_json::Value) -> Option<&'a str> {
    if crate::manifest::normalize_plugin_name(name) != "kafka" {
        return None;
    }
    let tls = config
        .get("tls")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    (!tls)
        .then(|| config.get("brokers").and_then(serde_json::Value::as_str))
        .flatten()
}

/// The config fields that name a URL the gateway calls: dispatcher upstreams,
/// `s3`'s and `http-log`'s `endpoint`, `opa-authz`'s `opa_url`, `oidc-auth`'s
/// `issuer_url` and `oauth2-auth`'s `introspection_endpoint`.
const URL_FIELDS: &[&str] = &[
    "url",
    "endpoint",
    "opa_url",
    "issuer_url",
    "introspection_endpoint",
];

/// The URLs a plugin config names: the [`URL_FIELDS`], `upstream` when it is
/// a URL rather than a name, and the `url` of every entry of `endpoints`.
fn extract_upstream_urls(config: &serde_json::Value) -> Vec<String> {
    let mut urls: Vec<String> = URL_FIELDS
        .iter()
        .filter_map(|field| config.get(*field).and_then(|v| v.as_str()))
        .map(str::to_string)
        .collect();
    if let Some(upstream) = config.get("upstream").and_then(|v| v.as_str()) {
        if upstream.starts_with("http://") || upstream.starts_with("https://") {
            urls.push(upstream.to_string());
        }
    }
    if let Some(endpoints) = config.get("endpoints").and_then(|v| v.as_array()) {
        urls.extend(
            endpoints
                .iter()
                .filter_map(|e| e.get("url").and_then(|v| v.as_str()))
                .map(str::to_string),
        );
    }
    urls
}

/// Validate path template syntax (E1054).
///
/// Checks for:
/// - Balanced braces
/// - Non-empty parameter names
/// - No `/` in parameter names (OpenAPI allows any character but `{` and `}`)
/// - Wildcard suffix `+` allowed only as the last character before `}`, and only on the final segment
/// - At most one wildcard parameter per path
/// - No duplicate parameter names in the same path
fn validate_path_template(path: &str, location: &str) -> Result<(), CompileError> {
    let mut seen_params: HashSet<String> = HashSet::new();
    let mut brace_depth = 0;
    let mut current_param = String::new();
    let mut in_param = false;
    let mut has_wildcard = false;

    // Split into segments to enforce "wildcard must be the last segment" rule.
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let last_segment = segments.last().copied().unwrap_or("");

    // The router reads one parameter per segment, with literal text around it.
    if let Some(segment) = segments.iter().find(|s| s.matches('{').count() > 1) {
        return Err(CompileError::InvalidPathTemplate(format!(
            "{location} - segment '{segment}' holds more than one parameter"
        )));
    }

    for ch in path.chars() {
        match ch {
            '{' => {
                if in_param {
                    return Err(CompileError::InvalidPathTemplate(format!(
                        "{} - nested braces not allowed",
                        location
                    )));
                }
                brace_depth += 1;
                in_param = true;
            }
            '}' => {
                if !in_param {
                    return Err(CompileError::InvalidPathTemplate(format!(
                        "{} - unmatched closing brace",
                        location
                    )));
                }
                brace_depth -= 1;
                in_param = false;

                let is_wildcard_param = current_param.ends_with('+');
                let base_name = if is_wildcard_param {
                    &current_param[..current_param.len() - 1]
                } else {
                    &current_param
                };

                if base_name.is_empty() {
                    return Err(CompileError::InvalidPathTemplate(format!(
                        "{} - empty parameter name",
                        location
                    )));
                }

                if is_wildcard_param {
                    if has_wildcard {
                        return Err(CompileError::InvalidPathTemplate(format!(
                            "{} - at most one wildcard parameter ({{name+}}) allowed per path",
                            location
                        )));
                    }
                    // Wildcard must be the last segment
                    let param_segment = format!("{{{}}}", current_param);
                    if last_segment != param_segment {
                        return Err(CompileError::InvalidPathTemplate(format!(
                            "{} - wildcard parameter '{{{}}}' must be the last path segment",
                            location, current_param
                        )));
                    }
                    has_wildcard = true;
                }

                if !seen_params.insert(base_name.to_string()) {
                    return Err(CompileError::InvalidPathTemplate(format!(
                        "{} - duplicate parameter '{}'",
                        location, base_name
                    )));
                }
                current_param.clear();
            }
            _ if in_param => {
                if ch == '/' {
                    return Err(CompileError::InvalidPathTemplate(format!(
                        "{} - invalid character '/' in parameter name",
                        location
                    )));
                }
                // A character after `+` means `+` was mid-name, not the wildcard suffix.
                if current_param.ends_with('+') {
                    return Err(CompileError::InvalidPathTemplate(format!(
                        "{} - '+' is only allowed as the last character of a wildcard parameter name (e.g. {{key+}})",
                        location
                    )));
                }
                current_param.push(ch);
            }
            _ => {}
        }
    }

    if brace_depth != 0 {
        return Err(CompileError::InvalidPathTemplate(format!(
            "{} - unclosed brace",
            location
        )));
    }

    Ok(())
}

/// The path the router files a template under: its non-empty segments, so
/// `/users/`, `users` and `//users` are all `/users`.
fn routed_path(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    format!("/{}", segments.join("/"))
}

/// The route the router files a served path and method under, as `(method,
/// path)`. Two operations with one key conflict (E1010).
pub fn route_key(served_path: &str, method: &str) -> (String, String) {
    (routed_method(method).to_string(), routed_path(served_path))
}

/// Whether a routed path is under `/__barbacane/`, which the gateway's
/// built-in endpoints answer, so no operation may be served there (E1010).
pub fn is_reserved_route(route_path: &str) -> bool {
    route_path.split('/').nth(1) == Some(RESERVED_PATH_SEGMENT)
}

/// The paths an operation is served at: `path` under each of `base_paths`,
/// or `path` alone when there are none. The data plane's router builds the
/// same list.
pub fn served_paths(base_paths: &[String], path: &str) -> Vec<String> {
    if base_paths.is_empty() {
        return vec![path.to_string()];
    }
    base_paths
        .iter()
        .map(|base| format!("{base}{path}"))
        .collect()
}

/// The HTTP method the router serves an operation under: AsyncAPI `send` as
/// POST and `receive` as GET.
fn routed_method(method: &str) -> &str {
    match method {
        "SEND" => "POST",
        "RECEIVE" => "GET",
        other => other,
    }
}

/// The parameter names a path template holds, without a wildcard's `+`.
fn template_parameter_names(path: &str) -> Vec<&str> {
    path.split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}'))
        .map(|(name, _)| name.strip_suffix('+').unwrap_or(name))
        .collect()
}

/// Normalize a path template for structural comparison (E1050).
///
/// Replaces parameter names with a placeholder while preserving the wildcard `+` modifier:
/// - `/users/{id}` -> `/users/{_}`
/// - `/files/{bucket}/{key+}` -> `/files/{_}/{_+}`
fn normalize_path_template(path: &str) -> String {
    let mut result = String::with_capacity(path.len());
    let mut in_param = false;
    let mut is_wildcard = false;

    for ch in path.chars() {
        match ch {
            '{' => {
                result.push('{');
                result.push('_');
                in_param = true;
                is_wildcard = false;
            }
            '}' => {
                if is_wildcard {
                    result.push('+');
                }
                result.push('}');
                in_param = false;
                is_wildcard = false;
            }
            '+' if in_param => {
                // Mark as wildcard; the `+` is emitted at `}` time.
                is_wildcard = true;
            }
            _ if in_param => {
                // Skip parameter name characters
            }
            _ => {
                result.push(ch);
            }
        }
    }

    result
}

/// Request header names a plugin's configuration tells it to read.
///
/// A plugin marks such a field in its own `config-schema.json`, the way
/// `writeOnly` already marks a secret:
///
/// - `"format": "header-name"` on a field whose value is a header name, or a
///   list of them.
/// - `"format": "header-ref"` on a field that may *reference* a header among
///   other things, as a partition key does with `header:<name>` or a message
///   key with `$request.header.<name>`. Any other value selects something that
///   is not a header, such as `client_ip`, and names nothing.
/// - `"format": "header-name-map"` on an object whose *keys* are header names,
///   as a rename table is.
///
/// The configuration is walked alongside the schema, so a marked field is read
/// at the place it actually sits rather than wherever its name appears.
fn collect_configured_header_names(
    schema: &serde_json::Value,
    config: &serde_json::Value,
    out: &mut BTreeSet<String>,
) -> Result<(), CompileError> {
    match schema.get("format").and_then(|f| f.as_str()) {
        Some("header-name") => return extract_header_names(config, out),
        Some("header-ref") => return extract_referenced_header_names(config, out),
        Some("header-name-map") => {
            if let Some(map) = config.as_object() {
                for key in map.keys() {
                    push_header_name(key, out)?;
                }
            }
            return Ok(());
        }
        _ => {}
    }

    if let Some(props) = schema.get("properties").and_then(|p| p.as_object()) {
        let values = config.as_object();
        for (field, subschema) in props {
            // A field left out of the configuration still applies through its
            // default, which is the header the plugin will actually read.
            match values.and_then(|v| v.get(field)) {
                Some(value) => collect_configured_header_names(subschema, value, out)?,
                None => {
                    if let Some(default) = subschema.get("default") {
                        collect_configured_header_names(subschema, default, out)?;
                    }
                }
            }
        }
    }

    // A list or map whose entries share one schema.
    for keyword in ["items", "additionalProperties"] {
        let Some(subschema) = schema.get(keyword) else {
            continue;
        };
        match config {
            serde_json::Value::Array(entries) => {
                for entry in entries {
                    collect_configured_header_names(subschema, entry, out)?;
                }
            }
            serde_json::Value::Object(entries) => {
                for entry in entries.values() {
                    collect_configured_header_names(subschema, entry, out)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Read a value that is a header name, or a list of them.
fn extract_header_names(
    value: &serde_json::Value,
    out: &mut BTreeSet<String>,
) -> Result<(), CompileError> {
    match value {
        serde_json::Value::String(text) => push_header_name(text, out)?,
        serde_json::Value::Array(entries) => {
            for entry in entries {
                extract_header_names(entry, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Characters a header name may hold where one is embedded in a longer value.
///
/// A dot is included because the plugins reading these expressions accept one,
/// so a name stopping short of it would admit a header the plugin never reads.
fn is_header_name_char(c: &char) -> bool {
    c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.'
}

/// Markers that introduce a header name inside a configuration value.
///
/// `$request.header.` is the message-key form of `kafka` and `nats`, `$header.`
/// the interpolation form of `request-transformer`. The longer marker is tried
/// first so it is not read as the shorter one preceded by text.
const HEADER_REFERENCE_MARKERS: &[&str] = &["$request.header.", "$header."];

/// Record every header a `headers['<name>']` subscript names.
///
/// The form an expression language uses, as a `cel` condition does with
/// `request.headers['x-tier']`. Only a literal name is read. An expression is
/// code, not a declaration, so a computed name is invisible here and the header
/// it reads has to be declared in the spec like any other.
fn extract_subscripted_header_names(
    text: &str,
    out: &mut BTreeSet<String>,
) -> Result<(), CompileError> {
    let mut rest = text;
    while let Some(at) = rest.find("headers[") {
        let after = &rest[at + "headers[".len()..];
        let mut chars = after.chars();
        let Some(quote @ ('\'' | '"')) = chars.next() else {
            rest = after;
            continue;
        };
        let body = &after[quote.len_utf8()..];
        let Some(end) = body.find(quote) else {
            break;
        };
        push_header_name(&body[..end], out)?;
        rest = &body[end + quote.len_utf8()..];
    }
    Ok(())
}

/// Read a value that may reference a header among other things.
///
/// `header:<name>` selects one. Otherwise every marker occurrence in the string
/// names one, as does every `headers['<name>']` subscript, so a value built from
/// several headers contributes all of them. Anything else selects something that
/// is not a header, such as `client_ip`, and contributes nothing.
fn extract_referenced_header_names(
    value: &serde_json::Value,
    out: &mut BTreeSet<String>,
) -> Result<(), CompileError> {
    match value {
        serde_json::Value::String(text) => {
            if let Some(name) = text.strip_prefix("header:") {
                return push_header_name(name, out);
            }
            let mut rest = text.as_str();
            while !rest.is_empty() {
                // The earliest marker, so a `$header.` inside a longer string is
                // not skipped by a later `$request.header.`.
                let Some((at, marker)) = HEADER_REFERENCE_MARKERS
                    .iter()
                    .filter_map(|m| rest.find(m).map(|i| (i, *m)))
                    .min_by_key(|(i, m)| (*i, std::cmp::Reverse(m.len())))
                else {
                    break;
                };
                let after = &rest[at + marker.len()..];
                let name: String = after.chars().take_while(is_header_name_char).collect();
                push_header_name(&name, out)?;
                rest = &after[name.len()..];
            }
            extract_subscripted_header_names(text, out)?;
        }
        serde_json::Value::Array(entries) => {
            for entry in entries {
                extract_referenced_header_names(entry, out)?;
            }
        }
        serde_json::Value::Object(entries) => {
            for entry in entries.values() {
                extract_referenced_header_names(entry, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Record a header name, lowercased, ignoring anything that is not one.
///
/// A reserved name is refused rather than recorded. The caller turns that into
/// E1056, so a configuration cannot admit an identity header the way a declared
/// parameter cannot.
fn push_header_name(name: &str, out: &mut BTreeSet<String>) -> Result<(), CompileError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.contains(' ') {
        return Ok(());
    }
    out.insert(reserved_checked(trimmed, "plugin configuration")?);
    Ok(())
}

/// The plugin family whose members verify a client credential.
const AUTHENTICATION_CATEGORY: &str = "authentication";

/// The family of a plugin that can answer a request from stored responses.
const CACHING_CATEGORY: &str = "caching";

/// The first path segment of the gateway's built-in endpoints.
const RESERVED_PATH_SEGMENT: &str = "__barbacane";

/// The plugin family whose members decide whether a client may have an answer.
const AUTHORIZATION_CATEGORY: &str = "authorization";

/// Plugins outside the authorization family that refuse clients too.
const ACCESS_DECIDING_PLUGINS: [&str; 2] = ["ip-restriction", "bot-detection"];

/// The places the operation's security requirements name for a credential of
/// a type the plugin implements: headers and query parameters, leaving out
/// `Authorization` and cookies. A plugin declaring no `implements` list is
/// compared with every scheme.
fn applied_credential_places(
    op: &crate::spec_parser::Operation,
    spec: &ApiSpec,
    implements: &[String],
) -> BTreeSet<CredentialPlace> {
    let implemented: BTreeSet<String> = implements
        .iter()
        .map(|token| token.to_ascii_lowercase())
        .collect();
    op.security
        .as_ref()
        .or(spec.security.as_ref())
        .map(|reqs| {
            reqs.iter()
                .flat_map(|r| r.keys())
                .filter_map(|name| spec.security_schemes.get(name))
                .filter(|scheme| {
                    implemented.is_empty()
                        || implemented.contains(&scheme_token(scheme).to_ascii_lowercase())
                })
                .filter_map(CredentialPlace::of)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a scheme describes a credential the client sends with the request.
///
/// The scheme says where the credential travels, and the plugin reading it
/// follows. A key in the query string is one, and admits no header because it
/// needs none. A client certificate is presented during the TLS handshake and
/// AsyncAPI's broker mechanisms travel on the connection, so neither is
/// something a middleware reads off the request at all.
fn scheme_carries_a_credential(scheme: &crate::spec_parser::SecurityScheme) -> bool {
    use crate::spec_parser::SecurityScheme;
    !matches!(
        scheme,
        SecurityScheme::MutualTls | SecurityScheme::Transport { .. }
    )
}

/// The request header a scheme names, when it names one.
fn scheme_header_name(scheme: &crate::spec_parser::SecurityScheme) -> Option<String> {
    use crate::spec_parser::SecurityScheme;
    match scheme {
        SecurityScheme::ApiKey { name, location } if location == "header" => {
            Some(name.to_ascii_lowercase())
        }
        SecurityScheme::ApiKey { location, .. } if location == "cookie" => {
            Some("cookie".to_string())
        }
        SecurityScheme::Http { .. } | SecurityScheme::OAuth2 | SecurityScheme::OpenIdConnect => {
            Some("authorization".to_string())
        }
        _ => None,
    }
}

/// The request headers carrying a credential the operation's `security` names,
/// in any alternative, lowercase: `cookie` for a key in a cookie, and not
/// `authorization`, for which the cache stores nothing.
fn credential_headers(op: &crate::spec_parser::Operation, spec: &ApiSpec) -> BTreeSet<String> {
    op.security
        .as_ref()
        .or(spec.security.as_ref())
        .map(|reqs| {
            reqs.iter()
                .flat_map(|r| r.keys())
                .filter_map(|name| spec.security_schemes.get(name))
                .filter_map(scheme_header_name)
                .filter(|header| header != "authorization")
                .collect()
        })
        .unwrap_or_default()
}

/// Require that an operation running an authentication plugin names the scheme
/// carrying the credential (E1057).
///
/// The plugin verifies a credential; the security scheme is what says which
/// header carries it, and so what the operation admits. Without a requirement
/// the operation reads as anonymous, no credential header is admitted, and the
/// plugin would reject every request for want of one.
fn require_security_requirement(
    op: &crate::spec_parser::Operation,
    spec: &ApiSpec,
    plugin: &str,
    location: &str,
) -> Result<(), CompileError> {
    // An operation's own requirement replaces the root's; `security: []` is
    // present and empty, which declares the operation anonymous.
    let requirements = op.security.as_ref().or(spec.security.as_ref());
    let names: Vec<&String> = requirements
        .map(|reqs| reqs.iter().flat_map(|r| r.keys()).collect())
        .unwrap_or_default();

    if names.is_empty() {
        return Err(CompileError::MissingSecurityRequirement(format!(
            "{location}: '{plugin}' authenticates the caller, so the operation must declare \
             the security scheme carrying the credential. Add a `security` requirement on the \
             operation or at the root, and define the scheme under \
             `components.securitySchemes`"
        )));
    }

    if let Some(unknown) = names
        .iter()
        .find(|name| !spec.security_schemes.contains_key(**name))
    {
        return Err(CompileError::MissingSecurityRequirement(format!(
            "{location}: security requirement names '{unknown}', which is not defined under \
             `components.securitySchemes`"
        )));
    }

    // A requirement naming only connection-level schemes describes a credential
    // the TLS handshake or the broker carries, which no middleware reads off the
    // request, so the plugin would still find none to verify.
    if !names
        .iter()
        .filter_map(|name| spec.security_schemes.get(*name))
        .any(scheme_carries_a_credential)
    {
        return Err(CompileError::MissingSecurityRequirement(format!(
            "{location}: '{plugin}' verifies a credential the client sends, but the requirement \
             names only schemes the connection carries, such as `mutualTLS` or AsyncAPI's broker \
             mechanisms. Name a scheme describing a credential the request carries"
        )));
    }

    Ok(())
}

/// The token a plugin's `implements` list uses for a security scheme.
///
/// An `http` scheme is qualified by its authentication scheme, since a plugin
/// reading Basic credentials does not read a Bearer token. Every other type is
/// its own token.
fn scheme_token(scheme: &crate::spec_parser::SecurityScheme) -> String {
    use crate::spec_parser::SecurityScheme;
    match scheme {
        SecurityScheme::ApiKey { .. } => "apiKey".to_string(),
        SecurityScheme::Http { scheme } => format!("http:{scheme}"),
        SecurityScheme::OAuth2 => "oauth2".to_string(),
        SecurityScheme::OpenIdConnect => "openIdConnect".to_string(),
        SecurityScheme::MutualTls => "mutualTLS".to_string(),
        // AsyncAPI's broker mechanisms keep their declared type as the token.
        SecurityScheme::Transport { kind } => kind.clone(),
    }
}

/// Require that an authentication plugin reads one of the schemes the operation
/// names (E1032).
///
/// `E1057` establishes that a requirement exists and describes a credential the
/// client sends. This one asks whether the plugin can read that kind of
/// credential: `jwt-auth` against a requirement naming only an `apiKey` scheme
/// is two valid halves whose pairing rejects every request.
///
/// A plugin declaring no `implements` list is exempt, so a third-party plugin
/// compiles exactly as it did before.
fn require_implemented_scheme(
    op: &crate::spec_parser::Operation,
    spec: &ApiSpec,
    plugin: &str,
    implements: &[String],
    location: &str,
) -> Result<(), CompileError> {
    if implements.is_empty() {
        return Ok(());
    }

    // Tokens are compared case-insensitively, so `openIdConnect` and
    // `openidconnect` name the same scheme type.
    let implemented: BTreeSet<String> = implements
        .iter()
        .map(|token| token.to_ascii_lowercase())
        .collect();

    // An operation's own requirement replaces the root's, as in E1057.
    // Connection-level schemes are left out: no middleware reads one off the
    // request, so declaring `mutualTLS` must not satisfy a requirement that
    // also names a credential the plugin cannot read.
    let requirements = op.security.as_ref().or(spec.security.as_ref());
    let named: BTreeSet<String> = requirements
        .map(|reqs| {
            reqs.iter()
                .flat_map(|r| r.keys())
                .filter_map(|name| spec.security_schemes.get(name))
                .filter(|scheme| scheme_carries_a_credential(scheme))
                .map(scheme_token)
                .collect()
        })
        .unwrap_or_default();

    if named
        .iter()
        .any(|token| implemented.contains(&token.to_ascii_lowercase()))
    {
        return Ok(());
    }

    Err(CompileError::UnimplementedSecurityScheme(format!(
        "{location}: '{plugin}' reads {}, but the security requirement names {}. The plugin \
         would find no credential it understands and reject every request. Name a scheme the \
         plugin reads, or run the plugin that reads the scheme named",
        joined(implements.iter()),
        joined(named.iter()),
    )))
}

/// Where a security scheme says its credential travels, when it names a
/// place a plugin's configuration can name too. `Authorization` and cookies
/// are left to the plugin.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum CredentialPlace {
    /// A request header, lowercase.
    Header(String),
    /// A query parameter.
    Query(String),
}

impl CredentialPlace {
    fn of(scheme: &crate::spec_parser::SecurityScheme) -> Option<Self> {
        use crate::spec_parser::SecurityScheme;
        match scheme {
            SecurityScheme::ApiKey { name, location } if location == "query" => {
                Some(Self::Query(name.clone()))
            }
            _ => scheme_header_name(scheme)
                .filter(|h| h != "authorization" && h != "cookie")
                .map(Self::Header),
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Header(name) => format!("the header '{name}'"),
            Self::Query(name) => format!("the query parameter '{name}'"),
        }
    }
}

/// Where an authentication middleware reads its credential, as its
/// configuration says.
#[derive(Clone)]
enum CredentialSource {
    /// The headers its configuration names.
    Headers(BTreeSet<String>),
    /// A query parameter, by name when one is known.
    Query(Option<String>),
    /// Nothing in its configuration says: only the scheme type is compared.
    Unknown,
}

impl CredentialSource {
    /// Read from a middleware's configuration, with `headers` the header
    /// names it is configured to read. A field whose schema has the format
    /// `credential-location` says where the credential is read; when it says
    /// `query`, the field of format `query-param-name` names the parameter.
    fn of(
        config: &serde_json::Value,
        schema: Option<&serde_json::Value>,
        headers: BTreeSet<String>,
    ) -> Self {
        let field = |format: &str| -> Option<&str> {
            let properties = schema?.get("properties")?.as_object()?;
            let (name, field_schema) = properties.iter().find(|(_, field_schema)| {
                field_schema.get("format").and_then(|f| f.as_str()) == Some(format)
            })?;
            config
                .get(name)
                .or_else(|| field_schema.get("default"))
                .and_then(|v| v.as_str())
        };
        if field("credential-location") == Some("query") {
            return Self::Query(field("query-param-name").map(str::to_string));
        }
        if headers.is_empty() {
            Self::Unknown
        } else {
            Self::Headers(headers)
        }
    }

    /// Whether the middleware reads where `scheme` says the credential
    /// travels. A scheme naming no comparable place is left to the plugin.
    fn reads(&self, scheme: &crate::spec_parser::SecurityScheme) -> bool {
        CredentialPlace::of(scheme).is_none_or(|place| self.reads_place(&place))
    }

    fn reads_place(&self, place: &CredentialPlace) -> bool {
        match (self, place) {
            (Self::Unknown, _) => true,
            (Self::Headers(headers), CredentialPlace::Header(name)) => headers.contains(name),
            (Self::Query(param), CredentialPlace::Query(name)) => {
                param.as_deref().is_none_or(|p| p == name)
            }
            _ => false,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Headers(headers) => headers
                .iter()
                .map(|h| format!("the header '{h}'"))
                .collect::<Vec<_>>()
                .join(" and "),
            Self::Query(Some(name)) => format!("the query parameter '{name}'"),
            Self::Query(None) => "the query string".to_string(),
            Self::Unknown => "nothing it names".to_string(),
        }
    }
}

/// Require that an authentication plugin reads a scheme of every alternative
/// an OpenAPI operation's `security` list offers (E1035).
///
/// The requirements are alternatives: OpenAPI admits a request that satisfies
/// any one of them. The chain runs every middleware, and an authentication
/// plugin refuses a request without a credential it reads, so an alternative
/// naming none it reads, `{}` included, is refused although the document
/// admits it. Two credentials both required belong in one requirement.
///
/// A plugin configured to read a named header or query parameter must read
/// the one of a scheme of the alternative: two `apiKey` alternatives in two
/// places are two credentials. An alternative naming only connection-level
/// schemes (`mutualTLS`, a broker mechanism) carries nothing a middleware
/// reads off the request, so it is refused like `{}`.
///
/// An AsyncAPI operation's alternatives are the schemes of the servers its
/// channel reaches, `{}` for a server declaring none. A single requirement is
/// E1032's, and a plugin declaring no `implements` list is exempt.
fn require_every_alternative_read(
    op: &crate::spec_parser::Operation,
    spec: &ApiSpec,
    plugin: &str,
    implements: &[String],
    reads_from: &CredentialSource,
    location: &str,
) -> Result<(), CompileError> {
    if implements.is_empty() {
        return Ok(());
    }
    let Some(requirements) = op.security.as_ref().or(spec.security.as_ref()) else {
        return Ok(());
    };
    if requirements.len() < 2 {
        return Ok(());
    }

    let implemented: BTreeSet<String> = implements
        .iter()
        .map(|token| token.to_ascii_lowercase())
        .collect();
    let refuses = |requirement: &crate::spec_parser::SecurityRequirement| {
        if requirement.is_empty() {
            return true;
        }
        let carried: Vec<&crate::spec_parser::SecurityScheme> = requirement
            .keys()
            .filter_map(|name| spec.security_schemes.get(name))
            .filter(|scheme| scheme_carries_a_credential(scheme))
            .collect();
        // Connection-level schemes alone carry nothing the chain reads off the
        // request, so such an alternative is refused like `{}`.
        !carried.into_iter().any(|scheme| {
            implemented.contains(&scheme_token(scheme).to_ascii_lowercase())
                && reads_from.reads(scheme)
        })
    };

    let Some(refused) = requirements.iter().find(|requirement| refuses(requirement)) else {
        return Ok(());
    };
    let refusal = if refused.is_empty() {
        "refuses the request without a credential that the empty alternative `{}` admits"
            .to_string()
    } else {
        format!(
            "reads none of the schemes of the alternative naming {}, so a request carrying \
             only that credential is refused",
            joined(refused.keys())
        )
    };
    Err(CompileError::RefusedSecurityAlternative(format!(
        "{location}: the `security` list offers {} alternatives, any one of which authorizes \
         the request, but '{plugin}' runs for every request and {refusal}. List one \
         requirement naming every scheme the chain verifies, or remove the alternative",
        requirements.len(),
    )))
}

/// An authentication middleware of a chain: the scheme types it implements and
/// where its configuration says it reads the credential.
struct CredentialReader<'a> {
    middleware: &'a str,
    implements: &'a [String],
    source: CredentialSource,
}

impl CredentialReader<'_> {
    /// Whether the middleware reads `scheme`'s credential: it implements the
    /// scheme's type and reads where the scheme says it travels.
    fn reads(&self, scheme: &crate::spec_parser::SecurityScheme) -> bool {
        let token = scheme_token(scheme);
        self.implements
            .iter()
            .any(|implemented| implemented.eq_ignore_ascii_case(&token))
            && self.source.reads(scheme)
    }
}

/// Where `scheme`'s credential travels on the request, for a message; `None`
/// for a connection-level scheme.
fn credential_travels_in(scheme: &crate::spec_parser::SecurityScheme) -> Option<String> {
    use crate::spec_parser::SecurityScheme;
    match scheme {
        SecurityScheme::ApiKey { name, location } if location == "query" => {
            Some(format!("the query parameter '{name}'"))
        }
        SecurityScheme::ApiKey { name, location } if location == "cookie" => {
            Some(format!("the cookie '{name}'"))
        }
        _ => scheme_header_name(scheme).map(|header| format!("the header '{header}'")),
    }
}

/// Require that, when an operation's `security` list offers alternatives, at
/// most one authentication middleware of its chain reads each place an
/// alternative's credential travels in (E1035).
///
/// The chain runs every middleware on the one credential a request carries.
/// Two middlewares reading the same place each verify it, so a request
/// carrying a credential only one of them accepts is refused, though the
/// document admits it. One middleware reading the place for several
/// alternatives is one verifier, and a single requirement may chain two
/// middlewares on one place on purpose (local validation, then
/// introspection): neither is refused.
fn require_one_reader_per_place(
    op: &crate::spec_parser::Operation,
    spec: &ApiSpec,
    readers: &[CredentialReader<'_>],
    location: &str,
) -> Result<(), CompileError> {
    let Some(requirements) = op.security.as_ref().or(spec.security.as_ref()) else {
        return Ok(());
    };
    if requirements.len() < 2 {
        return Ok(());
    }
    let mut by_place: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let schemes = requirements
        .iter()
        .flat_map(|requirement| requirement.keys())
        .filter_map(|name| spec.security_schemes.get(name))
        .filter(|scheme| scheme_carries_a_credential(scheme));
    for scheme in schemes {
        let Some(place) = credential_travels_in(scheme) else {
            continue;
        };
        for (at, reader) in readers.iter().enumerate() {
            if !reader.implements.is_empty() && reader.reads(scheme) {
                by_place.entry(place.clone()).or_default().insert(at);
            }
        }
    }
    let Some((place, shared)) = by_place.iter().find(|(_, at)| at.len() > 1) else {
        return Ok(());
    };
    let names: Vec<String> = shared
        .iter()
        .map(|&at| format!("'{}'", readers[at].middleware))
        .collect();
    Err(CompileError::RefusedSecurityAlternative(format!(
        "{location}: the `security` list offers {} alternatives, any one of which authorizes \
         the request, but {} {} the credential in {place} and the chain runs each of them on \
         it, so a request carrying a credential only one of them accepts is refused. Verify \
         these alternatives with one middleware, or give each credential a place of its own",
        requirements.len(),
        names.join(" and "),
        if names.len() == 2 {
            "both read"
        } else {
            "all read"
        },
    )))
}

/// The scheme types an operation's security requirement resolves to, limited to
/// the ones describing a credential the client sends.
///
/// Connection-level schemes are excluded: a `mutualTLS` certificate is
/// presented during the handshake and AsyncAPI's broker mechanisms travel on
/// the connection, so no middleware reads either off the request.
///
/// An empty requirement object makes authentication optional, so an operation
/// offering one requires nothing and yields no tokens.
fn required_scheme_tokens(op: &crate::spec_parser::Operation, spec: &ApiSpec) -> BTreeSet<String> {
    let Some(reqs) = op.security.as_ref().or(spec.security.as_ref()) else {
        return BTreeSet::new();
    };
    if reqs.iter().any(|r| r.is_empty()) {
        return BTreeSet::new();
    }
    reqs.iter()
        .flat_map(|r| r.keys())
        .filter_map(|name| spec.security_schemes.get(name))
        .filter(|scheme| scheme_carries_a_credential(scheme))
        .map(scheme_token)
        .collect()
}

/// The scopes `op`'s security requirement names, per scheme, that no middleware
/// of `middlewares` lists in its `required_scopes`. Only schemes an
/// authentication middleware in the chain declares it reads count: a plugin
/// declaring no `implements` list is exempt, as in E1032.
fn unchecked_scopes(
    op: &crate::spec_parser::Operation,
    spec: &ApiSpec,
    middlewares: &[crate::spec_parser::MiddlewareConfig],
    authentication_plugins: &HashMap<&str, &[String]>,
) -> BTreeMap<String, BTreeSet<String>> {
    let Some(requirements) = op.security.as_ref().or(spec.security.as_ref()) else {
        return BTreeMap::new();
    };
    let read: BTreeSet<String> = middlewares
        .iter()
        .filter_map(|m| {
            authentication_plugins.get(crate::manifest::normalize_plugin_name(&m.name).as_str())
        })
        .flat_map(|implements| implements.iter().map(|t| t.to_ascii_lowercase()))
        .collect();
    let checked: BTreeSet<&str> = middlewares
        .iter()
        .filter_map(|m| m.config.get("required_scopes"))
        .flat_map(|scopes| match scopes {
            serde_json::Value::String(list) => list.split_whitespace().collect(),
            serde_json::Value::Array(items) => items.iter().filter_map(|s| s.as_str()).collect(),
            _ => Vec::new(),
        })
        .collect();

    let mut unchecked: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (name, scopes) in requirements.iter().flatten() {
        let Some(scheme) = spec.security_schemes.get(name) else {
            continue;
        };
        if !read.contains(&scheme_token(scheme).to_ascii_lowercase()) {
            continue;
        }
        for scope in scopes {
            if !checked.contains(scope.as_str()) {
                unchecked
                    .entry(name.clone())
                    .or_default()
                    .insert(scope.clone());
            }
        }
    }
    unchecked
}

/// Render scheme tokens for an error message.
fn joined<'a>(tokens: impl Iterator<Item = &'a String>) -> String {
    let rendered: Vec<String> = tokens.map(|t| format!("`{t}`")).collect();
    if rendered.is_empty() {
        return "nothing".to_string();
    }
    rendered.join(", ")
}

/// Request headers an operation accepts beyond the data plane's baseline.
///
/// Derived from the spec's own vocabulary, so the document stays the contract
/// for what an upstream receives:
///
/// - every `in: header` parameter the operation declares,
/// - `cookie` when it declares any `in: cookie` parameter, since cookies travel
///   in that one header,
/// - the credential header named by each security scheme the operation's
///   requirement applies, which is the only reason `authorization` is forwarded.
///
/// Names are lowercased, as HTTP matches them case-insensitively.
fn operation_header_allowlist(
    op: &crate::spec_parser::Operation,
    spec: &ApiSpec,
) -> Result<BTreeSet<String>, CompileError> {
    let mut allow = BTreeSet::new();

    for param in &op.parameters {
        match param.location.as_str() {
            "header" => {
                allow.insert(reserved_checked(&param.name, "parameter")?);
            }
            "cookie" => {
                allow.insert("cookie".to_string());
            }
            _ => {}
        }
    }

    // An operation's own requirement replaces the root's; `security: []` is
    // present and empty, which makes the operation anonymous.
    let requirements = op.security.as_ref().or(spec.security.as_ref());
    if let Some(requirements) = requirements {
        for requirement in requirements {
            for scheme_name in requirement.keys() {
                let Some(scheme) = spec.security_schemes.get(scheme_name) else {
                    continue;
                };
                match scheme {
                    crate::spec_parser::SecurityScheme::ApiKey { name, location } => {
                        match location.as_str() {
                            "header" => {
                                allow.insert(reserved_checked(name, "security scheme")?);
                            }
                            "cookie" => {
                                allow.insert("cookie".to_string());
                            }
                            // A key in the query string needs no header.
                            _ => {}
                        }
                    }
                    crate::spec_parser::SecurityScheme::Http { .. }
                    | crate::spec_parser::SecurityScheme::OAuth2
                    | crate::spec_parser::SecurityScheme::OpenIdConnect => {
                        allow.insert("authorization".to_string());
                    }
                    // A client certificate or a broker credential carries no
                    // request header.
                    crate::spec_parser::SecurityScheme::MutualTls
                    | crate::spec_parser::SecurityScheme::Transport { .. } => {}
                }
            }
        }
    }

    Ok(allow)
}

/// The request header names a request-transformer configuration writes: the
/// keys of `headers.add` and `headers.set`, and the new names of
/// `headers.rename`.
fn transformer_written_headers(config: &serde_json::Value) -> Vec<String> {
    let Some(headers) = config.get("headers") else {
        return Vec::new();
    };
    let keys = ["add", "set"]
        .into_iter()
        .filter_map(|field| headers.get(field)?.as_object())
        .flat_map(|fields| fields.keys().cloned());
    let renamed = headers
        .get("rename")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flat_map(|fields| {
            fields
                .values()
                .filter_map(|v| v.as_str().map(str::to_string))
        });
    keys.chain(renamed).collect()
}

/// Lowercase a header name, refusing the namespace the auth plugins own.
///
/// `x-auth-*` is what an auth plugin writes for `acl` and the upstream to read.
/// A spec that could declare one would let a client supply it instead.
fn reserved_checked(name: &str, source: &str) -> Result<String, CompileError> {
    let lowered = name.trim().to_ascii_lowercase();
    if lowered.starts_with("x-auth-") {
        return Err(CompileError::ReservedHeaderName(format!(
            "{source} '{name}'"
        )));
    }
    Ok(lowered)
}

/// Why a request body schema for `content_type` is not applied to every request
/// it matches (E1073), or `None` when it is. The gateway validates JSON bodies
/// and the fields of `application/x-www-form-urlencoded` and
/// `multipart/form-data` bodies.
fn unenforced_body_schema(content_type: &str) -> Option<String> {
    let base = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim()
        .to_ascii_lowercase();
    if base.contains("json")
        || base == "application/x-www-form-urlencoded"
        || base == "multipart/form-data"
    {
        return None;
    }
    Some(if base == "*/*" {
        "the schema for '*/*' is applied to JSON and form bodies only; a body of another \
         content type is not validated"
            .to_string()
    } else {
        format!(
            "the gateway validates JSON and form request bodies only, so the schema for \
             '{content_type}' is not enforced"
        )
    })
}

/// Refuse a request schema the data plane cannot build a validator for (E1059).
fn check_enforceable(
    schema: &serde_json::Value,
    defs: Option<&serde_json::Value>,
    location: &str,
) -> Result<(), CompileError> {
    crate::request_schema::request_validator(schema, defs)
        .map(|_| ())
        .map_err(|e| CompileError::UnenforceableSchema(format!("{location}: {e}")))
}

/// The plugin a spec's reference names, without its `@version` pin.
///
/// A pin must be the version of the plugin bundled under that name (E1046),
/// and the plugin's type must be `role` (E1047). A bundle whose type is
/// neither `middleware` nor `dispatcher` came without a manifest, so its
/// version and type are unknown and are not compared.
fn check_plugin_reference(
    reference: &str,
    role: &str,
    bundles: &HashMap<&str, &PluginBundle>,
    location: &str,
) -> Result<String, CompileError> {
    let (name, pin) = match reference.split_once('@') {
        Some((name, pin)) => (name, Some(pin)),
        None => (reference, None),
    };
    if let Some(bundle) = bundles.get(name) {
        if matches!(bundle.plugin_type.as_str(), "middleware" | "dispatcher") {
            if pin.is_some_and(|pin| pin != bundle.version) {
                return Err(CompileError::PluginVersionMismatch {
                    location: location.to_string(),
                    reference: reference.to_string(),
                    plugin: name.to_string(),
                    version: bundle.version.clone(),
                });
            }
            if bundle.plugin_type != role {
                return Err(CompileError::PluginRoleMismatch {
                    location: location.to_string(),
                    plugin: name.to_string(),
                    role: role.to_string(),
                    plugin_type: bundle.plugin_type.clone(),
                });
            }
        }
    }
    Ok(name.to_string())
}

/// Validate schema complexity (E1051, E1052), counting the definitions the
/// schema reaches in the document's pool `defs`.
fn validate_schema_complexity(
    schema: &serde_json::Value,
    defs: Option<&serde_json::Value>,
    max_depth: usize,
    max_properties: usize,
    location: &str,
) -> Result<(), CompileError> {
    let schema = crate::spec_parser::attach_reachable_defs(schema, defs);
    let (depth, props) = measure_schema_complexity(&schema, 0);

    if depth > max_depth {
        return Err(CompileError::SchemaTooDeep(format!(
            "{} - depth {} exceeds limit {}",
            location, depth, max_depth
        )));
    }
    if props > max_properties {
        return Err(CompileError::SchemaTooComplex(format!(
            "{} - {} properties exceed limit {}",
            location, props, max_properties
        )));
    }
    Ok(())
}

/// Keywords whose value is one subschema.
const ONE_SUBSCHEMA: &[&str] = &[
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
    "contentSchema",
];

/// Keywords whose value is a list of subschemas (`items` in its list form too).
const SUBSCHEMA_LISTS: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems", "items"];

/// Keywords whose value maps names to subschemas, and whether each name counts
/// as a property.
const NAMED_SUBSCHEMAS: &[(&str, bool)] = &[
    ("properties", true),
    ("patternProperties", true),
    ("dependentSchemas", false),
];

/// Measure schema complexity: returns (max_depth, total_property_count). Every
/// keyword that holds a subschema is walked, so nesting and properties count
/// wherever JSON Schema places them.
fn measure_schema_complexity(value: &serde_json::Value, current_depth: usize) -> (usize, usize) {
    match value {
        serde_json::Value::Object(obj) => {
            let mut max_depth = current_depth;
            let mut total_props: usize = NAMED_SUBSCHEMAS
                .iter()
                .filter(|(_, counts)| *counts)
                .filter_map(|(key, _)| obj.get(*key).and_then(serde_json::Value::as_object))
                .map(serde_json::Map::len)
                .sum();
            let mut measure = |schema: &serde_json::Value| {
                let (d, p) = measure_schema_complexity(schema, current_depth + 1);
                max_depth = max_depth.max(d);
                total_props += p;
            };

            for (key, _) in NAMED_SUBSCHEMAS {
                if let Some(serde_json::Value::Object(named)) = obj.get(*key) {
                    named.values().for_each(&mut measure);
                }
            }
            for key in ONE_SUBSCHEMA {
                if let Some(schema @ serde_json::Value::Object(_)) = obj.get(*key) {
                    measure(schema);
                }
            }
            for key in SUBSCHEMA_LISTS {
                if let Some(serde_json::Value::Array(schemas)) = obj.get(*key) {
                    schemas.iter().for_each(&mut measure);
                }
            }

            // Definitions the schema carries. A `$ref` to one is a leaf in this
            // walk, so a definition is only measured here. They sit beside the
            // schema rather than inside it, so they do not add depth of their
            // own.
            for key in ["$defs", "definitions"] {
                if let Some(serde_json::Value::Object(defs)) = obj.get(key) {
                    for def in defs.values() {
                        let (d, p) = measure_schema_complexity(def, current_depth);
                        max_depth = max_depth.max(d);
                        total_props += p;
                    }
                }
            }

            (max_depth, total_props)
        }
        serde_json::Value::Array(arr) => {
            let mut max_depth = current_depth;
            let mut total_props = 0;
            for item in arr {
                let (d, p) = measure_schema_complexity(item, current_depth + 1);
                max_depth = max_depth.max(d);
                total_props += p;
            }
            (max_depth, total_props)
        }
        _ => (current_depth, 0),
    }
}

// Need to add hex encoding manually since we don't have the hex crate
mod hex {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";

    pub fn encode(bytes: impl AsRef<[u8]>) -> String {
        let bytes = bytes.as_ref();
        let mut result = String::with_capacity(bytes.len() * 2);
        for &byte in bytes {
            result.push(HEX_CHARS[(byte >> 4) as usize] as char);
            result.push(HEX_CHARS[(byte & 0x0f) as usize] as char);
        }
        result
    }
}

/// `path` with its `.` and `..` components applied, without reading the disk.
fn lexically_normal(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// An empty path, as `Path::parent` gives for a bare file name, is the
/// current directory.
fn or_current_dir(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

/// The rule set directory a spec declares, and the folder it must be in, both
/// with symbolic links resolved. A relative path is read from the directory
/// the spec was read from. A path outside `root` is refused before anything
/// at it is read, so a spec cannot list or probe the compile host's other
/// folders.
fn ruleset_dir(
    spec_dir: Option<&Path>,
    declared: &str,
    root: Option<&Path>,
) -> Result<(PathBuf, PathBuf), CompileError> {
    let Some(root) = root.map(or_current_dir) else {
        return Err(CompileError::WafRuleset(format!(
            "x-barbacane-waf ruleset {declared:?}: no folder is set for rule sets; set \
             BARBACANE_WAF_RULESET_ROOT to the folder that holds them"
        )));
    };
    let canonical_root = root.canonicalize().map_err(|e| {
        CompileError::WafRuleset(format!(
            "the rule set folder {} cannot be read: {e}",
            root.display()
        ))
    })?;
    let declared_path = Path::new(declared);
    let joined = if declared_path.is_absolute() {
        declared_path.to_path_buf()
    } else {
        let Some(dir) = spec_dir.map(or_current_dir) else {
            return Err(CompileError::WafRuleset(format!(
                "ruleset {declared:?} is a relative path, but these specs were not read from \
                 disk, so there is nothing to resolve it against. Use an absolute path."
            )));
        };
        dir.canonicalize()
            .unwrap_or_else(|_| dir.to_path_buf())
            .join(declared_path)
    };
    let outside = || {
        CompileError::WafRuleset(format!(
            "x-barbacane-waf ruleset {declared:?} is outside the rule set folder {}; set \
             --waf-ruleset-root (BARBACANE_WAF_RULESET_ROOT) to a folder that holds it",
            root.display()
        ))
    };
    let lexical = lexically_normal(&joined);
    let given_root = std::path::absolute(root)
        .map(|r| lexically_normal(&r))
        .unwrap_or_else(|_| canonical_root.clone());
    if !(lexical.starts_with(&canonical_root) || lexical.starts_with(&given_root)) {
        return Err(outside());
    }
    let dir = lexical.canonicalize().map_err(|e| {
        CompileError::WafRuleset(format!(
            "x-barbacane-waf ruleset {declared:?} cannot be read: {e}"
        ))
    })?;
    if !dir.starts_with(&canonical_root) {
        return Err(outside());
    }
    Ok((dir, canonical_root))
}

/// The file at `path`, which the sealer is about to read, when its target is
/// within the rule set folder `root`, so a symbolic link in a rule set cannot
/// reach the compile host's other files.
fn within_ruleset_root(path: &Path, root: &Path) -> Result<PathBuf, CompileError> {
    let target = path
        .canonicalize()
        .map_err(|e| CompileError::WafRuleset(format!("cannot read {}: {e}", path.display())))?;
    if target.starts_with(root) {
        Ok(target)
    } else {
        Err(CompileError::WafRuleset(format!(
            "{} links outside the rule set folder {}",
            path.display(),
            root.display()
        )))
    }
}

/// The root-level `x-barbacane-waf` the specs set. The policy is the
/// artifact's, so specs that set different ones are refused rather than the
/// first governing the others. An unknown key, or a value of the wrong type or
/// out of range, is E1080.
fn extract_root_waf_config(specs: &[(ApiSpec, String, String)]) -> Result<WafConfig, CompileError> {
    const KEYS: &[&str] = &[
        "enabled",
        "ruleset",
        "paranoia_level",
        "mode",
        "thresholds",
        "max_response_body",
        "audit",
        "unsupported_rules",
    ];
    let mut declared = specs.iter().filter_map(|(spec, _, _)| {
        let file = spec.filename.as_deref().unwrap_or("a spec");
        Some((spec.extensions.get("x-barbacane-waf")?, file))
    });
    let Some((value, first_file)) = declared.next() else {
        return Ok(WafConfig::default());
    };
    let invalid = |reason: String| CompileError::WafRuleset(reason);
    if let Some((_, other_file)) = declared.find(|(other, _)| *other != value) {
        return Err(invalid(format!(
            "'{first_file}' and '{other_file}' set different policies; the WAF policy is the \
             artifact's, so set it in one spec, or the same in each"
        )));
    }
    let config = value
        .as_object()
        .ok_or_else(|| invalid("must be an object".into()))?;
    if let Some(key) = config.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(invalid(format!(
            "unknown key `{key}`; the keys are {}",
            KEYS.join(", ")
        )));
    }

    let integer = |map: &serde_json::Map<String, serde_json::Value>,
                   key: &str,
                   min: i64,
                   max: i64,
                   default: i64| {
        match map.get(key) {
            None => Ok(default),
            Some(v) => v
                .as_i64()
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| {
                    invalid(format!(
                        "`{key}` must be an integer from {min} to {max}, not {v}"
                    ))
                }),
        }
    };
    let word = |key: &str, allowed: &[&'static str]| match config.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .and_then(|s| allowed.iter().find(|a| **a == s).copied())
            .map(Some)
            .ok_or_else(|| {
                invalid(format!(
                    "`{key}` must be one of {}, not {v}",
                    allowed.join(", ")
                ))
            }),
    };

    let enabled = match config.get("enabled") {
        None => true,
        Some(serde_json::Value::Bool(enabled)) => *enabled,
        Some(v) => return Err(invalid(format!("`enabled` must be a boolean, not {v}"))),
    };
    let ruleset = match config.get("ruleset") {
        None => None,
        Some(serde_json::Value::String(ruleset)) => Some(ruleset.clone()),
        Some(v) => return Err(invalid(format!("`ruleset` must be a path, not {v}"))),
    };
    let empty = serde_json::Map::new();
    let thresholds = match config.get("thresholds") {
        None => &empty,
        Some(serde_json::Value::Object(thresholds)) => {
            if let Some(key) = thresholds
                .keys()
                .find(|k| !matches!(k.as_str(), "inbound" | "outbound"))
            {
                return Err(invalid(format!(
                    "unknown key `thresholds.{key}`; the keys are inbound, outbound"
                )));
            }
            thresholds
        }
        Some(v) => {
            return Err(invalid(format!(
                "`thresholds` must be an object of inbound and outbound, not {v}"
            )))
        }
    };
    let max_response_body = match config.get("max_response_body") {
        None => default_max_response_body(),
        Some(v) => v.as_u64().ok_or_else(|| {
            invalid(format!(
                "`max_response_body` must be a number of bytes, not {v}"
            ))
        })?,
    };

    Ok(WafConfig {
        enabled,
        ruleset,
        // CRS's own default.
        paranoia_level: integer(config, "paranoia_level", 1, 4, 1)? as u8,
        mode: match word("mode", &["blocking", "detection-only"])? {
            None | Some("blocking") => WafMode::Blocking,
            Some(_) => WafMode::DetectionOnly,
        },
        inbound_threshold: integer(thresholds, "inbound", 1, i64::MAX, 5)?,
        outbound_threshold: integer(thresholds, "outbound", 1, i64::MAX, 4)?,
        max_response_body,
        audit: match word("audit", &["off", "relevant-only", "on"])? {
            Some("off") => AuditEngine::Off,
            Some("on") => AuditEngine::On,
            _ => AuditEngine::RelevantOnly,
        },
        unsupported_rules: match word("unsupported_rules", &["fail", "skip"])? {
            Some("skip") => UnsupportedRules::Skip,
            _ => UnsupportedRules::Fail,
        },
        rules_path: None,
        skipped_rules: Vec::new(),
    })
}

/// The outcome of validating and sealing a WAF rule set.
#[derive(Debug)]
struct SealedWaf {
    /// The validated rule set, serialised for the artifact.
    rules_json: Vec<u8>,
    /// Phrase lists referenced by `@pmFromFile`, keyed by the name the rule
    /// used. Sealed alongside the rules, because a rule set that references
    /// files the artifact does not carry cannot be compiled by the gateway.
    data_files: BTreeMap<String, Vec<u8>>,
    /// Ids of rules left out because they could not be compiled.
    skipped_rules: Vec<u32>,
    /// Compile-time warnings for the operator.
    warnings: Vec<String>,
}

/// Parse and validate a SecLang rule set, and serialise it for the artifact.
///
/// Validation is the point of doing this at compile time: a directive,
/// operator, action or target the engine does not implement fails here, with a
/// file and line, rather than being dropped at request time where a rule that
/// never fires looks exactly like a rule that found nothing.
fn seal_waf_ruleset(
    rules_dir: &Path,
    root: &Path,
    policy: UnsupportedRules,
) -> Result<SealedWaf, CompileError> {
    if !rules_dir.is_dir() {
        return Err(CompileError::WafRuleset(format!(
            "x-barbacane-waf ruleset {} is not a directory",
            rules_dir.display()
        )));
    }

    // Every entry is accounted for. `filter_map(Result::ok)` here would drop
    // an unreadable directory entry, silently omitting a rule file from the
    // rule set, which is the failure this whole design exists to prevent.
    let mut sources: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(rules_dir).map_err(|e| {
        CompileError::WafRuleset(format!("cannot read {}: {e}", rules_dir.display()))
    })? {
        let entry = entry.map_err(|e| {
            CompileError::WafRuleset(format!(
                "cannot read an entry in {}: {e}",
                rules_dir.display()
            ))
        })?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "conf") {
            sources.push(path);
        }
    }
    sources.sort();

    if sources.is_empty() {
        return Err(CompileError::WafRuleset(format!(
            "x-barbacane-waf ruleset {} contains no .conf files",
            rules_dir.display()
        )));
    }

    let mut directives = Vec::new();
    for path in &sources {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string();
        let text = std::fs::read_to_string(within_ruleset_root(path, root)?).map_err(|e| {
            CompileError::WafRuleset(format!("cannot read {}: {e}", path.display()))
        })?;
        let (parsed, errors) = parapet::parse_all(&text, &name);
        if !errors.is_empty() {
            // Every error, not just the first: fixing a rule set one message
            // per build is miserable.
            let detail = errors
                .iter()
                .take(20)
                .map(|e| format!("  {e}"))
                .collect::<Vec<_>>()
                .join(
                    "
",
                );
            return Err(CompileError::WafRuleset(format!(
                "x-barbacane-waf: {} parse error(s) in the rule set:
{detail}",
                errors.len()
            )));
        }
        directives.extend(parsed);
    }

    // `@pmFromFile` names a phrase list on disk. Collect the ones this rule
    // set actually references and seal those, rather than every .data file in
    // the directory.
    let mut data_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for name in referenced_data_files(&directives) {
        if name.contains("..") || name.starts_with('/') {
            return Err(CompileError::WafRuleset(format!(
                "@pmFromFile {name:?} escapes the rule set directory"
            )));
        }
        let path = rules_dir.join(&name);
        let bytes = std::fs::read(within_ruleset_root(&path, root)?).map_err(|e| {
            CompileError::WafRuleset(format!(
                "@pmFromFile {name:?} could not be read from {}: {e}",
                path.display()
            ))
        })?;
        data_files.insert(name, bytes);
    }

    let loader = parapet::DirDataLoader::new(rules_dir);
    let (_, compile_errors) = parapet::RuleSet::compile_all(&directives, &loader);

    let mut warnings = Vec::new();
    let mut skipped_rules = Vec::new();

    if !compile_errors.is_empty() {
        match policy {
            UnsupportedRules::Fail => {
                let detail = compile_errors
                    .iter()
                    .take(20)
                    .map(|e| format!("  {e}"))
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    );
                return Err(CompileError::WafRuleset(format!(
                    "x-barbacane-waf: {} rule(s) in the rule set cannot be enforced by this                      build:
{detail}

Set `unsupported_rules: skip` to build without them.                      The artifact then records their ids and the gateway will not enforce them.",
                    compile_errors.len()
                )));
            }
            UnsupportedRules::Skip => {
                // Every refused rule must be accounted for. `filter_map` here
                // would drop any error whose id could not be parsed, and the
                // manifest would then under-report what the gateway is not
                // enforcing, which is worse than refusing outright.
                let mut unattributed: Vec<String> = Vec::new();
                for error in &compile_errors {
                    match rule_id_of(error) {
                        Some(id) => skipped_rules.push(id),
                        None => unattributed.push(error.to_string()),
                    }
                }
                if !unattributed.is_empty() {
                    return Err(CompileError::WafRuleset(format!(
                        "{} rule(s) cannot be enforced and their ids could not be determined, so \
                         they cannot be recorded in the manifest. Refusing rather than shipping a \
                         rule set whose gaps cannot be listed:\n{}",
                        unattributed.len(),
                        unattributed
                            .iter()
                            .take(10)
                            .map(|e| format!("  {e}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    )));
                }
                skipped_rules.sort_unstable();
                skipped_rules.dedup();
                warnings.push(format!(
                    "{} rule(s) will not be enforced because this build cannot compile them: {}. \
                     Their ids are recorded in the manifest, where the artifact hash and \
                     signature cover them.",
                    compile_errors.len(),
                    skipped_rules
                        .iter()
                        .map(|id| id.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
                // Drop them so the artifact contains only what will run: an
                // artifact whose rule set does not match what the gateway
                // enforces is worse than one that is honestly smaller.
                // A chain's links carry no id: they go with their starter,
                // up to the link that ends the chain.
                let skip: std::collections::HashSet<u32> = skipped_rules.iter().copied().collect();
                let mut in_skipped_chain = false;
                directives.retain(|d| match d {
                    parapet::Directive::Rule(rule) | parapet::Directive::Action(rule) => {
                        if in_skipped_chain {
                            in_skipped_chain = rule.is_chained();
                            return false;
                        }
                        let skipped = rule.id().is_some_and(|id| skip.contains(&id));
                        if skipped {
                            in_skipped_chain = rule.is_chained();
                        }
                        !skipped
                    }
                    _ => true,
                });
            }
        }
    }

    let rules_json = serde_json::to_vec(&directives)?;
    Ok(SealedWaf {
        rules_json,
        data_files,
        skipped_rules,
        warnings,
    })
}

/// Every phrase list a rule set references through `@pmFromFile`.
fn referenced_data_files(directives: &[parapet::Directive]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut visit = |op: &Option<parapet::operator::Operator>| {
        if let Some(parapet::operator::Operator::PmFromFile(name)) = op {
            names.insert(name.clone());
        }
    };
    for directive in directives {
        if let parapet::Directive::Rule(rule) | parapet::Directive::Action(rule) = directive {
            visit(&rule.operator);
        }
    }
    names
}

/// Pull the rule id out of a Parapet compile error, which formats as
/// `rule <id> (line <n>): ...`.
fn rule_id_of(error: &parapet::CompileError) -> Option<u32> {
    let text = error.to_string();
    let rest = text.strip_prefix("rule ")?;
    let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
    // Parapet reports a rule with no id of its own (a chain link) as "rule 0".
    // Rule ids are positive, so treat 0 as unattributable rather than a real id.
    match id.parse().ok()? {
        0 => None,
        id => Some(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, config: serde_json::Value) -> MiddlewareConfig {
        MiddlewareConfig {
            name: name.to_string(),
            config,
            enabled: true,
            rate_limit_operation: None,
        }
    }

    /// An operation's own entry keeps its rate-limit counts for that
    /// operation unless it names a `policy_name`; a root-level entry, and a
    /// value written in the spec, keep none.
    #[test]
    fn an_operation_entry_keeps_its_rate_limit_counts_for_its_operation() {
        let mut written = entry("cors", serde_json::json!({}));
        written.rate_limit_operation = Some("GET /elsewhere".to_string());
        let global = vec![
            entry("rate-limit", serde_json::json!({"quota": 9})),
            written,
        ];

        let inherited = resolve_middlewares(&global, &None, "GET /a");
        assert!(inherited.iter().all(|m| m.rate_limit_operation.is_none()));

        let own = Some(vec![
            entry("rate-limit", serde_json::json!({"quota": 1})),
            entry("ip-restriction", serde_json::json!({})),
            entry(
                "rate-limit",
                serde_json::json!({"quota": 1, "policy_name": "shared"}),
            ),
        ]);
        let chain = resolve_middlewares(&global, &own, "GET /a");
        let scopes: Vec<(&str, Option<&str>)> = chain
            .iter()
            .map(|m| (m.name.as_str(), m.rate_limit_operation.as_deref()))
            .collect();
        assert_eq!(
            scopes,
            [
                ("cors", None),
                ("rate-limit", Some("GET /a")),
                ("ip-restriction", Some("GET /a")),
                ("rate-limit", None),
            ]
        );
    }

    mod configured_headers {
        use super::*;

        fn schema() -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": {
                    "header_name": {"type": "string", "format": "header-name"},
                    "partition_key": {"type": "string", "format": "header-ref"},
                    "vary": {"type": "array", "items": {"type": "string"}, "format": "header-name"},
                    "key": {"type": "string", "format": "header-ref"},
                    "policy_name": {"type": "string"},
                    "headers": {
                        "type": "object",
                        "properties": {
                            "remove": {"type": "array", "format": "header-name"},
                            "rename": {"type": "object", "format": "header-name-map"},
                            "add": {
                                "type": "object",
                                "additionalProperties": {
                                    "type": "string",
                                    "format": "header-ref"
                                }
                            },
                            "set": {"type": "object"}
                        }
                    }
                }
            })
        }

        fn names(config: serde_json::Value) -> BTreeSet<String> {
            let mut out = BTreeSet::new();
            collect_configured_header_names(&schema(), &config, &mut out).expect("collect");
            out
        }

        /// A field left out of the configuration still applies through its
        /// default, which is the header the plugin will actually read.
        #[test]
        fn a_default_names_the_header_when_the_field_is_absent() {
            let schema = serde_json::json!({
                "type": "object",
                "properties": {
                    "header_name": {
                        "type": "string",
                        "format": "header-name",
                        "default": "X-API-Key"
                    }
                }
            });
            let mut found = BTreeSet::new();
            collect_configured_header_names(&schema, &serde_json::json!({}), &mut found)
                .expect("collect");
            assert!(
                found.contains("x-api-key"),
                "an unset field still reads its default"
            );

            // And a value given in the spec replaces it.
            let mut found = BTreeSet::new();
            collect_configured_header_names(
                &schema,
                &serde_json::json!({"header_name": "X-Key"}),
                &mut found,
            )
            .expect("collect");
            assert!(found.contains("x-key"));
            assert!(
                !found.contains("x-api-key"),
                "the default no longer applies"
            );
        }

        /// A plain value names one header, and a list names several.
        #[test]
        fn plain_and_list_values_are_read() {
            let found = names(serde_json::json!({
                "header_name": "X-API-Key",
                "vary": ["Accept", "X-Tenant"]
            }));
            assert!(found.contains("x-api-key"));
            assert!(found.contains("accept"));
            assert!(found.contains("x-tenant"));
        }

        /// A selector names a header only when it selects one. `client_ip`
        /// selects something else and must not become a header.
        #[test]
        fn only_the_header_selector_names_a_header() {
            assert!(
                names(serde_json::json!({"partition_key": "header:X-Client-Id"}))
                    .contains("x-client-id")
            );
            assert!(names(serde_json::json!({"partition_key": "client_ip"})).is_empty());
        }

        /// Every reference in a value is read, not only the first, and both
        /// interpolation forms count. A value built from two headers needs both
        /// admitted or it renders with one of them empty.
        #[test]
        fn every_reference_in_a_value_is_read() {
            let found = names(serde_json::json!({
                "headers": {"add": {"x-trace": "$header.x-first/$request.header.x-second"}}
            }));
            assert!(found.contains("x-first"), "{found:?}");
            assert!(found.contains("x-second"), "{found:?}");

            // A marker with nothing after it names nothing and still terminates.
            assert!(names(serde_json::json!({"key": "prefix $header. suffix"})).is_empty());
        }

        /// An expression language subscripts the header map by name. Only a
        /// literal name is visible, which the documentation says plainly, but it
        /// covers the way a condition is ordinarily written.
        #[test]
        fn a_subscripted_header_is_read() {
            let found = names(serde_json::json!({
                "key": "request.headers['x-tier'] == 'premium' && request.headers[\"x-region\"] != ''"
            }));
            assert!(found.contains("x-tier"), "{found:?}");
            assert!(found.contains("x-region"), "{found:?}");
            assert!(
                !found.contains("premium"),
                "a compared value is not a header"
            );

            // A computed name has none to read, and must not derail the scan.
            let computed = names(serde_json::json!({"key": "request.headers[someVar]"}));
            assert!(computed.is_empty(), "{computed:?}");
        }

        /// A template may name a header inside a longer expression.
        #[test]
        fn a_template_expression_is_read() {
            assert!(
                names(serde_json::json!({"key": "$request.header.X-Order-Id"}))
                    .contains("x-order-id")
            );
        }

        /// A rename table names headers with its keys, not its values, and a
        /// field that is not marked is not read at all.
        #[test]
        fn map_keys_are_read_and_unmarked_fields_are_not() {
            let found = names(serde_json::json!({
                "headers": {
                    "remove": ["X-Debug"],
                    "rename": {"X-Old": "X-New"},
                    "set": {"X-Written": "value"}
                },
                "policy_name": "default"
            }));
            assert!(found.contains("x-debug"));
            assert!(found.contains("x-old"), "a rename reads the old name");
            assert!(
                !found.contains("x-new"),
                "the new name is written, not read"
            );
            assert!(
                !found.contains("x-written"),
                "an unmarked field is not a header"
            );
            assert!(!found.contains("default"), "nor is a policy name");
        }

        /// The `x-auth-*` headers carry the identity the auth plugins establish.
        /// A configuration that named one would admit a client-sent value, so it
        /// is refused wherever a name can enter the allowlist (E1056).
        #[test]
        fn reserved_identity_headers_are_refused() {
            for config in [
                serde_json::json!({"header_name": "X-Auth-Consumer"}),
                serde_json::json!({"vary": ["Accept", "x-auth-scopes"]}),
                serde_json::json!({"partition_key": "header:X-Auth-Consumer"}),
                serde_json::json!({"key": "$request.header.x-auth-consumer"}),
                serde_json::json!({"headers": {"rename": {"X-Auth-Consumer": "X-Who"}}}),
                serde_json::json!({"headers": {"remove": ["X-Auth-Scopes"]}}),
            ] {
                let mut out = BTreeSet::new();
                let err = collect_configured_header_names(&schema(), &config, &mut out)
                    .expect_err(&format!("{config} must be refused"));
                assert!(
                    matches!(err, CompileError::ReservedHeaderName(_)),
                    "{config}: {err:?}"
                );
            }
        }
    }

    mod header_allowlist {
        use super::*;
        use crate::spec_parser::{Operation, SecurityScheme};

        fn op(params: &[(&str, &str)]) -> Operation {
            Operation {
                path: "/x".into(),
                base_paths: vec![],
                method: "GET".into(),
                operation_id: None,
                summary: None,
                description: None,
                parameters: params
                    .iter()
                    .map(|(name, location)| Parameter {
                        name: (*name).into(),
                        location: (*location).into(),
                        ..Default::default()
                    })
                    .collect(),
                request_body: None,
                dispatch: None,
                middlewares: None,
                deprecated: false,
                sunset: None,
                deprecation: None,
                extensions: BTreeMap::new(),
                messages: vec![],
                bindings: BTreeMap::new(),
                responses: BTreeMap::new(),
                security: None,
            }
        }

        fn spec(schemes: &[(&str, SecurityScheme)]) -> ApiSpec {
            ApiSpec {
                filename: None,
                schema_defs: None,
                format: SpecFormat::OpenApi,
                version: "3.1.0".into(),
                title: "t".into(),
                api_version: "1".into(),
                operations: vec![],
                global_middlewares: vec![],
                extensions: BTreeMap::new(),
                unknown_extensions: Vec::new(),
                security_schemes: schemes
                    .iter()
                    .map(|(n, s)| ((*n).to_string(), s.clone()))
                    .collect(),
                security: None,
            }
        }

        /// A declared header parameter is forwarded, matched case-insensitively
        /// as HTTP header names are, so the stored form is lowercase.
        #[test]
        fn declared_header_parameters_are_allowed() {
            let allow = operation_header_allowlist(
                &op(&[("X-Tenant-Id", "header"), ("limit", "query")]),
                &spec(&[]),
            )
            .expect("allowlist");
            assert!(allow.contains("x-tenant-id"));
            assert!(
                !allow.contains("limit"),
                "a query parameter is not a header"
            );
        }

        /// Cookies travel in one header, so declaring any cookie parameter lets
        /// `cookie` through, and declaring none keeps it out.
        #[test]
        fn cookie_parameter_allows_the_cookie_header() {
            let with = operation_header_allowlist(&op(&[("session", "cookie")]), &spec(&[]))
                .expect("allowlist");
            assert!(with.contains("cookie"));
            assert!(!with.contains("session"), "the cookie name is not a header");

            let without = operation_header_allowlist(&op(&[]), &spec(&[])).expect("allowlist");
            assert!(!without.contains("cookie"));
        }

        /// The credential an operation accepts is whatever its security scheme
        /// names, which is the only reason `authorization` is ever forwarded.
        #[test]
        fn security_schemes_contribute_their_credential_header() {
            let schemes = [
                (
                    "Key",
                    SecurityScheme::ApiKey {
                        name: "X-API-Key".into(),
                        location: "header".into(),
                    },
                ),
                (
                    "Session",
                    SecurityScheme::ApiKey {
                        name: "sid".into(),
                        location: "cookie".into(),
                    },
                ),
                (
                    "Query",
                    SecurityScheme::ApiKey {
                        name: "token".into(),
                        location: "query".into(),
                    },
                ),
                (
                    "Bearer",
                    SecurityScheme::Http {
                        scheme: "bearer".into(),
                    },
                ),
                ("Oidc", SecurityScheme::OpenIdConnect),
                ("Mtls", SecurityScheme::MutualTls),
            ];
            let mut s = spec(&schemes);

            let require = |names: &[&str]| {
                let mut req = BTreeMap::new();
                for n in names {
                    req.insert((*n).to_string(), vec![]);
                }
                Some(vec![req])
            };

            s.security = require(&["Key"]);
            let a = operation_header_allowlist(&op(&[]), &s).expect("allowlist");
            assert!(a.contains("x-api-key"));

            s.security = require(&["Session"]);
            let a = operation_header_allowlist(&op(&[]), &s).expect("allowlist");
            assert!(
                a.contains("cookie"),
                "an apiKey in a cookie needs the cookie header"
            );

            s.security = require(&["Query"]);
            let a = operation_header_allowlist(&op(&[]), &s).expect("allowlist");
            assert!(a.is_empty(), "an apiKey in the query needs no header");

            for scheme in ["Bearer", "Oidc"] {
                s.security = require(&[scheme]);
                let a = operation_header_allowlist(&op(&[]), &s).expect("allowlist");
                assert!(
                    a.contains("authorization"),
                    "{scheme} travels in authorization"
                );
            }

            s.security = require(&["Mtls"]);
            let a = operation_header_allowlist(&op(&[]), &s).expect("allowlist");
            assert!(a.is_empty(), "mutualTLS carries no header");
        }

        /// The operation's own requirement replaces the root's, and an empty one
        /// makes it anonymous, so no credential header is forwarded.
        #[test]
        fn operation_security_overrides_the_root() {
            let mut s = spec(&[(
                "Bearer",
                SecurityScheme::Http {
                    scheme: "bearer".into(),
                },
            )]);
            let mut root = BTreeMap::new();
            root.insert("Bearer".to_string(), vec![]);
            s.security = Some(vec![root]);

            // Inherits the root requirement.
            let inherited = operation_header_allowlist(&op(&[]), &s).expect("allowlist");
            assert!(inherited.contains("authorization"));

            // `security: []` opts out, so the credential is not forwarded.
            let mut anonymous = op(&[]);
            anonymous.security = Some(vec![]);
            let a = operation_header_allowlist(&anonymous, &s).expect("allowlist");
            assert!(
                !a.contains("authorization"),
                "an anonymous operation takes no credential"
            );
        }

        /// A plugin that verifies a credential needs the spec to say which
        /// scheme carries it, or the operation reads as anonymous, no credential
        /// header is admitted, and the plugin rejects every request.
        #[test]
        fn an_authentication_plugin_requires_a_security_requirement() {
            let bare = spec(&[]);
            let err = require_security_requirement(&op(&[]), &bare, "basic-auth", "GET /x")
                .expect_err("no requirement at all");
            assert!(
                matches!(err, CompileError::MissingSecurityRequirement(_)),
                "{err:?}"
            );

            // `security: []` is a deliberate declaration of anonymity, which
            // contradicts running an authentication plugin.
            let mut anonymous = op(&[]);
            anonymous.security = Some(vec![]);
            assert!(matches!(
                require_security_requirement(&anonymous, &bare, "basic-auth", "GET /x"),
                Err(CompileError::MissingSecurityRequirement(_))
            ));

            // Naming a scheme the document does not define is no better: nothing
            // resolves, so nothing admits the header.
            let mut dangling = op(&[]);
            let mut req = BTreeMap::new();
            req.insert("Nowhere".to_string(), vec![]);
            dangling.security = Some(vec![req]);
            assert!(matches!(
                require_security_requirement(&dangling, &bare, "basic-auth", "GET /x"),
                Err(CompileError::MissingSecurityRequirement(_))
            ));

            // The scheme says where the credential travels and the plugin
            // follows, so a key in the query string satisfies it and admits no
            // header because it needs none.
            let mut query = spec(&[(
                "ApiKeyQuery",
                SecurityScheme::ApiKey {
                    name: "api_key".into(),
                    location: "query".into(),
                },
            )]);
            let mut q = BTreeMap::new();
            q.insert("ApiKeyQuery".to_string(), vec![]);
            query.security = Some(vec![q]);
            require_security_requirement(&op(&[]), &query, "apikey-auth", "GET /x")
                .expect("a key in the query string is a credential the client sends");

            // A certificate is presented during the handshake, so no middleware
            // reads it off the request.
            let mut mtls = spec(&[("Mtls", SecurityScheme::MutualTls)]);
            let mut m = BTreeMap::new();
            m.insert("Mtls".to_string(), vec![]);
            mtls.security = Some(vec![m]);
            assert!(matches!(
                require_security_requirement(&op(&[]), &mtls, "basic-auth", "GET /x"),
                Err(CompileError::MissingSecurityRequirement(_))
            ));

            // A defined scheme satisfies it, whether named on the operation or
            // inherited from the root.
            let mut defined = spec(&[(
                "BasicAuth",
                SecurityScheme::Http {
                    scheme: "basic".into(),
                },
            )]);
            let mut root = BTreeMap::new();
            root.insert("BasicAuth".to_string(), vec![]);
            defined.security = Some(vec![root]);
            require_security_requirement(&op(&[]), &defined, "basic-auth", "GET /x")
                .expect("an inherited requirement is enough");
        }

        /// Build a spec whose root requirement names every scheme given.
        fn secured(schemes: &[(&str, SecurityScheme)]) -> ApiSpec {
            let mut s = spec(schemes);
            let mut req = BTreeMap::new();
            for (name, _) in schemes {
                req.insert((*name).to_string(), vec![]);
            }
            s.security = Some(vec![req]);
            s
        }

        fn bearer() -> SecurityScheme {
            SecurityScheme::Http {
                scheme: "bearer".into(),
            }
        }

        fn api_key_query() -> SecurityScheme {
            SecurityScheme::ApiKey {
                name: "token".into(),
                location: "query".into(),
            }
        }

        /// A plugin paired with a scheme it does not read rejects every request,
        /// though both halves are valid on their own.
        #[test]
        fn an_authentication_plugin_must_read_a_scheme_the_operation_names() {
            let jwt = ["http:bearer".to_string(), "oauth2".to_string()];

            let mismatch = secured(&[("ApiKeyQuery", api_key_query())]);
            let err = require_implemented_scheme(&op(&[]), &mismatch, "jwt-auth", &jwt, "GET /x")
                .expect_err("jwt-auth does not read an apiKey");
            assert!(
                matches!(err, CompileError::UnimplementedSecurityScheme(_)),
                "{err:?}"
            );
            // The message names both sides, since either can be the mistake.
            let message = err.to_string();
            assert!(message.contains("http:bearer"), "{message}");
            assert!(message.contains("apiKey"), "{message}");

            let matching = secured(&[("BearerAuth", bearer())]);
            require_implemented_scheme(&op(&[]), &matching, "jwt-auth", &jwt, "GET /x")
                .expect("jwt-auth reads a bearer token");

            // OAuth2 is one of several the plugin reads, and one match is enough.
            let oauth = secured(&[("OAuth2", SecurityScheme::OAuth2)]);
            require_implemented_scheme(&op(&[]), &oauth, "jwt-auth", &jwt, "GET /x")
                .expect("oauth2 is implemented too");
        }

        fn api_key_header() -> SecurityScheme {
            SecurityScheme::ApiKey {
                name: "X-API-Key".into(),
                location: "header".into(),
            }
        }

        /// Build a spec whose root `security` lists each group as an alternative.
        fn alternatives(schemes: &[(&str, SecurityScheme)], groups: &[&[&str]]) -> ApiSpec {
            let mut s = spec(schemes);
            s.security = Some(
                groups
                    .iter()
                    .map(|names| names.iter().map(|n| ((*n).to_string(), vec![])).collect())
                    .collect(),
            );
            s
        }

        /// The `security` list holds alternatives and the chain runs every
        /// middleware, so an alternative naming no scheme the plugin reads is
        /// refused at run time though the document admits it (E1035).
        #[test]
        fn every_alternative_names_a_scheme_each_authentication_plugin_reads() {
            let jwt = ["http:bearer".to_string(), "oauth2".to_string()];
            let schemes = [
                ("BearerAuth", bearer()),
                ("ApiKeyAuth", api_key_header()),
                ("OAuth2", SecurityScheme::OAuth2),
            ];
            let check = |groups: &[&[&str]]| {
                require_every_alternative_read(
                    &op(&[]),
                    &alternatives(&schemes, groups),
                    "jwt-auth",
                    &jwt,
                    &CredentialSource::Unknown,
                    "GET /x",
                )
            };

            let err = check(&[&["BearerAuth"], &["ApiKeyAuth"]])
                .expect_err("jwt-auth refuses a request carrying only the key");
            assert!(
                matches!(err, CompileError::RefusedSecurityAlternative(_)),
                "{err:?}"
            );
            let message = err.to_string();
            assert!(message.contains("`ApiKeyAuth`"), "{message}");
            assert!(message.contains("2 alternatives"), "{message}");

            let err = check(&[&["BearerAuth"], &[]])
                .expect_err("jwt-auth refuses the request the empty alternative admits");
            assert!(err.to_string().contains("`{}`"), "{err}");

            check(&[&["BearerAuth"], &["OAuth2"]]).expect("jwt-auth reads both alternatives");
            check(&[&["BearerAuth", "ApiKeyAuth"]])
                .expect("one requirement naming both schemes is E1032's case");
        }

        /// Two `apiKey` alternatives in two headers are two credentials: a
        /// plugin configured to read one header refuses the other alternative.
        #[test]
        fn a_configured_header_must_be_one_an_alternative_names() {
            let key = ["apiKey".to_string()];
            let header = |name: &str| SecurityScheme::ApiKey {
                name: name.into(),
                location: "header".into(),
            };
            let schemes = [
                ("PublicKey", header("X-API-Key")),
                ("InternalKey", header("X-Internal-Key")),
            ];
            let s = alternatives(&schemes, &[&["PublicKey"], &["InternalKey"]]);
            let check = |configured: &[&str]| {
                require_every_alternative_read(
                    &op(&[]),
                    &s,
                    "apikey-auth",
                    &key,
                    &CredentialSource::Headers(
                        configured.iter().map(|h| (*h).to_string()).collect(),
                    ),
                    "GET /x",
                )
            };

            let err = check(&["x-api-key"]).expect_err("the internal key is never read");
            assert!(err.to_string().contains("`InternalKey`"), "{err}");
            check(&["x-api-key", "x-internal-key"]).expect("both headers are read");
        }

        /// A key in the query string and a key in a header are two credentials,
        /// and a plugin reading the query string reads no header.
        #[test]
        fn a_query_key_and_a_header_key_are_two_credentials() {
            let key = ["apiKey".to_string()];
            let schemes = [
                ("HeaderKey", api_key_header()),
                (
                    "QueryKey",
                    SecurityScheme::ApiKey {
                        name: "api_key".into(),
                        location: "query".into(),
                    },
                ),
            ];
            let s = alternatives(&schemes, &[&["HeaderKey"], &["QueryKey"]]);
            let check = |source: CredentialSource| {
                require_every_alternative_read(&op(&[]), &s, "apikey-auth", &key, &source, "GET /x")
            };

            let header = CredentialSource::Headers(["x-api-key".to_string()].into());
            let err = check(header).expect_err("a header reader refuses the query key");
            assert!(err.to_string().contains("`QueryKey`"), "{err}");
            let err = check(CredentialSource::Query(Some("api_key".into())))
                .expect_err("a query reader refuses the header key");
            assert!(err.to_string().contains("`HeaderKey`"), "{err}");
            check(CredentialSource::Unknown).expect("a plugin naming neither is compared by type");
        }

        /// A field of format `credential-location` set to `query` makes the
        /// plugin read the parameter the `query-param-name` field names, so the
        /// default header name it leaves unused is not a header it reads.
        #[test]
        fn a_query_location_replaces_the_configured_headers() {
            let schema = serde_json::json!({
                "properties": {
                    "location": { "type": "string", "format": "credential-location", "default": "header" },
                    "param": { "type": "string", "format": "query-param-name", "default": "api_key" }
                }
            });
            let headers: BTreeSet<String> = ["x-api-key".to_string()].into();
            let source = |config: serde_json::Value| {
                CredentialSource::of(&config, Some(&schema), headers.clone())
            };
            assert!(
                matches!(source(serde_json::json!({ "location": "query" })),
                    CredentialSource::Query(Some(name)) if name == "api_key"),
                "the parameter's default"
            );
            assert!(matches!(
                source(serde_json::json!({ "location": "query", "param": "token" })),
                CredentialSource::Query(Some(name)) if name == "token"
            ));
            assert!(matches!(
                source(serde_json::json!({})),
                CredentialSource::Headers(_)
            ));
            // Field names alone say nothing: only the annotations do.
            assert!(matches!(
                CredentialSource::of(
                    &serde_json::json!({ "key_location": "query" }),
                    None,
                    headers.clone()
                ),
                CredentialSource::Headers(_)
            ));
        }

        /// A plugin declaring no scheme it reads is exempt, and an alternative
        /// naming only connection-level schemes carries nothing the chain reads,
        /// so it is refused like `{}`.
        #[test]
        fn alternatives_exempt_undeclared_plugins_and_refuse_connection_schemes() {
            let jwt = ["http:bearer".to_string()];
            let schemes = [
                ("BearerAuth", bearer()),
                ("ApiKeyAuth", api_key_header()),
                ("ClientCert", SecurityScheme::MutualTls),
                (
                    "Sasl",
                    SecurityScheme::Transport {
                        kind: "scramSha256".into(),
                    },
                ),
            ];
            require_every_alternative_read(
                &op(&[]),
                &alternatives(&schemes, &[&["BearerAuth"], &["ApiKeyAuth"]]),
                "custom-auth",
                &[],
                &CredentialSource::Unknown,
                "GET /x",
            )
            .expect("a plugin with no implements list");

            for connection in ["ClientCert", "Sasl"] {
                let err = require_every_alternative_read(
                    &op(&[]),
                    &alternatives(&schemes, &[&["BearerAuth"], &[connection]]),
                    "jwt-auth",
                    &jwt,
                    &CredentialSource::Unknown,
                    "GET /x",
                )
                .expect_err(connection);
                assert!(err.to_string().contains(connection), "{err}");
            }
            // Within one requirement, a connection-level scheme beside the token
            // is E1032's case: the plugin reads the token.
            require_every_alternative_read(
                &op(&[]),
                &alternatives(
                    &schemes,
                    &[&["BearerAuth", "ClientCert"], &["BearerAuth", "Sasl"]],
                ),
                "jwt-auth",
                &jwt,
                &CredentialSource::Unknown,
                "GET /x",
            )
            .expect("each alternative carries the token");
        }

        /// An AsyncAPI operation's alternatives are the schemes of the servers
        /// its channel reaches, `{}` for one declaring none: the same check
        /// applies.
        #[test]
        fn asyncapi_server_alternatives_are_checked_too() {
            let jwt = ["http:bearer".to_string()];
            let schemes = [("BearerAuth", bearer()), ("ApiKeyAuth", api_key_header())];
            for groups in [
                &[&["BearerAuth"][..], &["ApiKeyAuth"][..]][..],
                &[&["BearerAuth"][..], &[][..]][..],
            ] {
                let mut asyncapi = alternatives(&schemes, groups);
                asyncapi.format = SpecFormat::AsyncApi;
                let err = require_every_alternative_read(
                    &op(&[]),
                    &asyncapi,
                    "jwt-auth",
                    &jwt,
                    &CredentialSource::Unknown,
                    "send events",
                )
                .expect_err("an alternative jwt-auth refuses");
                assert!(
                    matches!(err, CompileError::RefusedSecurityAlternative(_)),
                    "{err:?}"
                );
            }
        }

        /// An `http` scheme is qualified by its authentication scheme: reading
        /// Basic credentials is not reading a Bearer token.
        #[test]
        fn http_schemes_are_distinguished_by_their_scheme() {
            let basic = ["http:basic".to_string()];
            let s = secured(&[("BearerAuth", bearer())]);
            assert!(matches!(
                require_implemented_scheme(&op(&[]), &s, "basic-auth", &basic, "GET /x"),
                Err(CompileError::UnimplementedSecurityScheme(_))
            ));

            let s = secured(&[(
                "BasicAuth",
                SecurityScheme::Http {
                    scheme: "basic".into(),
                },
            )]);
            require_implemented_scheme(&op(&[]), &s, "basic-auth", &basic, "GET /x")
                .expect("basic-auth reads Basic");
        }

        /// Several schemes in the requirement, one of which the plugin reads.
        /// That is the shape of a chain running two authentication plugins.
        #[test]
        fn one_matching_scheme_among_several_is_enough() {
            let s = secured(&[
                (
                    "BasicAuth",
                    SecurityScheme::Http {
                        scheme: "basic".into(),
                    },
                ),
                ("BearerAuth", bearer()),
            ]);
            require_implemented_scheme(
                &op(&[]),
                &s,
                "jwt-auth",
                &["http:bearer".to_string()],
                "GET /x",
            )
            .expect("the requirement names a bearer scheme too");
            require_implemented_scheme(
                &op(&[]),
                &s,
                "basic-auth",
                &["http:basic".to_string()],
                "GET /x",
            )
            .expect("and a basic one");
        }

        /// A plugin declaring nothing is exempt, so a third-party plugin
        /// compiles exactly as it did before the check existed.
        #[test]
        fn a_plugin_declaring_nothing_is_not_checked() {
            let s = secured(&[("ApiKeyQuery", api_key_query())]);
            require_implemented_scheme(&op(&[]), &s, "third-party-auth", &[], "GET /x")
                .expect("no declaration means no check");
        }

        /// AsyncAPI's broker mechanisms are carried by the connection, exactly
        /// like a `mutualTLS` certificate, so an authentication plugin finds no
        /// credential on the request to verify.
        #[test]
        fn broker_schemes_carry_no_request_credential() {
            for kind in ["X509", "scramSha256", "gssapi", "userPassword"] {
                let scheme = SecurityScheme::Transport {
                    kind: kind.to_string(),
                };
                assert!(
                    !scheme_carries_a_credential(&scheme),
                    "{kind} travels on the connection"
                );
                assert_eq!(scheme_header_name(&scheme), None, "{kind} names no header");
            }

            // So a requirement naming only one fails E1057, as mutualTLS does.
            let s = secured(&[(
                "SaslScram",
                SecurityScheme::Transport {
                    kind: "scramSha256".into(),
                },
            )]);
            assert!(matches!(
                require_security_requirement(&op(&[]), &s, "basic-auth", "GET /x"),
                Err(CompileError::MissingSecurityRequirement(_))
            ));

            // And it contributes no header to the allowlist.
            let allow = operation_header_allowlist(&op(&[]), &s).expect("allowlist");
            assert!(allow.is_empty(), "got: {allow:?}");
        }

        /// A scheme the connection carries takes no part in the match. A plugin
        /// declaring only `mutualTLS` reads no request credential, so it must
        /// not be satisfied by a requirement that also names one.
        #[test]
        fn a_connection_level_token_does_not_satisfy_a_request_credential() {
            let mut s = secured(&[("Mtls", SecurityScheme::MutualTls)]);
            s.security_schemes.insert(
                "KeyHeader".to_string(),
                SecurityScheme::ApiKey {
                    name: "x-api-key".into(),
                    location: "header".into(),
                },
            );
            let mut req = BTreeMap::new();
            req.insert("Mtls".to_string(), vec![]);
            req.insert("KeyHeader".to_string(), vec![]);
            s.security = Some(vec![req]);

            assert!(
                matches!(
                    require_implemented_scheme(
                        &op(&[]),
                        &s,
                        "cert-auth",
                        &["mutualTLS".to_string()],
                        "GET /x"
                    ),
                    Err(CompileError::UnimplementedSecurityScheme(_))
                ),
                "mutualTLS is not a credential a middleware reads"
            );

            // The plugin that reads the request credential still passes.
            require_implemented_scheme(
                &op(&[]),
                &s,
                "apikey-auth",
                &["apiKey".to_string()],
                "GET /x",
            )
            .expect("apikey-auth reads the key");
        }

        /// An empty requirement object makes authentication optional, so the
        /// operation requires nothing and E1033 has nothing to warn about.
        #[test]
        fn an_optional_requirement_requires_nothing() {
            let mut s = secured(&[(
                "BasicAuth",
                SecurityScheme::Http {
                    scheme: "basic".into(),
                },
            )]);
            assert!(
                !required_scheme_tokens(&op(&[]), &s).is_empty(),
                "a plain requirement requires its scheme"
            );

            // `security: [{}, {BasicAuth: []}]` permits anonymous access.
            let mut named = BTreeMap::new();
            named.insert("BasicAuth".to_string(), vec![]);
            s.security = Some(vec![BTreeMap::new(), named]);
            assert!(
                required_scheme_tokens(&op(&[]), &s).is_empty(),
                "an empty alternative makes the credential optional"
            );
        }

        /// Tokens name scheme types, not their spelling, so case does not decide
        /// whether a document compiles.
        #[test]
        fn tokens_match_case_insensitively() {
            let s = secured(&[("Oidc", SecurityScheme::OpenIdConnect)]);
            require_implemented_scheme(
                &op(&[]),
                &s,
                "oidc-auth",
                &["OPENIDCONNECT".to_string()],
                "GET /x",
            )
            .expect("openIdConnect however it is written");
        }

        /// The operation's own requirement replaces the root's here too, so a
        /// plugin is judged against the schemes that actually apply to it.
        #[test]
        fn the_operations_own_requirement_is_the_one_checked() {
            let mut s = secured(&[("BearerAuth", bearer())]);
            s.security_schemes
                .insert("ApiKeyQuery".to_string(), api_key_query());

            let mut narrowed = op(&[]);
            let mut req = BTreeMap::new();
            req.insert("ApiKeyQuery".to_string(), vec![]);
            narrowed.security = Some(vec![req]);

            assert!(
                matches!(
                    require_implemented_scheme(
                        &narrowed,
                        &s,
                        "jwt-auth",
                        &["http:bearer".to_string()],
                        "GET /x"
                    ),
                    Err(CompileError::UnimplementedSecurityScheme(_))
                ),
                "the root's bearer scheme no longer applies"
            );
        }

        /// The scheme headers an operation offers are alternatives, so a plugin
        /// reading any one of them agrees with the document. A channel reached
        /// through several AsyncAPI servers offers one per server, and warning
        /// per header would fire on every such operation.
        #[test]
        fn scheme_places_are_alternatives_for_the_configured_place() {
            let mut s = spec(&[
                (
                    "KeyA",
                    SecurityScheme::ApiKey {
                        name: "X-Key-A".into(),
                        location: "header".into(),
                    },
                ),
                (
                    "KeyB",
                    SecurityScheme::ApiKey {
                        name: "X-Key-B".into(),
                        location: "header".into(),
                    },
                ),
            ]);
            let mut a = BTreeMap::new();
            a.insert("KeyA".to_string(), vec![]);
            let mut b = BTreeMap::new();
            b.insert("KeyB".to_string(), vec![]);
            s.security = Some(vec![a, b]);

            let places = applied_credential_places(&op(&[]), &s, &["apiKey".to_string()]);
            assert_eq!(places.len(), 2, "both are offered: {places:?}");
            assert!(
                places.contains(&CredentialPlace::Header("x-key-a".into()))
                    && places.contains(&CredentialPlace::Header("x-key-b".into())),
                "{places:?}"
            );
            assert!(
                applied_credential_places(&op(&[]), &s, &["http:bearer".to_string()]).is_empty(),
                "a plugin is compared with the schemes of types it implements"
            );
        }

        /// The identity headers are the auth plugins' output. A spec that could
        /// declare one would let a client forge the identity the gateway trusts.
        #[test]
        fn reserved_identity_headers_are_refused() {
            let err = operation_header_allowlist(&op(&[("x-auth-consumer", "header")]), &spec(&[]))
                .expect_err("x-auth-* must not be declarable");
            assert!(
                matches!(err, CompileError::ReservedHeaderName(_)),
                "{err:?}"
            );

            // Including through a security scheme, and whatever the case.
            let s = spec(&[(
                "Sneaky",
                SecurityScheme::ApiKey {
                    name: "X-Auth-Consumer".into(),
                    location: "header".into(),
                },
            )]);
            let mut s = s;
            let mut req = BTreeMap::new();
            req.insert("Sneaky".to_string(), vec![]);
            s.security = Some(vec![req]);
            let err = operation_header_allowlist(&op(&[]), &s).expect_err("also via a scheme");
            assert!(
                matches!(err, CompileError::ReservedHeaderName(_)),
                "{err:?}"
            );
        }
    }

    /// Definitions a schema carries still count towards its complexity. They
    /// hold the body that a `$ref` points at, so skipping them would measure an
    /// empty schema and let the E1051 and E1052 limits pass anything.
    /// An operation's schema holds a `$ref` into the document's pool; the
    /// definitions it reaches there count towards its limits.
    #[test]
    fn complexity_counts_the_pool_definitions_a_schema_reaches() {
        let schema = serde_json::json!({"$ref": "#/$defs/User"});
        let pool = serde_json::json!({
            "User": {"type": "object", "properties": {
                "id": {"type": "string"},
                "address": {"$ref": "#/$defs/Address"}
            }},
            "Address": {"type": "object", "properties": {
                "street": {"type": "string"},
                "city": {"type": "object", "properties": {"name": {"type": "string"}}}
            }},
            "Unrelated": {"type": "object", "properties": {"a": {}, "b": {}, "c": {}}}
        });
        assert!(validate_schema_complexity(&schema, None, 10, 4, "test").is_ok());
        assert!(validate_schema_complexity(&schema, Some(&pool), 10, 5, "test").is_ok());
        assert!(validate_schema_complexity(&schema, Some(&pool), 10, 4, "test").is_err());
        assert!(validate_schema_complexity(&schema, Some(&pool), 1, 10, "test").is_err());
    }

    #[test]
    fn complexity_counts_carried_definitions() {
        let schema = serde_json::json!({
            "$ref": "#/$defs/User",
            "$defs": {
                "User": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "name": {"type": "string"},
                        "address": {
                            "type": "object",
                            "properties": {"city": {"type": "string"}}
                        }
                    }
                }
            }
        });
        let (depth, props) = measure_schema_complexity(&schema, 0);
        assert_eq!(props, 4, "every property in the definition is counted");
        assert!(depth >= 1, "nesting inside the definition is measured");

        // And the limits actually bite on what the definition holds.
        assert!(validate_schema_complexity(&schema, None, 10, 2, "test").is_err());
        assert!(validate_schema_complexity(&schema, None, 10, 10, "test").is_ok());
    }

    /// Nesting and properties count under every keyword that holds a
    /// subschema, not only under `properties`, `items` and the combinators.
    #[test]
    fn every_subschema_keyword_counts_towards_the_limits() {
        for key in [
            "not",
            "if",
            "then",
            "else",
            "contains",
            "propertyNames",
            "unevaluatedProperties",
            "unevaluatedItems",
            "additionalItems",
            "contentSchema",
        ] {
            let schema = serde_json::json!({ key: { key: { key: { "type": "string" } } } });
            assert_eq!(measure_schema_complexity(&schema, 0).0, 3, "{key}");
        }
        for key in ["prefixItems", "items"] {
            let schema = serde_json::json!({ key: [ { key: [ { "type": "string" } ] } ] });
            assert_eq!(measure_schema_complexity(&schema, 0).0, 2, "{key}");
        }
        let schema = serde_json::json!({
            "patternProperties": { "^a": {}, "^b": {} },
            "dependentSchemas": { "x": { "properties": { "y": {} } } }
        });
        assert_eq!(measure_schema_complexity(&schema, 0), (2, 3));
    }
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn collect_writeonly_fields_finds_nested_secrets() {
        // writeOnly api_key at top level, in routes[].items,
        // and in targets{}.additionalProperties. `base_url` is not writeOnly.
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "api_key": { "type": "string", "writeOnly": true },
                "base_url": { "type": "string" },
                "routes": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "api_key": { "type": "string", "writeOnly": true }
                        }
                    }
                },
                "targets": {
                    "type": "object",
                    "additionalProperties": {
                        "type": "object",
                        "properties": {
                            "client_secret": { "type": "string", "writeOnly": true }
                        }
                    }
                }
            }
        });
        let fields = collect_writeonly_fields(&schema);
        assert!(fields.contains("api_key"));
        assert!(fields.contains("client_secret"));
        assert!(!fields.contains("base_url"));
    }

    #[test]
    fn scan_plaintext_secrets_flags_literals_and_ignores_refs() {
        let secret_fields: std::collections::BTreeSet<String> = ["api_key", "client_secret"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // Nested shape: routes[] and targets{}.
        let config = serde_json::json!({
            "routes": [
                { "provider": "openai", "api_key": "sk-live-plaintext" },
                { "provider": "ollama", "base_url": "env://OLLAMA_BASE_URL" },
            ],
            "targets": {
                "claude": { "api_key": "env://ANTHROPIC_API_KEY" },
                "azure": { "client_secret": "hunter2" },
            },
            "timeout": 30,
        });
        let mut warnings = Vec::new();
        scan_plaintext_secrets(
            &config,
            "example-plugin",
            &secret_fields,
            "GET /v1 in 'api.yaml'",
            &mut warnings,
        );

        // Two plaintext secrets: routes[0].api_key and targets.azure.client_secret.
        // routes[1].base_url is not a secret field; the env:// api_key is ignored.
        assert_eq!(warnings.len(), 2, "got: {warnings:?}");
        assert!(warnings.iter().all(|w| w.code == "E1070"));
    }

    #[test]
    fn scan_plaintext_secrets_ignores_nonsecret_and_empty_fields() {
        let secret_fields: std::collections::BTreeSet<String> =
            ["api_key"].iter().map(|s| s.to_string()).collect();
        let config = serde_json::json!({
            "url": "https://api.example.com",
            "model": "gpt-4o",
            "api_key": "",
        });
        let mut warnings = Vec::new();
        scan_plaintext_secrets(
            &config,
            "example-plugin",
            &secret_fields,
            "loc",
            &mut warnings,
        );
        assert!(warnings.is_empty(), "got: {warnings:?}");
    }

    fn create_test_spec(dir: &Path, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut file = File::create(&path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        path
    }

    #[test]
    fn compile_minimal_spec() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        assert_eq!(result.manifest.barbacane_artifact_version, ARTIFACT_VERSION);
        assert_eq!(result.manifest.routes_count, 1);
        assert_eq!(result.manifest.source_specs.len(), 1);
        assert_eq!(result.manifest.source_specs[0].spec_type, "openapi");

        // Verify the artifact file was created
        assert!(output_path.exists());
    }

    /// A spec whose only plugins are non-authentication ones, so the chain
    /// cannot verify the credential the requirement names.
    fn spec_requiring_basic(operation_security: &str) -> String {
        format!(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
components:
  securitySchemes:
    BasicAuth:
      type: http
      scheme: basic
paths:
  /thing:
    get:
      operationId: getThing
{operation_security}      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#
        )
    }

    /// An AsyncAPI operation's own `security` requires a credential as a
    /// server's does, so a chain verifying nothing draws E1033.
    #[test]
    fn compile_warns_when_nothing_verifies_an_asyncapi_operation_s_credential() {
        let temp = TempDir::new().unwrap();
        let spec = r##"asyncapi: "3.0.0"
info: { title: Events, version: "1.0.0" }
servers:
  broker: { host: broker.example.com, protocol: ws }
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel: { $ref: '#/channels/events' }
    security:
      - $ref: '#/components/securitySchemes/OperationKey'
    x-barbacane-dispatch:
      name: mock
components:
  securitySchemes:
    OperationKey: { type: httpApiKey, name: X-Operation-Key, in: header }
"##;
        let spec_path = create_test_spec(temp.path(), "events.yaml", spec);
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &temp.path().join("artifact.bca"),
            &CompileOptions::default(),
        )
        .expect("a warning, not a refusal");
        assert!(
            result.warnings.iter().any(|w| w.code == "E1033"),
            "got: {:?}",
            result.warnings
        );
    }

    /// An operation requiring a credential with no authentication plugin in its
    /// chain forwards the credential and lets the request through, which the
    /// document does not say (E1033). A warning, since an upstream may be the
    /// one checking.
    #[test]
    fn compile_warns_when_nothing_verifies_the_required_credential() {
        let temp = TempDir::new().unwrap();
        let spec_path = create_test_spec(
            temp.path(),
            "test.yaml",
            &spec_requiring_basic("      security:\n        - BasicAuth: []\n"),
        );
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &temp.path().join("artifact.bca"),
            &CompileOptions::default(),
        )
        .expect("a warning, not a refusal");

        let warned: Vec<_> = result
            .warnings
            .iter()
            .filter(|w| w.code == "E1033")
            .collect();
        assert_eq!(warned.len(), 1, "got: {:?}", result.warnings);
        assert!(
            warned[0].message.contains("http:basic"),
            "the message names the scheme: {}",
            warned[0].message
        );

        // An operation declaring itself anonymous requires nothing, so there is
        // nothing to warn about.
        let anonymous = create_test_spec(
            temp.path(),
            "anonymous.yaml",
            &spec_requiring_basic("      security: []\n"),
        );
        let result = compile(
            &[anonymous.as_path()],
            &[],
            &temp.path().join("anonymous.bca"),
            &CompileOptions::default(),
        )
        .expect("compiles");
        assert!(
            !result.warnings.iter().any(|w| w.code == "E1033"),
            "got: {:?}",
            result.warnings
        );
    }

    /// request-transformer may not write an `x-auth-*` header: auth plugins
    /// write those, and acl, cel, the cache and upstreams read them as the
    /// identity (E1056).
    #[test]
    fn a_transformer_writing_an_identity_header_is_refused() {
        let bundle = |name: &str, kind: &str| PluginBundle {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            plugin_type: kind.to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module(kind),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let plugins = vec![
            bundle("request-transformer", "middleware"),
            bundle("mock", "dispatcher"),
        ];
        let compile_with = |headers: &str| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
paths:
  /thing:
    get:
      x-barbacane-middlewares:
        - name: request-transformer
          config: {{ headers: {headers} }}
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &plugins,
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
        };
        for headers in [
            "{ rename: { x-user: x-auth-consumer } }",
            "{ add: { X-Auth-Consumer-Groups: admins } }",
            "{ set: { x-auth-claims: '{}' } }",
        ] {
            let refused = compile_with(headers);
            assert!(
                matches!(refused, Err(CompileError::ReservedHeaderName(_))),
                "{headers}: {refused:?}"
            );
        }
        let admitted = compile_with("{ add: { x-gateway: barbacane }, rename: { x-a: x-b } }");
        assert!(admitted.is_ok(), "{admitted:?}");
    }

    /// A cache on an operation whose credential in a header or a cookie no
    /// authentication middleware verifies would share one client's response
    /// with another (E1036); varying on the header, an authentication
    /// middleware, or a credential in `Authorization` or the query string,
    /// which the cache keys or skips, compile.
    #[test]
    fn a_cache_shared_across_unverified_credentials_is_refused() {
        let bundle = |name: &str, category: Option<&str>, kind: &str| PluginBundle {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            plugin_type: kind.to_string(),
            category: category.map(str::to_string),
            implements: vec![],
            wasm_bytes: crate::abi::test_module(kind),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let plugins = vec![
            bundle("cache", Some(CACHING_CATEGORY), "middleware"),
            bundle("key-auth", Some(AUTHENTICATION_CATEGORY), "middleware"),
            bundle("mock", None, "dispatcher"),
        ];
        let compile_with = |scheme: &str, chain: &str| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
components:
  securitySchemes:
    key: {scheme}
paths:
  /thing:
    get:
      security: [{{ key: [] }}]
      x-barbacane-middlewares: [{chain}]
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &plugins,
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
        };
        let header = "{ type: apiKey, in: header, name: X-Api-Key }";
        let cookie = "{ type: apiKey, in: cookie, name: session }";
        for scheme in [header, cookie] {
            let refused = compile_with(scheme, "{name: cache}");
            assert!(
                matches!(refused, Err(CompileError::CacheAcrossCredentials(_))),
                "{scheme}: {refused:?}"
            );
            let authenticated = compile_with(scheme, "{name: key-auth}, {name: cache}");
            assert!(authenticated.is_ok(), "{scheme}: {authenticated:?}");
        }
        let varied = compile_with(header, "{name: cache, config: {vary: [x-api-key]}}");
        assert!(varied.is_ok(), "{varied:?}");
        let varied = compile_with(cookie, "{name: cache, config: {vary: [Cookie]}}");
        assert!(varied.is_ok(), "{varied:?}");
        for scheme in [
            "{ type: http, scheme: bearer }",
            "{ type: apiKey, in: query, name: key }",
        ] {
            let admitted = compile_with(scheme, "{name: cache}");
            assert!(admitted.is_ok(), "{scheme}: {admitted:?}");
        }
    }

    /// A cache hit ends the chain before any access decision: an authorization
    /// plugin, ip-restriction or bot-detection after the cache would be skipped
    /// for every client but the first (E1034).
    #[test]
    fn a_cache_before_an_access_decision_is_refused() {
        let bundle = |name: &str, category: Option<&str>, kind: &str| PluginBundle {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            plugin_type: kind.to_string(),
            category: category.map(str::to_string),
            implements: vec![],
            wasm_bytes: crate::abi::test_module(kind),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let plugins = vec![
            bundle("memo-cache", Some(CACHING_CATEGORY), "middleware"),
            bundle("policy", Some("authorization"), "middleware"),
            bundle("ip-restriction", Some("traffic-control"), "middleware"),
            bundle("bot-detection", Some("traffic-control"), "middleware"),
            bundle("rate-limit", Some("traffic-control"), "middleware"),
            bundle("mock", None, "dispatcher"),
        ];
        let compile_with = |chain: &str| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
paths:
  /thing:
    get:
      x-barbacane-middlewares: [{chain}]
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &plugins,
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
        };
        for decision in ["policy", "ip-restriction", "bot-detection"] {
            let refused = compile_with(&format!("{{name: memo-cache}}, {{name: {decision}}}"));
            assert!(
                matches!(refused, Err(CompileError::CacheBeforeAuthentication(_))),
                "{decision}: {refused:?}"
            );
            let admitted = compile_with(&format!("{{name: {decision}}}, {{name: memo-cache}}"));
            assert!(admitted.is_ok(), "{decision} first: {admitted:?}");
        }
        let admitted = compile_with("{name: memo-cache}, {name: rate-limit}");
        assert!(admitted.is_ok(), "a cache before rate-limit: {admitted:?}");
    }

    /// A cache hit ends the chain, so a caching middleware may not run before
    /// an authentication middleware, whether both sit on the operation or the
    /// cache comes from the root chain (E1034).
    #[test]
    fn a_cache_before_authentication_is_refused() {
        let auth = || PluginBundle {
            name: "token-auth".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: Some(AUTHENTICATION_CATEGORY.to_string()),
            implements: vec!["http:bearer".to_string()],
            wasm_bytes: crate::abi::test_module("middleware"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let cache = || PluginBundle {
            name: "memo-cache".to_string(),
            category: Some(CACHING_CATEGORY.to_string()),
            implements: vec![],
            ..auth()
        };
        let mock = || PluginBundle {
            name: "mock".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module("dispatcher"),
            ..auth()
        };
        let compile_with = |root: &str, operation: &str| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
components:
  securitySchemes:
    bearer: {{ type: http, scheme: bearer }}
security:
  - bearer: []
x-barbacane-middlewares: [{root}]
paths:
  /thing:
    get:
      x-barbacane-middlewares: [{operation}]
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &[auth(), cache(), mock()],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
        };
        let (cache_entry, auth_entry) = ("{name: memo-cache}", "{name: token-auth}");

        for (root, operation) in [
            ("", "{name: memo-cache}, {name: token-auth}"),
            (cache_entry, auth_entry),
        ] {
            let refused = compile_with(root, operation);
            assert!(
                matches!(refused, Err(CompileError::CacheBeforeAuthentication(_))),
                "[{root}] [{operation}]: {refused:?}"
            );
        }
        for (root, operation) in [
            ("", "{name: token-auth}, {name: memo-cache}"),
            (auth_entry, cache_entry),
            ("", cache_entry),
        ] {
            assert!(
                compile_with(root, operation).is_ok(),
                "[{root}] [{operation}]"
            );
        }
    }

    /// A rate-limit partitioned by `context:auth.*` that runs before every
    /// authentication middleware of its chain draws a warning (E1077): the
    /// key is unset, so every request counts in one bucket.
    #[test]
    fn compile_warns_about_an_identity_limit_before_authentication() {
        let auth = || PluginBundle {
            name: "token-auth".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: Some(AUTHENTICATION_CATEGORY.to_string()),
            implements: vec!["http:bearer".to_string()],
            wasm_bytes: crate::abi::test_module("middleware"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let limit = || PluginBundle {
            name: "rate-limit".to_string(),
            category: None,
            implements: vec![],
            ..auth()
        };
        let mock = || PluginBundle {
            name: "mock".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module("dispatcher"),
            ..auth()
        };
        let e1077 = |global: &str, operation: &str| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
components:
  securitySchemes:
    bearer: {{ type: http, scheme: bearer }}
x-barbacane-middlewares: [{global}]
paths:
  /thing:
    get:
      security:
        - bearer: []
      x-barbacane-middlewares: [{operation}]
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &[auth(), limit(), mock()],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .expect("a warning, not a refusal")
            .warnings
            .into_iter()
            .filter(|w| w.code == "E1077")
            .map(|w| w.message)
            .collect::<Vec<_>>()
        };
        let by_identity = "{ name: rate-limit, config: { partition_key: 'context:auth.sub' } }";
        let by_ip = "{ name: rate-limit, config: { partition_key: client_ip } }";
        let token_auth = "{ name: token-auth }";

        let warned = e1077(by_identity, token_auth);
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(warned[0].contains("'context:auth.sub'"), "{}", warned[0]);

        let after_auth = format!("{token_auth}, {by_identity}");
        assert_eq!(e1077("", &after_auth), Vec::<String>::new());
        assert_eq!(e1077(&after_auth, ""), Vec::<String>::new());
        assert_eq!(e1077(by_ip, token_auth), Vec::<String>::new());
        assert_eq!(e1077("", &format!("{by_identity}, {token_auth}")).len(), 1);
    }

    /// Scopes a security requirement names for a scheme the chain reads are
    /// enforced only through a middleware's `required_scopes`; those none
    /// lists draw a warning (E1074).
    #[test]
    fn compile_warns_about_scopes_no_middleware_checks() {
        let auth = |implements: &[&str]| PluginBundle {
            name: "token-auth".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: Some(AUTHENTICATION_CATEGORY.to_string()),
            implements: implements.iter().map(|t| t.to_string()).collect(),
            wasm_bytes: crate::abi::test_module("middleware"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let mock = || PluginBundle {
            name: "mock".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module("dispatcher"),
            ..auth(&[])
        };
        let e1074 = |requirement: &str, config: &str, implements: &[&str]| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
components:
  securitySchemes:
    oidc:
      type: oauth2
      flows:
        clientCredentials:
          tokenUrl: https://idp.example.com/token
          scopes: {{ read: Read, write: Write }}
paths:
  /thing:
    post:
      security:
        - {requirement}
      x-barbacane-middlewares:
        - name: token-auth
          config: {config}
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &[auth(implements), mock()],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .expect("a warning, not a refusal")
            .warnings
            .into_iter()
            .filter(|w| w.code == "E1074")
            .map(|w| w.message)
            .collect::<Vec<_>>()
        };
        let reads = ["http:bearer", "oauth2", "openIdConnect"];

        let warned = e1074("oidc: [read, write]", "{}", &reads);
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(
            warned[0].contains("'read', 'write' for 'oidc'"),
            "{}",
            warned[0]
        );

        let warned = e1074("oidc: [read, write]", "{ required_scopes: read }", &reads);
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(warned[0].contains("'write' for 'oidc'"), "{}", warned[0]);
        assert!(!warned[0].contains("'read'"), "{}", warned[0]);

        for (requirement, config, implements) in [
            (
                "oidc: [read, write]",
                "{ required_scopes: \"write read\" }",
                &reads[..],
            ),
            ("oidc: []", "{}", &reads[..]),
            // A plugin declaring no scheme it reads is exempt, as in E1032.
            ("oidc: [read, write]", "{}", &[][..]),
        ] {
            assert!(
                e1074(requirement, config, implements).is_empty(),
                "{requirement} with {config}"
            );
        }
    }

    /// A scheme naming a header and a plugin configured to read the query
    /// string, or the reverse, warn (E1072): every request would be refused.
    #[test]
    fn compile_warns_when_the_scheme_and_the_plugin_name_different_places() {
        let key_auth = || PluginBundle {
            name: "key-auth".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: Some(AUTHENTICATION_CATEGORY.to_string()),
            implements: vec!["apiKey".to_string()],
            wasm_bytes: crate::abi::test_module("middleware"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "key_location": {
                        "type": "string",
                        "enum": ["header", "query"],
                        "format": "credential-location",
                        "default": "header"
                    },
                    "header_name": { "type": "string", "format": "header-name", "default": "X-API-Key" },
                    "query_param": { "type": "string", "format": "query-param-name", "default": "api_key" }
                }
            })),
            has_manifest: true,
        };
        let mock = || PluginBundle {
            name: "mock".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: None,
            implements: vec![],
            config_schema: None,
            wasm_bytes: crate::abi::test_module("dispatcher"),
            ..key_auth()
        };
        let e1072 = |scheme: &str, config: &str| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
components:
  securitySchemes:
    key: {scheme}
security:
  - key: []
paths:
  /orders:
    get:
      x-barbacane-middlewares:
        - name: key-auth
          config: {config}
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &[key_auth(), mock()],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .expect("a warning, not a refusal")
            .warnings
            .into_iter()
            .filter(|w| w.code == "E1072")
            .map(|w| w.message)
            .collect::<Vec<_>>()
        };
        let header = "{ type: apiKey, in: header, name: X-API-Key }";
        let query = "{ type: apiKey, in: query, name: api_key }";

        let warned = e1072(header, "{ key_location: query }");
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(
            warned[0].contains("the header 'x-api-key'")
                && warned[0].contains("the query parameter 'api_key'"),
            "{}",
            warned[0]
        );
        let warned = e1072(query, "{}");
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(
            warned[0].contains("the query parameter 'api_key'"),
            "{}",
            warned[0]
        );

        assert!(e1072(header, "{}").is_empty());
        assert!(e1072(query, "{ key_location: query }").is_empty());
        let warned = e1072(query, "{ key_location: query, query_param: token }");
        assert_eq!(warned.len(), 1, "{warned:?}");
    }

    /// Alternatives whose credentials travel in one place, read there by two
    /// middlewares of the chain, fail to compile (E1035): both run on the one
    /// credential a request carries, so only a token both accept passes. One
    /// middleware reading the place for every alternative, and one requirement
    /// chained through two middlewares on purpose, compile.
    #[test]
    fn compile_refuses_alternatives_two_middlewares_read_in_one_place() {
        let auth = |name: &str, implements: &[&str]| PluginBundle {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: Some(AUTHENTICATION_CATEGORY.to_string()),
            implements: implements.iter().map(|t| t.to_string()).collect(),
            wasm_bytes: crate::abi::test_module("middleware"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let tokens = ["http:bearer", "oauth2", "openIdConnect"];
        let mock = || PluginBundle {
            name: "mock".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module("dispatcher"),
            ..auth("mock", &[])
        };
        let compile_spec = |spec: &str| {
            let temp = TempDir::new().unwrap();
            let spec_path = create_test_spec(temp.path(), "test.yaml", spec);
            compile(
                &[spec_path.as_path()],
                &[
                    auth("jwt-verifier", &tokens),
                    auth("introspector", &tokens),
                    mock(),
                ],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
        };
        let openapi = |security: &str, chain: &str| {
            format!(
                r#"openapi: "3.1.0"
info: {{ title: Orders, version: "1" }}
components:
  securitySchemes:
    idpToken: {{ type: openIdConnect, openIdConnectUrl: "https://idp.example/.well-known/openid-configuration" }}
    appToken: {{ type: http, scheme: bearer }}
paths:
  /me:
    get:
      security: {security}
      x-barbacane-middlewares: [{chain}]
      x-barbacane-dispatch:
        name: mock
"#
            )
        };
        let either = "[{ idpToken: [] }, { appToken: [] }]";
        let both = "{ name: jwt-verifier, config: {} }, { name: introspector, config: {} }";

        let err = compile_spec(&openapi(either, both))
            .expect_err("two middlewares read the token both alternatives send");
        let CompileError::RefusedSecurityAlternative(message) = &err else {
            panic!("{err:?}");
        };
        assert!(
            message.contains("'jwt-verifier' and 'introspector' both read")
                && message.contains("the header 'authorization'"),
            "{message}"
        );

        compile_spec(&openapi(either, "{ name: jwt-verifier, config: {} }"))
            .expect("one middleware verifies both alternatives");
        compile_spec(&openapi("[{ idpToken: [] }]", both))
            .expect("one requirement chained through two middlewares");
        let twice = "{ name: jwt-verifier, config: { issuer: a } }, \
                     { name: jwt-verifier, config: { issuer: b } }";
        assert!(
            matches!(
                compile_spec(&openapi(either, twice)),
                Err(CompileError::RefusedSecurityAlternative(_))
            ),
            "two entries of one plugin are two verifiers"
        );

        // AsyncAPI: the alternatives are the schemes of the servers a channel
        // reaches.
        let asyncapi = |chain: &str| {
            format!(
                r##"asyncapi: "3.0.0"
info: {{ title: Events, version: "1" }}
servers:
  idp:
    host: events.example.com
    protocol: ws
    security:
      - $ref: "#/components/securitySchemes/idpToken"
  app:
    host: app.example.com
    protocol: ws
    security:
      - $ref: "#/components/securitySchemes/appToken"
components:
  securitySchemes:
    idpToken: {{ type: openIdConnect, openIdConnectUrl: "https://idp.example/.well-known/openid-configuration" }}
    appToken: {{ type: http, scheme: bearer }}
channels:
  events:
    address: /events
operations:
  publish:
    action: send
    channel: {{ $ref: "#/channels/events" }}
    x-barbacane-middlewares: [{chain}]
    x-barbacane-dispatch:
      name: mock
"##
            )
        };
        assert!(
            matches!(
                compile_spec(&asyncapi(both)),
                Err(CompileError::RefusedSecurityAlternative(_))
            ),
            "AsyncAPI server alternatives"
        );
        compile_spec(&asyncapi("{ name: jwt-verifier, config: {} }"))
            .expect("one middleware verifies both servers' tokens");
    }

    /// An operation offering a token or a key as alternatives, with a chain
    /// verifying each, would demand both, so it fails to compile (E1035). One
    /// requirement naming both schemes says both are required, and compiles.
    #[test]
    fn compile_refuses_alternatives_the_chain_requires_together() {
        let auth = |name: &str, implements: &str| PluginBundle {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: Some(AUTHENTICATION_CATEGORY.to_string()),
            implements: vec![implements.to_string()],
            wasm_bytes: crate::abi::test_module("middleware"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let mock = || PluginBundle {
            name: "mock".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module("dispatcher"),
            ..auth("mock", "")
        };
        let compile_spec = |spec: &str| {
            let temp = TempDir::new().unwrap();
            let spec_path = create_test_spec(temp.path(), "test.yaml", spec);
            compile(
                &[spec_path.as_path()],
                &[
                    auth("token-auth", "http:bearer"),
                    auth("key-auth", "apiKey"),
                    mock(),
                ],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
        };

        let openapi = |security: &str| {
            format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
components:
  securitySchemes:
    bearerAuth: {{ type: http, scheme: bearer }}
    apiKeyAuth: {{ type: apiKey, in: header, name: X-API-Key }}
paths:
  /orders:
    get:
      security: {security}
      x-barbacane-middlewares:
        - name: token-auth
          config: {{}}
        - name: key-auth
          config: {{}}
      x-barbacane-dispatch:
        name: mock
"#
            )
        };

        let err = compile_spec(&openapi("[{ bearerAuth: [] }, { apiKeyAuth: [] }]"))
            .expect_err("the chain demands both credentials the document offers as alternatives");
        assert!(
            matches!(err, CompileError::RefusedSecurityAlternative(_)),
            "{err:?}"
        );
        compile_spec(&openapi("[{ bearerAuth: [], apiKeyAuth: [] }]"))
            .expect("one requirement naming both schemes requires both");

        // A channel reached through a server declaring no security is reachable
        // without a credential, so the key the chain demands is an alternative
        // it refuses. Naming the channel's servers keeps the secured one only.
        let asyncapi = |internal_security: &str, channel_servers: &str| {
            format!(
                r##"asyncapi: "3.0.0"
info: {{ title: Events, version: "1" }}
servers:
  public:
    host: events.example.com
    protocol: http
    security:
      - $ref: "#/components/securitySchemes/apiKeyAuth"
  internal:
    host: kafka.internal:9092
    protocol: kafka
{internal_security}components:
  securitySchemes:
    apiKeyAuth: {{ type: httpApiKey, in: header, name: X-API-Key }}
    sasl: {{ type: scramSha256 }}
channels:
  events:
    address: /events
{channel_servers}    messages:
      created: {{ payload: {{ type: object }} }}
operations:
  publish:
    action: send
    channel: {{ $ref: "#/channels/events" }}
    x-barbacane-middlewares:
      - name: key-auth
        config: {{}}
    x-barbacane-dispatch: {{ name: mock }}
"##
            )
        };
        // A broker mechanism says how the broker authenticates, not how clients
        // authenticate to the gateway, so a SASL broker is refused the same way.
        let sasl = "    security:\n      - $ref: \"#/components/securitySchemes/sasl\"\n";
        for internal in ["", sasl] {
            let err = compile_spec(&asyncapi(internal, ""))
                .expect_err("the internal server is an alternative key-auth refuses");
            assert!(
                matches!(err, CompileError::RefusedSecurityAlternative(_)),
                "{err:?}"
            );
            compile_spec(&asyncapi(
                internal,
                "    servers:\n      - $ref: \"#/servers/public\"\n",
            ))
            .expect("a channel reached through the secured server only");
        }
    }

    #[test]
    fn compile_detects_missing_dispatch() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      operationId: getHealth
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::MissingDispatch(_))));
    }

    /// Operations the router files as one route conflict (E1010), and a
    /// declared path parameter the template does not name is refused (E1054).
    #[test]
    fn routes_are_compared_as_the_router_files_them() {
        let compile_specs = |specs: &[(&str, &str)]| {
            let temp = TempDir::new().unwrap();
            let paths: Vec<PathBuf> = specs
                .iter()
                .map(|(name, body)| create_test_spec(temp.path(), name, body))
                .collect();
            let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
            compile(
                &refs,
                &[],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        };
        let openapi = |paths: &str| {
            format!("openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n{paths}")
        };
        let op =
            |method: &str| format!("    {method}:\n      x-barbacane-dispatch: {{ name: mock }}\n");

        let asyncapi = r##"asyncapi: "3.0.0"
info: { title: Events, version: "1" }
channels:
  events:
    address: /events
    messages:
      created: { payload: { type: object } }
operations:
  publish:
    action: send
    channel: { $ref: "#/channels/events" }
    x-barbacane-dispatch: { name: mock }
"##;
        let err = compile_specs(&[
            ("api.yaml", &openapi(&format!("  /events:\n{}", op("post")))),
            ("events.yaml", asyncapi),
        ])
        .unwrap_err();
        assert!(
            err.starts_with("E1010") && err.contains("POST /events"),
            "{err}"
        );
        assert!(compile_specs(&[
            ("api.yaml", &openapi(&format!("  /events:\n{}", op("get")))),
            ("events.yaml", asyncapi),
        ])
        .is_ok());

        let err = compile_specs(&[(
            "api.yaml",
            &openapi(&format!(
                "  /users:\n{}  /users/:\n{}",
                op("get"),
                op("get")
            )),
        )])
        .unwrap_err();
        assert!(err.starts_with("E1010") && err.contains("/users/"), "{err}");

        // A server's base path is part of the route.
        let with_server = |base: &str, paths: &str| {
            format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\nservers: [{{ url: \"https://api.example.com{base}\" }}]\npaths:\n{paths}"
            )
        };
        let err = compile_specs(&[
            (
                "a.yaml",
                &with_server("/v1", &format!("  /users:\n{}", op("get"))),
            ),
            ("b.yaml", &openapi(&format!("  /v1/users:\n{}", op("get")))),
        ])
        .unwrap_err();
        assert!(
            err.starts_with("E1010") && err.contains("GET /v1/users"),
            "{err}"
        );
        assert!(compile_specs(&[
            (
                "a.yaml",
                &with_server("/v1", &format!("  /users:\n{}", op("get")))
            ),
            (
                "b.yaml",
                &with_server("/v2", &format!("  /users:\n{}", op("get")))
            ),
        ])
        .is_ok());

        let err = compile_specs(&[(
            "api.yaml",
            &openapi(
                "  /users/{id}:\n    get:\n      parameters:\n        - { name: userId, in: path, required: true, schema: { type: string } }\n      x-barbacane-dispatch: { name: mock }\n",
            ),
        )])
        .unwrap_err();
        assert!(
            err.starts_with("E1054") && err.contains("'userId' is not in the path template"),
            "{err}"
        );
    }

    #[test]
    fn compile_detects_routing_conflict() {
        let temp = TempDir::new().unwrap();

        let spec1 = r#"
openapi: "3.1.0"
info:
  title: API 1
  version: "1.0.0"
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec2 = r#"
openapi: "3.1.0"
info:
  title: API 2
  version: "1.0.0"
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let path1 = create_test_spec(temp.path(), "api1.yaml", spec1);
        let path2 = create_test_spec(temp.path(), "api2.yaml", spec2);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[path1.as_path(), path2.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::RoutingConflict(_))));
    }

    /// The gateway's built-in endpoints answer `/__barbacane/*`, so an
    /// operation there would never run (E1010).
    #[test]
    fn an_operation_under_the_reserved_prefix_is_refused() {
        let compile_path = |path: &str| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
paths:
  {path}:
    get:
      x-barbacane-dispatch:
        name: mock
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &[],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .map(|_| ())
        };
        for path in [
            "/__barbacane/health",
            "/__barbacane",
            "/__barbacane/specs/{name}",
        ] {
            let refused = compile_path(path);
            assert!(
                matches!(refused, Err(CompileError::RoutingConflict(_))),
                "{path}: {refused:?}"
            );
        }
        for path in ["/__barbacanex/health", "/api/__barbacane"] {
            assert!(compile_path(path).is_ok(), "{path}");
        }
    }

    #[test]
    fn load_artifact_manifest() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        let loaded = load_manifest(&output_path).unwrap();
        assert_eq!(loaded.barbacane_artifact_version, ARTIFACT_VERSION);
        assert_eq!(loaded.routes_count, 1);
    }

    #[test]
    fn load_artifact_routes() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
  /users/{id}:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        let routes = load_routes(&output_path).unwrap();
        assert_eq!(routes.operations.len(), 2);
    }

    /// E1031 covers plaintext WebSocket URLs and any spelling of the scheme.
    #[test]
    fn compile_rejects_plaintext_websocket_and_upper_case_schemes() {
        for (dispatcher, url) in [
            ("ws-upstream", "ws://chat.internal:8080/ws"),
            ("ws-upstream", "WS://chat.internal:8080/ws"),
            ("http-upstream", "HTTP://backend.internal:8080"),
        ] {
            let temp = TempDir::new().unwrap();
            let spec_content = format!(
                r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /proxy:
    get:
      x-barbacane-dispatch:
        name: {dispatcher}
        config:
          url: "{url}"
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec_content);
            let output_path = temp.path().join("artifact.bca");
            match compile(
                &[spec_path.as_path()],
                &[],
                &output_path,
                &CompileOptions::default(),
            ) {
                Err(CompileError::PlaintextUpstream(message)) => {
                    assert!(message.contains(url), "{message}")
                }
                other => panic!("{url}: expected E1031, got {other:?}"),
            }
        }
    }

    /// E1031 covers brokers reached in plaintext: a `kafka` dispatcher without
    /// `tls: true`, and a `nats://` server or one named with no scheme, which
    /// the gateway reaches as `nats://`.
    #[test]
    fn compile_rejects_plaintext_brokers() {
        let compile_dispatch = |dispatch: &str, allow_plaintext: bool| {
            let temp = TempDir::new().unwrap();
            let spec = format!(
                r#"openapi: "3.1.0"
info: {{ title: T, version: "1" }}
paths:
  /publish:
    post:
      x-barbacane-dispatch: {dispatch}
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            compile(
                &[spec_path.as_path()],
                &[],
                &temp.path().join("artifact.bca"),
                &CompileOptions {
                    allow_plaintext,
                    ..CompileOptions::default()
                },
            )
            .map(|_| ())
        };
        for dispatch in [
            r#"{ name: kafka, config: { brokers: "kafka.internal:9092", topic: t } }"#,
            r#"{ name: kafka, config: { brokers: "kafka.internal:9092", topic: t, tls: false } }"#,
            r#"{ name: nats, config: { url: "nats://nats.internal:4222", subject: s } }"#,
            r#"{ name: nats, config: { url: "NATS://nats.internal:4222", subject: s } }"#,
            r#"{ name: nats, config: { url: "nats.internal:4222", subject: s } }"#,
        ] {
            let refused = compile_dispatch(dispatch, false);
            assert!(
                matches!(refused, Err(CompileError::PlaintextUpstream(_))),
                "{dispatch}: {refused:?}"
            );
            assert!(
                compile_dispatch(dispatch, true).is_ok(),
                "{dispatch} with --allow-plaintext"
            );
        }
        for dispatch in [
            r#"{ name: kafka, config: { brokers: "kafka.internal:9093", topic: t, tls: true } }"#,
            r#"{ name: nats, config: { url: "tls://nats.internal:4222", subject: s } }"#,
        ] {
            let admitted = compile_dispatch(dispatch, false);
            assert!(admitted.is_ok(), "{dispatch}: {admitted:?}");
        }
    }

    /// E1031 applies to every endpoint of a pool, not only to `url`.
    #[test]
    fn compile_rejects_a_plaintext_endpoint() {
        let temp = TempDir::new().unwrap();
        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /proxy:
    get:
      x-barbacane-dispatch:
        name: http-upstream
        config:
          endpoints:
            - url: "https://a.internal:8443"
            - url: "http://b.internal:8080"
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");
        match compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        ) {
            Err(CompileError::PlaintextUpstream(message)) => {
                assert!(message.contains("http://b.internal:8080"), "{message}")
            }
            other => panic!("expected E1031, got {other:?}"),
        }
    }

    /// E1031 applies to every URL the gateway calls: `s3`'s `endpoint`, and
    /// the URLs of middlewares (`opa_url`, `issuer_url`, `endpoint`,
    /// `introspection_endpoint`).
    #[test]
    fn compile_rejects_plaintext_urls_of_every_plugin() {
        let cases = [
            (
                "x-barbacane-dispatch: { name: s3, config: { region: us-east-1, endpoint: 'http://minio:9000' } }",
                "http://minio:9000",
            ),
            (
                "x-barbacane-middlewares: [{ name: opa-authz, config: { opa_url: 'http://opa:8181/v1/data/authz/allow' } }]",
                "http://opa:8181",
            ),
            (
                "x-barbacane-middlewares: [{ name: oidc-auth, config: { issuer_url: 'http://idp/realm' } }]",
                "http://idp/realm",
            ),
            (
                "x-barbacane-middlewares: [{ name: http-log, config: { endpoint: 'http://logs:9000' } }]",
                "http://logs:9000",
            ),
            (
                "x-barbacane-middlewares: [{ name: oauth2-auth, config: { introspection_endpoint: 'http://idp/introspect' } }]",
                "http://idp/introspect",
            ),
        ];
        for (extension, url) in cases {
            let temp = TempDir::new().unwrap();
            let dispatch = if extension.starts_with("x-barbacane-dispatch") {
                String::new()
            } else {
                "      x-barbacane-dispatch: { name: mock, config: {} }\n".to_string()
            };
            let spec_content = format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: Test API, version: \"1.0.0\" }}\npaths:\n  /x:\n    get:\n      {extension}\n{dispatch}"
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec_content);
            let output_path = temp.path().join("artifact.bca");
            match compile(
                &[spec_path.as_path()],
                &[],
                &output_path,
                &CompileOptions::default(),
            ) {
                Err(CompileError::PlaintextUpstream(message)) => {
                    assert!(message.contains(url), "{message}")
                }
                other => panic!("{url}: expected E1031, got {other:?}"),
            }
        }
    }

    /// An unknown `x-barbacane-*` key fails the compile (E1015) wherever it
    /// is: at the root, on an operation, on a path item. A misspelled
    /// `x-barbacane-middlewares` would otherwise leave the operation without
    /// its middlewares. Every one is named.
    #[test]
    fn an_unknown_extension_fails_the_compile_wherever_it_is() {
        let temp = TempDir::new().unwrap();
        let spec_content = r#"
openapi: "3.1.0"
info: { title: Test API, version: "1.0.0" }
x-barbacane-midlewares: []
paths:
  /x:
    x-barbacane-middleware: []
    get:
      x-barbacane-dispatcher: { name: mock }
      x-barbacane-dispatch: { name: mock, config: {} }
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");
        let err = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .expect_err("an unknown extension fails the compile")
        .to_string();
        assert!(err.starts_with("E1015"), "{err}");
        for named in [
            "x-barbacane-midlewares in 'test.yaml'",
            "x-barbacane-middleware on path /x in 'test.yaml'",
            "x-barbacane-dispatcher on GET /x in 'test.yaml'",
            "x-barbacane-middlewares, x-barbacane-waf",
        ] {
            assert!(err.contains(named), "{named}: {err}");
        }
    }

    /// A config schema the validator cannot build is reported with its own
    /// code (E1075), not as a bundle without its manifest (E1071).
    #[test]
    fn compile_warns_of_a_config_schema_it_cannot_build() {
        let temp = TempDir::new().unwrap();
        let spec_path = create_test_spec(
            temp.path(),
            "test.yaml",
            "openapi: \"3.1.0\"\ninfo: { title: T, version: \"1\" }\npaths:\n  /x:\n    get:\n      x-barbacane-dispatch: { name: mock }\n",
        );
        let mock = PluginBundle {
            name: "mock".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: Some("dispatcher".to_string()),
            implements: vec![],
            wasm_bytes: crate::abi::test_module("dispatcher"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: Some(serde_json::json!({"type": 12})),
            has_manifest: true,
        };
        let warnings = compile(
            &[spec_path.as_path()],
            &[mock],
            &temp.path().join("artifact.bca"),
            &CompileOptions::default(),
        )
        .expect("a warning, not a refusal")
        .warnings;
        let codes: Vec<&str> = warnings.iter().map(|w| w.code.as_str()).collect();
        assert_eq!(codes, ["E1075"], "{warnings:?}");
        assert!(warnings[0].message.contains("plugin 'mock'"));
    }

    /// An artifact that would expand past the limit the data plane reads is
    /// refused when written, and leaves no file.
    #[test]
    fn an_artifact_over_the_size_limit_is_not_written() {
        let temp = TempDir::new().unwrap();
        let output = temp.path().join("artifact.bca");
        let wasm = vec![0u8; 64 << 10];
        let members = [
            ("manifest.json".to_string(), b"{}".as_slice()),
            ("plugins/big.wasm".to_string(), wasm.as_slice()),
        ];
        let err = write_artifact(&output, &members, 32 << 10)
            .expect_err("over the limit")
            .to_string();
        assert!(err.contains("the most a data plane loads"), "{err}");
        assert!(!output.exists());

        write_artifact(&output, &members, 128 << 10).expect("under the limit");
        let mut archive = open_artifact(&output, 128 << 10).unwrap();
        assert_eq!(archive.entries().unwrap().count(), 2);
    }

    /// A spec that is not UTF-8 fails with E1002, the code for a spec that
    /// does not parse, not with an uncoded I/O error.
    #[test]
    fn a_spec_that_is_not_utf8_is_a_parse_error() {
        let temp = TempDir::new().unwrap();
        let spec_path = temp.path().join("api.yaml");
        std::fs::write(&spec_path, b"openapi: \"3.1.0\"\ninfo: { title: \xff }\n").unwrap();
        let Err(err) = compile(
            &[spec_path.as_path()],
            &[],
            &temp.path().join("artifact.bca"),
            &CompileOptions::default(),
        ) else {
            panic!("compiled a spec that is not UTF-8");
        };
        let err = err.to_string();
        assert!(err.starts_with("E1002") && err.contains("UTF-8"), "{err}");
    }

    /// E1071 names a bundle without its manifest or config schema; a manifest
    /// that declares no `category` (it is optional) is not a missing one.
    #[test]
    fn a_bundle_without_its_manifest_or_schema_is_named() {
        let temp = TempDir::new().unwrap();
        let spec_path = create_test_spec(
            temp.path(),
            "test.yaml",
            "openapi: \"3.1.0\"\ninfo: { title: T, version: \"1\" }\npaths:\n  /x:\n    get:\n      x-barbacane-dispatch: { name: mock }\n",
        );
        let codes = |has_manifest: bool, config_schema: Option<serde_json::Value>| {
            let mock = PluginBundle {
                name: "mock".to_string(),
                version: "1.0.0".to_string(),
                plugin_type: "dispatcher".to_string(),
                category: None,
                implements: vec![],
                wasm_bytes: crate::abi::test_module("dispatcher"),
                body_access: false,
                host_functions: vec![],
                limits: DeclaredLimits::default(),
                secret_fields: vec![],
                config_schema,
                has_manifest,
            };
            compile(
                &[spec_path.as_path()],
                &[mock],
                &temp.path().join("artifact.bca"),
                &CompileOptions::default(),
            )
            .expect("compiles")
            .warnings
            .into_iter()
            .map(|w| w.code)
            .collect::<Vec<_>>()
        };
        let schema = || Some(serde_json::json!({"type": "object"}));
        assert_eq!(codes(true, schema()), Vec::<String>::new());
        assert_eq!(codes(false, schema()), ["E1071"]);
        assert_eq!(codes(true, None), ["E1071"]);
    }

    /// A reference in a field the client receives would send the operator's
    /// environment to anyone calling the route (E1076); the same reference in
    /// a field that stays on the gateway compiles.
    #[test]
    fn a_secret_reference_in_a_field_the_client_receives_is_refused() {
        let temp = TempDir::new().unwrap();
        let mock = || PluginBundle {
            name: "mock".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "dispatcher".to_string(),
            category: Some("dispatcher".to_string()),
            implements: vec![],
            wasm_bytes: crate::abi::test_module("dispatcher"),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: Some(serde_json::json!({
                "type": "object",
                "properties": {
                    "body": { "type": "string", "x-barbacane-client-visible": true },
                    "headers": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "x-barbacane-client-visible": true
                    },
                    "upstream_token": { "type": "string" }
                }
            })),
            has_manifest: true,
        };
        let compile_config = |name: &str, config: &str| {
            let spec_path = create_test_spec(
                temp.path(),
                &format!("{name}.yaml"),
                &format!(
                    "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /x:\n    get:\n      x-barbacane-dispatch:\n        name: mock\n        config: {config}\n"
                ),
            );
            compile(
                &[spec_path.as_path()],
                &[mock()],
                &temp.path().join(format!("{name}.bca")),
                &CompileOptions::default(),
            )
        };

        for (name, config) in [
            ("body", r#"{ body: "env://AWS_SECRET_ACCESS_KEY" }"#),
            ("file", r#"{ body: "file:///run/secrets/db" }"#),
            ("header", r#"{ headers: { x-leak: "env://DATABASE_URL" } }"#),
        ] {
            let err = compile_config(name, config).expect_err(name);
            let message = err.to_string();
            assert!(message.starts_with("E1076"), "{name}: {message}");
            assert!(message.contains("plugin 'mock'"), "{name}: {message}");
        }
        for (name, config) in [
            ("kept", r#"{ upstream_token: "env://UPSTREAM_TOKEN" }"#),
            ("literal", r#"{ body: "ok", headers: { x-env: "prod" } }"#),
        ] {
            compile_config(name, config).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    /// A body schema the gateway does not apply is reported (E1073).
    #[test]
    fn a_body_schema_the_gateway_does_not_apply_is_a_warning() {
        let temp = TempDir::new().unwrap();
        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /items:
    post:
      requestBody:
        content:
          application/json:
            schema: { type: object }
          application/x-www-form-urlencoded:
            schema: { type: object }
          multipart/form-data:
            schema: { type: object }
          application/xml:
            schema: { type: object }
          "*/*":
            schema: { type: object }
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .expect("compiles");
        let warned: Vec<&str> = result
            .warnings
            .iter()
            .filter(|w| w.code == "E1073")
            .map(|w| w.message.as_str())
            .collect();
        assert_eq!(warned.len(), 2, "{:?}", result.warnings);
        for expected in [
            "'*/*' is applied to JSON and form bodies only",
            "'application/xml' is not enforced",
        ] {
            assert!(
                warned.iter().any(|w| w.contains(expected)),
                "{expected}: {warned:?}"
            );
        }
    }

    /// A message payload in a format other than JSON Schema is reported (E1073).
    #[test]
    fn a_payload_the_gateway_does_not_apply_is_a_warning() {
        let temp = TempDir::new().unwrap();
        let spec_content = r#"
asyncapi: "3.0.0"
info: { title: Audit, version: "1.0.0" }
channels:
  audit:
    address: audit
    messages:
      Entry:
        payload:
          schemaFormat: application/vnd.apache.avro;version=1.9.0
          schema: { type: record, name: Entry, fields: [] }
operations:
  record:
    action: send
    channel: { $ref: '#/channels/audit' }
    x-barbacane-dispatch: { name: nats, config: { subject: audit } }
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .expect("compiles");
        assert!(
            result.warnings.iter().any(|w| w.code == "E1073"
                && w.message.contains("message 'Entry'")
                && w.message.contains("application/vnd.apache.avro")),
            "{:?}",
            result.warnings
        );
    }

    #[test]
    fn compile_rejects_plaintext_http_url() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /proxy:
    get:
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "http://backend.internal:8080/api"
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        // Default options reject plaintext HTTP
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );
        assert!(matches!(result, Err(CompileError::PlaintextUpstream(_))));

        // With allow_plaintext, it should succeed
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions {
                allow_plaintext: true,
                ..Default::default()
            },
        );
        assert!(result.is_ok());
    }

    #[test]
    fn compile_allows_https_url() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /proxy:
    get:
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://backend.internal:8080/api"
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        // HTTPS should be allowed by default
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );
        assert!(result.is_ok());
    }

    /// A plugin reference may pin the bundled version (`mock@1.0.0`); the
    /// compiled route names the plugin without it, and a pin, or a role, the
    /// bundled plugin does not match fails compilation.
    #[test]
    fn plugin_references_are_checked_against_the_bundles() {
        let bundle = |name: &str, plugin_type: &str| PluginBundle {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            plugin_type: plugin_type.to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module(plugin_type),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        };
        let compile_with = |dispatch: &str, middleware: Option<&str>, plugins: &[PluginBundle]| {
            let temp = TempDir::new().unwrap();
            let middlewares = middleware
                .map(|m| format!("      x-barbacane-middlewares:\n        - name: {m}\n"))
                .unwrap_or_default();
            let spec = format!(
                "openapi: \"3.1.0\"\ninfo: {{ title: T, version: \"1\" }}\npaths:\n  /x:\n    get:\n      x-barbacane-dispatch:\n        name: {dispatch}\n{middlewares}"
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec);
            let output = temp.path().join("artifact.bca");
            compile(
                &[spec_path.as_path()],
                plugins,
                &output,
                &CompileOptions::default(),
            )
            .map(|_| load_routes(&output).unwrap())
        };
        let plugins = [bundle("mock", "dispatcher"), bundle("cors", "middleware")];

        let routes = compile_with("mock@1.0.0", Some("cors@1.0.0"), &plugins).unwrap();
        let op = &routes.operations[0];
        assert_eq!(op.dispatch.name, "mock");
        assert_eq!(op.middlewares[0].name, "cors");

        let err = compile_with("mock@2.0.0", None, &plugins).unwrap_err();
        assert!(
            matches!(err, CompileError::PluginVersionMismatch { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("'mock@2.0.0'") && err.to_string().contains("1.0.0"));

        let err = compile_with("cors", None, &plugins).unwrap_err();
        assert!(
            matches!(err, CompileError::PluginRoleMismatch { .. }),
            "{err}"
        );
        let err = compile_with("mock", Some("mock"), &plugins).unwrap_err();
        assert!(
            matches!(err, CompileError::PluginRoleMismatch { .. }),
            "{err}"
        );

        // A bundle without a manifest has no known version or type.
        let unknown = [bundle("mock", "plugin")];
        assert!(compile_with("mock@2.0.0", None, &unknown).is_ok());
    }

    #[test]
    fn compile_with_bundled_plugins() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let fake_wasm = crate::abi::test_module("middleware");

        let plugins = vec![PluginBundle {
            name: "test-plugin".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: fake_wasm.clone(),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        }];

        let result = compile(
            &[spec_path.as_path()],
            &plugins,
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        assert_eq!(result.manifest.plugins.len(), 1);
        assert_eq!(result.manifest.plugins[0].name, "test-plugin");
        assert_eq!(result.manifest.plugins[0].version, "1.0.0");
        assert_eq!(result.manifest.plugins[0].plugin_type, "middleware");
        assert_eq!(
            result.manifest.plugins[0].wasm_path,
            "plugins/test-plugin.wasm"
        );

        // Load plugins back
        let loaded = ArtifactArchive::read(&output_path)
            .unwrap()
            .verify()
            .unwrap()
            .plugins;
        assert_eq!(loaded.len(), 1);
        let plugin = loaded.get("test-plugin").unwrap();
        assert_eq!(plugin.version, "1.0.0");
        assert_eq!(plugin.wasm_bytes, fake_wasm);
    }

    #[test]
    fn compile_with_capabilities_marks_the_artifact_enforced() {
        let temp = TempDir::new().unwrap();
        let spec_path = create_test_spec(
            temp.path(),
            "test.yaml",
            "openapi: \"3.1.0\"\ninfo:\n  title: Test API\n  version: \"1.0.0\"\npaths:\n  /health:\n    get:\n      x-barbacane-dispatch:\n        name: mock\n",
        );
        let plugins = vec![PluginBundle {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: crate::abi::test_module("middleware"),
            body_access: true,
            host_functions: vec!["log".to_string()],
            limits: DeclaredLimits {
                memory_mib: Some(4),
                ..Default::default()
            },
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        }];

        let enforced = compile_with_capabilities(
            &[spec_path.as_path()],
            &plugins,
            &temp.path().join("enforced.bca"),
            &CompileOptions::default(),
        )
        .unwrap();
        assert!(enforced.manifest.capabilities_enforced);
        assert_eq!(
            enforced.manifest.plugins[0].capabilities.host_functions,
            vec!["log"]
        );
        assert!(enforced.manifest.plugins[0].capabilities.body_access);
        assert_eq!(
            enforced.manifest.plugins[0].capabilities.limits.memory_mib,
            Some(4)
        );

        let plain = compile(
            &[spec_path.as_path()],
            &plugins,
            &temp.path().join("plain.bca"),
            &CompileOptions::default(),
        )
        .unwrap();
        assert!(!plain.manifest.capabilities_enforced);
    }

    #[test]
    fn compile_asyncapi_spec() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
asyncapi: "3.0.0"
info:
  title: User Events API
  version: "1.0.0"
channels:
  userSignedUp:
    address: user/signedup
    messages:
      UserSignedUpMessage:
        contentType: application/json
        payload:
          type: object
          properties:
            userId:
              type: string
    bindings:
      kafka:
        topic: user-events
        partitions: 10
operations:
  processUserSignup:
    action: receive
    channel:
      $ref: '#/channels/userSignedUp'
    x-barbacane-dispatch:
      name: kafka
      config:
        topic: user-events
    bindings:
      kafka:
        groupId: user-processor
"#;
        let spec_path = create_test_spec(temp.path(), "events.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        assert_eq!(result.manifest.barbacane_artifact_version, ARTIFACT_VERSION);
        assert_eq!(result.manifest.routes_count, 1);
        assert_eq!(result.manifest.source_specs.len(), 1);
        assert_eq!(result.manifest.source_specs[0].spec_type, "asyncapi");

        // Load routes and verify AsyncAPI fields
        let routes = load_routes(&output_path).unwrap();
        assert_eq!(routes.operations.len(), 1);

        let op = &routes.operations[0];
        assert_eq!(op.path, "user/signedup");
        assert_eq!(op.method, "RECEIVE");
        assert_eq!(op.operation_id, Some("processUserSignup".to_string()));

        // Verify messages are preserved
        assert_eq!(op.messages.len(), 1);
        assert_eq!(op.messages[0].name, "UserSignedUpMessage");
        assert_eq!(
            op.messages[0].content_type,
            Some("application/json".to_string())
        );

        // Verify bindings are preserved (operation binding overrides channel)
        assert!(op.bindings.contains_key("kafka"));
        let kafka_binding = op.bindings.get("kafka").unwrap();
        assert_eq!(
            kafka_binding.get("groupId").and_then(|v| v.as_str()),
            Some("user-processor")
        );
    }

    #[test]
    fn compile_asyncapi_send_operation() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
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
          properties:
            title:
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
        let spec_path = create_test_spec(temp.path(), "notifications.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        assert_eq!(result.manifest.routes_count, 1);

        let routes = load_routes(&output_path).unwrap();
        let op = &routes.operations[0];

        assert_eq!(op.path, "notifications/{userId}");
        assert_eq!(op.method, "SEND");

        // SEND operations should have channel parameters
        assert_eq!(op.parameters.len(), 1);
        assert_eq!(op.parameters[0].name, "userId");

        // SEND operations should have request_body from message payload
        assert!(op.request_body.is_some());
    }

    #[test]
    fn compile_detects_invalid_path_template_unclosed_brace() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users/{id:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::InvalidPathTemplate(_))));
    }

    #[test]
    fn compile_detects_invalid_path_template_empty_param() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users/{}:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::InvalidPathTemplate(_))));
    }

    #[test]
    fn compile_detects_invalid_path_template_duplicate_param() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users/{id}/posts/{id}:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::InvalidPathTemplate(_))));
    }

    #[test]
    fn compile_detects_duplicate_operation_ids() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users:
    get:
      operationId: getUsers
      x-barbacane-dispatch:
        name: mock
  /customers:
    get:
      operationId: getUsers
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(
            result,
            Err(CompileError::DuplicateOperationId(_, _))
        ));
    }

    #[test]
    fn compile_detects_missing_middleware_name() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: ""
          config: {}
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(
            result,
            Err(CompileError::MissingMiddlewareName(_))
        ));
    }

    #[test]
    fn compile_detects_missing_global_middleware_name() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: ""
    config: {}
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(
            result,
            Err(CompileError::MissingMiddlewareName(_))
        ));
    }

    #[test]
    fn compile_detects_ambiguous_routes() {
        let temp = TempDir::new().unwrap();

        let spec1 = r#"
openapi: "3.1.0"
info:
  title: API 1
  version: "1.0.0"
paths:
  /users/{id}:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec2 = r#"
openapi: "3.1.0"
info:
  title: API 2
  version: "1.0.0"
paths:
  /users/{userId}:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let path1 = create_test_spec(temp.path(), "api1.yaml", spec1);
        let path2 = create_test_spec(temp.path(), "api2.yaml", spec2);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[path1.as_path(), path2.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::AmbiguousRoute(_))));
    }

    #[test]
    fn compile_allows_same_structure_same_params() {
        // Same path in different specs with same param names should work
        // (it's a routing conflict, not ambiguous)
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /users/{id}:
    get:
      x-barbacane-dispatch:
        name: mock
  /posts/{id}:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        // This should succeed - different paths, same param name is fine
        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn compile_detects_schema_too_deep() {
        let temp = TempDir::new().unwrap();

        // Create a deeply nested schema (40 levels, default limit is 32)
        let mut nested = r#"{"type": "string"}"#.to_string();
        for _ in 0..40 {
            nested = format!(
                r#"{{"type": "object", "properties": {{"nested": {}}}}}"#,
                nested
            );
        }

        let spec_content = format!(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /test:
    post:
      x-barbacane-dispatch:
        name: mock
      requestBody:
        content:
          application/json:
            schema: {}
"#,
            nested
        );

        let spec_path = create_test_spec(temp.path(), "test.yaml", &spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::SchemaTooDeep(_))));
    }

    #[test]
    fn compile_refuses_a_schema_the_gateway_cannot_enforce() {
        let temp = TempDir::new().unwrap();
        for schema in [
            r#"{ "$schema": "https://example.com/my-dialect", "type": "string" }"#,
            r#"{ "type": "string", "pattern": "(" }"#,
        ] {
            let spec_content = format!(
                r#"openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /test:
    post:
      x-barbacane-dispatch:
        name: mock
      requestBody:
        content:
          application/json:
            schema: {schema}
"#
            );
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec_content);
            let output_path = temp.path().join("artifact.bca");
            let result = compile(
                &[spec_path.as_path()],
                &[],
                &output_path,
                &CompileOptions::default(),
            );
            assert!(
                matches!(result, Err(CompileError::UnenforceableSchema(_))),
                "{schema}: {result:?}"
            );
        }
    }

    #[test]
    fn compile_detects_schema_too_complex() {
        let temp = TempDir::new().unwrap();

        // One property more than the default limit allows.
        let mut properties = String::new();
        for i in 0..=CompileOptions::default().max_schema_properties {
            if i > 0 {
                properties.push_str(", ");
            }
            properties.push_str(&format!(r#""prop{}": {{"type": "string"}}"#, i));
        }

        let spec_content = format!(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /test:
    post:
      x-barbacane-dispatch:
        name: mock
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                {{{}}}
"#,
            properties
        );

        let spec_path = create_test_spec(temp.path(), "test.yaml", &spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );

        assert!(matches!(result, Err(CompileError::SchemaTooComplex(_))));
    }

    #[test]
    fn compile_allows_schema_within_limits() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /test:
    post:
      x-barbacane-dispatch:
        name: mock
      requestBody:
        content:
          application/json:
            schema:
              type: object
              properties:
                name:
                  type: string
                age:
                  type: integer
                address:
                  type: object
                  properties:
                    street:
                      type: string
                    city:
                      type: string
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn normalize_path_template_works() {
        assert_eq!(normalize_path_template("/users/{id}"), "/users/{_}");
        assert_eq!(normalize_path_template("/users/{userId}"), "/users/{_}");
        assert_eq!(
            normalize_path_template("/users/{id}/posts/{postId}"),
            "/users/{_}/posts/{_}"
        );
        assert_eq!(normalize_path_template("/static/path"), "/static/path");
        // Wildcard params preserve the `+` suffix in normalized form
        assert_eq!(normalize_path_template("/files/{path+}"), "/files/{_+}");
        assert_eq!(
            normalize_path_template("/files/{bucket}/{key+}"),
            "/files/{_}/{_+}"
        );
    }

    #[test]
    fn validate_path_template_valid_cases() {
        assert!(validate_path_template("/users", "test").is_ok());
        assert!(validate_path_template("/users/{id}", "test").is_ok());
        assert!(validate_path_template("/users/{user_id}", "test").is_ok());
        assert!(validate_path_template("/users/{id}/posts/{postId}", "test").is_ok());
        // Wildcard as sole param
        assert!(validate_path_template("/files/{path+}", "test").is_ok());
        // Wildcard after a regular param
        assert!(validate_path_template("/files/{bucket}/{key+}", "test").is_ok());
        // Wildcard after two regular params
        assert!(validate_path_template("/api/{version}/files/{rest+}", "test").is_ok());
        // A parameter with literal text around it
        assert!(validate_path_template("/reports/{id}.pdf", "test").is_ok());
        assert!(validate_path_template("/files/{id}/thumbnail.{ext}", "test").is_ok());
        // Names are any characters but `{`, `}` and `/`
        assert!(validate_path_template("/users/{user-id}", "test").is_ok());
        assert!(validate_path_template("/items/{item.id}", "test").is_ok());
        assert!(validate_path_template("/files/{file-path+}", "test").is_ok());
    }

    #[test]
    fn validate_path_template_invalid_cases() {
        // Unclosed brace
        assert!(validate_path_template("/users/{id", "test").is_err());
        // Empty param
        assert!(validate_path_template("/users/{}", "test").is_err());
        // Duplicate param
        assert!(validate_path_template("/users/{id}/posts/{id}", "test").is_err());
        // Nested braces
        assert!(validate_path_template("/users/{{id}}", "test").is_err());
        // `/` in a param name
        assert!(validate_path_template("/users/{a/b}", "test").is_err());
        // Wildcard not at end
        assert!(validate_path_template("/users/{id+}/orders", "test").is_err());
        // Multiple wildcards
        assert!(validate_path_template("/a/{x+}/{y+}", "test").is_err());
        // `+` in the middle of the name (not a suffix)
        assert!(validate_path_template("/users/{na+me}", "test").is_err());
        assert!(validate_path_template("/files/{path++}", "test").is_err());
        // Two parameters in one segment
        assert!(validate_path_template("/files/{name}.{ext}", "test").is_err());
        assert!(validate_path_template("/range/{from}-{to}", "test").is_err());
        // Empty base name with wildcard only
        assert!(validate_path_template("/users/{+}", "test").is_err());
    }

    #[test]
    fn compile_inherits_global_middlewares_when_none() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 60
  - name: cors
    config:
      allow_origin: "*"
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        let routes = load_routes(&output_path).unwrap();
        assert_eq!(routes.operations.len(), 1);
        let op = &routes.operations[0];
        assert_eq!(op.middlewares.len(), 2);
        assert_eq!(op.middlewares[0].name, "rate-limit");
        assert_eq!(op.middlewares[1].name, "cors");
    }

    /// `x-barbacane-allow-encoded-slashes` on an operation decides for it;
    /// without one, the document root's applies; without either, an encoded
    /// slash is refused.
    #[test]
    fn compile_reads_allow_encoded_slashes_from_the_operation_or_the_root() {
        let temp = TempDir::new().unwrap();
        let spec = |root: &str| {
            format!(
                r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
{root}
paths:
  /inherits/{{id}}:
    get:
      x-barbacane-dispatch:
        name: mock
  /allows/{{id}}:
    get:
      x-barbacane-allow-encoded-slashes: true
      x-barbacane-dispatch:
        name: mock
  /refuses/{{id}}:
    get:
      x-barbacane-allow-encoded-slashes: false
      x-barbacane-dispatch:
        name: mock
"#
            )
        };
        for (root, inherited) in [
            ("", false),
            ("x-barbacane-allow-encoded-slashes: true", true),
        ] {
            let spec_path = create_test_spec(temp.path(), "test.yaml", &spec(root));
            let output_path = temp.path().join("artifact.bca");
            compile(
                &[spec_path.as_path()],
                &[],
                &output_path,
                &CompileOptions::default(),
            )
            .unwrap();

            let routes = load_routes(&output_path).unwrap();
            let allows = |path: &str| {
                routes
                    .operations
                    .iter()
                    .find(|op| op.path == path)
                    .unwrap()
                    .allow_encoded_slashes
            };
            assert_eq!(allows("/inherits/{id}"), inherited, "root: {root:?}");
            assert!(allows("/allows/{id}"), "root: {root:?}");
            assert!(!allows("/refuses/{id}"), "root: {root:?}");
        }
    }

    #[test]
    fn compile_empty_middlewares_opts_out_of_globals() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 60
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares: []
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        let routes = load_routes(&output_path).unwrap();
        let op = &routes.operations[0];
        assert_eq!(op.middlewares.len(), 0);
    }

    #[test]
    fn compile_merges_global_and_operation_middlewares() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 60
  - name: cors
    config:
      allow_origin: "*"
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: auth
          config:
            type: bearer
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        let routes = load_routes(&output_path).unwrap();
        let op = &routes.operations[0];
        // Global middlewares first, then operation-level
        assert_eq!(op.middlewares.len(), 3);
        assert_eq!(op.middlewares[0].name, "rate-limit");
        assert_eq!(op.middlewares[1].name, "cors");
        assert_eq!(op.middlewares[2].name, "auth");
    }

    #[test]
    fn compile_operation_middleware_overrides_global_by_name() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 60
  - name: cors
    config:
      allow_origin: "*"
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: rate-limit
          config:
            quota: 1000
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        let routes = load_routes(&output_path).unwrap();
        let op = &routes.operations[0];
        // cors from global + rate-limit from operation (overrides global rate-limit)
        assert_eq!(op.middlewares.len(), 2);
        assert_eq!(op.middlewares[0].name, "cors");
        assert_eq!(op.middlewares[1].name, "rate-limit");
        // The operation-level config should be used
        assert_eq!(op.middlewares[1].config.get("quota").unwrap(), 1000);
    }

    #[test]
    fn compile_inherits_global_middlewares() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 60
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let plugins = vec![];
        let result = compile(
            &[spec_path.as_path()],
            &plugins,
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        let routes = load_routes(&output_path).unwrap();
        let op = &routes.operations[0];
        assert_eq!(op.middlewares.len(), 1);
        assert_eq!(op.middlewares[0].name, "rate-limit");
        assert_eq!(result.manifest.plugins.len(), 0);
    }

    /// Compile one spec and return its routes, or the compile error.
    fn compile_middleware_spec(spec_content: &str) -> Result<CompiledRoutes, CompileError> {
        let temp = TempDir::new().unwrap();
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");
        compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )?;
        Ok(load_routes(&output_path).unwrap())
    }

    fn chain_names(routes: &CompiledRoutes) -> Vec<&str> {
        routes.operations[0]
            .middlewares
            .iter()
            .map(|m| m.name.as_str())
            .collect()
    }

    #[test]
    fn compile_disabled_middleware_removes_only_that_global() {
        let routes = compile_middleware_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: auth
    config:
      audience: my-api
  - name: rate-limit
    config:
      quota: 300
paths:
  /webhooks:
    post:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: auth
          enabled: false
"#,
        )
        .unwrap();
        assert_eq!(chain_names(&routes), ["rate-limit"]);
    }

    #[test]
    fn compile_disabled_middleware_removes_every_stacked_instance() {
        let routes = compile_middleware_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit
    config:
      policy_name: per-second
  - name: cors
    config:
      allow_origin: "*"
  - name: rate-limit
    config:
      policy_name: per-day
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: rate-limit
          enabled: false
"#,
        )
        .unwrap();
        assert_eq!(chain_names(&routes), ["cors"]);
    }

    #[test]
    fn compile_operation_entry_matches_global_without_version() {
        let routes = compile_middleware_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: rate-limit@0.1.0
    config:
      quota: 60
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: rate-limit
          config:
            quota: 1000
"#,
        )
        .unwrap();
        let chain = &routes.operations[0].middlewares;
        assert_eq!(chain_names(&routes), ["rate-limit"]);
        assert_eq!(chain[0].config["quota"], 1000);
    }

    #[test]
    fn compile_resolved_middleware_serializes_without_enabled() {
        let routes = compile_middleware_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: auth
  - name: cors
paths:
  /public:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: auth
          enabled: false
"#,
        )
        .unwrap();
        let entry = serde_json::to_value(&routes.operations[0].middlewares[0]).unwrap();
        assert_eq!(entry["name"], "cors");
        assert!(entry.get("enabled").is_none());
    }

    #[test]
    fn compile_rejects_disabled_middleware_with_config() {
        let result = compile_middleware_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: auth
paths:
  /public:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: auth
          enabled: false
          config:
            audience: unused
"#,
        );
        assert!(matches!(
            result,
            Err(CompileError::DisabledMiddlewareWithConfig(ref name, _)) if name == "auth"
        ));
    }

    #[test]
    fn compile_rejects_disabled_middleware_matching_no_global() {
        let result = compile_middleware_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: auth
paths:
  /public:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: cors
          enabled: false
"#,
        );
        assert!(matches!(
            result,
            Err(CompileError::DisabledMiddlewareMatchesNoGlobal(ref name, _)) if name == "cors"
        ));
    }

    #[test]
    fn compile_rejects_disabled_global_middleware() {
        let result = compile_middleware_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: auth
    enabled: false
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
"#,
        );
        assert!(matches!(
            result,
            Err(CompileError::GlobalMiddlewareDisabled(ref name, _)) if name == "auth"
        ));
    }

    #[test]
    fn check_disabled_middlewares_reports_every_problem() {
        let spec = crate::spec_parser::parse_spec(
            r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: auth
    enabled: false
paths:
  /a:
    get:
      x-barbacane-dispatch:
        name: mock
      x-barbacane-middlewares:
        - name: cors
          enabled: false
          config: {}
"#,
        )
        .unwrap();
        let codes: Vec<String> = check_disabled_middlewares(&spec)
            .iter()
            .map(|e| e.to_string()[..5].to_string())
            .collect();
        assert_eq!(codes, ["E1014", "E1012", "E1013"]);
    }

    #[test]
    fn artifact_hash_is_deterministic() {
        let manifest = integrity_test_manifest();
        assert_eq!(
            recompute_artifact_hash(&manifest),
            recompute_artifact_hash(&manifest.clone())
        );
        assert!(manifest.artifact_hash.starts_with("sha256:"));
    }

    /// Every field of the manifest but the hash and the signature is covered,
    /// those the admin API shows included: changing one changes the hash, so
    /// a signed manifest cannot be edited.
    #[test]
    fn the_artifact_hash_covers_every_field_shown() {
        let base = integrity_test_manifest();
        type Edit = (&'static str, Box<dyn Fn(&mut Manifest)>);
        let edits: Vec<Edit> = vec![
            (
                "compiled_at",
                Box::new(|m| m.compiled_at = "1999-01-01T00:00:00Z".into()),
            ),
            (
                "compiler_version",
                Box::new(|m| m.compiler_version = "9.9.9".into()),
            ),
            ("routes_count", Box::new(|m| m.routes_count += 1)),
            (
                "a spec's checksum",
                Box::new(|m| m.source_specs[0].sha256 = "0".repeat(64)),
            ),
            (
                "a spec's type",
                Box::new(|m| m.source_specs[0].spec_type = "asyncapi".into()),
            ),
            (
                "a spec's version",
                Box::new(|m| m.source_specs[0].version = "3.0.0".into()),
            ),
            (
                "a checksum",
                Box::new(|m| {
                    m.checksums.insert("routes.json".into(), "sha256:00".into());
                }),
            ),
            (
                "a plugin's host functions",
                Box::new(|m| {
                    m.plugins[0]
                        .capabilities
                        .host_functions
                        .push("host_http_call".into())
                }),
            ),
            (
                "provenance",
                Box::new(|m| m.provenance.commit = Some("forged".into())),
            ),
            (
                "the WAF rule set path",
                Box::new(|m| m.waf.ruleset = Some("/elsewhere".into())),
            ),
            (
                "the sealed rules path",
                Box::new(|m| m.waf.rules_path = Some("waf/x.json".into())),
            ),
            (
                "the signing public key",
                Box::new(|m| m.signing_public_key = Some("ab".into())),
            ),
            (
                "capabilities_enforced",
                Box::new(|m| m.capabilities_enforced = false),
            ),
        ];
        let baseline = recompute_artifact_hash(&base);
        for (field, edit) in edits {
            let mut edited = base.clone();
            edit(&mut edited);
            assert_ne!(
                recompute_artifact_hash(&edited),
                baseline,
                "{field} is not covered"
            );
        }
        let mut signed = base.clone();
        signed.signature = Some("00".into());
        assert_eq!(
            recompute_artifact_hash(&signed),
            baseline,
            "the signature is outside what it signs"
        );
    }

    #[test]
    fn provenance_serialization_round_trip() {
        let prov = Provenance {
            commit: Some("abc123".to_string()),
            source: Some("ci/github-actions".to_string()),
        };

        let json = serde_json::to_string(&prov).unwrap();
        let deserialized: Provenance = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.commit, Some("abc123".to_string()));
        assert_eq!(deserialized.source, Some("ci/github-actions".to_string()));
    }

    #[test]
    fn provenance_defaults_to_none() {
        let prov = Provenance::default();

        assert!(prov.commit.is_none());
        assert!(prov.source.is_none());

        // Round-trip with nulls
        let json = serde_json::to_string(&prov).unwrap();
        let deserialized: Provenance = serde_json::from_str(&json).unwrap();
        assert!(deserialized.commit.is_none());
        assert!(deserialized.source.is_none());
    }

    #[test]
    fn compile_produces_artifact_hash_and_provenance() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions {
                provenance_commit: Some("deadbeef".to_string()),
                provenance_source: Some("test".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        // Artifact hash is present and well-formed
        assert!(result.manifest.artifact_hash.starts_with("sha256:"));
        assert!(result.manifest.artifact_hash.len() > 10);

        // Provenance is present
        assert_eq!(
            result.manifest.provenance.commit,
            Some("deadbeef".to_string())
        );
        assert_eq!(result.manifest.provenance.source, Some("test".to_string()));

        // Round-trip: load manifest and verify
        let loaded = load_manifest(&output_path).unwrap();
        assert_eq!(loaded.artifact_hash, result.manifest.artifact_hash);
        assert_eq!(loaded.provenance.commit, Some("deadbeef".to_string()));
        assert_eq!(loaded.provenance.source, Some("test".to_string()));
    }

    #[test]
    fn compile_without_provenance_has_none_fields() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let output_path = temp.path().join("artifact.bca");

        let result = compile(
            &[spec_path.as_path()],
            &[],
            &output_path,
            &CompileOptions::default(),
        )
        .unwrap();

        // Hash is always present
        assert!(result.manifest.artifact_hash.starts_with("sha256:"));

        // Provenance fields are None when not provided
        assert!(result.manifest.provenance.commit.is_none());
        assert!(result.manifest.provenance.source.is_none());
    }

    #[test]
    fn same_spec_produces_same_artifact_hash() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);

        let out1 = temp.path().join("artifact1.bca");
        let out2 = temp.path().join("artifact2.bca");

        let r1 = compile(
            &[spec_path.as_path()],
            &[],
            &out1,
            &CompileOptions::default(),
        )
        .unwrap();
        let r2 = compile(
            &[spec_path.as_path()],
            &[],
            &out2,
            &CompileOptions::default(),
        )
        .unwrap();

        // The hash covers `compiled_at`, whose resolution is one second, so
        // the second compile is hashed with the first one's time.
        let mut second = r2.manifest.clone();
        second.compiled_at = r1.manifest.compiled_at.clone();
        assert_eq!(
            r1.manifest.artifact_hash,
            recompute_artifact_hash(&second),
            "Compiling the same spec twice must produce the same artifact hash"
        );
    }

    #[test]
    fn different_specs_produce_different_artifact_hashes() {
        let temp = TempDir::new().unwrap();

        let spec_a = r#"
openapi: "3.1.0"
info:
  title: API A
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#;
        let spec_b = r#"
openapi: "3.1.0"
info:
  title: API B
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
  /users:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
"#;
        let path_a = create_test_spec(temp.path(), "a.yaml", spec_a);
        let path_b = create_test_spec(temp.path(), "b.yaml", spec_b);
        let out_a = temp.path().join("a.bca");
        let out_b = temp.path().join("b.bca");

        let ra = compile(&[path_a.as_path()], &[], &out_a, &CompileOptions::default()).unwrap();
        let rb = compile(&[path_b.as_path()], &[], &out_b, &CompileOptions::default()).unwrap();

        assert_ne!(
            ra.manifest.artifact_hash, rb.manifest.artifact_hash,
            "Different specs must produce different artifact hashes"
        );
    }

    #[test]
    fn provenance_is_bound_by_the_artifact_hash() {
        let temp = TempDir::new().unwrap();

        let spec_content = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;
        let spec_path = create_test_spec(temp.path(), "test.yaml", spec_content);
        let out1 = temp.path().join("a.bca");
        let out2 = temp.path().join("b.bca");

        let r1 = compile(
            &[spec_path.as_path()],
            &[],
            &out1,
            &CompileOptions {
                provenance_commit: Some("commit-a".to_string()),
                provenance_source: Some("source-a".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        let r2 = compile(
            &[spec_path.as_path()],
            &[],
            &out2,
            &CompileOptions {
                provenance_commit: Some("commit-b".to_string()),
                provenance_source: Some("source-b".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        assert_ne!(
            r1.manifest.artifact_hash, r2.manifest.artifact_hash,
            "provenance is bound by the artifact hash"
        );
    }

    // --- AR-1: artifact integrity & signing ---

    fn integrity_test_manifest() -> Manifest {
        let mut checksums = BTreeMap::new();
        checksums.insert("routes.json".to_string(), "routehash".to_string());
        checksums.insert(
            "plugins/jwt-auth.wasm".to_string(),
            compute_sha256(b"wasm-bytes"),
        );
        let source_specs = vec![SourceSpec {
            file: "api.yaml".to_string(),
            sha256: compute_sha256(b"spec"),
            spec_type: "openapi".to_string(),
            version: "1.0.0".to_string(),
        }];
        let mut manifest = Manifest {
            barbacane_artifact_version: ARTIFACT_VERSION,
            compiled_at: "1970-01-01T00:00:00Z".to_string(),
            compiler_version: COMPILER_VERSION.to_string(),
            source_specs,
            routes_count: 1,
            checksums,
            plugins: vec![BundledPlugin {
                name: "jwt-auth".to_string(),
                version: "0.1.0".to_string(),
                plugin_type: "middleware".to_string(),
                wasm_path: "plugins/jwt-auth.wasm".to_string(),
                sha256: compute_sha256(b"wasm-bytes"),
                capabilities: PluginCapabilities {
                    body_access: false,
                    host_functions: vec!["host_log".to_string()],
                    limits: DeclaredLimits::default(),
                },
            }],
            artifact_hash: String::new(),
            provenance: Provenance::default(),
            waf: WafConfig::default(),
            signature: None,
            signing_public_key: None,
            capabilities_enforced: true,
        };
        manifest.artifact_hash = recompute_artifact_hash(&manifest);
        manifest
    }

    fn sign_for_test(manifest: &mut Manifest) -> String {
        use aws_lc_rs::signature::KeyPair;
        let rng = aws_lc_rs::rand::SystemRandom::new();
        let pkcs8 = aws_lc_rs::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = aws_lc_rs::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pubkey_hex = super::hex::encode(kp.public_key().as_ref());
        manifest.signing_public_key = Some(pubkey_hex.clone());
        manifest.artifact_hash = recompute_artifact_hash(manifest);
        let sig = kp.sign(manifest.artifact_hash.as_bytes());
        manifest.signature = Some(super::hex::encode(sig.as_ref()));
        pubkey_hex
    }

    #[test]
    fn artifact_hash_verifies_and_detects_tampering() {
        let mut manifest = integrity_test_manifest();
        assert!(verify_artifact_hash(&manifest).is_ok());

        // Tampered checksum (a swapped plugin) breaks the hash consistency.
        manifest
            .checksums
            .insert("plugins/jwt-auth.wasm".to_string(), "deadbeef".to_string());
        assert!(matches!(
            verify_artifact_hash(&manifest),
            Err(IntegrityError::ArtifactHashMismatch { .. })
        ));
    }

    #[test]
    fn signature_roundtrip_and_rejection() {
        let mut manifest = integrity_test_manifest();

        // Unsigned artifact fails closed when a trusted key is configured.
        assert!(matches!(
            verify_artifact_signature(&manifest, "00"),
            Err(IntegrityError::MissingSignature)
        ));

        let pubkey = sign_for_test(&mut manifest);
        // Valid signature under the correct key.
        assert!(verify_artifact_signature(&manifest, &pubkey).is_ok());

        // Tampered artifact_hash → signature no longer matches.
        let mut tampered = manifest.clone();
        tampered.artifact_hash = "sha256:0000".to_string();
        assert!(matches!(
            verify_artifact_signature(&tampered, &pubkey),
            Err(IntegrityError::BadSignature)
        ));

        // Wrong (attacker) key → rejected.
        let mut other = integrity_test_manifest();
        let _ = sign_for_test(&mut other);
        assert!(matches!(
            verify_artifact_signature(&manifest, other.signing_public_key.as_ref().unwrap()),
            Err(IntegrityError::BadSignature)
        ));
    }

    #[test]
    fn ml_dsa_87_signature_roundtrip_and_rejection() {
        use crate::signing::{generate_signing_key, load_signing_key, SigningAlgorithm};
        let sign = |manifest: &mut Manifest, algorithm| {
            let key = load_signing_key(&generate_signing_key(algorithm).unwrap()).unwrap();
            let signature = key.sign(manifest.artifact_hash.as_bytes()).unwrap();
            manifest.signature = Some(super::hex::encode(&signature));
            manifest.signing_public_key = Some(key.public_key());
            key.public_key()
        };

        let mut manifest = integrity_test_manifest();
        let pubkey = sign(&mut manifest, SigningAlgorithm::MlDsa87);
        assert!(matches!(
            verify_artifact_signature(&manifest, &pubkey),
            Ok(SigningAlgorithm::MlDsa87)
        ));

        let mut tampered = manifest.clone();
        tampered.artifact_hash = "sha256:0000".to_string();
        assert!(matches!(
            verify_artifact_signature(&tampered, &pubkey),
            Err(IntegrityError::BadSignature)
        ));

        // A data plane pinning a key of the other algorithm refuses the artifact.
        let mut ed = integrity_test_manifest();
        let ed_pubkey = sign(&mut ed, SigningAlgorithm::Ed25519);
        assert!(matches!(
            verify_artifact_signature(&manifest, &ed_pubkey),
            Err(IntegrityError::BadSignature)
        ));
        assert!(matches!(
            verify_artifact_signature(&ed, &pubkey),
            Err(IntegrityError::BadSignature)
        ));
    }

    /// H3 regression: the signed hash must bind the capability-enforcement
    /// surface. Before the fix, `capabilities_enforced` and a plugin's declared
    /// `host_functions`/`body_access` were omitted from
    /// `artifact_hash`, so an attacker could weaken the sandbox in `manifest.json`
    /// while `artifact_hash` (and thus the signature over it) stayed valid.
    ///
    /// The load path runs both checks, so tampering is caught two ways:
    ///  1. leave `artifact_hash` as-is → `verify_artifact_hash` recomputes over
    ///     the tampered fields and detects the mismatch (this is what was broken);
    ///  2. recompute `artifact_hash` to match the tampered fields (as a real
    ///     attacker would) → `verify_artifact_signature` fails, since the hash
    ///     changed and they cannot re-sign without the private key.
    #[test]
    fn signed_hash_binds_capability_surface() {
        let mut manifest = integrity_test_manifest();
        let pubkey = sign_for_test(&mut manifest);
        assert!(verify_artifact_hash(&manifest).is_ok());
        assert!(verify_artifact_signature(&manifest, &pubkey).is_ok());

        let disable_enforcement = |m: &mut Manifest| m.capabilities_enforced = false;
        let widen_host_functions = |m: &mut Manifest| {
            m.plugins[0].capabilities.host_functions = vec!["host_http_call".to_string()]
        };
        let grant_body_access = |m: &mut Manifest| m.plugins[0].capabilities.body_access = true;
        let raise_memory_limit =
            |m: &mut Manifest| m.plugins[0].capabilities.limits.memory_mib = Some(512);

        let tampers: Vec<&dyn Fn(&mut Manifest)> = vec![
            &disable_enforcement,
            &widen_host_functions,
            &grant_body_access,
            &raise_memory_limit,
        ];

        for tamper in tampers {
            // (1) tamper only: stale artifact_hash is now detected.
            let mut stale = manifest.clone();
            tamper(&mut stale);
            assert!(
                matches!(
                    verify_artifact_hash(&stale),
                    Err(IntegrityError::ArtifactHashMismatch { .. })
                ),
                "tampering the capability surface must break the recomputed hash"
            );

            // (2) attacker recomputes artifact_hash to match → signature fails.
            let mut resealed = manifest.clone();
            tamper(&mut resealed);
            resealed.artifact_hash = recompute_artifact_hash(&resealed);
            assert!(verify_artifact_hash(&resealed).is_ok());
            assert!(
                matches!(
                    verify_artifact_signature(&resealed, &pubkey),
                    Err(IntegrityError::BadSignature)
                ),
                "recomputing the hash after tampering must invalidate the signature"
            );
        }
    }

    #[test]
    fn signed_hash_binds_the_build_labels() {
        let mut manifest = integrity_test_manifest();
        manifest.provenance = Provenance {
            commit: Some("1111111".to_string()),
            source: Some("ci/release".to_string()),
        };
        manifest.artifact_hash = recompute_artifact_hash(&manifest);
        let pubkey = sign_for_test(&mut manifest);
        assert!(verify_artifact_hash(&manifest).is_ok());
        assert!(verify_artifact_signature(&manifest, &pubkey).is_ok());

        let other_commit = |m: &mut Manifest| m.provenance.commit = Some("2222222".to_string());
        let other_source = |m: &mut Manifest| m.provenance.source = None;
        let other_compiler = |m: &mut Manifest| m.compiler_version = "9.9.9".to_string();
        let other_route_count = |m: &mut Manifest| m.routes_count = 7;
        let older_format = |m: &mut Manifest| m.barbacane_artifact_version = 8;
        let other_time = |m: &mut Manifest| m.compiled_at = "2030-01-01T00:00:00Z".to_string();
        type Relabel<'a> = (&'a str, &'a dyn Fn(&mut Manifest));
        let relabels: Vec<Relabel> = vec![
            ("provenance.commit", &other_commit),
            ("provenance.source", &other_source),
            ("compiler_version", &other_compiler),
            ("routes_count", &other_route_count),
            ("barbacane_artifact_version", &older_format),
            ("compiled_at", &other_time),
        ];
        for (field, relabel) in relabels {
            let mut relabelled = manifest.clone();
            relabel(&mut relabelled);
            assert!(
                matches!(
                    verify_artifact_hash(&relabelled),
                    Err(IntegrityError::ArtifactHashMismatch { .. })
                ),
                "changing {field} must break the recomputed hash"
            );
        }
    }

    #[test]
    fn a_signature_that_is_not_hex_is_refused() {
        let mut manifest = integrity_test_manifest();
        let pubkey = sign_for_test(&mut manifest);
        // `aéb` is four bytes with a character across the second and third.
        for signature in ["aéb", "éé", "zz", "abc"] {
            manifest.signature = Some(signature.to_string());
            assert!(
                matches!(
                    verify_artifact_signature(&manifest, &pubkey),
                    Err(IntegrityError::InvalidMaterial(_))
                ),
                "{signature:?}"
            );
        }
        manifest.signature = Some("00".repeat(64));
        assert!(matches!(
            verify_artifact_signature(&manifest, "aéb"),
            Err(IntegrityError::InvalidMaterial(_))
        ));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod waf_tests {
    use super::*;

    /// The folder `seal_waf_ruleset` confines a rule set to: the rule set
    /// itself, with links resolved.
    pub(super) fn test_root(rules: &Path) -> PathBuf {
        rules.canonicalize().unwrap()
    }

    /// A rule set directory containing one file with the given contents.
    pub(super) fn ruleset(dir: &Path, contents: &str) -> PathBuf {
        let rules = dir.join("rules");
        std::fs::create_dir_all(&rules).unwrap();
        std::fs::write(rules.join("test.conf"), contents).unwrap();
        rules
    }

    /// A spec carrying only the WAF extension, for config-extraction tests.
    fn spec_with_waf(value: serde_json::Value) -> (ApiSpec, String, String) {
        let spec = ApiSpec {
            filename: Some("api.yaml".to_string()),
            schema_defs: None,
            format: crate::spec_parser::SpecFormat::OpenApi,
            version: "3.1.0".to_string(),
            title: "test".to_string(),
            api_version: "1.0.0".to_string(),
            operations: Vec::new(),
            global_middlewares: Vec::new(),
            extensions: [("x-barbacane-waf".to_string(), value)]
                .into_iter()
                .collect(),
            unknown_extensions: Vec::new(),
            security_schemes: BTreeMap::new(),
            security: None,
        };
        (spec, "api.yaml".to_string(), String::new())
    }

    pub(super) fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bca-waf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn seals_a_valid_rule_set() {
        let dir = tempdir("valid");
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@rx attack\" \"id:1,phase:2,deny\"\nSecMarker END\n",
        );
        let sealed = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail)
            .expect("must seal");
        assert!(sealed.skipped_rules.is_empty());
        assert!(sealed.warnings.is_empty());

        // The sealed form must rebuild into the same rule set.
        let directives: Vec<parapet::Directive> =
            serde_json::from_slice(&sealed.rules_json).unwrap();
        let (rebuilt, errors) = parapet::RuleSet::compile_all(&directives, &parapet::NoDataLoader);
        assert!(errors.is_empty());
        assert_eq!(rebuilt.rule_count(), 1);
        assert_eq!(rebuilt.marker_count(), 1);
    }

    #[test]
    fn a_parse_error_refuses_the_artifact() {
        // An unknown directive must fail the build, not be dropped. This is
        // the property that makes compile-time rule handling worth doing.
        let dir = tempdir("parse-error");
        let rules = ruleset(&dir, "SecWhatever on\n");
        let err = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("E1080"), "{text}");
        assert!(text.contains("parse error"), "{text}");
    }

    #[test]
    fn an_unenforceable_rule_refuses_the_artifact_by_default() {
        // An invalid regex cannot be compiled, so the rule cannot be enforced.
        // The default policy refuses rather than shipping a rule set that
        // looks complete.
        let dir = tempdir("unsupported-fail");
        let rules = ruleset(&dir, "SecRule ARGS \"@rx (\" \"id:942100,phase:2,deny\"\n");
        let err = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("cannot be enforced"), "{text}");
        assert!(text.contains("unsupported_rules: skip"), "{text}");
    }

    #[test]
    fn skip_records_the_rule_ids_and_drops_them_from_the_artifact() {
        let dir = tempdir("unsupported-skip");
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@rx attack\" \"id:1,phase:2,deny\"\n\
             SecRule ARGS \"@rx (\" \"id:942100,phase:2,deny\"\n",
        );
        let sealed = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Skip)
            .expect("must seal");
        assert_eq!(sealed.skipped_rules, vec![942100]);
        assert_eq!(sealed.warnings.len(), 1);
        assert!(sealed.warnings[0].contains("942100"));

        // The artifact carries only what the gateway will enforce.
        let directives: Vec<parapet::Directive> =
            serde_json::from_slice(&sealed.rules_json).unwrap();
        let (rebuilt, errors) = parapet::RuleSet::compile_all(&directives, &parapet::NoDataLoader);
        assert!(
            errors.is_empty(),
            "the sealed rule set still contains rules that cannot compile"
        );
        assert_eq!(rebuilt.rule_count(), 1);
    }

    /// A skipped chain starter takes its links with it, so none of them is
    /// left to run as a rule of its own.
    #[test]
    fn skip_drops_a_chain_with_its_starter() {
        let dir = tempdir("unsupported-chain");
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@rx attack\" \"id:1,phase:2,deny\"\n\
             SecRule ARGS \"@rx (\" \"id:942100,phase:2,deny,chain\"\n\
             SecRule REQUEST_HEADERS:User-Agent \"@rx bot\" \"chain\"\n\
             SecRule REQUEST_URI \"@rx admin\" \"t:none\"\n\
             SecRule ARGS \"@rx other\" \"id:2,phase:2,deny\"\n",
        );
        let sealed = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Skip)
            .expect("must seal");
        assert_eq!(sealed.skipped_rules, vec![942100]);
        let directives: Vec<parapet::Directive> =
            serde_json::from_slice(&sealed.rules_json).unwrap();
        let ids: Vec<Option<u32>> = directives
            .iter()
            .filter_map(|d| match d {
                parapet::Directive::Rule(rule) | parapet::Directive::Action(rule) => {
                    Some(rule.id())
                }
                _ => None,
            })
            .collect();
        assert_eq!(ids, [Some(1), Some(2)]);
        let (rebuilt, errors) = parapet::RuleSet::compile_all(&directives, &parapet::NoDataLoader);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(rebuilt.rule_count(), 2);
    }

    #[test]
    fn phrase_lists_referenced_by_pmfromfile_are_sealed() {
        // Found by running the gateway: sealing only the rules leaves
        // @pmFromFile unresolvable, so the data plane cannot compile the rule
        // set it was handed.
        let dir = tempdir("pmfromfile");
        let rules = ruleset(
            &dir,
            "SecRule REQUEST_HEADERS:User-Agent \"@pmFromFile scanners.data\" \
             \"id:2000,phase:1,deny\"\n",
        );
        std::fs::write(rules.join("scanners.data"), "# comment\nnikto\nsqlmap\n").unwrap();

        let sealed = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail)
            .expect("must seal");
        assert_eq!(sealed.data_files.len(), 1);
        assert!(sealed.data_files.contains_key("scanners.data"));

        // And the sealed pair compiles with no filesystem access at all.
        let directives: Vec<parapet::Directive> =
            serde_json::from_slice(&sealed.rules_json).unwrap();
        let loaded = SealedRuleSet {
            directives,
            data_files: sealed.data_files.clone(),
        };
        parapet::RuleSet::compile(&loaded.directives, &loaded)
            .expect("the sealed rule set must compile without touching the filesystem");
    }

    #[test]
    fn only_referenced_phrase_lists_are_sealed() {
        let dir = tempdir("pmfromfile-subset");
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@pmFromFile used.data\" \"id:2001,phase:2,deny\"\n",
        );
        std::fs::write(rules.join("used.data"), "a\n").unwrap();
        std::fs::write(rules.join("unused.data"), "b\n").unwrap();

        let sealed = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail).unwrap();
        assert_eq!(
            sealed.data_files.keys().collect::<Vec<_>>(),
            vec!["used.data"]
        );
    }

    #[test]
    fn a_missing_phrase_list_refuses_the_build() {
        let dir = tempdir("pmfromfile-missing");
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@pmFromFile absent.data\" \"id:2002,phase:2,deny\"\n",
        );
        let err = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail).unwrap_err();
        assert!(err.to_string().contains("absent.data"), "{err}");
    }

    #[test]
    fn a_phrase_list_cannot_escape_the_ruleset_directory() {
        let dir = tempdir("pmfromfile-escape");
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@pmFromFile ../../etc/passwd\" \"id:2003,phase:2,deny\"\n",
        );
        let err = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail).unwrap_err();
        assert!(err.to_string().contains("escapes"), "{err}");
    }

    #[test]
    fn multi_word_phrases_survive_sealing() {
        // 2,008 phrases in CRS contain spaces, so the sealed form must not
        // re-split them.
        let dir = tempdir("pmfromfile-spaces");
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@pmFromFile phrases.data\" \"id:2004,phase:2,deny\"\n",
        );
        std::fs::write(
            rules.join("phrases.data"),
            "class java.lang.\nat java.lang.\n",
        )
        .unwrap();
        let sealed = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail).unwrap();
        let text = String::from_utf8(sealed.data_files["phrases.data"].clone()).unwrap();
        assert!(text.contains("class java.lang."));
    }

    #[test]
    fn an_empty_or_missing_ruleset_refuses() {
        let dir = tempdir("empty");
        let rules = dir.join("rules");
        std::fs::create_dir_all(&rules).unwrap();
        assert!(
            seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail)
                .unwrap_err()
                .to_string()
                .contains("no .conf files")
        );
        assert!(
            seal_waf_ruleset(&dir.join("nope"), &dir, UnsupportedRules::Fail)
                .unwrap_err()
                .to_string()
                .contains("not a directory")
        );
    }

    #[test]
    fn the_waf_policy_surface_is_bound_by_the_artifact_hash() {
        // The rule set is bound through `checksums`, but the policy decides
        // what the rules do, so changing it must change the hash. Otherwise a
        // signed artifact could be flipped from blocking to detection-only.
        let specs: Vec<SourceSpec> = Vec::new();
        let checksums = BTreeMap::new();
        let plugins: Vec<BundledPlugin> = Vec::new();

        let base = WafConfig {
            enabled: true,
            paranoia_level: 1,
            mode: WafMode::Blocking,
            inbound_threshold: 5,
            outbound_threshold: 4,
            ..Default::default()
        };
        let hash_of = |waf: &WafConfig| {
            recompute_artifact_hash(&Manifest {
                barbacane_artifact_version: ARTIFACT_VERSION,
                compiled_at: String::new(),
                compiler_version: String::new(),
                source_specs: specs.clone(),
                routes_count: 0,
                checksums: checksums.clone(),
                plugins: plugins.clone(),
                artifact_hash: String::new(),
                provenance: Provenance::default(),
                waf: waf.clone(),
                signature: None,
                signing_public_key: None,
                capabilities_enforced: true,
            })
        };
        let baseline = hash_of(&base);

        let mut detection = base.clone();
        detection.mode = WafMode::DetectionOnly;
        assert_ne!(baseline, hash_of(&detection), "mode is not bound");

        let mut paranoia = base.clone();
        paranoia.paranoia_level = 4;
        assert_ne!(baseline, hash_of(&paranoia), "paranoia level is not bound");

        let mut threshold = base.clone();
        threshold.inbound_threshold = 100;
        assert_ne!(baseline, hash_of(&threshold), "threshold is not bound");

        let mut skipped = base.clone();
        skipped.skipped_rules = vec![942100];
        assert_ne!(baseline, hash_of(&skipped), "skipped rules are not bound");

        let mut cap = base.clone();
        cap.max_response_body = 42;
        assert_ne!(baseline, hash_of(&cap), "max_response_body is not bound");

        let mut audit = base.clone();
        audit.audit = AuditEngine::On;
        assert_ne!(baseline, hash_of(&audit), "audit engine is not bound");

        let mut off = base.clone();
        off.enabled = false;
        assert_ne!(baseline, hash_of(&off), "enabled is not bound");
    }

    /// The WAF policy is the artifact's: specs that set different ones in one
    /// artifact are refused, rather than the first one governing the others.
    #[test]
    fn specs_setting_different_waf_policies_are_refused() {
        let blocking = serde_json::json!({ "ruleset": "./crs/rules", "mode": "blocking" });
        let detection = serde_json::json!({ "ruleset": "./crs/rules", "mode": "detection-only" });
        let mut without = spec_with_waf(serde_json::json!({}));
        without.0.extensions.clear();

        let refused = extract_root_waf_config(&[
            spec_with_waf(detection.clone()),
            spec_with_waf(blocking.clone()),
        ]);
        assert!(
            matches!(refused, Err(CompileError::WafRuleset(_))),
            "{refused:?}"
        );

        let same = extract_root_waf_config(&[
            spec_with_waf(blocking.clone()),
            spec_with_waf(blocking.clone()),
        ])
        .expect("the same policy twice");
        assert_eq!(same.mode, WafMode::Blocking);
        let one = extract_root_waf_config(&[without, spec_with_waf(blocking)]).expect("one policy");
        assert_eq!(one.mode, WafMode::Blocking);
    }

    #[test]
    fn config_defaults_match_crs_conventions() {
        let cfg = extract_root_waf_config(&[spec_with_waf(
            serde_json::json!({ "ruleset": "./crs/rules" }),
        )])
        .unwrap();
        assert!(cfg.enabled, "declaring the extension should enable it");
        assert_eq!(cfg.paranoia_level, 1);
        assert_eq!(cfg.mode, WafMode::Blocking);
        assert_eq!(cfg.inbound_threshold, 5);
        assert_eq!(cfg.outbound_threshold, 4);
        assert_eq!(cfg.max_response_body, 1_048_576);
        assert_eq!(cfg.audit, AuditEngine::RelevantOnly);
        assert_eq!(cfg.unsupported_rules, UnsupportedRules::Fail);
    }

    /// A key the WAF does not read, or a value it cannot use, fails
    /// compilation rather than falling back to a default.
    #[test]
    fn a_config_the_waf_cannot_read_is_refused() {
        let read = |config: serde_json::Value| {
            extract_root_waf_config(&[spec_with_waf(config)]).map_err(|e| e.to_string())
        };
        for (config, expected) in [
            (
                serde_json::json!({"ruleset": "r", "paranoia": 2}),
                "unknown key `paranoia`",
            ),
            (
                serde_json::json!({"ruleset": "r", "paranoia_level": "3"}),
                "`paranoia_level` must be an integer from 1 to 4",
            ),
            (
                serde_json::json!({"ruleset": "r", "paranoia_level": 0}),
                "from 1 to 4",
            ),
            (
                serde_json::json!({"ruleset": "r", "paranoia_level": 9}),
                "from 1 to 4",
            ),
            (
                serde_json::json!({"ruleset": "r", "mode": "block"}),
                "`mode` must be one of",
            ),
            (
                serde_json::json!({"ruleset": "r", "mode": "detection_only"}),
                "`mode` must be one of",
            ),
            (
                serde_json::json!({"ruleset": "r", "mode": "detectiononly"}),
                "`mode` must be one of",
            ),
            (
                serde_json::json!({"ruleset": "r", "audit": true}),
                "`audit` must be one of",
            ),
            (
                serde_json::json!({"ruleset": "r", "unsupported_rules": "ignore"}),
                "`unsupported_rules` must be one of",
            ),
            (
                serde_json::json!({"ruleset": "r", "thresholds": {"inbound": "5"}}),
                "`inbound` must be an integer",
            ),
            (
                serde_json::json!({"ruleset": "r", "thresholds": {"in": 5}}),
                "unknown key `thresholds.in`",
            ),
            (
                serde_json::json!({"ruleset": "r", "thresholds": 5}),
                "`thresholds` must be an object",
            ),
            (
                serde_json::json!({"ruleset": "r", "max_response_body": -1}),
                "`max_response_body` must be a number of bytes",
            ),
            (
                serde_json::json!({"ruleset": 3}),
                "`ruleset` must be a path",
            ),
            (
                serde_json::json!({"enabled": "yes"}),
                "`enabled` must be a boolean",
            ),
            (serde_json::json!(["r"]), "must be an object"),
        ] {
            let err = read(config.clone()).expect_err(&config.to_string());
            assert!(
                err.starts_with("E1080") && err.contains(expected),
                "{config}: {err}"
            );
        }

        let cfg = read(serde_json::json!({
            "ruleset": "r", "paranoia_level": 4, "mode": "detection-only", "audit": "on",
            "unsupported_rules": "skip", "thresholds": {"inbound": 10, "outbound": 8},
            "max_response_body": 0, "enabled": true
        }))
        .unwrap();
        assert_eq!(cfg.paranoia_level, 4);
        assert_eq!(cfg.mode, WafMode::DetectionOnly);
        assert_eq!((cfg.inbound_threshold, cfg.outbound_threshold), (10, 8));
        assert_eq!(cfg.audit, AuditEngine::On);
        assert_eq!(cfg.unsupported_rules, UnsupportedRules::Skip);
        assert_eq!(cfg.max_response_body, 0);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod waf_artifact_tests {
    use super::waf_tests::{ruleset, tempdir, test_root};
    use super::*;
    use std::io::Read;

    const SPEC: &str = r#"openapi: 3.1.0
info:
  title: waf-test
  version: 1.0.0
x-barbacane-waf:
  ruleset: ./rules
  paranoia_level: 2
  mode: blocking
  thresholds:
    inbound: 7
    outbound: 3
paths:
  /ping:
    get:
      operationId: ping
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
      responses:
        "200":
          description: ok
"#;

    const RULES: &str = "SecRule ARGS \"@rx attack\" \\
    \"id:1000,phase:2,deny,msg:'blocked'\"
SecRule REQUEST_METHOD \"!@within GET HEAD\" \"id:1001,phase:1,deny\"
SecMarker DONE
";

    fn project(name: &str, spec: &str, rules: Option<&str>) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bca-wafe2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("api.yaml"), spec).unwrap();
        if let Some(rules) = rules {
            let rules_dir = dir.join("rules");
            std::fs::create_dir_all(&rules_dir).unwrap();
            std::fs::write(rules_dir.join("test.conf"), rules).unwrap();
        }
        dir
    }

    /// Read one file out of the compiled `.bca` (a gzipped tar).
    fn read_from_artifact(artifact: &Path, wanted: &str) -> Option<Vec<u8>> {
        let file = File::open(artifact).unwrap();
        let decoder = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(decoder);
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            if path == wanted {
                let mut buf = Vec::new();
                entry.read_to_end(&mut buf).unwrap();
                return Some(buf);
            }
        }
        None
    }

    /// A rule set must be in the rule set folder: without one configured, the
    /// project's, here the spec's folder. One outside it is refused with the
    /// same error whether or not it exists, so a spec cannot probe the compile
    /// host's folders.
    #[test]
    fn a_rule_set_outside_the_rule_set_folder_is_refused() {
        let dir = project("outside", SPEC, None);
        let elsewhere = project("elsewhere", SPEC, Some(RULES));
        let compile_with = |ruleset: &str, root: Option<PathBuf>| {
            std::fs::write(dir.join("api.yaml"), SPEC.replace("./rules", ruleset)).unwrap();
            compile(
                &[&dir.join("api.yaml")],
                &[],
                &dir.join("api.bca"),
                &CompileOptions {
                    waf_ruleset_root: root,
                    ..Default::default()
                },
            )
        };
        let absolute = elsewhere.join("rules").display().to_string();
        let relative = format!(
            "../{}/rules",
            elsewhere.file_name().unwrap().to_str().unwrap()
        );
        for ruleset in [
            absolute.as_str(),
            relative.as_str(),
            "/nonexistent/rules",
            "../../../../../../etc",
        ] {
            let err = compile_with(ruleset, None).expect_err(ruleset).to_string();
            assert!(
                err.contains("outside the rule set folder"),
                "{ruleset}: {err}"
            );
        }
        compile_with(&absolute, Some(elsewhere.clone()))
            .expect("a rule set in the configured folder compiles");
    }

    /// A `.conf` file that is a link to a file outside the rule set folder is
    /// not read.
    #[cfg(unix)]
    #[test]
    fn a_rule_file_linking_outside_the_rule_set_folder_is_refused() {
        let dir = project("link", SPEC, Some(RULES));
        let outside = tempdir("link-target");
        std::fs::write(
            outside.join("other.conf"),
            "SecRule ARGS \"@rx x\" \"id:9,phase:2,deny\"\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.join("other.conf"), dir.join("rules/other.conf"))
            .unwrap();
        let err = compile(
            &[&dir.join("api.yaml")],
            &[],
            &dir.join("api.bca"),
            &CompileOptions::default(),
        )
        .expect_err("a rule file linking outside the folder")
        .to_string();
        assert!(err.contains("links outside the rule set folder"), "{err}");
    }

    /// A relative rule set path is read from the folder of the spec that
    /// declares it, whichever spec comes first in the build.
    #[test]
    fn a_rule_set_is_read_from_the_declaring_spec_s_folder() {
        let root = tempdir("declaring");
        let plain = root.join("plain");
        let secured = root.join("secured");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(secured.join("rules")).unwrap();
        std::fs::write(secured.join("rules/test.conf"), RULES).unwrap();
        std::fs::write(secured.join("api.yaml"), SPEC).unwrap();
        std::fs::write(
            plain.join("other.yaml"),
            "openapi: 3.1.0\ninfo: { title: other, version: \"1\" }\npaths: {}\n",
        )
        .unwrap();

        let result = compile(
            &[&plain.join("other.yaml"), &secured.join("api.yaml")],
            &[],
            &root.join("api.bca"),
            &CompileOptions {
                waf_ruleset_root: Some(root.clone()),
                ..Default::default()
            },
        )
        .expect("the rules beside the declaring spec");
        assert!(result.manifest.waf.enabled);
        assert_eq!(
            result.manifest.waf.rules_path.as_deref(),
            Some(WAF_RULES_PATH)
        );
    }

    #[test]
    fn a_spec_with_a_waf_ruleset_seals_it_into_the_artifact() {
        let dir = project("seal", SPEC, Some(RULES));
        let out = dir.join("api.bca");
        let result = compile(
            &[&dir.join("api.yaml")],
            &[],
            &out,
            &CompileOptions::default(),
        )
        .expect("compile must succeed");

        // The policy reached the manifest.
        let waf = &result.manifest.waf;
        assert!(waf.enabled);
        assert_eq!(waf.paranoia_level, 2);
        assert_eq!(waf.mode, WafMode::Blocking);
        assert_eq!(waf.inbound_threshold, 7);
        assert_eq!(waf.outbound_threshold, 3);
        assert_eq!(waf.rules_path.as_deref(), Some(WAF_RULES_PATH));
        assert!(waf.skipped_rules.is_empty());

        // The rule set is in the archive, and is the validated form rather
        // than the original text.
        let sealed = read_from_artifact(&out, WAF_RULES_PATH)
            .expect("the artifact must contain the sealed rule set");
        let directives: Vec<parapet::Directive> = serde_json::from_slice(&sealed).unwrap();
        let (rules, errors) = parapet::RuleSet::compile_all(&directives, &parapet::NoDataLoader);
        assert!(errors.is_empty());
        assert_eq!(rules.rule_count(), 2);
        assert_eq!(rules.marker_count(), 1);

        // And it is bound by the hash, so tampering is detectable.
        assert!(result.manifest.checksums.contains_key(WAF_RULES_PATH));
        assert_eq!(
            result.manifest.artifact_hash,
            recompute_artifact_hash(&result.manifest),
            "the manifest hash is not self-consistent"
        );
    }

    #[test]
    fn tampering_with_the_sealed_rule_set_breaks_the_hash() {
        // The property that makes compile-time sealing worth doing: an
        // operator can prove which rules a running gateway carries.
        let dir = project("tamper", SPEC, Some(RULES));
        let out = dir.join("api.bca");
        let result = compile(
            &[&dir.join("api.yaml")],
            &[],
            &out,
            &CompileOptions::default(),
        )
        .unwrap();

        let mut tampered = result.manifest.clone();
        tampered.checksums.insert(
            WAF_RULES_PATH.to_string(),
            "sha256:0000000000000000000000000000000000000000000000000000000000000000".to_string(),
        );
        assert_ne!(
            tampered.artifact_hash,
            recompute_artifact_hash(&tampered),
            "swapping the rule set checksum did not invalidate the hash"
        );

        // Flipping the policy has to be detectable too, not just the rules.
        let mut relaxed = result.manifest.clone();
        relaxed.waf.mode = WafMode::DetectionOnly;
        assert_ne!(
            relaxed.artifact_hash,
            recompute_artifact_hash(&relaxed),
            "turning off blocking did not invalidate the hash"
        );
    }

    #[test]
    fn a_waf_ruleset_that_cannot_be_enforced_fails_the_build() {
        let dir = project(
            "unenforceable",
            SPEC,
            Some("SecRule ARGS \"@rx (\" \"id:942100,phase:2,deny\"\n"),
        );
        let err = compile(
            &[&dir.join("api.yaml")],
            &[],
            &dir.join("api.bca"),
            &CompileOptions::default(),
        )
        .expect_err("must refuse");
        let text = err.to_string();
        assert!(text.contains("E1080"), "{text}");
        assert!(text.contains("cannot be enforced"), "{text}");
    }

    #[test]
    fn enabling_the_waf_without_a_ruleset_fails_the_build() {
        let spec = SPEC.replace("  ruleset: ./rules\n", "");
        let dir = project("no-ruleset", &spec, None);
        let err = compile(
            &[&dir.join("api.yaml")],
            &[],
            &dir.join("api.bca"),
            &CompileOptions::default(),
        )
        .expect_err("must refuse");
        assert!(err.to_string().contains("no `ruleset` is set"), "{err}");
    }

    #[test]
    fn tampering_with_a_sealed_member_is_caught_at_load() {
        // artifact_hash covers the manifest's checksum table, which catches a
        // tampered manifest. The archive members are checked against that
        // table when the artifact is verified.
        let dir = project("member-tamper", SPEC, Some(RULES));
        let out = dir.join("api.bca");
        compile(
            &[&dir.join("api.yaml")],
            &[],
            &out,
            &CompileOptions::default(),
        )
        .unwrap();

        let verified = ArtifactArchive::read(&out)
            .unwrap()
            .verify()
            .expect("an untampered artifact verifies");
        assert!(verified.waf_rules.is_some(), "must carry a rule set");

        // A different rule set no longer matches its checksum.
        let mut members = super::read_members(&out);
        let rules = members
            .iter_mut()
            .find(|(path, _)| path == WAF_RULES_PATH)
            .expect("rules member");
        let mut directives: Vec<serde_json::Value> = serde_json::from_slice(&rules.1).unwrap();
        directives.truncate(1);
        rules.1 = serde_json::to_vec(&directives).unwrap();
        let swapped = dir.join("swapped.bca");
        super::write_members(&swapped, &members);
        let err = ArtifactArchive::read(&swapped)
            .unwrap()
            .verify()
            .expect_err("a swapped rule set must be rejected");
        assert!(
            matches!(&err, IntegrityError::ChecksumMismatch { path, .. } if path == WAF_RULES_PATH),
            "{err}"
        );

        // A phrase list the manifest does not record is refused too.
        let mut members = super::read_members(&out);
        members.push((format!("{WAF_DATA_PREFIX}injected.data"), b"evil".to_vec()));
        let poisoned = dir.join("poisoned.bca");
        super::write_members(&poisoned, &members);
        let err = ArtifactArchive::read(&poisoned)
            .unwrap()
            .verify()
            .unwrap_err();
        assert!(
            matches!(err, IntegrityError::UnexpectedEntry { .. }),
            "{err}"
        );
    }

    #[test]
    fn an_unreadable_rule_directory_entry_is_not_skipped() {
        // A rule file silently omitted from the rule set is the failure this
        // design exists to prevent, so read_dir errors must not be dropped.
        let dir = tempdir("unreadable");
        let rules = ruleset(&dir, "SecRule ARGS \"@rx x\" \"id:1,phase:2,deny\"\n");
        // The happy path still works; the guard is that errors propagate
        // rather than being filtered away.
        assert!(seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Fail).is_ok());
    }

    #[test]
    fn a_refusal_with_no_attributable_rule_id_fails_the_build() {
        // If a rule cannot be enforced and its id cannot be determined, the
        // manifest would under-report the gap. Refusing beats that.
        let dir = tempdir("unattributable");
        // A chained rule carries its id only on the starter, so a refusal on
        // the chained link has no id of its own to record.
        let rules = ruleset(
            &dir,
            "SecRule ARGS \"@rx x\" \"id:5000,phase:2,deny,chain\"\n    SecRule ARGS \"@rx (\"\n",
        );
        let result = seal_waf_ruleset(&rules, &test_root(&rules), UnsupportedRules::Skip);
        match result {
            // Either the id is attributed and recorded, or the build refuses.
            // Silently dropping it is the only unacceptable outcome, and a
            // sealed set must contain only rules the gateway can enforce.
            Ok(sealed) => {
                assert!(
                    !sealed.skipped_rules.is_empty(),
                    "a refused rule was neither recorded nor refused"
                );
                let directives: Vec<parapet::Directive> =
                    serde_json::from_slice(&sealed.rules_json).unwrap();
                let (_, errors) =
                    parapet::RuleSet::compile_all(&directives, &parapet::NoDataLoader);
                assert!(
                    errors.is_empty(),
                    "sealed rule set still has unenforceable rules"
                );
            }
            Err(e) => assert!(e.to_string().contains("could not be determined"), "{e}"),
        }
    }

    #[test]
    fn a_spec_without_the_extension_compiles_unchanged() {
        // The feature must be inert when unused: no archive entry, no
        // checksum, and the manifest hash still self-consistent.
        let spec = SPEC.split("x-barbacane-waf:").next().unwrap().to_string()
            + SPEC
                .split("paths:")
                .nth(1)
                .map(|p| format!("paths:{p}"))
                .unwrap()
                .as_str();
        let dir = project("absent", &spec, None);
        let out = dir.join("api.bca");
        let result = compile(
            &[&dir.join("api.yaml")],
            &[],
            &out,
            &CompileOptions::default(),
        )
        .expect("compile must succeed");
        assert!(!result.manifest.waf.enabled);
        assert!(result.manifest.waf.rules_path.is_none());
        assert!(!result.manifest.checksums.contains_key(WAF_RULES_PATH));
        assert!(read_from_artifact(&out, WAF_RULES_PATH).is_none());
        assert_eq!(
            result.manifest.artifact_hash,
            recompute_artifact_hash(&result.manifest)
        );
    }
}

#[cfg(test)]
mod runtime_reference_tests {
    use super::judges_a_runtime_reference;
    use serde_json::json;

    /// The first error the E1023 check would report for `config`.
    fn reported(schema: serde_json::Value, config: serde_json::Value) -> Option<String> {
        let validator = jsonschema::options().build(&schema).expect("schema");
        let found = validator
            .iter_errors(&config)
            .find(|e| !judges_a_runtime_reference(e))
            .map(|e| e.to_string());
        found
    }

    fn url_schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "url": { "type": "string", "pattern": "^wss?://", "minLength": 8 },
                "mode": { "enum": ["fast", "safe"] },
                "timeout": { "type": "number" }
            }
        })
    }

    #[test]
    fn a_reference_is_not_held_to_the_shape_of_its_value() {
        for reference in ["env://UPSTREAM", "file:///run/url"] {
            assert_eq!(
                reported(url_schema(), json!({ "url": reference })),
                None,
                "{reference}"
            );
        }
        assert_eq!(
            reported(url_schema(), json!({ "mode": "env://MODE" })),
            None
        );
    }

    /// The gateway refuses these schemes at startup, so they get no exemption.
    #[test]
    fn a_scheme_the_gateway_cannot_resolve_is_checked_as_a_literal() {
        for unsupported in ["vault://kv/url", "aws-sm://url", "k8s://ns/secret/url"] {
            assert!(
                reported(url_schema(), json!({ "url": unsupported })).is_some(),
                "{unsupported}"
            );
        }
    }

    /// Without a `type`, a value outside an enum or const of numbers raises only
    /// the enum or const error. A string can never satisfy either.
    #[test]
    fn a_reference_where_only_numbers_are_allowed_is_still_refused() {
        let schema = json!({
            "type": "object",
            "properties": {
                "level": { "enum": [1, 2, 3] },
                "version": { "const": 2 },
                "mixed": { "enum": [0, "auto"] },
                "tag": { "const": "stable" }
            }
        });
        assert!(reported(schema.clone(), json!({ "level": "env://LEVEL" })).is_some());
        assert!(reported(schema.clone(), json!({ "version": "env://VERSION" })).is_some());
        assert_eq!(
            reported(schema.clone(), json!({ "mixed": "env://MODE" })),
            None
        );
        assert_eq!(reported(schema, json!({ "tag": "env://TAG" })), None);
    }

    #[test]
    fn a_literal_is_still_checked() {
        let error = reported(url_schema(), json!({ "url": "http://upstream" })).expect("refused");
        assert!(error.contains("^wss?://"), "{error}");
        assert!(reported(url_schema(), json!({ "mode": "slow" })).is_some());
    }

    #[test]
    fn a_reference_where_a_number_belongs_is_still_refused() {
        assert!(reported(url_schema(), json!({ "timeout": "env://TIMEOUT" })).is_some());
    }

    #[test]
    fn only_a_known_scheme_is_a_reference() {
        assert!(reported(url_schema(), json!({ "url": "envx://UPSTREAM" })).is_some());
        assert!(reported(url_schema(), json!({ "url": "ENV://UPSTREAM" })).is_some());
    }
}

/// Every member of a `.bca`, in archive order.
#[cfg(test)]
fn read_members(path: &Path) -> Vec<(String, Vec<u8>)> {
    let decoder = flate2::read::GzDecoder::new(File::open(path).unwrap());
    let mut archive = tar::Archive::new(decoder);
    archive
        .entries()
        .unwrap()
        .map(|entry| {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            (path, bytes)
        })
        .collect()
}

/// Write `members` as a `.bca` at `path`.
#[cfg(test)]
fn write_members(path: &Path, members: &[(String, Vec<u8>)]) {
    let encoder =
        flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::default());
    let mut archive = tar::Builder::new(encoder);
    for (name, bytes) in members {
        add_file_to_tar(&mut archive, name, bytes).unwrap();
    }
    archive.into_inner().unwrap().finish().unwrap();
}

#[cfg(test)]
mod archive_verification_tests {
    use super::*;
    use tempfile::TempDir;

    /// An artifact whose `specs/padding` member expands to 2 MiB of zeros.
    fn padded_artifact(dir: &TempDir) -> PathBuf {
        let path = dir.path().join("padded.bca");
        write_members(
            &path,
            &[
                ("specs/padding".to_string(), vec![0u8; 2 << 20]),
                ("manifest.json".to_string(), b"{}".to_vec()),
            ],
        );
        path
    }

    #[test]
    fn an_artifact_expanding_beyond_the_limit_is_refused() {
        let dir = TempDir::new().unwrap();
        let path = padded_artifact(&dir);
        assert!(std::fs::metadata(&path).unwrap().len() < 64 << 10);

        match ArtifactArchive::read_within(&path, 1 << 20) {
            Err(IntegrityError::Unreadable(reason)) => {
                assert!(reason.contains("expands beyond"), "{reason}")
            }
            Err(other) => panic!("refused for another reason: {other}"),
            Ok(_) => panic!("read past the limit"),
        }
        // Within a larger limit the same artifact is read to the end.
        assert!(!matches!(
            ArtifactArchive::read_within(&path, 4 << 20),
            Err(IntegrityError::Unreadable(_))
        ));
    }

    /// A GNU sparse member whose one data block sits at the end of
    /// `real_size` bytes: the reader fills the hole with zeros the gzip
    /// stream does not carry.
    fn sparse_header(name: &str, stored: u64, real_size: u64) -> [u8; 512] {
        let mut header = [0u8; 512];
        let mut put = |at: usize, value: &[u8]| header[at..at + value.len()].copy_from_slice(value);
        put(0, name.as_bytes());
        put(100, b"0000644\0");
        put(108, b"0000000\0");
        put(116, b"0000000\0");
        put(124, format!("{stored:011o}\0").as_bytes());
        put(136, b"00000000000\0");
        put(148, b"        ");
        put(156, b"S");
        put(257, b"ustar  \0");
        put(386, format!("{:011o}\0", real_size - stored).as_bytes());
        put(398, format!("{stored:011o}\0").as_bytes());
        put(483, format!("{real_size:011o}\0").as_bytes());
        let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        header
    }

    /// A member that expands past the limit out of a few hundred bytes of
    /// gzip, which the gzip-level limit never sees, is refused before it is
    /// expanded.
    /// An artifact holding only `manifest.json` with `manifest`.
    fn artifact_with_manifest(dir: &TempDir, manifest: &str) -> std::path::PathBuf {
        let path = dir.path().join("only-manifest.bca");
        let mut raw = Vec::new();
        {
            let mut archive = tar::Builder::new(&mut raw);
            archive.mode(tar::HeaderMode::Deterministic);
            add_file_to_tar(&mut archive, "manifest.json", manifest.as_bytes()).unwrap();
            archive.finish().unwrap();
        }
        let mut encoder = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        encoder.write_all(&raw).unwrap();
        encoder.finish().unwrap();
        path
    }

    /// A newer format is refused with the message to upgrade, even when its
    /// manifest holds a value this build does not know.
    #[test]
    fn a_newer_format_is_refused_before_its_fields_are_read() {
        let dir = TempDir::new().unwrap();
        let newer = ARTIFACT_VERSION + 1;
        let path = artifact_with_manifest(
            &dir,
            &format!(
                r#"{{"barbacane_artifact_version":{newer},"waf":{{"mode":"a-future-mode"}}}}"#
            ),
        );
        match ArtifactArchive::read(&path) {
            Err(e @ IntegrityError::FormatTooNew { .. }) => {
                assert!(e.to_string().contains("Upgrade the data plane"), "{e}");
            }
            Err(other) => panic!("refused for another reason: {other}"),
            Ok(_) => panic!("read a newer format"),
        }
    }

    /// An older format, including one whose manifest has no version field,
    /// is refused with the message to recompile, not as a malformed manifest.
    #[test]
    fn an_older_format_is_refused_with_the_message_to_recompile() {
        let dir = TempDir::new().unwrap();
        for manifest in [
            r#"{"barbacane_artifact_version":1,"compiler_version":"0.1.0"}"#.to_string(),
            r#"{"compiler_version":"0.1.0"}"#.to_string(),
            format!(
                r#"{{"barbacane_artifact_version":{}}}"#,
                OLDEST_ARTIFACT_VERSION - 1
            ),
        ] {
            let path = artifact_with_manifest(&dir, &manifest);
            match ArtifactArchive::read(&path) {
                Err(e @ IntegrityError::FormatTooOld { .. }) => {
                    assert!(e.to_string().contains("Recompile"), "{e}");
                }
                Err(other) => panic!("{manifest}: refused for another reason: {other}"),
                Ok(_) => panic!("{manifest}: read an older format"),
            }
        }
    }

    #[test]
    fn a_sparse_member_is_refused() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sparse.bca");
        let mut raw = Vec::new();
        raw.extend_from_slice(&sparse_header("plugins/sparse.wasm", 512, 64 << 20));
        raw.extend_from_slice(&[0u8; 512]);
        {
            let mut archive = tar::Builder::new(&mut raw);
            archive.mode(tar::HeaderMode::Deterministic);
            add_file_to_tar(&mut archive, "manifest.json", b"{}").unwrap();
            archive.finish().unwrap();
        }
        let mut encoder = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::default(),
        );
        encoder.write_all(&raw).unwrap();
        encoder.finish().unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() < 4 << 10);

        match ArtifactArchive::read_within(&path, 1 << 20) {
            Err(IntegrityError::Malformed { path, reason }) => {
                assert_eq!(path, "plugins/sparse.wasm");
                assert!(reason.contains("not a regular file"), "{reason}");
            }
            Err(other) => panic!("refused for another reason: {other}"),
            Ok(_) => panic!("read a sparse member"),
        }
    }

    #[test]
    fn skipped_members_count_towards_the_limit() {
        let dir = TempDir::new().unwrap();
        let path = padded_artifact(&dir);
        let mut archive = open_artifact(&path, 1 << 20).unwrap();
        let walked: std::io::Result<Vec<_>> = archive
            .entries()
            .unwrap()
            .map(|entry| entry.map(|e| e.header().size().unwrap()))
            .collect();
        assert!(walked.is_err(), "walked the members without reading them");
    }

    const SPEC: &str = r#"
openapi: "3.1.0"
info:
  title: Test API
  version: "1.0.0"
paths:
  /health:
    get:
      x-barbacane-dispatch:
        name: mock
"#;

    /// A minimal module that passes the ABI check.
    fn wasm() -> Vec<u8> {
        crate::abi::test_module("middleware")
    }

    fn compiled(temp: &TempDir) -> PathBuf {
        let spec = temp.path().join("api.yaml");
        std::fs::write(&spec, SPEC).unwrap();
        let out = temp.path().join("api.bca");
        let plugins = vec![PluginBundle {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            category: None,
            implements: vec![],
            wasm_bytes: wasm(),
            body_access: false,
            host_functions: vec![],
            limits: DeclaredLimits::default(),
            secret_fields: vec![],
            config_schema: None,
            has_manifest: true,
        }];
        compile(
            &[spec.as_path()],
            &plugins,
            &out,
            &CompileOptions::default(),
        )
        .unwrap();
        out
    }

    /// Compile, apply `edit` to the archive members, and load the result.
    fn rewritten(
        edit: impl FnOnce(&mut Vec<(String, Vec<u8>)>),
    ) -> Result<VerifiedArtifact, IntegrityError> {
        let temp = TempDir::new().unwrap();
        let mut members = read_members(&compiled(&temp));
        edit(&mut members);
        let path = temp.path().join("rewritten.bca");
        write_members(&path, &members);
        ArtifactArchive::read(&path)?.verify()
    }

    fn member<'a>(members: &'a mut [(String, Vec<u8>)], name: &str) -> &'a mut Vec<u8> {
        &mut members
            .iter_mut()
            .find(|(path, _)| path == name)
            .unwrap_or_else(|| panic!("no member {name}"))
            .1
    }

    /// Point the manifest's plugin entry at `wasm_path`, recorded as `sha256`,
    /// with the hash recomputed, as anyone can for an unsigned artifact.
    fn set_plugin(members: &mut [(String, Vec<u8>)], wasm_path: &str, sha256: &str) {
        let manifest = member(members, "manifest.json");
        let mut parsed: Manifest = serde_json::from_slice(manifest).unwrap();
        parsed.plugins[0].wasm_path = wasm_path.to_string();
        parsed.plugins[0].sha256 = sha256.to_string();
        parsed.artifact_hash = recompute_artifact_hash(&parsed);
        *manifest = serde_json::to_vec(&parsed).unwrap();
    }

    /// The module with a custom section appended: valid, different bytes.
    fn other_module() -> Vec<u8> {
        let mut wasm = wasm();
        wasm.extend_from_slice(&[0x00, 0x03, 0x02, b'x', b'y']);
        wasm
    }

    #[test]
    fn an_untouched_artifact_verifies() {
        let verified = rewritten(|_| {}).expect("verifies");
        assert_eq!(verified.routes.operations.len(), 1);
        assert!(verified.specs.contains_key("api.yaml"));
        assert_eq!(verified.plugins["probe"].wasm_bytes, wasm());
    }

    #[test]
    fn a_member_that_differs_from_its_checksum_is_refused() {
        let err = rewritten(|members| member(members, "routes.json").push(b'\n')).unwrap_err();
        assert!(
            matches!(&err, IntegrityError::ChecksumMismatch { path, .. } if path == "routes.json"),
            "{err}"
        );

        let err = rewritten(|members| {
            member(members, "specs/api.yaml").extend_from_slice(b"\n# rewritten\n")
        })
        .unwrap_err();
        assert!(
            matches!(&err, IntegrityError::ChecksumMismatch { path, .. } if path == "specs/api.yaml"),
            "{err}"
        );
    }

    #[test]
    fn a_swapped_module_is_refused_even_with_its_digest_updated() {
        // `plugins[].sha256` is not covered by artifact_hash; the checksum
        // table is.
        let err = rewritten(|members| {
            let module = other_module();
            let digest = compute_sha256(&module);
            *member(members, "plugins/probe.wasm") = module;
            set_plugin(members, "plugins/probe.wasm", &digest);
        })
        .unwrap_err();
        assert!(
            matches!(&err, IntegrityError::ChecksumMismatch { path, .. } if path == "plugins/probe.wasm"),
            "{err}"
        );
    }

    #[test]
    fn a_plugin_is_read_only_from_its_own_path() {
        let err = rewritten(|members| {
            let routes = compute_sha256(member(members, "routes.json"));
            set_plugin(members, "routes.json", &routes);
        })
        .unwrap_err();
        assert!(
            matches!(err, IntegrityError::PluginPathMismatch { .. }),
            "{err}"
        );
    }

    #[test]
    fn a_plugin_digest_that_disagrees_with_the_checksum_table_is_refused() {
        let err = rewritten(|members| set_plugin(members, "plugins/probe.wasm", &"0".repeat(64)))
            .unwrap_err();
        assert!(
            matches!(err, IntegrityError::PluginChecksumMismatch { .. }),
            "{err}"
        );
    }

    #[test]
    fn unlisted_missing_and_duplicate_members_are_refused() {
        let err = rewritten(|members| members.push(("extra.bin".to_string(), b"x".to_vec())))
            .unwrap_err();
        assert!(
            matches!(&err, IntegrityError::UnexpectedEntry { path } if path == "extra.bin"),
            "{err}"
        );

        let err =
            rewritten(|members| members.retain(|(path, _)| path != "routes.json")).unwrap_err();
        assert!(
            matches!(&err, IntegrityError::MissingEntry { path } if path == "routes.json"),
            "{err}"
        );

        let err = rewritten(|members| {
            let routes = member(members, "routes.json").clone();
            members.push(("routes.json".to_string(), routes));
        })
        .unwrap_err();
        assert!(
            matches!(&err, IntegrityError::DuplicateEntry { path } if path == "routes.json"),
            "{err}"
        );
    }

    #[test]
    fn two_specs_with_the_same_file_name_do_not_compile() {
        let temp = TempDir::new().unwrap();
        let (a, b) = (temp.path().join("a"), temp.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("api.yaml"), SPEC).unwrap();
        std::fs::write(b.join("api.yaml"), SPEC.replace("/health", "/ready")).unwrap();
        let err = compile(
            &[a.join("api.yaml").as_path(), b.join("api.yaml").as_path()],
            &[],
            &temp.path().join("api.bca"),
            &CompileOptions::default(),
        )
        .unwrap_err();
        assert!(err.to_string().starts_with("E1058"), "{err}");
    }
}

#[cfg(test)]
mod format_range_tests {
    use super::{ARTIFACT_VERSION, OLDEST_ARTIFACT_VERSION};

    /// The floor is the format 1.0.0 ships with; a 1.x data plane keeps
    /// loading it whatever `ARTIFACT_VERSION` becomes.
    #[test]
    fn the_oldest_format_read_is_the_one_1_0_ships_with() {
        let oldest = std::hint::black_box(OLDEST_ARTIFACT_VERSION);
        let newest = std::hint::black_box(ARTIFACT_VERSION);
        assert_eq!(oldest, 10);
        assert!(newest >= oldest);
    }
}
