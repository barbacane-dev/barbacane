//! Project manifest (`barbacane.yaml`) parser.
//!
//! The manifest declares which plugins are available to the gateway.
//! This follows the "explicit is better than implicit" principle from ADR-0006.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use aws_lc_rs::digest::{digest, SHA256};

use crate::cache::PluginCache;
use crate::download;
use crate::error::CompileError;
use crate::limits::DeclaredLimits;
use crate::spec_parser::ApiSpec;
use serde::{Deserialize, Serialize};

/// The capability names a plugin may declare in `[capabilities]
/// host_functions`. The data plane's list (`barbacane_wasm`) is the same; a
/// test in the `barbacane` crate holds them equal.
pub const KNOWN_CAPABILITIES: &[&str] = &[
    "log",
    "context_get",
    "context_set",
    "clock_now",
    "get_secret",
    "http_call",
    "http_pool",
    "kafka_publish",
    "nats_publish",
    "ldap",
    "telemetry",
    "generate_uuid",
    "verify_signature",
    "hash",
    "ws_upgrade",
    "cache",
    "rate_limit",
];

/// A plugin's `plugin.toml`. Every table and key is one the format has: an
/// unknown one is refused rather than ignored, so a misplaced or misspelled
/// key (`body_access` under `[plugin]`) cannot silently change nothing.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginToml {
    plugin: PluginMeta,
    #[serde(default)]
    capabilities: PluginTomlCapabilities,
    #[serde(default)]
    limits: toml::Table,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginMeta {
    #[serde(default, rename = "name")]
    _name: Option<String>,
    #[serde(default, rename = "description")]
    _description: Option<String>,
    #[serde(default, rename = "wasm")]
    _wasm: Option<String>,
    version: String,
    #[serde(rename = "type")]
    plugin_type: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    implements: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginTomlCapabilities {
    #[serde(default)]
    body_access: bool,
    #[serde(default)]
    host_functions: Vec<String>,
}

/// Plugin metadata extracted from plugin.toml.
struct PluginMetadata {
    version: String,
    plugin_type: String,
    /// The plugin's family, as its manifest states it. `authentication` is the
    /// one the compiler acts on: such a plugin verifies a credential, so the
    /// operation must name the security scheme that carries it.
    category: Option<String>,
    /// The security scheme types an authentication plugin reads, as tokens:
    /// `apiKey`, `http:<scheme>`, `oauth2`, `openIdConnect`. Empty
    /// when the plugin declares none, which exempts it from the check.
    implements: Vec<String>,
    body_access: bool,
    host_functions: Vec<String>,
    /// The `[limits]` table, or why it is invalid.
    limits: Result<DeclaredLimits, String>,
}

/// Parse plugin metadata from TOML content, or say why it cannot be read.
fn parse_plugin_metadata(content: &str) -> Result<PluginMetadata, String> {
    let parsed: PluginToml = toml::from_str(content).map_err(|e| e.message().to_string())?;
    if let Some(unknown) = parsed
        .capabilities
        .host_functions
        .iter()
        .find(|name| !KNOWN_CAPABILITIES.contains(&name.as_str()))
    {
        return Err(format!(
            "[capabilities] host_functions names '{unknown}', which is not a capability"
        ));
    }
    Ok(PluginMetadata {
        version: parsed.plugin.version,
        plugin_type: parsed.plugin.plugin_type,
        category: parsed.plugin.category,
        implements: parsed.plugin.implements,
        body_access: parsed.capabilities.body_access,
        host_functions: parsed.capabilities.host_functions,
        limits: DeclaredLimits::from_toml(&parsed.limits),
    })
}

/// The `plugin.toml` in the same directory as the WASM file, if there is one.
fn read_plugin_toml(wasm_path: &Path) -> Option<String> {
    let plugin_toml_path = wasm_path.parent()?.join("plugin.toml");
    std::fs::read_to_string(&plugin_toml_path).ok()
}

/// Name of the custom WASM section into which the plugin macros embed the
/// plugin's `plugin.toml`. Keep in sync with `barbacane-plugin-macros`.
const MANIFEST_SECTION: &str = "barbacane_manifest";

/// Name of the custom WASM section into which the plugin macros embed the
/// plugin's `config-schema.json`. Keep in sync with `barbacane-plugin-macros`.
const CONFIG_SCHEMA_SECTION: &str = "barbacane_config_schema";

/// Read a LEB128-encoded unsigned integer, returning the value and the number
/// of bytes consumed. Bounded to `u32` (WASM section sizes and name lengths fit).
fn read_uleb128(bytes: &[u8]) -> Option<(u32, usize)> {
    let mut result: u32 = 0;
    let mut shift = 0;
    for (i, &byte) in bytes.iter().enumerate() {
        // 5 bytes is the maximum for a u32 LEB128; reject anything longer.
        if i >= 5 {
            return None;
        }
        result |= u32::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some((result, i + 1));
        }
        shift += 7;
    }
    None
}

/// Extract the plugin manifest (`plugin.toml`) embedded in the WASM binary's
/// `barbacane_manifest` custom section, if present. Plugins built with the
/// current SDK macros are self-describing this way, so their declared
/// capabilities travel inside the `.wasm` with no sidecar file. Returns `None`
/// for plugins built before this convention (the caller then falls back to a
/// sibling `plugin.toml`).
fn read_embedded_manifest(wasm: &[u8]) -> Option<String> {
    read_custom_section(wasm, MANIFEST_SECTION)
}

/// Extract a named custom section's payload as text.
fn read_custom_section(wasm: &[u8], want: &str) -> Option<String> {
    // Skip the 8-byte module header (magic + version); validated by the caller.
    let mut pos = 8usize;
    while pos < wasm.len() {
        let section_id = wasm[pos];
        pos += 1;
        let (section_len, consumed) = read_uleb128(wasm.get(pos..)?)?;
        pos += consumed;
        let section_end = pos.checked_add(section_len as usize)?;
        let section = wasm.get(pos..section_end)?;
        // Section id 0 is a custom section: name (LEB128 len + bytes) then payload.
        if section_id == 0 {
            let (name_len, n) = read_uleb128(section)?;
            let name_end = n.checked_add(name_len as usize)?;
            let name = section.get(n..name_end)?;
            if name == want.as_bytes() {
                return String::from_utf8(section.get(name_end..)?.to_vec()).ok();
            }
        }
        pos = section_end;
    }
    None
}

