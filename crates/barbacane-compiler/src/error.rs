use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A warning produced during compilation (non-blocking).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompileWarning {
    /// Warning code (e.g., "E1015").
    pub code: String,
    /// Warning message.
    pub message: String,
    /// Location in the spec (e.g., "GET /users in 'api.yaml'").
    pub location: Option<String>,
}

/// Errors produced during compilation.
#[derive(Debug, Error)]
pub enum CompileError {
    /// Spec parsing failed.
    #[error(transparent)]
    Parse(#[from] crate::spec_parser::ParseError),

    /// E1080: The WAF rule set is missing, unreadable, or cannot be enforced.
    ///
    /// Compilation refuses rather than shipping a rule set the gateway would
    /// only partly enforce: a rule that never fires is indistinguishable from
    /// a rule that found nothing.
    #[error("E1080: x-barbacane-waf: {0}")]
    WafRuleset(String),

    /// E1010: Routing conflict.
    #[error("E1010: routing conflict: {0}")]
    RoutingConflict(String),

    /// E1020: Operation has no dispatcher.
    #[error("E1020: operation has no x-barbacane-dispatch: {0}")]
    MissingDispatch(String),

    /// E1031: A plaintext upstream in production mode: an `http://`,
    /// `ws://` or `nats://` URL, or Kafka brokers without TLS.
    #[error("E1031: plaintext upstream not allowed in production: {0}")]
    PlaintextUpstream(String),

    /// E1040: Plugin used in spec but not declared in manifest.
    #[error("E1040: plugin '{0}' used in spec but not declared in barbacane.yaml")]
    UndeclaredPlugin(String),

    /// E1011: Middleware entry missing required 'name' field.
    #[error("E1011: middleware missing 'name': {0}")]
    MissingMiddlewareName(String),

    /// E1012: A middleware entry with `enabled: false` also sets `config`.
    #[error(
        "E1012: middleware entry '{0}' sets enabled: false and a config that would never be used: {1}"
    )]
    DisabledMiddlewareWithConfig(String, String),

    /// E1013: An operation entry with `enabled: false` matches no global entry.
    #[error(
        "E1013: middleware entry '{0}' sets enabled: false but no global middleware entry matches it, so it removes nothing: {1}"
    )]
    DisabledMiddlewareMatchesNoGlobal(String, String),

    /// E1014: A global middleware entry sets `enabled: false`.
    #[error(
        "E1014: global middleware entry '{0}' sets enabled: false; only an operation entry can disable a global middleware: {1}"
    )]
    GlobalMiddlewareDisabled(String, String),

    /// E1049: A plugin's `plugin.toml`, embedded in its WASM or beside it,
    /// cannot be read: invalid TOML, a table or key the format does not have,
    /// or a capability name that does not exist.
    #[error("E1049: plugin '{plugin}' has a plugin.toml that cannot be read: {reason}")]
    InvalidPluginManifest { plugin: String, reason: String },

    /// E1050: Ambiguous route - paths are structurally equivalent but differ in parameter names.
    #[error("E1050: ambiguous route: {0}")]
    AmbiguousRoute(String),

    /// E1056: A declared header name, or one `request-transformer` writes, is
    /// in the `x-auth-*` namespace, which belongs to the auth plugins' output.
    /// A spec able to declare or write one would let a client supply an
    /// identity the gateway trusts.
    #[error("E1056: reserved header name, x-auth-* belongs to auth plugins: {0}")]
    ReservedHeaderName(String),

    /// E1057: An operation runs an authentication plugin without naming the
    /// security scheme that carries the credential, so nothing says which header
    /// the caller sends it in and the operation reads as anonymous.
    #[error("E1057: authentication plugin without a security requirement: {0}")]
    MissingSecurityRequirement(String),

    /// E1034: A caching middleware runs before an authentication middleware,
    /// or one deciding access, in an operation's chain. A cache hit ends the
    /// chain, so a cached response would answer a request that was never
    /// checked.
    #[error("E1034: cache before an access check: {0}")]
    CacheBeforeAuthentication(String),

    /// E1036: A caching middleware runs on an operation whose `security`
    /// names a credential in a header or a cookie that no authentication
    /// middleware verifies, and the cache does not vary on it, so one
    /// client's response would answer another's request.
    #[error("E1036: cache shared across credentials: {0}")]
    CacheAcrossCredentials(String),

    /// E1015: A spec sets an `x-barbacane-*` key the gateway does not know. A
    /// misspelled key would drop what it was meant to set, such as an
    /// operation's middlewares and its authentication with them.
    #[error("E1015: unknown extension: {0}")]
    UnknownExtension(String),

    /// E1023: A plugin's configuration does not satisfy the JSON Schema the
    /// plugin publishes for it. The plugin refuses such a configuration at
    /// init, which the data plane surfaces as a 500 on every request through it,
    /// so the artifact is refused instead.
    #[error("E1023: invalid config for plugin '{0}': {1}")]
    InvalidPluginConfig(String, String),

    /// E1076: A plugin config field whose value reaches the client holds an
    /// `env://` or `file://` reference, which would send the operator's
    /// environment or secret files to whoever calls the route.
    #[error("E1076: secret reference in a field the client receives: {0}")]
    SecretReachesClient(String),

    /// E1032: An operation pairs an authentication plugin with a security
    /// requirement naming no scheme that plugin reads. Both halves are valid on
    /// their own; the pairing rejects every request, since the plugin looks for
    /// a credential the document says the client does not send.
    #[error("E1032: security scheme the authentication plugin does not implement: {0}")]
    UnimplementedSecurityScheme(String),

    /// E1035: An OpenAPI operation's `security` list offers alternatives, and
    /// an authentication plugin of its chain reads none of the schemes of one
    /// of them. The chain runs every middleware, so a request carrying only
    /// that alternative's credential is refused, though the document admits it.
    #[error("E1035: security alternative the chain refuses: {0}")]
    RefusedSecurityAlternative(String),

    /// E1044: A plugin's `[limits]` table is invalid.
    #[error("E1044: plugin '{plugin}' declares invalid [limits]: {reason}")]
    InvalidLimits { plugin: String, reason: String },

    /// E1044: `barbacane.yaml` sets invalid limits for a plugin.
    #[error("E1044: barbacane.yaml sets invalid limits for plugin '{plugin}': {reason}")]
    InvalidLimitsOverride { plugin: String, reason: String },

    /// E1045: A plugin is not built for this gateway's plugin ABI: no ABI
    /// version, another version, or a missing export.
    #[error(
        "E1045: plugin '{plugin}' is not a plugin this gateway runs: {reason}; \
         rebuild it with barbacane-plugin-sdk 1.x"
    )]
    IncompatibleAbi { plugin: String, reason: String },

    /// E1046: A spec pins a plugin version (`name@1.2.0`) other than the
    /// version of the plugin bundled under that name.
    #[error(
        "E1046: {location} names '{reference}', but the bundled '{plugin}' is version {version}"
    )]
    PluginVersionMismatch {
        location: String,
        reference: String,
        plugin: String,
        version: String,
    },

    /// E1047: A plugin is named in a role its type does not have: a
    /// middleware in `x-barbacane-dispatch`, or a dispatcher in
    /// `x-barbacane-middlewares`.
    #[error("E1047: {location} uses '{plugin}' as a {role}, but it is a {plugin_type}")]
    PluginRoleMismatch {
        location: String,
        plugin: String,
        role: String,
        plugin_type: String,
    },

    /// E1048: A plugin's manifest names a `type` other than `middleware` or
    /// `dispatcher`.
    #[error(
        "E1048: plugin '{plugin}' has type '{plugin_type}' in its plugin.toml; \
         the type is `middleware` or `dispatcher`"
    )]
    UnknownPluginType { plugin: String, plugin_type: String },

    /// E1043: A plugin imports a function the gateway does not provide.
    #[error(
        "E1043: plugin '{plugin}' imports {module}::{name}, which the gateway does not provide; \
         plugins import `barbacane` host functions and, from {wasi}, only {supported}"
    )]
    UnsupportedImport {
        plugin: String,
        module: String,
        name: String,
        wasi: &'static str,
        supported: String,
    },

    /// E1051: Schema exceeds maximum nesting depth.
    #[error("E1051: schema too deep: {0}")]
    SchemaTooDeep(String),

    /// E1052: Schema exceeds maximum property count.
    #[error("E1052: schema too complex: {0}")]
    SchemaTooComplex(String),

    /// E1054: Invalid path template syntax.
    #[error("E1054: invalid path template: {0}")]
    InvalidPathTemplate(String),

    /// E1055: Duplicate operationId across specs.
    #[error("E1055: duplicate operationId '{0}': {1}")]
    DuplicateOperationId(String, String),

    /// E1058: Two specs share a file name. The artifact stores each spec
    /// under its file name, so one would replace the other.
    #[error("E1058: two specs are named '{0}'; rename one")]
    DuplicateSpecFile(String),

    /// E1059: A request schema the gateway cannot build a validator for, such
    /// as one naming a dialect it does not know or a resource outside the spec.
    #[error("E1059: schema cannot be enforced: {0}")]
    UnenforceableSchema(String),

    /// Manifest parsing or loading error.
    #[error("manifest error: {0}")]
    ManifestError(String),

    /// Plugin resolution error (loading WASM bytes).
    #[error("plugin resolution error: {0}")]
    PluginResolution(String),

    /// I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Artifact signing failed (bad/missing signing key).
    #[error("artifact signing error: {0}")]
    Signing(String),
}