/// Read config-schema.json next to the WASM and return the names of fields
/// marked `writeOnly` (secret). Best-effort: an absent or invalid schema yields
/// an empty list (no secret-field warnings for that plugin).
/// Read a plugin's `config-schema.json`, which carries the annotations the
/// compiler reads: `writeOnly` for a secret, and the header-name formats.
fn read_config_schema(wasm_path: &Path) -> Option<serde_json::Value> {
    let dir = wasm_path.parent()?;
    let content = std::fs::read_to_string(dir.join("config-schema.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&content).ok()
}

/// Read the config schema a plugin carries inside its WASM binary.
///
/// For a caller that holds the bytes and not a path, as the control plane does
/// when it loads a plugin from its registry.
pub fn embedded_config_schema(wasm: &[u8]) -> Option<serde_json::Value> {
    read_embedded_config_schema(wasm)
}

/// Read the family a plugin declares in the manifest inside its WASM binary.
pub fn embedded_category(wasm: &[u8]) -> Option<String> {
    read_embedded_manifest(wasm)
        .as_deref()
        .and_then(|manifest| parse_plugin_metadata(manifest).ok())
        .and_then(|m| m.category)
}

/// Read the capabilities a plugin declares in the manifest inside its WASM
/// binary. `Ok(None)` when the binary carries no manifest, so its capabilities
/// are unknown; `E1044` when its `[limits]` are invalid.
pub fn embedded_capabilities(
    name: &str,
    wasm: &[u8],
) -> Result<Option<crate::artifact::PluginCapabilities>, CompileError> {
    let Some(manifest) = read_embedded_manifest(wasm) else {
        return Ok(None);
    };
    let metadata =
        parse_plugin_metadata(&manifest).map_err(|reason| CompileError::InvalidPluginManifest {
            plugin: name.to_string(),
            reason,
        })?;
    Ok(Some(crate::artifact::PluginCapabilities {
        body_access: metadata.body_access,
        host_functions: metadata.host_functions,
        limits: metadata
            .limits
            .map_err(|reason| CompileError::InvalidLimits {
                plugin: name.to_string(),
                reason,
            })?,
    }))
}

/// Read the security scheme types a plugin declares it reads, from the manifest
/// inside its WASM binary.
pub fn embedded_implements(wasm: &[u8]) -> Vec<String> {
    read_embedded_manifest(wasm)
        .as_deref()
        .and_then(|manifest| parse_plugin_metadata(manifest).ok())
        .map(|m| m.implements)
        .unwrap_or_default()
}

/// The plugin's `config-schema.json` as embedded in the WASM binary.
///
/// Preferred over a sibling file, so the annotations saying which headers a
/// plugin reads reach the compiler wherever the `.wasm` travels: a container
/// image holding only the binary, a release download, or a URL.
fn read_embedded_config_schema(wasm: &[u8]) -> Option<serde_json::Value> {
    serde_json::from_str(&read_custom_section(wasm, CONFIG_SCHEMA_SECTION)?).ok()
}

/// Resolve a WASM path from a plugin source, relative to a base path.
fn resolve_wasm_path(path_source: &PathSource, base_path: &Path) -> std::path::PathBuf {
    if Path::new(&path_source.path).is_absolute() {
        Path::new(&path_source.path).to_path_buf()
    } else {
        base_path.join(&path_source.path)
    }
}

/// Resolve a single plugin: read WASM bytes, validate, and extract metadata.
fn resolve_plugin(
    name: &str,
    source: &PluginSource,
    base_path: &Path,
    no_cache: bool,
) -> Result<ResolvedPlugin, CompileError> {
    let (wasm_bytes, plugin_toml_content) = match source {
        PluginSource::Path(path_source) => {
            let wasm_path = resolve_wasm_path(path_source, base_path);
            let bytes = std::fs::read(&wasm_path).map_err(|e| {
                CompileError::PluginResolution(format!(
                    "failed to read plugin '{}' from {}: {}",
                    name,
                    wasm_path.display(),
                    e
                ))
            })?;
            (bytes, None)
        }
        PluginSource::Url(url_source) => resolve_url_plugin(name, url_source, no_cache)?,
    };

    // Validate WASM magic number
    if wasm_bytes.len() < 8
        || wasm_bytes[0..4] != [0x00, 0x61, 0x73, 0x6d]
        || wasm_bytes[4..8] != [0x01, 0x00, 0x00, 0x00]
    {
        return Err(CompileError::PluginResolution(format!(
            "plugin '{}' is not a valid WASM file (invalid magic number)",
            name
        )));
    }

    // Declared capabilities come from the plugin's manifest. Prefer the copy
    // embedded in the WASM (self-describing plugins built with the current SDK
    // macros), so the .wasm carries its capability contract with no sidecar.
    // Fall back to a sibling plugin.toml (local path) or the downloaded
    // plugin.toml (URL) for plugins built before this convention.
    let manifest = read_embedded_manifest(&wasm_bytes).or_else(|| match source {
        PluginSource::Path(path_source) => {
            read_plugin_toml(&resolve_wasm_path(path_source, base_path))
        }
        PluginSource::Url(_) => plugin_toml_content.clone(),
    });
    let metadata = manifest
        .map(|manifest| parse_plugin_metadata(&manifest))
        .transpose()
        .map_err(|reason| CompileError::InvalidPluginManifest {
            plugin: name.to_string(),
            reason,
        })?;

    // No manifest from either source means declared capabilities record as
    // empty. With enforcement on, the data plane then rejects the plugin the
    // moment it imports any host function, so surface this loudly rather than
    // letting it fail opaquely at load time.
    if metadata.is_none() {
        tracing::warn!(
            plugin = name,
            "no embedded manifest or plugin.toml found for plugin; declared \
             capabilities will be empty and the data plane may reject it on load"
        );
    }

    if let Some(plugin_type) = metadata.as_ref().map(|m| m.plugin_type.as_str()) {
        if !matches!(plugin_type, "middleware" | "dispatcher") {
            return Err(CompileError::UnknownPluginType {
                plugin: name.to_string(),
                plugin_type: plugin_type.to_string(),
            });
        }
    }

    let limits = match metadata.as_ref().map(|m| m.limits.clone()) {
        Some(Err(reason)) => {
            return Err(CompileError::InvalidLimits {
                plugin: name.to_string(),
                reason,
            })
        }
        Some(Ok(limits)) => limits,
        None => DeclaredLimits::default(),
    }
    .overridden_by(source.limits());

    // The config schema carries the secret (writeOnly) fields and the
    // annotations naming the request headers the plugin reads. Prefer the copy
    // embedded in the WASM, so it reaches the compiler wherever the binary
    // travels; fall back to a sibling file for plugins built before that.
    let config_schema = read_embedded_config_schema(&wasm_bytes).or_else(|| match source {
        PluginSource::Path(path_source) => {
            read_config_schema(&resolve_wasm_path(path_source, base_path))
        }
        PluginSource::Url(_) => None,
    });
    let secret_fields = config_schema
        .as_ref()
        .map(|schema| {
            crate::artifact::collect_writeonly_fields(schema)
                .into_iter()
                .collect()
        })
        .unwrap_or_default();

    Ok(ResolvedPlugin {
        name: name.to_string(),
        source: source.description(),
        wasm_bytes,
        version: metadata.as_ref().map(|m| m.version.clone()),
        plugin_type: metadata.as_ref().map(|m| m.plugin_type.clone()),
        category: metadata.as_ref().and_then(|m| m.category.clone()),
        implements: metadata
            .as_ref()
            .map(|m| m.implements.clone())
            .unwrap_or_default(),
        body_access: metadata.as_ref().is_some_and(|m| m.body_access),
        host_functions: metadata
            .as_ref()
            .map(|m| m.host_functions.clone())
            .unwrap_or_default(),
        limits,
        secret_fields,
        config_schema,
        has_manifest: metadata.is_some(),
    })
}

/// Resolve a plugin from a remote URL, using the cache when possible.
fn resolve_url_plugin(
    name: &str,
    url_source: &UrlSource,
    no_cache: bool,
) -> Result<(Vec<u8>, Option<String>), CompileError> {
    let cache = if no_cache {
        None
    } else {
        Some(PluginCache::new()?)
    };
    resolve_url_plugin_with(name, url_source, cache.as_ref(), download::download_plugin)
}

/// [`resolve_url_plugin`] with the cache, if any, and the download given.
fn resolve_url_plugin_with(
    name: &str,
    url_source: &UrlSource,
    cache: Option<&PluginCache>,
    download: impl Fn(&str) -> Result<download::DownloadResult, CompileError>,
) -> Result<(Vec<u8>, Option<String>), CompileError> {
    let url = &url_source.url;

    if !url.starts_with("https://") {
        return Err(CompileError::PluginResolution(format!(
            "plugin '{name}' URL must use HTTPS: {url}"
        )));
    }

    // Only a pinned plugin is read from, or written to, the cache: anyone who
    // can write the cache would otherwise choose an unpinned one.
    let pinned = url_source.sha256.as_deref();
    if let (Some(cache), Some(wasm_sha256)) = (cache, pinned) {
        if let Some(cached) = cache.get(url, wasm_sha256, url_source.plugin_toml_sha256.as_deref())
        {
            tracing::info!(name, url, "using cached plugin");
            return Ok((cached.wasm_bytes, cached.plugin_toml));
        }
    }

    let downloaded = download(url)?;

    let wasm_digest = hex::encode(digest(&SHA256, &downloaded.wasm_bytes));
    if let Some(expected) = pinned {
        if wasm_digest != expected {
            return Err(CompileError::PluginResolution(format!(
                "plugin '{name}' checksum mismatch: expected {expected}, got {wasm_digest}"
            )));
        }
    }
    let toml_digest = downloaded
        .plugin_toml
        .as_deref()
        .map(|toml| hex::encode(digest(&SHA256, toml.as_bytes())));
    if let Some(expected) = &url_source.plugin_toml_sha256 {
        match &toml_digest {
            Some(actual) if actual == expected => {}
            Some(actual) => {
                return Err(CompileError::PluginResolution(format!(
                    "plugin '{name}' plugin.toml checksum mismatch: expected {expected}, got \
                     {actual}"
                )))
            }
            None => {
                return Err(CompileError::PluginResolution(format!(
                    "plugin '{name}' pins plugin_toml_sha256, but no plugin.toml was found \
                     beside {url}"
                )))
            }
        }
    }
    if pinned.is_none() || (toml_digest.is_some() && url_source.plugin_toml_sha256.is_none()) {
        tracing::warn!(
            name,
            url,
            sha256 = %wasm_digest,
            plugin_toml_sha256 = toml_digest.as_deref().unwrap_or("none"),
            "remote plugin not fully pinned: it is downloaded on every compile; pin it \
             with these digests to check it and cache it"
        );
    }

    if let (Some(cache), Some(_)) = (cache, pinned) {
        cache.put(
            url,
            &downloaded.wasm_bytes,
            downloaded.plugin_toml.as_deref(),
        )?;
        tracing::info!(name, url, "cached remote plugin");
    }

    Ok((downloaded.wasm_bytes, downloaded.plugin_toml))
}

/// A project manifest (`barbacane.yaml`).
///
/// Declares the plugins available for use in OpenAPI specs.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProjectManifest {
    /// Plugin declarations: name -> source.
    pub plugins: HashMap<String, PluginSource>,

    /// Path to a folder containing spec files (relative to manifest or absolute).
    /// All `*.yaml` and `*.json` files in this folder are discovered as specs.
    /// Used by `barbacane dev` and as a fallback for `barbacane compile`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub specs: Option<String>,
}

/// Source location for a plugin.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum PluginSource {
    /// Local file path.
    Path(PathSource),
    /// Remote URL.
    Url(UrlSource),
}

/// Plugin sourced from a local file.
#[derive(Debug, Clone, Serialize)]
pub struct PathSource {
    /// Path to the .wasm file (relative to manifest or absolute).
    pub path: String,
    /// Limits that replace the plugin's own, key by key.
    #[serde(skip_serializing_if = "DeclaredLimits::is_empty")]
    pub limits: DeclaredLimits,
}

/// Plugin sourced from a remote URL.
#[derive(Debug, Clone, Serialize)]
pub struct UrlSource {
    /// HTTPS URL to the .wasm file.
    pub url: String,
    /// SHA-256 of the .wasm file. Only a pinned plugin is read from the cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// SHA-256 of the plugin's `plugin.toml` sidecar. Only a pinned sidecar
    /// is read from the cache.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_toml_sha256: Option<String>,
    /// Limits that replace the plugin's own, key by key.
    #[serde(skip_serializing_if = "DeclaredLimits::is_empty")]
    pub limits: DeclaredLimits,
}

impl PluginSource {
    /// The limits `barbacane.yaml` sets for this plugin.
    pub fn limits(&self) -> &DeclaredLimits {
        match self {
            PluginSource::Path(p) => &p.limits,
            PluginSource::Url(u) => &u.limits,
        }
    }

    /// Get a description of the source for error messages.
    pub fn description(&self) -> String {
        match self {
            PluginSource::Path(p) => format!("path: {}", p.path),
            PluginSource::Url(u) => format!("url: {}", u.url),
        }
    }
}

/// A resolved plugin ready for bundling.
#[derive(Debug, Clone)]
pub struct ResolvedPlugin {
    /// Plugin name.
    pub name: String,
    /// Source description.
    pub source: String,
    /// WASM binary content.
    pub wasm_bytes: Vec<u8>,
    /// Plugin version (from plugin.toml if available).
    pub version: Option<String>,
    /// Plugin type: "middleware" or "dispatcher" (from plugin.toml if available).
    pub plugin_type: Option<String>,
    /// The plugin's family from plugin.toml, such as `authentication`.
    pub category: Option<String>,
    /// The security scheme types an authentication plugin reads, as tokens:
    /// `apiKey`, `http:<scheme>`, `oauth2`, `openIdConnect`. Empty
    /// when the plugin declares none, which exempts it from the check.
    pub implements: Vec<String>,
    /// Whether this plugin needs the request body in `on_request`.
    pub body_access: bool,
    /// Declared capability host-function names from plugin.toml.
    pub host_functions: Vec<String>,
    /// Resource limits from plugin.toml's `[limits]`.
    pub limits: DeclaredLimits,
    /// Config fields marked `writeOnly` (secret) in config-schema.json, if present.
    pub secret_fields: Vec<String>,
    /// The plugin's `config-schema.json`, kept so the compiler can read the
    /// annotations on it. Absent for a URL-sourced plugin, whose schema is not
    /// fetched, and for one that ships none.
    pub config_schema: Option<serde_json::Value>,
    /// Whether the plugin's manifest was read, embedded or as `plugin.toml`.
    pub has_manifest: bool,
}

/// Why a plugin entry in `barbacane.yaml` was refused.
enum EntryError {
    /// The entry's shape: an unknown key, a missing or doubled source.
    Format(String),
    /// Its `limits` (E1044).
    Limits(String),
}

/// Read one plugin entry: `path`, or `url` with optional `sha256` and
/// `plugin_toml_sha256`, and optional `limits`.
fn parse_plugin_entry(entry: serde_json::Value) -> Result<PluginSource, EntryError> {
    let format = |reason: &str| EntryError::Format(reason.to_string());
    let serde_json::Value::Object(entry) = entry else {
        return Err(format("an entry is a mapping with `path` or `url`"));
    };
    let mut path = None;
    let mut url = None;
    let mut sha256 = None;
    let mut plugin_toml_sha256 = None;
    let mut limits = DeclaredLimits::default();
    for (key, value) in entry {
        match (key.as_str(), value) {
            ("path", serde_json::Value::String(v)) => path = Some(v),
            ("url", serde_json::Value::String(v)) => url = Some(v),
            ("sha256", serde_json::Value::String(v)) => sha256 = Some(v),
            ("plugin_toml_sha256", serde_json::Value::String(v)) => plugin_toml_sha256 = Some(v),
            ("limits", serde_json::Value::Object(object)) => {
                limits = DeclaredLimits::from_json(&object).map_err(EntryError::Limits)?;
            }
            ("limits", _) => {
                return Err(EntryError::Limits(
                    "limits are a mapping of memory_mib, fuel and timeout_ms".into(),
                ))
            }
            ("path" | "url" | "sha256" | "plugin_toml_sha256", _) => {
                return Err(EntryError::Format(format!("`{key}` must be a string")))
            }
            (other, _) => {
                return Err(EntryError::Format(format!(
                    "unknown key `{other}`; a plugin entry takes `path` or `url`, `sha256` \
                     and `plugin_toml_sha256` with `url`, and `limits`"
                )))
            }
        }
    }
    match (path, url) {
        (Some(path), None) if sha256.is_none() && plugin_toml_sha256.is_none() => {
            Ok(PluginSource::Path(PathSource { path, limits }))
        }
        (Some(_), None) => Err(format("`sha256` and `plugin_toml_sha256` go with `url`")),
        (None, Some(url)) => Ok(PluginSource::Url(UrlSource {
            url,
            sha256,
            plugin_toml_sha256,
            limits,
        })),
        (Some(_), Some(_)) => Err(format("an entry has `path` or `url`, not both")),
        (None, None) => Err(format("an entry needs `path` or `url`")),
    }
}

impl ProjectManifest {
    /// Load a manifest from a YAML file.
    pub fn load(path: &Path) -> Result<Self, CompileError> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            CompileError::ManifestError(format!("failed to read {}: {}", path.display(), e))
        })?;

        Self::parse(&content, path)
    }

    /// Parse a manifest from YAML content. A key the format does not have,
    /// at the top level or in a plugin entry, is an error.
    pub fn parse(content: &str, path: &Path) -> Result<Self, CompileError> {
        let invalid = |reason: String| {
            CompileError::ManifestError(format!("failed to parse {}: {reason}", path.display()))
        };
        let root = match crate::yaml::from_str::<serde_json::Value>(content).map_err(invalid)? {
            serde_json::Value::Null => serde_json::Map::new(),
            serde_json::Value::Object(root) => root,
            _ => return Err(invalid("the manifest must be a mapping".into())),
        };
        let mut manifest = Self::default();
        for (key, value) in root {
            match (key.as_str(), value) {
                ("specs", serde_json::Value::Null) => {}
                ("specs", serde_json::Value::String(specs)) => manifest.specs = Some(specs),
                ("specs", _) => return Err(invalid("`specs` must be a folder path".into())),
                ("plugins", serde_json::Value::Null) => {}
                ("plugins", serde_json::Value::Object(plugins)) => {
                    for (name, entry) in plugins {
                        let source = parse_plugin_entry(entry).map_err(|e| match e {
                            EntryError::Format(reason) => {
                                invalid(format!("plugin `{name}`: {reason}"))
                            }
                            EntryError::Limits(reason) => CompileError::InvalidLimitsOverride {
                                plugin: name.clone(),
                                reason,
                            },
                        })?;
                        manifest.plugins.insert(name, source);
                    }
                }
                ("plugins", _) => {
                    return Err(invalid("`plugins` must map plugin names to entries".into()))
                }
                (other, _) => {
                    return Err(invalid(format!(
                        "unknown key `{other}`; barbacane.yaml takes `specs` and `plugins`"
                    )))
                }
            }
        }
        Ok(manifest)
    }

    /// Discover spec files from the `specs` folder.
    ///
    /// Resolves the `specs` path relative to `base_path`, then globs for all
    /// `*.yaml` and `*.json` files in it. Returns sorted paths.
    /// Returns `Ok(vec![])` if no `specs` folder is configured.
    pub fn discover_spec_files(
        &self,
        base_path: &Path,
    ) -> Result<Vec<std::path::PathBuf>, CompileError> {
        let specs_dir_str = match &self.specs {
            Some(s) => s,
            None => return Ok(vec![]),
        };

        let specs_dir = if Path::new(specs_dir_str).is_absolute() {
            std::path::PathBuf::from(specs_dir_str)
        } else {
            base_path.join(specs_dir_str)
        };

        if !specs_dir.is_dir() {
            return Err(CompileError::ManifestError(format!(
                "specs folder not found: {}",
                specs_dir.display()
            )));
        }

        let folder = specs_dir.canonicalize().map_err(|e| {
            CompileError::ManifestError(format!(
                "failed to read specs folder {}: {}",
                specs_dir.display(),
                e
            ))
        })?;

        let mut spec_files = Vec::new();
        let entries = std::fs::read_dir(&specs_dir).map_err(|e| {
            CompileError::ManifestError(format!(
                "failed to read specs folder {}: {}",
                specs_dir.display(),
                e
            ))
        })?;

        for entry in entries {
            let entry = entry.map_err(|e| {
                CompileError::ManifestError(format!("failed to read directory entry: {}", e))
            })?;
            let path = entry.path();
            let is_spec = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext == "yaml" || ext == "yml" || ext == "json");
            if is_spec && path.is_file() {
                // A link is read only when it resolves inside the folder.
                let inside = path
                    .canonicalize()
                    .is_ok_and(|target| target.starts_with(&folder));
                if !inside {
                    return Err(CompileError::ManifestError(format!(
                        "spec file {} resolves outside the specs folder; name a file outside it with --spec",
                        path.display()
                    )));
                }
                spec_files.push(path);
            }
        }

        spec_files.sort();

        if spec_files.is_empty() {
            return Err(CompileError::ManifestError(format!(
                "no spec files (*.yaml, *.yml, *.json) found in {}",
                specs_dir.display()
            )));
        }

        Ok(spec_files)
    }

    /// Check if a plugin is declared in the manifest.
    pub fn has_plugin(&self, name: &str) -> bool {
        self.plugins.contains_key(name)
    }

    /// Get all declared plugin names.
    pub fn plugin_names(&self) -> Vec<&str> {
        self.plugins.keys().map(|s| s.as_str()).collect()
    }

    /// Get resolved paths for all local (`path:`) plugin WASM files.
    ///
    /// Useful for file watching in dev mode — only local plugins can change.
    pub fn local_plugin_paths(&self, base_path: &Path) -> Vec<std::path::PathBuf> {
        self.plugins
            .values()
            .filter_map(|source| match source {
                PluginSource::Path(p) => Some(resolve_wasm_path(p, base_path)),
                PluginSource::Url(_) => None,
            })
            .collect()
    }

    /// Resolve all plugins: load WASM bytes from their sources.
    ///
    /// The `base_path` is used to resolve relative paths in `path:` sources.
    /// If `no_cache` is true, remote plugins are always re-downloaded.
    pub fn resolve_plugins(
        &self,
        base_path: &Path,
        no_cache: bool,
    ) -> Result<Vec<ResolvedPlugin>, CompileError> {
        self.plugins
            .iter()
            .map(|(name, source)| resolve_plugin(name, source, base_path, no_cache))
            .collect()
    }

    /// Validate that all plugins used in specs are declared in the manifest.
    ///
    /// Returns `Ok(())` if all plugins are declared, or an error listing undeclared plugins.
    pub fn validate_specs(&self, specs: &[ApiSpec]) -> Result<(), CompileError> {
        let used = extract_plugin_names(specs);
        let undeclared: Vec<_> = used
            .iter()
            .filter(|name| !self.plugins.contains_key(*name))
            .cloned()
            .collect();

        if undeclared.is_empty() {
            Ok(())
        } else {
            // Return error for the first undeclared plugin (cleaner error messages)
            Err(CompileError::UndeclaredPlugin(undeclared[0].clone()))
        }
    }

    /// Resolve only the plugins that are actually used in the specs.
    ///
    /// This is more efficient than `resolve_plugins` when not all declared plugins are used.
    /// If `no_cache` is true, remote plugins are always re-downloaded.
    pub fn resolve_used_plugins(
        &self,
        specs: &[ApiSpec],
        base_path: &Path,
        no_cache: bool,
    ) -> Result<Vec<ResolvedPlugin>, CompileError> {
        self.validate_specs(specs)?;

        let used = extract_plugin_names(specs);
        let mut resolved = Vec::new();

        for name in used {
            let source = match self.plugins.get(&name) {
                Some(s) => s,
                None => continue, // Already validated, shouldn't happen
            };
            resolved.push(resolve_plugin(&name, source, base_path, no_cache)?);
        }

        Ok(resolved)
    }
}

/// Extract all unique plugin names used in a set of specs.
///
/// Collects plugins from:
/// - `x-barbacane-dispatch.name` on each operation
/// - `x-barbacane-middlewares[].name` at both global and operation level
pub fn extract_plugin_names(specs: &[ApiSpec]) -> HashSet<String> {
    let mut plugins = HashSet::new();

    for spec in specs {
        // Global middlewares
        for mw in spec.global_middlewares.iter().filter(|m| m.enabled) {
            plugins.insert(normalize_plugin_name(&mw.name));
        }

        // Per-operation plugins
        for op in &spec.operations {
            // Dispatcher
            if let Some(dispatch) = &op.dispatch {
                plugins.insert(normalize_plugin_name(&dispatch.name));
            }

            // Operation-level middlewares
            if let Some(middlewares) = &op.middlewares {
                // An entry with `enabled: false` runs no plugin.
                for mw in middlewares.iter().filter(|m| m.enabled) {
                    plugins.insert(normalize_plugin_name(&mw.name));
                }
            }
        }
    }

    plugins
}

/// Normalize a plugin name by stripping version suffix.
///
/// Handles formats like "rate-limit@1.0.0" -> "rate-limit".
pub(crate) fn normalize_plugin_name(name: &str) -> String {
    match name.split_once('@') {
        Some((base, _version)) => base.to_string(),
        None => name.to_string(),
    }
}

#[cfg(test)]
mod tests {
    /// A `plugin.toml` with a table, a key or a capability the format does not
    /// have, or that is not TOML, cannot be read; the keys it has are read.
    #[test]
    fn a_plugin_toml_is_read_strictly() {
        let base = "[plugin]\nname = \"p\"\nversion = \"1.0.0\"\ntype = \"middleware\"\ndescription = \"d\"\nwasm = \"p.wasm\"\n";
        let meta = parse_plugin_metadata(&format!(
            "{base}[capabilities]\nbody_access = true\nhost_functions = [\"log\", \"http_call\"]\n"
        ))
        .expect("a valid manifest");
        assert!(meta.body_access);
        assert_eq!(meta.host_functions, ["log", "http_call"]);

        for (manifest, expected) in [
            (format!("{base}body_access = true\n"), "body_access"),
            (format!("{base}[capabilities]\nlog = true\n"), "log"),
            (format!("{base}[metadata]\nowner = \"x\"\n"), "metadata"),
            (
                format!("{base}[capabilities]\nhost_functions = [\"http_calls\"]\n"),
                "'http_calls', which is not a capability",
            ),
            ("[plugin\nversion = 1".to_string(), ""),
        ] {
            let reason = parse_plugin_metadata(&manifest)
                .err()
                .unwrap_or_else(|| panic!("read: {manifest}"));
            assert!(reason.contains(expected), "{manifest}: {reason}");
        }
    }

    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn parse_empty_manifest() {
        let content = "plugins: {}";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        assert!(manifest.plugins.is_empty());
    }

    /// Build a minimal WASM module (valid header) carrying a single custom
    /// section with the given name and payload.
    fn wasm_with_custom_section(name: &str, payload: &[u8]) -> Vec<u8> {
        fn uleb128(mut v: u32, out: &mut Vec<u8>) {
            loop {
                let mut byte = (v & 0x7f) as u8;
                v >>= 7;
                if v != 0 {
                    byte |= 0x80;
                }
                out.push(byte);
                if v == 0 {
                    break;
                }
            }
        }
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
        let mut content = Vec::new();
        uleb128(name.len() as u32, &mut content);
        content.extend_from_slice(name.as_bytes());
        content.extend_from_slice(payload);
        wasm.push(0x00); // custom section id
        uleb128(content.len() as u32, &mut wasm);
        wasm.extend_from_slice(&content);
        wasm
    }

    #[test]
    fn uleb128_roundtrip() {
        assert_eq!(read_uleb128(&[0x00]), Some((0, 1)));
        assert_eq!(read_uleb128(&[0x7f]), Some((127, 1)));
        assert_eq!(read_uleb128(&[0x80, 0x01]), Some((128, 2)));
        assert_eq!(read_uleb128(&[0xe5, 0x8e, 0x26]), Some((624485, 3)));
        // Overlong (> 5 bytes) is rejected.
        assert_eq!(read_uleb128(&[0x80, 0x80, 0x80, 0x80, 0x80, 0x01]), None);
    }

    #[test]
    fn embedded_manifest_extracted() {
        let toml = b"[plugin]\nversion = \"1.0.0\"\ntype = \"middleware\"\n";
        let wasm = wasm_with_custom_section(MANIFEST_SECTION, toml);
        assert_eq!(
            read_embedded_manifest(&wasm).as_deref(),
            Some("[plugin]\nversion = \"1.0.0\"\ntype = \"middleware\"\n")
        );
    }

    #[test]
    fn embedded_manifest_absent_when_other_sections() {
        let wasm = wasm_with_custom_section("producers", b"rustc");
        assert_eq!(read_embedded_manifest(&wasm), None);
        // Header-only module has no sections.
        assert_eq!(
            read_embedded_manifest(&[0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]),
            None
        );
    }

    #[test]
    fn embedded_manifest_capabilities_parse() {
        let toml = concat!(
            "[plugin]\nname=\"cors\"\nversion=\"0.1.0\"\ntype=\"middleware\"\n",
            "[capabilities]\nhost_functions=[\"log\",\"context_get\",\"context_set\"]\n"
        );
        let wasm = wasm_with_custom_section(MANIFEST_SECTION, toml.as_bytes());
        let embedded = read_embedded_manifest(&wasm).expect("section present");
        let meta = parse_plugin_metadata(&embedded).expect("valid toml");
        assert_eq!(
            meta.host_functions,
            vec!["log", "context_get", "context_set"]
        );
    }

    fn parse_error(content: &str) -> String {
        ProjectManifest::parse(content, Path::new("barbacane.yaml"))
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn an_unknown_key_is_refused_and_named() {
        let error = parse_error("spec: ./specs/\n");
        assert!(error.contains("unknown key `spec`"), "{error}");
        let error =
            parse_error("plugins:\n  mock:\n    path: ./mock.wasm\n    limit:\n      fuel: 1\n");
        assert!(
            error.contains("plugin `mock`") && error.contains("unknown key `limit`"),
            "{error}"
        );
    }

    #[test]
    fn a_plugin_entry_has_one_source() {
        for (entry, expected) in [
            (
                "    path: ./a.wasm\n    url: https://x/a.wasm\n",
                "not both",
            ),
            ("    sha256: abc\n", "needs `path` or `url`"),
            (
                "    path: ./a.wasm\n    sha256: abc\n",
                "`sha256` and `plugin_toml_sha256` go with `url`",
            ),
            ("    path: 3\n", "`path` must be a string"),
        ] {
            let error = parse_error(&format!("plugins:\n  p:\n{entry}"));
            assert!(error.contains(expected), "{entry}: {error}");
        }
        let error = parse_error("plugins:\n  p: ./a.wasm\n");
        assert!(error.contains("an entry is a mapping"), "{error}");
    }

    #[test]
    fn limits_in_barbacane_yaml_are_read_and_checked() {
        let manifest = ProjectManifest::parse(
            "plugins:\n  p:\n    url: https://x/p.wasm\n    limits:\n      memory_mib: 64\n",
            Path::new("barbacane.yaml"),
        )
        .unwrap();
        assert_eq!(manifest.plugins["p"].limits().memory_mib, Some(64));

        for (limits, expected) in [
            ("      memory_mib: 4096\n", "ceiling"),
            ("      memory: 4\n", "unknown key `memory`"),
            ("      fuel: 0\n", "at least 1"),
        ] {
            let error = parse_error(&format!(
                "plugins:\n  p:\n    path: ./p.wasm\n    limits:\n{limits}"
            ));
            assert!(
                error.starts_with("E1044: barbacane.yaml sets invalid limits for plugin 'p'")
                    && error.contains(expected),
                "{limits}: {error}"
            );
        }
        let error = parse_error("plugins:\n  p:\n    path: ./p.wasm\n    limits: 4\n");
        assert!(error.starts_with("E1044"), "{error}");
    }

    #[test]
    fn limits_in_barbacane_yaml_replace_the_plugins_key_by_key() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("p.wasm"),
            [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00],
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            "[plugin]\nname=\"p\"\nversion=\"1.0.0\"\ntype=\"middleware\"\n\
             [limits]\nmemory_mib = 4\nfuel = 5000\n",
        )
        .unwrap();
        let content = "plugins:\n  p:\n    path: ./plugins/p.wasm\n    limits:\n      memory_mib: 64\n      timeout_ms: 250\n";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let resolved = manifest.resolve_plugins(temp.path(), false).unwrap();
        assert_eq!(
            resolved[0].limits,
            DeclaredLimits {
                memory_mib: Some(64),
                fuel: Some(5000),
                timeout_ms: Some(250),
            }
        );
    }

    #[test]
    fn parse_manifest_with_path_sources() {
        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
  http-upstream:
    path: /absolute/path/to/http-upstream.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        assert_eq!(manifest.plugins.len(), 2);
        assert!(manifest.has_plugin("mock"));
        assert!(manifest.has_plugin("http-upstream"));
        assert!(!manifest.has_plugin("unknown"));
    }

    #[test]
    fn parse_manifest_with_url_sources() {
        let content = r#"
plugins:
  jwt-auth:
    url: https://plugins.barbacane.io/jwt-auth/1.0.0/jwt-auth.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        assert!(manifest.has_plugin("jwt-auth"));
        if let PluginSource::Url(u) = &manifest.plugins["jwt-auth"] {
            assert!(u.url.starts_with("https://"));
            assert!(u.sha256.is_none());
        } else {
            panic!("Expected URL source");
        }
    }

    const PLUGIN_URL: &str = "https://plugins.example/p.wasm";

    fn sha(bytes: &[u8]) -> String {
        hex::encode(digest(&SHA256, bytes))
    }

    fn url_source(sha256: Option<String>, plugin_toml_sha256: Option<String>) -> UrlSource {
        UrlSource {
            url: PLUGIN_URL.to_string(),
            sha256,
            plugin_toml_sha256,
            limits: DeclaredLimits::default(),
        }
    }

    /// A download that serves `wasm` and `toml`.
    fn serves(
        wasm: &'static [u8],
        toml: Option<&'static str>,
    ) -> impl Fn(&str) -> Result<download::DownloadResult, CompileError> {
        move |_| {
            Ok(download::DownloadResult {
                wasm_bytes: wasm.to_vec(),
                plugin_toml: toml.map(str::to_string),
            })
        }
    }

    fn cache_in(temp: &TempDir) -> PluginCache {
        PluginCache::with_dir(temp.path().join("cache")).expect("cache")
    }

    #[test]
    fn an_unpinned_plugin_is_never_taken_from_the_cache() {
        let temp = TempDir::new().expect("tempdir");
        let cache = cache_in(&temp);
        cache
            .put(
                PLUGIN_URL,
                b"poisoned",
                Some("[plugin]\nbody_access = true\n"),
            )
            .expect("put");

        let (wasm, toml) = resolve_url_plugin_with(
            "p",
            &url_source(None, None),
            Some(&cache),
            serves(b"genuine", Some("genuine")),
        )
        .expect("resolved");

        assert_eq!(wasm, b"genuine");
        assert_eq!(toml.as_deref(), Some("genuine"));
    }

    #[test]
    fn a_cached_plugin_toml_is_not_taken_unless_pinned() {
        let temp = TempDir::new().expect("tempdir");
        let cache = cache_in(&temp);
        cache
            .put(
                PLUGIN_URL,
                b"genuine",
                Some("[plugin]\nbody_access = true\n"),
            )
            .expect("put");

        let (_, toml) = resolve_url_plugin_with(
            "p",
            &url_source(Some(sha(b"genuine")), None),
            Some(&cache),
            serves(b"genuine", Some("genuine")),
        )
        .expect("resolved");

        assert_eq!(toml.as_deref(), Some("genuine"));
    }

    #[test]
    fn a_plugin_toml_that_is_not_the_pinned_one_fails_the_compile() {
        let error = resolve_url_plugin_with(
            "p",
            &url_source(Some(sha(b"genuine")), Some(sha(b"expected"))),
            None,
            serves(b"genuine", Some("other")),
        )
        .expect_err("a mismatched plugin.toml");

        assert!(
            error.to_string().contains("plugin.toml checksum mismatch"),
            "{error}"
        );
    }

    #[test]
    fn a_fully_pinned_plugin_is_taken_from_the_cache() {
        let temp = TempDir::new().expect("tempdir");
        let cache = cache_in(&temp);
        cache
            .put(PLUGIN_URL, b"genuine", Some("toml"))
            .expect("put");

        let (wasm, toml) = resolve_url_plugin_with(
            "p",
            &url_source(Some(sha(b"genuine")), Some(sha(b"toml"))),
            Some(&cache),
            |_| Err(CompileError::PluginResolution("offline".to_string())),
        )
        .expect("served from the cache");

        assert_eq!(wasm, b"genuine");
        assert_eq!(toml.as_deref(), Some("toml"));
    }

    #[test]
    fn plugin_toml_sha256_goes_with_url() {
        let parse = |entry: serde_json::Value| parse_plugin_entry(entry);
        let pinned = parse(serde_json::json!({"url": PLUGIN_URL, "plugin_toml_sha256": "ab"}));
        assert!(
            matches!(pinned, Ok(PluginSource::Url(ref u)) if u.plugin_toml_sha256.as_deref() == Some("ab"))
        );
        assert!(
            parse(serde_json::json!({"path": "./p.wasm", "plugin_toml_sha256": "ab"})).is_err()
        );
    }

    #[test]
    fn parse_manifest_with_url_and_sha256() {
        let content = r#"
plugins:
  jwt-auth:
    url: https://plugins.barbacane.io/jwt-auth/1.0.0/jwt-auth.wasm
    sha256: abc123def456
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        if let PluginSource::Url(u) = &manifest.plugins["jwt-auth"] {
            assert_eq!(u.sha256.as_deref(), Some("abc123def456"));
        } else {
            panic!("Expected URL source");
        }
    }

    #[test]
    fn reject_http_url_in_resolve() {
        let source = PluginSource::Url(UrlSource {
            plugin_toml_sha256: None,
            url: "http://example.com/plugin.wasm".to_string(),
            sha256: None,
            limits: DeclaredLimits::default(),
        });
        let result = resolve_plugin("test", &source, Path::new("."), false);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("HTTPS"));
    }

    #[test]
    fn resolve_plugins_from_path() {
        let temp = TempDir::new().unwrap();

        // Create a valid WASM file (minimal)
        let wasm_content = vec![
            0x00, 0x61, 0x73, 0x6d, // magic
            0x01, 0x00, 0x00, 0x00, // version
        ];
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let wasm_path = plugin_dir.join("mock.wasm");
        let mut file = std::fs::File::create(&wasm_path).unwrap();
        file.write_all(&wasm_content).unwrap();

        // Create manifest
        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let resolved = manifest.resolve_plugins(temp.path(), false).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].name, "mock");
        assert_eq!(resolved[0].wasm_bytes, wasm_content);
    }

    #[test]
    fn resolve_reads_capabilities_from_embedded_manifest_without_sidecar() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();

        // A self-describing wasm: manifest embedded in the custom section, and
        // deliberately NO sidecar plugin.toml on disk.
        let toml = concat!(
            "[plugin]\nname=\"cors\"\nversion=\"0.1.0\"\ntype=\"middleware\"\n",
            "[capabilities]\nhost_functions=[\"log\",\"context_get\",\"context_set\"]\n"
        );
        let wasm = wasm_with_custom_section(MANIFEST_SECTION, toml.as_bytes());
        std::fs::write(plugin_dir.join("cors.wasm"), &wasm).unwrap();
        assert!(!plugin_dir.join("plugin.toml").exists());

        let content = "plugins:\n  cors:\n    path: ./plugins/cors.wasm\n";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let resolved = manifest.resolve_plugins(temp.path(), false).unwrap();

        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].plugin_type.as_deref(), Some("middleware"));
        assert_eq!(
            resolved[0].host_functions,
            vec!["log", "context_get", "context_set"]
        );
    }

    #[test]
    fn embedded_manifest_takes_precedence_over_sidecar() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();

        let embedded = concat!(
            "[plugin]\nname=\"p\"\nversion=\"2.0.0\"\ntype=\"middleware\"\n",
            "[capabilities]\nhost_functions=[\"log\"]\n"
        );
        let wasm = wasm_with_custom_section(MANIFEST_SECTION, embedded.as_bytes());
        std::fs::write(plugin_dir.join("p.wasm"), &wasm).unwrap();
        // Stale sidecar with different capabilities — must be ignored.
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            "[plugin]\nname=\"p\"\nversion=\"1.0.0\"\ntype=\"middleware\"\n\
             [capabilities]\nhost_functions=[\"http_call\"]\n",
        )
        .unwrap();

        let content = "plugins:\n  p:\n    path: ./plugins/p.wasm\n";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let resolved = manifest.resolve_plugins(temp.path(), false).unwrap();

        assert_eq!(resolved[0].version.as_deref(), Some("2.0.0"));
        assert_eq!(resolved[0].host_functions, vec!["log"]);
    }

    /// A project bundling one plugin whose sidecar `plugin.toml` ends with
    /// `limits` (a `[limits]` table, or nothing).
    fn resolve_with_sidecar_limits(limits: &str) -> Result<Vec<ResolvedPlugin>, CompileError> {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(
            plugin_dir.join("p.wasm"),
            [0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00],
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("plugin.toml"),
            format!("[plugin]\nname=\"p\"\nversion=\"1.0.0\"\ntype=\"middleware\"\n{limits}"),
        )
        .unwrap();
        let content = "plugins:\n  p:\n    path: ./plugins/p.wasm\n";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        manifest.resolve_plugins(temp.path(), false)
    }

    #[test]
    fn declared_limits_are_read_from_plugin_toml() {
        let resolved =
            resolve_with_sidecar_limits("[limits]\nmemory_mib = 4\ntimeout_ms = 20\n").unwrap();
        assert_eq!(
            resolved[0].limits,
            DeclaredLimits {
                memory_mib: Some(4),
                fuel: None,
                timeout_ms: Some(20),
            }
        );
        let resolved = resolve_with_sidecar_limits("").unwrap();
        assert!(resolved[0].limits.is_empty());
    }

    #[test]
    fn invalid_limits_in_plugin_toml_are_e1044() {
        for (limits, expected) in [
            ("[limits]\nmemory = 4\n", "unknown key `memory`"),
            ("[limits]\nmemory_mib = 4096\n", "ceiling"),
            ("[limits]\ntimeout_ms = 0\n", "at least 1"),
        ] {
            let error = resolve_with_sidecar_limits(limits).unwrap_err().to_string();
            assert!(
                error.starts_with("E1044: plugin 'p'") && error.contains(expected),
                "{limits}: {error}"
            );
        }
    }

    #[test]
    fn embedded_capabilities_carry_the_limits() {
        let toml = concat!(
            "[plugin]\nname=\"p\"\nversion=\"0.1.0\"\ntype=\"middleware\"\n",
            "[capabilities]\nhost_functions=[\"log\"]\n[limits]\nfuel = 5000\n"
        );
        let wasm = wasm_with_custom_section(MANIFEST_SECTION, toml.as_bytes());
        let capabilities = embedded_capabilities("p", &wasm)
            .unwrap()
            .expect("manifest");
        assert_eq!(capabilities.limits.fuel, Some(5000));
        assert_eq!(capabilities.host_functions, vec!["log"]);

        let invalid = toml.replace("fuel = 5000", "fuel = 0");
        let wasm = wasm_with_custom_section(MANIFEST_SECTION, invalid.as_bytes());
        let error = embedded_capabilities("p", &wasm).unwrap_err().to_string();
        assert!(error.starts_with("E1044: plugin 'p'"), "{error}");

        let bare = wasm_with_custom_section("producers", b"rustc");
        assert!(embedded_capabilities("p", &bare).unwrap().is_none());
    }

    #[test]
    fn resolve_plugins_invalid_wasm() {
        let temp = TempDir::new().unwrap();

        // Create an invalid WASM file
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let wasm_path = plugin_dir.join("bad.wasm");
        std::fs::write(&wasm_path, b"not a wasm file").unwrap();

        let content = r#"
plugins:
  bad:
    path: ./plugins/bad.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let result = manifest.resolve_plugins(temp.path(), false);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("invalid magic number"));
    }

    #[test]
    fn resolve_plugins_missing_file() {
        let temp = TempDir::new().unwrap();

        let content = r#"
plugins:
  missing:
    path: ./plugins/missing.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let result = manifest.resolve_plugins(temp.path(), false);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("failed to read"));
    }

    #[test]
    fn extract_plugin_names_from_specs() {
        use crate::spec_parser::{
            ApiSpec, DispatchConfig, MiddlewareConfig, Operation, SpecFormat,
        };
        use std::collections::BTreeMap;

        let spec = ApiSpec {
            filename: Some("test.yaml".to_string()),
            schema_defs: None,
            format: SpecFormat::OpenApi,
            version: "3.1.0".to_string(),
            title: "Test".to_string(),
            api_version: "1.0.0".to_string(),
            global_middlewares: vec![MiddlewareConfig {
                name: "rate-limit".to_string(),
                config: serde_json::json!({}),
                enabled: true,
                rate_limit_operation: None,
            }],
            extensions: BTreeMap::new(),
            operations: vec![
                Operation {
                    path: "/health".to_string(),
                    base_paths: vec![],
                    method: "GET".to_string(),
                    operation_id: None,
                    summary: None,
                    description: None,
                    parameters: vec![],
                    request_body: None,
                    dispatch: Some(DispatchConfig {
                        name: "mock".to_string(),
                        config: serde_json::json!({}),
                    }),
                    middlewares: None,
                    deprecated: false,
                    sunset: None,
                    deprecation: None,
                    extensions: BTreeMap::new(),
                    messages: vec![],
                    bindings: BTreeMap::new(),
                    responses: BTreeMap::new(),
                    security: None,
                },
                Operation {
                    path: "/api".to_string(),
                    base_paths: vec![],
                    method: "GET".to_string(),
                    operation_id: None,
                    summary: None,
                    description: None,
                    parameters: vec![],
                    request_body: None,
                    dispatch: Some(DispatchConfig {
                        name: "http-upstream".to_string(),
                        config: serde_json::json!({}),
                    }),
                    middlewares: Some(vec![MiddlewareConfig {
                        name: "jwt-auth@1.0.0".to_string(),
                        config: serde_json::json!({}),
                        enabled: true,
                        rate_limit_operation: None,
                    }]),
                    deprecated: false,
                    sunset: None,
                    deprecation: None,
                    extensions: BTreeMap::new(),
                    messages: vec![],
                    bindings: BTreeMap::new(),
                    responses: BTreeMap::new(),
                    security: None,
                },
            ],
            unknown_extensions: Vec::new(),
            security_schemes: BTreeMap::new(),
            security: None,
        };

        let plugins = extract_plugin_names(&[spec]);

        assert!(plugins.contains("mock"));
        assert!(plugins.contains("http-upstream"));
        assert!(plugins.contains("rate-limit"));
        // Version suffix should be stripped
        assert!(plugins.contains("jwt-auth"));
        assert!(!plugins.contains("jwt-auth@1.0.0"));
        assert_eq!(plugins.len(), 4);
    }

    #[test]
    fn validate_specs_all_declared() {
        use crate::spec_parser::{ApiSpec, DispatchConfig, Operation, SpecFormat};
        use std::collections::BTreeMap;

        let spec = ApiSpec {
            filename: Some("test.yaml".to_string()),
            schema_defs: None,
            format: SpecFormat::OpenApi,
            version: "3.1.0".to_string(),
            title: "Test".to_string(),
            api_version: "1.0.0".to_string(),
            global_middlewares: vec![],
            extensions: BTreeMap::new(),
            operations: vec![Operation {
                path: "/health".to_string(),
                base_paths: vec![],
                method: "GET".to_string(),
                operation_id: None,
                summary: None,
                description: None,
                parameters: vec![],
                request_body: None,
                dispatch: Some(DispatchConfig {
                    name: "mock".to_string(),
                    config: serde_json::json!({}),
                }),
                middlewares: None,
                deprecated: false,
                sunset: None,
                deprecation: None,
                extensions: BTreeMap::new(),
                messages: vec![],
                bindings: BTreeMap::new(),
                responses: BTreeMap::new(),
                security: None,
            }],
            unknown_extensions: Vec::new(),
            security_schemes: BTreeMap::new(),
            security: None,
        };

        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let result = manifest.validate_specs(&[spec]);
        assert!(result.is_ok());
    }

    #[test]
    fn validate_specs_undeclared_plugin() {
        use crate::spec_parser::{ApiSpec, DispatchConfig, Operation, SpecFormat};
        use std::collections::BTreeMap;

        let spec = ApiSpec {
            filename: Some("test.yaml".to_string()),
            schema_defs: None,
            format: SpecFormat::OpenApi,
            version: "3.1.0".to_string(),
            title: "Test".to_string(),
            api_version: "1.0.0".to_string(),
            global_middlewares: vec![],
            extensions: BTreeMap::new(),
            operations: vec![Operation {
                path: "/proxy".to_string(),
                base_paths: vec![],
                method: "GET".to_string(),
                operation_id: None,
                summary: None,
                description: None,
                parameters: vec![],
                request_body: None,
                dispatch: Some(DispatchConfig {
                    name: "http-upstream".to_string(),
                    config: serde_json::json!({}),
                }),
                middlewares: None,
                deprecated: false,
                sunset: None,
                deprecation: None,
                extensions: BTreeMap::new(),
                messages: vec![],
                bindings: BTreeMap::new(),
                responses: BTreeMap::new(),
                security: None,
            }],
            unknown_extensions: Vec::new(),
            security_schemes: BTreeMap::new(),
            security: None,
        };

        // Manifest declares "mock" but spec uses "http-upstream"
        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let result = manifest.validate_specs(&[spec]);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("E1040"));
        assert!(err.contains("http-upstream"));
    }

    fn make_spec_using_plugin(plugin_name: &str) -> ApiSpec {
        use crate::spec_parser::{DispatchConfig, Operation, SpecFormat};
        use std::collections::BTreeMap;

        ApiSpec {
            filename: Some("test.yaml".to_string()),
            schema_defs: None,
            format: SpecFormat::OpenApi,
            version: "3.1.0".to_string(),
            title: "Test".to_string(),
            api_version: "1.0.0".to_string(),
            global_middlewares: vec![],
            extensions: BTreeMap::new(),
            operations: vec![Operation {
                path: "/health".to_string(),
                base_paths: vec![],
                method: "GET".to_string(),
                operation_id: None,
                summary: None,
                description: None,
                parameters: vec![],
                request_body: None,
                dispatch: Some(DispatchConfig {
                    name: plugin_name.to_string(),
                    config: serde_json::json!({}),
                }),
                middlewares: None,
                deprecated: false,
                sunset: None,
                deprecation: None,
                extensions: BTreeMap::new(),
                messages: vec![],
                bindings: BTreeMap::new(),
                responses: BTreeMap::new(),
                security: None,
            }],
            unknown_extensions: Vec::new(),
            security_schemes: BTreeMap::new(),
            security: None,
        }
    }

    fn write_valid_wasm(dir: &Path, name: &str) -> Vec<u8> {
        let wasm_content = vec![
            0x00, 0x61, 0x73, 0x6d, // magic
            0x01, 0x00, 0x00, 0x00, // version
        ];
        let path = dir.join(name);
        std::fs::write(&path, &wasm_content).unwrap();
        wasm_content
    }

    #[test]
    fn resolve_used_plugins_from_path() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let wasm_content = write_valid_wasm(&plugin_dir, "mock.wasm");

        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let spec = make_spec_using_plugin("mock");

        let resolved = manifest
            .resolve_used_plugins(&[spec], temp.path(), false)
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].name, "mock");
        assert_eq!(resolved[0].wasm_bytes, wasm_content);
    }

    #[test]
    fn resolve_used_plugins_skips_unused() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        write_valid_wasm(&plugin_dir, "mock.wasm");
        write_valid_wasm(&plugin_dir, "unused.wasm");

        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
  unused:
    path: ./plugins/unused.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let spec = make_spec_using_plugin("mock");

        let resolved = manifest
            .resolve_used_plugins(&[spec], temp.path(), false)
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].name, "mock");
    }

    #[test]
    fn resolve_used_plugins_invalid_wasm() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("bad.wasm"), b"not a wasm file").unwrap();

        let content = r#"
plugins:
  bad:
    path: ./plugins/bad.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let spec = make_spec_using_plugin("bad");

        let result = manifest.resolve_used_plugins(&[spec], temp.path(), false);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("invalid magic number"));
    }

    #[test]
    fn resolve_used_plugins_missing_file() {
        let temp = TempDir::new().unwrap();

        let content = r#"
plugins:
  missing:
    path: ./plugins/missing.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let spec = make_spec_using_plugin("missing");

        let result = manifest.resolve_used_plugins(&[spec], temp.path(), false);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("failed to read"));
    }

    #[test]
    fn resolve_used_plugins_rejects_undeclared() {
        let temp = TempDir::new().unwrap();

        let content = "plugins: {}";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let spec = make_spec_using_plugin("unknown");

        let result = manifest.resolve_used_plugins(&[spec], temp.path(), false);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("E1040"));
    }

    #[test]
    fn resolve_plugins_reads_metadata() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        write_valid_wasm(&plugin_dir, "mock.wasm");

        // Create plugin.toml next to the wasm file
        let plugin_toml = r#"
[plugin]
name = "mock"
version = "1.2.3"
type = "dispatcher"
"#;
        std::fs::write(plugin_dir.join("plugin.toml"), plugin_toml).unwrap();

        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let resolved = manifest.resolve_plugins(temp.path(), false).unwrap();
        assert_eq!(resolved[0].version, Some("1.2.3".to_string()));
        assert_eq!(resolved[0].plugin_type, Some("dispatcher".to_string()));
    }

    #[test]
    fn a_plugin_type_other_than_middleware_or_dispatcher_is_refused() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        write_valid_wasm(&plugin_dir, "mock.wasm");
        let manifest = ProjectManifest::parse(
            "plugins:\n  mock:\n    path: ./plugins/mock.wasm\n",
            Path::new("barbacane.yaml"),
        )
        .unwrap();

        for plugin_type in ["middlware", "Dispatcher", "plugin", ""] {
            std::fs::write(
                plugin_dir.join("plugin.toml"),
                format!(
                    "[plugin]\nname = \"mock\"\nversion = \"1.0.0\"\ntype = \"{plugin_type}\"\n"
                ),
            )
            .unwrap();
            let err = manifest
                .resolve_plugins(temp.path(), false)
                .expect_err(plugin_type)
                .to_string();
            assert!(
                err.starts_with(&format!(
                    "E1048: plugin 'mock' has type '{plugin_type}' in its plugin.toml"
                )),
                "{plugin_type}: {err}"
            );
        }
    }

    #[test]
    fn resolve_used_plugins_reads_metadata() {
        let temp = TempDir::new().unwrap();
        let plugin_dir = temp.path().join("plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        write_valid_wasm(&plugin_dir, "mock.wasm");

        let plugin_toml = r#"
[plugin]
name = "mock"
version = "2.0.0"
type = "middleware"
"#;
        std::fs::write(plugin_dir.join("plugin.toml"), plugin_toml).unwrap();

        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let spec = make_spec_using_plugin("mock");

        let resolved = manifest
            .resolve_used_plugins(&[spec], temp.path(), false)
            .unwrap();
        assert_eq!(resolved[0].version, Some("2.0.0".to_string()));
        assert_eq!(resolved[0].plugin_type, Some("middleware".to_string()));
    }

    #[test]
    fn parse_manifest_without_specs() {
        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        assert!(manifest.specs.is_none());
    }

    #[test]
    fn parse_manifest_with_specs_folder() {
        let content = r#"
specs: ./specs/
plugins:
  mock:
    path: ./plugins/mock.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        assert_eq!(manifest.specs.as_deref(), Some("./specs/"));
    }

    #[test]
    fn discover_spec_files_from_folder() {
        let temp = TempDir::new().unwrap();
        let specs_dir = temp.path().join("specs");
        std::fs::create_dir_all(&specs_dir).unwrap();

        std::fs::write(specs_dir.join("api.yaml"), "openapi: '3.1.0'").unwrap();
        std::fs::write(specs_dir.join("events.json"), "{}").unwrap();
        std::fs::write(specs_dir.join("notes.txt"), "not a spec").unwrap();

        let content = "specs: ./specs/\nplugins: {}";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let files = manifest.discover_spec_files(temp.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files[0].ends_with("api.yaml"));
        assert!(files[1].ends_with("events.json"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_specs_folder_is_read_only_when_it_resolves_inside_it() {
        let temp = TempDir::new().unwrap();
        let specs_dir = temp.path().join("specs");
        std::fs::create_dir_all(specs_dir.join("shared")).unwrap();
        std::fs::write(specs_dir.join("api.yaml"), "openapi: '3.1.0'").unwrap();
        std::fs::write(specs_dir.join("shared/common.yaml"), "openapi: '3.1.0'").unwrap();
        std::os::unix::fs::symlink("shared/common.yaml", specs_dir.join("common.yaml")).unwrap();
        let manifest =
            ProjectManifest::parse("specs: ./specs/\nplugins: {}", Path::new("barbacane.yaml"))
                .unwrap();
        assert_eq!(manifest.discover_spec_files(temp.path()).unwrap().len(), 2);

        std::fs::write(temp.path().join("secret.yaml"), "db_password: hunter2").unwrap();
        std::os::unix::fs::symlink("../secret.yaml", specs_dir.join("leak.yaml")).unwrap();
        let err = manifest
            .discover_spec_files(temp.path())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("leak.yaml") && err.contains("outside the specs folder"),
            "{err}"
        );
        assert!(!err.contains("hunter2"), "{err}");
    }

    #[test]
    fn discover_spec_files_yml_extension() {
        let temp = TempDir::new().unwrap();
        let specs_dir = temp.path().join("specs");
        std::fs::create_dir_all(&specs_dir).unwrap();

        std::fs::write(specs_dir.join("api.yml"), "openapi: '3.1.0'").unwrap();

        let content = "specs: ./specs/\nplugins: {}";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let files = manifest.discover_spec_files(temp.path()).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("api.yml"));
    }

    #[test]
    fn discover_spec_files_no_specs_configured() {
        let manifest = ProjectManifest::parse("plugins: {}", Path::new("barbacane.yaml")).unwrap();
        let files = manifest.discover_spec_files(Path::new(".")).unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn discover_spec_files_missing_folder() {
        let content = "specs: ./nonexistent/\nplugins: {}";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let result = manifest.discover_spec_files(Path::new("."));
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("specs folder not found"));
    }

    #[test]
    fn discover_spec_files_empty_folder() {
        let temp = TempDir::new().unwrap();
        let specs_dir = temp.path().join("specs");
        std::fs::create_dir_all(&specs_dir).unwrap();

        let content = "specs: ./specs/\nplugins: {}";
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();

        let result = manifest.discover_spec_files(temp.path());
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("no spec files"));
    }

    #[test]
    fn local_plugin_paths_filters_url_sources() {
        let content = r#"
plugins:
  mock:
    path: ./plugins/mock.wasm
  jwt-auth:
    url: https://plugins.barbacane.io/jwt-auth.wasm
"#;
        let manifest = ProjectManifest::parse(content, Path::new("barbacane.yaml")).unwrap();
        let paths = manifest.local_plugin_paths(Path::new("/project"));

        assert_eq!(paths.len(), 1);
        assert!(paths[0].ends_with("plugins/mock.wasm"));
    }
}
