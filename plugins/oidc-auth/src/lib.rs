//! OIDC authentication middleware plugin for Barbacane API gateway.
//!
//! Validates Bearer tokens against an OIDC provider using auto-discovery,
//! JWKS key rotation, and cryptographic signature verification via the
//! `host_verify_signature` host function.

use barbacane_plugin_sdk::context;
use barbacane_plugin_sdk::groups;
use barbacane_plugin_sdk::http::{call, HttpError, HttpRequest};
use barbacane_plugin_sdk::jwt::{self, Audience};
use barbacane_plugin_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// OIDC authentication middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcAuth {
    /// OIDC issuer URL (e.g., "https://accounts.google.com").
    issuer_url: String,

    /// Expected audience (aud claim). If set, tokens must match.
    #[serde(default = "no_audience", deserialize_with = "audience")]
    audience: Option<String>,

    /// Required scopes (space-separated). If set, token must have all.
    #[serde(default)]
    required_scopes: Option<String>,

    /// Clock skew tolerance in seconds for exp/nbf validation.
    #[serde(default = "default_clock_skew")]
    clock_skew_seconds: u64,

    /// How long the discovery document and the JWKS are used before they are
    /// fetched again (seconds).
    #[serde(default = "default_jwks_refresh")]
    jwks_refresh_seconds: u64,

    /// Override the expected issuer claim. Useful when the provider's
    /// internal URL differs from its external URL (e.g., Docker networking).
    /// If not set, or set to an empty string, the issuer from the discovery
    /// document is used.
    #[serde(default, deserialize_with = "empty_as_none")]
    issuer_override: Option<String>,

    /// HTTP timeout for discovery/JWKS calls (seconds).
    #[serde(default = "default_timeout")]
    timeout: f64,

    /// Allow token extraction from the `access_token` query parameter
    /// (RFC 6750 §2.3). Disabled by default — tokens in URLs risk leaking
    /// via logs, referer headers, and browser history.
    #[serde(default)]
    allow_query_token: bool,

    /// Custom JWT claim to extract consumer groups from.
    /// Supports JSON Pointer (RFC 6901) for nested claims (e.g., "/realm_access/roles").
    /// A plain name like "roles" is treated as "/roles".
    /// When set, this claim REPLACES scope-based groups in `x-auth-consumer-groups`.
    #[serde(default)]
    groups_claim: Option<String>,

    /// Separator for splitting a string-valued groups claim into multiple groups.
    /// Only used when the claim value is a string (not a JSON array).
    /// If omitted and the claim is a string, it is treated as a single group.
    #[serde(default)]
    groups_claim_separator: Option<String>,

    /// Cached OIDC discovery document.
    #[serde(skip)]
    discovery: Option<DiscoveryDoc>,

    /// Cached JWKS keys.
    #[serde(skip)]
    jwks_cache: Option<JwksCache>,
}

fn default_clock_skew() -> u64 {
    60
}

fn default_jwks_refresh() -> u64 {
    300
}

fn default_timeout() -> f64 {
    5.0
}

/// An optional string where an empty value means unset, as a reference such as
/// `env://NAME` resolves to when the variable is set but empty.
fn empty_as_none<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value.filter(|s| !s.is_empty()))
}

/// Minimal percent-decoding for query parameter values (RFC 3986): a `%`
/// followed by two hex digits is a byte; anything else is kept as written.
fn percent_decode(input: &str) -> String {
    let hex = |b: u8| char::from(b).to_digit(16);
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// --- Internal types ---

/// Cached OIDC discovery document with fetch timestamp.
#[derive(Clone, Deserialize, Serialize)]
struct DiscoveryDoc {
    issuer: String,
    jwks_uri: String,
    fetched_at: u64,
}

/// Cached JWKS keys with fetch timestamp.
#[derive(Clone, Deserialize, Serialize)]
struct JwksCache {
    keys: Vec<Jwk>,
    fetched_at: u64,
}

/// How long a failed fetch is remembered: requests in that window make no
/// fetch of their own.
const RETRY_SECS: u32 = 10;

/// A document kept in the host cache, with the time it was fetched.
trait Fetched: Serialize + serde::de::DeserializeOwned {
    fn fetched_at(&self) -> u64;
}

impl Fetched for DiscoveryDoc {
    fn fetched_at(&self) -> u64 {
        self.fetched_at
    }
}

impl Fetched for JwksCache {
    fn fetched_at(&self) -> u64 {
        self.fetched_at
    }
}

/// Where the fetch of a cached document stands, kept beside it in the host
/// cache so that concurrent requests do not all fetch it.
#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum FetchState {
    /// A request is fetching the document.
    Running,
    /// The last fetch succeeded.
    Done,
    /// The last fetch failed, for `reason`.
    Failed { reason: String },
}

/// A JSON Web Key.
#[derive(Clone, Deserialize, Serialize)]
struct Jwk {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default, rename = "use")]
    use_: Option<String>,
    // RSA fields
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    // EC fields
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
    #[serde(default)]
    crv: Option<String>,
    // AKP fields
    #[serde(default, rename = "pub")]
    public: Option<String>,
}

/// JWKS document from the provider.
#[derive(Deserialize)]
struct JwksDocument {
    keys: Vec<Jwk>,
}

/// The `audience` setting. Without one, tokens for any audience at the issuer are
/// accepted (confused-deputy risk on shared IdPs), which `init` warns about.
fn audience<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let audience = Option::<String>::deserialize(deserializer)?;
    if audience.is_none() {
        warn_no_audience();
    }
    Ok(audience)
}

/// No `audience` setting: `init` warns.
fn no_audience() -> Option<String> {
    warn_no_audience();
    None
}

#[cfg(target_arch = "wasm32")]
fn warn_no_audience() {
    barbacane_plugin_sdk::log::warn(
        "oidc-auth: no 'audience' configured; tokens for any audience at this issuer are accepted (confused-deputy risk). Set 'audience' for multi-RP IdPs.",
    );
}

/// Counts the warnings, for the tests.
#[cfg(not(target_arch = "wasm32"))]
fn warn_no_audience() {
    NO_AUDIENCE_WARNINGS.with(|count| count.set(count.get() + 1));
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static NO_AUDIENCE_WARNINGS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether a JWK may be used to verify a token with the given algorithm:
/// the key type must match the algorithm family, the key's declared `alg` (if
/// present) must equal the token's `alg` (RFC 8725), and the key's `use` (if
/// present) must be `sig` (never an encryption key). An AKP key must declare
/// its `alg` (RFC 9964); an OKP key must be an Ed25519 key (RFC 8037).
fn key_is_compatible(key: &Jwk, expected_kty: &str, alg: &str) -> bool {
    key.kty == expected_kty
        && match key.alg.as_deref() {
            Some(key_alg) => key_alg == alg,
            None => key.kty != "AKP",
        }
        && (key.kty != "OKP" || key.crv.as_deref() == Some("Ed25519"))
        && key.use_.as_deref().is_none_or(|u| u == "sig")
}

/// Partial OIDC discovery response.
#[derive(Deserialize)]
struct DiscoveryResponse {
    issuer: String,
    jwks_uri: String,
}

/// Signature verification request for host_verify_signature.
#[derive(Serialize)]
struct VerifyRequest {
    algorithm: String,
    jwk: serde_json::Value,
    message: String,
    signature: Vec<u8>,
}

/// JWT header.
#[derive(Debug, Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    typ: Option<String>,
    #[serde(default)]
    kid: Option<String>,
    /// Extensions the token requires its verifier to understand.
    #[serde(default)]
    crit: Option<serde_json::Value>,
}

/// Whether `typ` names a JWT made for another use than an access token: a
/// `<use>+jwt` type other than `at+jwt` (RFC 8725 section 3.11), compared
/// without case and with or without the `application/` prefix.
fn typed_for_another_use(typ: Option<&str>) -> bool {
    typ.is_some_and(|typ| {
        let typ = typ.trim().to_ascii_lowercase();
        let typ = typ.strip_prefix("application/").unwrap_or(&typ);
        typ.ends_with("+jwt") && typ != "at+jwt"
    })
}

/// JWT claims.
#[derive(Debug, Deserialize, Serialize)]
struct JwtClaims {
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    iss: Option<String>,
    #[serde(default)]
    aud: Option<Audience>,
    #[serde(default)]
    exp: Option<u64>,
    #[serde(default)]
    nbf: Option<u64>,
    #[serde(default)]
    iat: Option<u64>,
    #[serde(default)]
    jti: Option<String>,
    #[serde(default, deserialize_with = "scope_claim")]
    scope: Option<String>,
    /// All non-standard claims (for groups_claim pointer traversal).
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

/// A `scope` claim: a space-separated string (RFC 8693 section 4.2) or an
/// array of scope tokens, which becomes that string. A token that is empty or
/// holds whitespace makes the claims invalid.
fn scope_claim<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Scope {
        Text(String),
        Tokens(Vec<String>),
    }
    match Option::<Scope>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Scope::Text(text)) => Ok(Some(text)),
        Some(Scope::Tokens(tokens)) => {
            if tokens
                .iter()
                .any(|token| token.is_empty() || token.contains(char::is_whitespace))
            {
                return Err(serde::de::Error::custom(
                    "a scope token is empty or holds whitespace",
                ));
            }
            Ok(Some(tokens.join(" ")))
        }
    }
}

/// Parsed JWT token.
struct ParsedJwt {
    header: JwtHeader,
    claims: JwtClaims,
    signing_input: String,
    signature: Vec<u8>,
}

/// OIDC validation error.
#[derive(Debug)]
enum OidcError {
    MissingToken,
    InvalidAuthHeader,
    DiscoveryFailed(String),
    JwksFetchFailed(String),
    MalformedToken,
    InvalidBase64,
    InvalidJson,
    KeyNotFound(String),
    SignatureInvalid,
    SignatureVerificationFailed(String),
    TokenExpired,
    TokenNotYetValid,
    InvalidIssuer,
    InvalidAudience,
    InsufficientScope,
    UnsupportedAlgorithm(String),
    MissingExpiration,
    UnsupportedCritical,
    WrongTokenType,
}

impl OidcError {
    fn as_str(&self) -> &'static str {
        match self {
            OidcError::MissingToken => "missing_token",
            OidcError::InvalidAuthHeader => "invalid_request",
            OidcError::DiscoveryFailed(_) => "server_error",
            OidcError::JwksFetchFailed(_) => "server_error",
            OidcError::MalformedToken => "invalid_token",
            OidcError::InvalidBase64 => "invalid_token",
            OidcError::InvalidJson => "invalid_token",
            OidcError::KeyNotFound(_) => "invalid_token",
            OidcError::SignatureInvalid => "invalid_token",
            OidcError::SignatureVerificationFailed(_) => "invalid_token",
            OidcError::TokenExpired => "invalid_token",
            OidcError::TokenNotYetValid => "invalid_token",
            OidcError::InvalidIssuer => "invalid_token",
            OidcError::InvalidAudience => "invalid_token",
            OidcError::InsufficientScope => "insufficient_scope",
            OidcError::UnsupportedAlgorithm(_) => "invalid_token",
            OidcError::MissingExpiration => "invalid_token",
            OidcError::UnsupportedCritical => "invalid_token",
            OidcError::WrongTokenType => "invalid_token",
        }
    }

    /// The text the client receives, in `WWW-Authenticate` and the body. It is
    /// fixed per error, so no token or provider content reaches the header's
    /// quoted string.
    fn description(&self) -> &'static str {
        match self {
            OidcError::MissingToken => "Bearer token required",
            OidcError::InvalidAuthHeader => "Invalid Authorization header format",
            OidcError::DiscoveryFailed(_) => "OIDC discovery failed",
            OidcError::JwksFetchFailed(_) => "JWKS fetch failed",
            OidcError::MalformedToken => "Malformed JWT token",
            OidcError::InvalidBase64 => "Invalid base64 encoding in token",
            OidcError::InvalidJson => "Invalid JSON in token",
            OidcError::KeyNotFound(_) => "No matching key found",
            OidcError::SignatureInvalid => "Token signature verification failed",
            OidcError::SignatureVerificationFailed(_) => "Signature verification error",
            OidcError::TokenExpired => "Token has expired",
            OidcError::TokenNotYetValid => "Token is not yet valid",
            OidcError::InvalidIssuer => "Token issuer mismatch",
            OidcError::InvalidAudience => "Token audience mismatch",
            OidcError::InsufficientScope => "Token does not have required scopes",
            OidcError::UnsupportedAlgorithm(_) => "Unsupported algorithm",
            OidcError::MissingExpiration => "Token has no expiration",
            OidcError::UnsupportedCritical => "Token requires an unsupported extension",
            OidcError::WrongTokenType => "Token is not an access token",
        }
    }

    /// The detail behind an error, for the gateway's log.
    fn detail(&self) -> Option<String> {
        match self {
            OidcError::DiscoveryFailed(msg)
            | OidcError::JwksFetchFailed(msg)
            | OidcError::SignatureVerificationFailed(msg) => Some(msg.clone()),
            OidcError::KeyNotFound(kid) => Some(format!("kid {kid:?}")),
            OidcError::UnsupportedAlgorithm(alg) => Some(format!("alg {alg:?}")),
            _ => None,
        }
    }

    /// 403 for missing scopes, 503 when the provider's discovery document or
    /// keys cannot be fetched (the token was not judged), 401 otherwise.
    fn status_code(&self) -> u16 {
        match self {
            OidcError::InsufficientScope => 403,
            OidcError::DiscoveryFailed(_) | OidcError::JwksFetchFailed(_) => 503,
            _ => 401,
        }
    }
}

/// Remove every `access_token` query parameter (RFC 6750 §2.3), so the token
/// is not forwarded upstream.
fn remove_query_token(req: &mut Request) {
    if let Some(query) = req.query.take() {
        let kept: Vec<&str> = query
            .split('&')
            .filter(|pair| {
                let name = pair.split_once('=').map_or(*pair, |(name, _)| name);
                percent_decode(name) != "access_token"
            })
            .collect();
        if !kept.is_empty() {
            req.query = Some(kept.join("&"));
        }
    }
}

// --- Implementation ---

impl OidcAuth {
    /// Handle incoming request - validate OIDC token.
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        match self.validate_request(&req) {
            Ok(claims) => Action::Continue(self.admit(req, &claims)),
            Err(e) => Action::ShortCircuit(self.error_response(&e)),
        }
    }

    /// The request admitted with `claims`: the identity headers and context
    /// the token gives it.
    fn admit(&self, req: Request, claims: &JwtClaims) -> Request {
        let mut modified_req = req;
        // A middleware earlier in the chain may have set another identity.
        barbacane_plugin_sdk::identity::clear(&mut modified_req.headers);
        if self.allow_query_token {
            remove_query_token(&mut modified_req);
        }

        if let Some(sub) = &claims.sub {
            modified_req
                .headers
                .insert("x-auth-sub".to_string(), sub.clone());
            // Standard consumer header for ACL and downstream middlewares,
            // and the same identity in the request context.
            modified_req
                .headers
                .insert("x-auth-consumer".to_string(), sub.clone());
            context::set(context::AUTH_SUB, sub);
        }

        if let Some(scope) = &claims.scope {
            modified_req
                .headers
                .insert("x-auth-scope".to_string(), scope.clone());
        }

        if self.groups_claim.is_some() {
            if let Ok(claims_value) = serde_json::to_value(claims) {
                if let Some(groups) = self.extract_groups_from_claim(&claims_value) {
                    modified_req
                        .headers
                        .insert("x-auth-consumer-groups".to_string(), groups.clone());
                    context::set(context::AUTH_GROUPS, &groups);
                }
            }
        } else if let Some(scope) = &claims.scope {
            let groups = groups::encode(scope.split_whitespace());
            if !groups.is_empty() {
                modified_req
                    .headers
                    .insert("x-auth-consumer-groups".to_string(), groups.clone());
                context::set(context::AUTH_GROUPS, &groups);
            }
        }

        if let Ok(claims_json) = serde_json::to_string(claims) {
            modified_req
                .headers
                .insert("x-auth-claims".to_string(), claims_json);
        }

        modified_req
    }

    /// Pass through responses unchanged.
    pub fn on_response(&mut self, resp: Response) -> Response {
        resp
    }

    /// Validate the OIDC token in the request.
    fn validate_request(&mut self, req: &Request) -> Result<JwtClaims, OidcError> {
        let token = self.extract_token(req)?;
        let parsed = self.parse_jwt(&token)?;
        self.validate_header(&parsed.header)?;

        // Ensure we have discovery and JWKS
        self.ensure_discovery()?;
        self.ensure_jwks()?;

        // Find the matching key. On a kid miss (likely provider key rotation),
        // force one rate-limited JWKS refresh and retry before giving up.
        let kid = parsed.header.kid.as_deref();
        let jwk = match self.find_key(kid, &parsed.header.alg) {
            Ok(jwk) => jwk,
            Err(OidcError::KeyNotFound(_)) => {
                self.refresh_jwks_on_miss()?;
                self.find_key(kid, &parsed.header.alg)?
            }
            Err(e) => return Err(e),
        };

        // Verify signature
        self.verify_token_signature(
            &jwk,
            &parsed.signing_input,
            &parsed.signature,
            &parsed.header.alg,
        )?;

        // Validate claims
        self.validate_claims(&parsed.claims)?;

        // Check scopes
        if let Some(required) = &self.required_scopes.clone() {
            self.check_scopes(&parsed.claims, required)?;
        }

        Ok(parsed.claims)
    }

    /// Extract Bearer token from Authorization header, falling back to the
    /// `access_token` query parameter when `allow_query_token` is enabled
    /// (RFC 6750 §2.3).
    fn extract_token(&self, req: &Request) -> Result<String, OidcError> {
        if let Some(auth_header) = req
            .headers
            .get("authorization")
            .or_else(|| req.headers.get("Authorization"))
        {
            return barbacane_plugin_sdk::jwt::bearer_token(auth_header)
                .map(|token| token.trim().to_string())
                .ok_or(OidcError::InvalidAuthHeader);
        }

        // RFC 6750 §2.3 — query parameter fallback
        if self.allow_query_token {
            if let Some(query) = &req.query {
                for pair in query.split('&') {
                    if let Some(value) = pair.strip_prefix("access_token=") {
                        let token = percent_decode(value);
                        if !token.is_empty() {
                            return Ok(token);
                        }
                    }
                }
            }
        }

        Err(OidcError::MissingToken)
    }

    /// Parse a JWT token into its components.
    fn parse_jwt(&self, token: &str) -> Result<ParsedJwt, OidcError> {
        let (header_part, claims_part, signature_part) =
            jwt::split(token).ok_or(OidcError::MalformedToken)?;

        let header_bytes =
            jwt::decode_segment(header_part).map_err(|_| OidcError::InvalidBase64)?;
        let claims_bytes =
            jwt::decode_segment(claims_part).map_err(|_| OidcError::InvalidBase64)?;
        let signature =
            jwt::decode_segment(signature_part).map_err(|_| OidcError::InvalidBase64)?;

        let header: JwtHeader =
            serde_json::from_slice(&header_bytes).map_err(|_| OidcError::InvalidJson)?;
        let claims: JwtClaims =
            serde_json::from_slice(&claims_bytes).map_err(|_| OidcError::InvalidJson)?;

        Ok(ParsedJwt {
            header,
            claims,
            signing_input: format!("{}.{}", header_part, claims_part),
            signature,
        })
    }

    /// Refuse a header that lists critical extensions, none of which the
    /// plugin understands (RFC 7515 section 4.1.11), or that types the token
    /// for another use, and check its algorithm.
    fn validate_header(&self, header: &JwtHeader) -> Result<(), OidcError> {
        if header.crit.is_some() {
            return Err(OidcError::UnsupportedCritical);
        }
        if typed_for_another_use(header.typ.as_deref()) {
            return Err(OidcError::WrongTokenType);
        }
        self.validate_algorithm(&header.alg)
    }

    /// Validate the JWT algorithm.
    fn validate_algorithm(&self, alg: &str) -> Result<(), OidcError> {
        match alg {
            "RS256" | "RS384" | "RS512" | "ES256" | "ES384" | "ML-DSA-44" | "ML-DSA-65"
            | "ML-DSA-87" | "Ed25519" | "EdDSA" => Ok(()),
            "none" | "HS256" | "HS384" | "HS512" => {
                Err(OidcError::UnsupportedAlgorithm(alg.to_string()))
            }
            other => Err(OidcError::UnsupportedAlgorithm(other.to_string())),
        }
    }

    /// Ensure the OIDC discovery document is at hand.
    fn ensure_discovery(&mut self) -> Result<(), OidcError> {
        if self.discovery.is_some() {
            return Ok(());
        }
        let doc = self
            .cached(&self.discovery_key(), || self.fetch_discovery())
            .map_err(OidcError::DiscoveryFailed)?;
        self.discovery = Some(doc);
        Ok(())
    }

    /// Fetch the discovery document from the provider.
    fn fetch_discovery(&self) -> Result<DiscoveryDoc, String> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.issuer_url.trim_end_matches('/')
        );
        let (status, body) = self.http_get(&url)?;
        if status != 200 {
            return Err(format!("status {status}"));
        }
        let body = body.ok_or_else(|| "empty response".to_string())?;
        let doc: DiscoveryResponse =
            serde_json::from_slice(&body).map_err(|e| format!("invalid JSON: {e}"))?;
        self.check_discovered_issuer(&doc.issuer)?;
        Ok(DiscoveryDoc {
            issuer: doc.issuer,
            jwks_uri: doc.jwks_uri,
            fetched_at: current_timestamp(),
        })
    }

    /// A discovery document names the issuer it was fetched for, `issuer_url`
    /// (OpenID Connect Discovery 4.3), or `issuer_override` when set, a
    /// trailing `/` aside: a provider reached by an internal URL may name
    /// either. Otherwise its `jwks_uri` and the tokens it vouches for are
    /// another issuer's.
    fn check_discovered_issuer(&self, discovered: &str) -> Result<(), String> {
        let discovered_issuer = discovered.trim_end_matches('/');
        let configured =
            std::iter::once(self.issuer_url.as_str()).chain(self.issuer_override.as_deref());
        if configured
            .clone()
            .any(|issuer| issuer.trim_end_matches('/') == discovered_issuer)
        {
            Ok(())
        } else {
            Err(format!(
                "the discovery document names issuer {discovered:?}, not {}",
                configured
                    .map(|issuer| format!("{issuer:?}"))
                    .collect::<Vec<_>>()
                    .join(" or ")
            ))
        }
    }

    /// Ensure the JWKS is at hand.
    fn ensure_jwks(&mut self) -> Result<(), OidcError> {
        if self.jwks_cache.is_some() {
            return Ok(());
        }
        let uri = self.jwks_uri()?;
        let jwks = self
            .cached(&Self::jwks_key(&uri), || self.fetch_jwks(&uri))
            .map_err(OidcError::JwksFetchFailed)?;
        self.jwks_cache = Some(jwks);
        Ok(())
    }

    /// The `jwks_uri` the discovery document names.
    fn jwks_uri(&self) -> Result<String, OidcError> {
        self.discovery
            .as_ref()
            .map(|d| d.jwks_uri.clone())
            .ok_or_else(|| OidcError::JwksFetchFailed("no discovery document".to_string()))
    }

    /// Fetch the JWKS from `jwks_uri`.
    fn fetch_jwks(&self, jwks_uri: &str) -> Result<JwksCache, String> {
        let (status, body) = self.http_get(jwks_uri)?;
        if status != 200 {
            return Err(format!("status {status}"));
        }
        let body = body.ok_or_else(|| "empty response".to_string())?;
        let doc: JwksDocument =
            serde_json::from_slice(&body).map_err(|e| format!("invalid JSON: {e}"))?;
        Ok(JwksCache {
            keys: doc.keys,
            fetched_at: current_timestamp(),
        })
    }

    /// The document under `key` in the host cache, fetched again once it is
    /// older than `jwks_refresh_seconds`. Up to [`Self::max_age`], the copy
    /// serves without a fetch while another request fetches the
    /// document or for [`RETRY_SECS`] after a fetch failed, and serves when
    /// this request's fetch fails. Without a copy, a failure remembered is
    /// returned without a fetch.
    fn cached<T: Fetched>(
        &self,
        key: &str,
        fetch: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let now = current_timestamp();
        let age = |doc: &T| now.saturating_sub(doc.fetched_at());
        let held = shared_cache::get::<T>(key).filter(|doc| age(doc) < self.max_age());
        let state = || shared_cache::get::<FetchState>(&Self::fetch_key(key));
        let Some(doc) = held else {
            if let Some(FetchState::Failed { reason }) = state() {
                return Err(reason);
            }
            return self.fetch_and_keep(key, fetch);
        };
        if age(&doc) < self.jwks_refresh_seconds
            || matches!(
                state(),
                Some(FetchState::Running | FetchState::Failed { .. })
            )
        {
            return Ok(doc);
        }
        self.fetch_and_keep(key, fetch).or_else(|reason| {
            barbacane_plugin_sdk::log::warn(&format!(
                "oidc-auth: {key} could not be fetched again ({reason}); the copy fetched {} s ago serves",
                age(&doc)
            ));
            Ok(doc)
        })
    }

    /// Fetch the document under `key` and keep it in the host cache, with the
    /// fetch's state beside it.
    fn fetch_and_keep<T: Fetched>(
        &self,
        key: &str,
        fetch: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let state_key = Self::fetch_key(key);
        shared_cache::set(&state_key, &FetchState::Running, self.fetch_ttl());
        match fetch() {
            Ok(doc) => {
                shared_cache::set(key, &doc, self.cache_ttl());
                shared_cache::set(&state_key, &FetchState::Done, RETRY_SECS);
                Ok(doc)
            }
            Err(reason) => {
                let failed = FetchState::Failed {
                    reason: reason.clone(),
                };
                shared_cache::set(&state_key, &failed, RETRY_SECS);
                Err(reason)
            }
        }
    }

    /// Host cache key of the discovery document.
    fn discovery_key(&self) -> String {
        format!("discovery:{}", self.issuer_url)
    }

    /// Host cache key of the JWKS fetched from `jwks_uri`.
    fn jwks_key(jwks_uri: &str) -> String {
        format!("jwks:{jwks_uri}")
    }

    /// Host cache key of the state of the fetch of the document under `key`.
    fn fetch_key(key: &str) -> String {
        format!("fetch:{key}")
    }

    /// The age past which a copy of the discovery document or the JWKS no
    /// longer serves: twice `jwks_refresh_seconds`. Past the first period, a
    /// copy serves only when it cannot be fetched again.
    fn max_age(&self) -> u64 {
        self.jwks_refresh_seconds.saturating_mul(2)
    }

    /// How long the host cache keeps the discovery document and the JWKS.
    fn cache_ttl(&self) -> u32 {
        self.max_age().min(u64::from(u32::MAX)) as u32
    }

    /// How long a running fetch keeps other requests holding a copy from
    /// fetching: the HTTP timeout and a second.
    fn fetch_ttl(&self) -> u32 {
        (self.timeout.ceil().clamp(0.0, 3600.0) as u32).saturating_add(1)
    }

    /// Refresh the JWKS once on a `kid` miss (provider key rotation), unless
    /// it was fetched in the last 10 seconds or a fetch failed in the last
    /// [`RETRY_SECS`], so a stream of unknown-`kid` tokens can't hammer the
    /// provider's JWKS URI.
    fn refresh_jwks_on_miss(&mut self) -> Result<(), OidcError> {
        const MIN_REFRESH_ON_MISS_SECS: u64 = 10;
        let now = current_timestamp();
        let refreshed_recently = self
            .jwks_cache
            .as_ref()
            .is_some_and(|c| now.saturating_sub(c.fetched_at) < MIN_REFRESH_ON_MISS_SECS);
        if refreshed_recently {
            return Ok(());
        }
        let uri = self.jwks_uri()?;
        let key = Self::jwks_key(&uri);
        if let Some(FetchState::Failed { reason }) = shared_cache::get(&Self::fetch_key(&key)) {
            return Err(OidcError::JwksFetchFailed(reason));
        }
        let jwks = self
            .fetch_and_keep(&key, || self.fetch_jwks(&uri))
            .map_err(OidcError::JwksFetchFailed)?;
        self.jwks_cache = Some(jwks);
        Ok(())
    }

    /// Find a key in the JWKS by kid and algorithm compatibility.
    fn find_key(&self, kid: Option<&str>, alg: &str) -> Result<Jwk, OidcError> {
        let cache = self
            .jwks_cache
            .as_ref()
            .ok_or_else(|| OidcError::KeyNotFound("no JWKS cached".to_string()))?;

        let expected_kty = match alg {
            "RS256" | "RS384" | "RS512" => "RSA",
            "ES256" | "ES384" => "EC",
            "ML-DSA-44" | "ML-DSA-65" | "ML-DSA-87" => "AKP",
            "Ed25519" | "EdDSA" => "OKP",
            _ => return Err(OidcError::UnsupportedAlgorithm(alg.to_string())),
        };

        // Try to match by kid first.
        if let Some(kid) = kid {
            for key in &cache.keys {
                if key.kid.as_deref() == Some(kid) && key_is_compatible(key, expected_kty, alg) {
                    return Ok(key.clone());
                }
            }
            return Err(OidcError::KeyNotFound(kid.to_string()));
        }

        // No kid: only accept an *unambiguous* match. Picking the first of
        // several compatible keys lets a token be verified against an unintended
        // key after rotation (RFC 8725).
        let mut candidates = cache
            .keys
            .iter()
            .filter(|k| key_is_compatible(k, expected_kty, alg));
        match (candidates.next(), candidates.next()) {
            (Some(key), None) => Ok(key.clone()),
            (Some(_), Some(_)) => Err(OidcError::KeyNotFound(
                "ambiguous: multiple candidate keys and token has no kid".to_string(),
            )),
            _ => Err(OidcError::KeyNotFound("none".to_string())),
        }
    }

    /// Verify the JWT signature via host_verify_signature.
    fn verify_token_signature(
        &self,
        jwk: &Jwk,
        signing_input: &str,
        signature: &[u8],
        alg: &str,
    ) -> Result<(), OidcError> {
        let jwk_value = serde_json::to_value(jwk)
            .map_err(|e| OidcError::SignatureVerificationFailed(e.to_string()))?;

        let request = VerifyRequest {
            algorithm: alg.to_string(),
            jwk: jwk_value,
            message: signing_input.to_string(),
            signature: signature.to_vec(),
        };

        let request_json = serde_json::to_vec(&request)
            .map_err(|e| OidcError::SignatureVerificationFailed(e.to_string()))?;

        let result = unsafe {
            host_verify_signature(request_json.as_ptr() as i32, request_json.len() as i32)
        };

        match result {
            1 => Ok(()),
            0 => Err(OidcError::SignatureInvalid),
            _ => Err(OidcError::SignatureVerificationFailed(
                "host function error".to_string(),
            )),
        }
    }

    /// Validate JWT claims.
    fn validate_claims(&self, claims: &JwtClaims) -> Result<(), OidcError> {
        let now = current_timestamp();

        // Validate expiration. A token without one would be valid forever, so
        // it is refused (RFC 9068 section 2.2, OpenID Connect Core 2).
        let exp = claims.exp.ok_or(OidcError::MissingExpiration)?;
        if now > exp.saturating_add(self.clock_skew_seconds) {
            return Err(OidcError::TokenExpired);
        }

        // Validate not before
        if let Some(nbf) = claims.nbf {
            if now.saturating_add(self.clock_skew_seconds) < nbf {
                return Err(OidcError::TokenNotYetValid);
            }
        }

        // Validate issuer — use explicit override if set, otherwise discovery doc
        let expected_issuer = self
            .issuer_override
            .as_ref()
            .or(self.discovery.as_ref().map(|d| &d.issuer));
        if let Some(expected) = expected_issuer {
            match &claims.iss {
                Some(iss) if iss == expected => {}
                Some(_) => return Err(OidcError::InvalidIssuer),
                None => return Err(OidcError::InvalidIssuer),
            }
        }

        // Validate audience. When unset, a token minted for any relying party at
        // this issuer is accepted; `init` warned about it.
        if let Some(expected_aud) = &self.audience {
            match &claims.aud {
                Some(aud) if aud.contains(expected_aud) => {}
                _ => return Err(OidcError::InvalidAudience),
            }
        }

        Ok(())
    }

    /// Check if the token has all required scopes.
    fn check_scopes(&self, claims: &JwtClaims, required: &str) -> Result<(), OidcError> {
        let token_scopes: Vec<&str> = claims
            .scope
            .as_ref()
            .map(|s| s.split_whitespace().collect())
            .unwrap_or_default();

        for scope in required.split_whitespace() {
            if !token_scopes.contains(&scope) {
                return Err(OidcError::InsufficientScope);
            }
        }

        Ok(())
    }

    /// Extract consumer groups from a custom JWT claim.
    ///
    /// The claim path is resolved as a JSON Pointer (RFC 6901). A plain name
    /// like "roles" is normalized to "/roles". Supports both JSON arrays
    /// (`["admin", "editor"]`) and strings (split by `groups_claim_separator`
    /// if configured, otherwise treated as a single group).
    fn extract_groups_from_claim(&self, claims_value: &serde_json::Value) -> Option<String> {
        let claim_path = self.groups_claim.as_ref()?;

        let pointer = if claim_path.starts_with('/') {
            claim_path.clone()
        } else {
            format!("/{}", claim_path)
        };

        let value = claims_value.pointer(&pointer)?;

        match value {
            serde_json::Value::Array(arr) => {
                let names: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
                if names.is_empty() {
                    None
                } else {
                    Some(groups::encode(names))
                }
            }
            serde_json::Value::String(s) => {
                if let Some(sep) = &self.groups_claim_separator {
                    let names: Vec<&str> = s
                        .split(sep.as_str())
                        .map(|g| g.trim())
                        .filter(|g| !g.is_empty())
                        .collect();
                    if names.is_empty() {
                        None
                    } else {
                        Some(groups::encode(names))
                    }
                } else if s.is_empty() {
                    None
                } else {
                    // Without a separator, the whole string is one group.
                    Some(groups::encode([s]))
                }
            }
            _ => None,
        }
    }

    /// Make an HTTP GET request via the SDK HTTP helper.
    /// Returns (status, body) where body is read from the side-channel.
    fn http_get(&self, url: &str) -> Result<(u16, Option<Vec<u8>>), String> {
        let http_request = HttpRequest::new("GET", url.to_string())
            .header("accept", "application/json")
            .timeout_ms((self.timeout * 1000.0) as u64);

        let response = call(&http_request, None).map_err(|e| match e {
            HttpError::Unreachable | HttpError::Unsupported => "connection failed".to_string(),
            HttpError::Empty | HttpError::ReadFailed => "failed to read response".to_string(),
            HttpError::InvalidResponse => "invalid response format".to_string(),
            _ => "request failed".to_string(),
        })?;

        Ok((response.status, response.body))
    }

    /// Build the discovery URL from the issuer.
    #[cfg(test)]
    fn discovery_url(&self) -> String {
        format!(
            "{}/.well-known/openid-configuration",
            self.issuer_url.trim_end_matches('/')
        )
    }

    /// Generate error response.
    fn error_response(&self, error: &OidcError) -> Response {
        if let Some(detail) = error.detail() {
            barbacane_plugin_sdk::log::warn(&format!(
                "oidc-auth: {}: {detail}",
                error.description()
            ));
        }
        let status = error.status_code();
        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_string(),
            vec!["application/problem+json".to_string()],
        );

        // RFC 6750: WWW-Authenticate header, on the answers that challenge the client.
        if status != 503 {
            let www_auth = format!(
                "Bearer realm=\"api\", error=\"{}\", error_description=\"{}\"",
                error.as_str(),
                error.description()
            );
            headers.insert("www-authenticate".to_string(), vec![www_auth]);
        }

        let (error_type, title) = match status {
            403 => (
                "urn:barbacane:error:authorization-failed",
                "Authorization failed",
            ),
            503 => (
                "urn:barbacane:error:oidc-unavailable",
                "Service Unavailable",
            ),
            _ => (
                "urn:barbacane:error:authentication-failed",
                "Authentication failed",
            ),
        };

        let body = serde_json::json!({
            "type": error_type,
            "title": title,
            "status": status,
            "detail": error.description()
        });

        Response::new(status)
            .with_headers(headers)
            .with_body(body.to_string().into_bytes())
    }
}

// --- Host function declarations ---

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "barbacane")]
extern "C" {
    fn host_verify_signature(req_ptr: i32, req_len: i32) -> i32;
    fn host_get_unix_timestamp() -> u64;
}

#[cfg(not(target_arch = "wasm32"))]
unsafe fn host_verify_signature(_req_ptr: i32, _req_len: i32) -> i32 {
    -1
}

// --- Host cache ---

/// The discovery document and the JWKS, kept in the host cache across
/// requests: each request runs in a fresh instance, so a field of the plugin
/// does not outlive the request that set it. The host namespaces keys by
/// plugin and expires them after the TTL given at `set`.
mod shared_cache {
    use serde::{de::DeserializeOwned, Deserialize, Serialize};

    /// The host cache's entry shape; the value travels as the body.
    #[derive(Deserialize, Serialize)]
    struct Entry {
        status: u16,
        headers: std::collections::BTreeMap<String, String>,
        #[serde(with = "barbacane_plugin_sdk::types::base64_body")]
        body: Option<Vec<u8>>,
    }

    #[derive(Deserialize)]
    struct Lookup {
        hit: bool,
        entry: Option<Entry>,
    }

    /// The value stored under `key`, if present, unexpired and readable.
    pub fn get<T: DeserializeOwned>(key: &str) -> Option<T> {
        let len = host::get(key);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if host::read_result(&mut buf) != len {
            return None;
        }
        let lookup: Lookup = serde_json::from_slice(&buf).ok()?;
        if !lookup.hit {
            return None;
        }
        serde_json::from_slice(&lookup.entry?.body?).ok()
    }

    /// Store `value` under `key` for `ttl_secs`. A failure only costs a fetch.
    pub fn set<T: Serialize>(key: &str, value: &T, ttl_secs: u32) {
        let Ok(body) = serde_json::to_vec(value) else {
            return;
        };
        let entry = Entry {
            status: 200,
            headers: Default::default(),
            body: Some(body),
        };
        if let Ok(json) = serde_json::to_string(&entry) {
            host::set(key, &json, ttl_secs);
        }
    }

    #[cfg(target_arch = "wasm32")]
    mod host {
        #[link(wasm_import_module = "barbacane")]
        extern "C" {
            fn host_cache_get(key_ptr: i32, key_len: i32) -> i32;
            fn host_cache_set(
                key_ptr: i32,
                key_len: i32,
                entry_ptr: i32,
                entry_len: i32,
                ttl_secs: u32,
            ) -> i32;
            fn host_cache_read_result(buf_ptr: i32, buf_len: i32) -> i32;
        }

        pub fn get(key: &str) -> i32 {
            // SAFETY: the pointer and length describe `key`, which outlives the call.
            unsafe { host_cache_get(key.as_ptr() as i32, key.len() as i32) }
        }

        pub fn read_result(buf: &mut [u8]) -> i32 {
            // SAFETY: the host writes at most `buf.len()` bytes into `buf`.
            unsafe { host_cache_read_result(buf.as_mut_ptr() as i32, buf.len() as i32) }
        }

        pub fn set(key: &str, entry_json: &str, ttl_secs: u32) {
            // SAFETY: both pointers and lengths describe live string slices.
            unsafe {
                host_cache_set(
                    key.as_ptr() as i32,
                    key.len() as i32,
                    entry_json.as_ptr() as i32,
                    entry_json.len() as i32,
                    ttl_secs,
                );
            }
        }
    }

    /// A thread-local map in place of the host cache, for native unit tests.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) mod host {
        use std::cell::RefCell;
        use std::collections::HashMap;

        thread_local! {
            static CACHE: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
            static LAST: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }

        pub fn get(key: &str) -> i32 {
            let result = CACHE.with(|c| match c.borrow().get(key) {
                Some(entry) => format!(r#"{{"hit":true,"entry":{entry}}}"#),
                None => r#"{"hit":false}"#.to_string(),
            });
            let len = result.len() as i32;
            LAST.with(|l| *l.borrow_mut() = result.into_bytes());
            len
        }

        pub fn read_result(buf: &mut [u8]) -> i32 {
            LAST.with(|l| {
                let data = l.borrow();
                let len = data.len().min(buf.len());
                buf[..len].copy_from_slice(&data[..len]);
                len as i32
            })
        }

        pub fn set(key: &str, entry_json: &str, _ttl_secs: u32) {
            CACHE.with(|c| {
                c.borrow_mut()
                    .insert(key.to_string(), entry_json.to_string())
            });
        }

        #[cfg(test)]
        pub fn clear() {
            CACHE.with(|c| c.borrow_mut().clear());
        }
    }
}

// --- Time functions ---

#[cfg(target_arch = "wasm32")]
fn current_timestamp() -> u64 {
    unsafe { host_get_unix_timestamp() }
}

#[cfg(not(target_arch = "wasm32"))]
mod mock_time {
    use std::cell::Cell;

    thread_local! {
        static MOCK_TIMESTAMP: Cell<u64> = const { Cell::new(0) };
    }

    #[allow(dead_code)]
    pub fn set_mock_timestamp(ts: u64) {
        MOCK_TIMESTAMP.with(|c| c.set(ts));
    }

    pub fn current_timestamp() -> u64 {
        MOCK_TIMESTAMP.with(|c| c.get())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn current_timestamp() -> u64 {
    mock_time::current_timestamp()
}

// --- Tests ---

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_escape_cut_short_is_kept_as_written() {
        assert_eq!(
            percent_decode("access_token%A\u{e9}"),
            "access_token%A\u{e9}"
        );
        assert_eq!(percent_decode("%\u{e9}\u{e9}"), "%\u{e9}\u{e9}");
        assert_eq!(percent_decode("%+a"), "%+a");
        assert_eq!(percent_decode("a%41%2"), "aA%2");
        assert_eq!(percent_decode("caf%C3%A9"), "caf\u{e9}");
    }

    #[test]
    fn a_query_name_whose_escape_is_cut_short_is_forwarded() {
        let mut req =
            Request::new("GET", "/x").with_query("access_token%A\u{e9}=x&access_token=t&page=1");
        remove_query_token(&mut req);
        assert_eq!(req.query.as_deref(), Some("access_token%A\u{e9}=x&page=1"));
    }
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    /// A fresh instance (each request runs in one) reads the discovery document
    /// and the JWKS another instance stored in the host cache, without
    /// fetching: natively a fetch fails, so success proves the cache was used.
    #[test]
    fn a_fresh_instance_reuses_the_cached_discovery_and_jwks() {
        shared_cache::host::clear();
        mock_time::set_mock_timestamp(1_000);
        let first = create_test_config();
        let doc = DiscoveryDoc {
            issuer: first.issuer_url.clone(),
            jwks_uri: "https://idp.example/jwks".to_string(),
            fetched_at: 990,
        };
        shared_cache::set(&first.discovery_key(), &doc, first.cache_ttl());
        let jwks = JwksCache {
            keys: vec![],
            fetched_at: 990,
        };
        shared_cache::set(&OidcAuth::jwks_key(&doc.jwks_uri), &jwks, first.cache_ttl());

        let mut fresh = create_test_config();
        fresh
            .ensure_discovery()
            .expect("discovery from the host cache");
        fresh.ensure_jwks().expect("JWKS from the host cache");
        assert_eq!(fresh.jwks_cache.as_ref().map(|c| c.fetched_at), Some(990));

        // A copy older than jwks_refresh_seconds is fetched again. Natively
        // the fetch fails, so the copy serves and the failure is kept.
        mock_time::set_mock_timestamp(990 + fresh.jwks_refresh_seconds);
        let mut late = create_test_config();
        late.ensure_discovery()
            .expect("the discovery copy serves when the fetch fails");
        late.ensure_jwks()
            .expect("the JWKS copy serves when the fetch fails");
        assert!(matches!(
            fetch_state(&OidcAuth::jwks_key(&doc.jwks_uri)),
            Some(FetchState::Failed { .. })
        ));
    }

    /// The state of the fetch of the document under `key`.
    fn fetch_state(key: &str) -> Option<FetchState> {
        shared_cache::get(&OidcAuth::fetch_key(key))
    }

    /// A config whose discovery is done, and the host cache key of its JWKS.
    fn discovered_config() -> (OidcAuth, String) {
        let mut config = create_test_config();
        let jwks_uri = "https://idp.example/jwks".to_string();
        config.discovery = Some(DiscoveryDoc {
            issuer: config.issuer_url.clone(),
            jwks_uri: jwks_uri.clone(),
            fetched_at: 0,
        });
        (config, OidcAuth::jwks_key(&jwks_uri))
    }

    /// Past jwks_refresh_seconds, a copy serves without a fetch while another
    /// request fetches the document or after a fetch failed. Natively a fetch
    /// fails, so a state left as set proves no fetch was made.
    #[test]
    fn an_expired_copy_serves_without_a_fetch_while_one_runs_or_after_a_failure() {
        shared_cache::host::clear();
        let (config, key) = discovered_config();
        mock_time::set_mock_timestamp(1_000 + config.jwks_refresh_seconds);
        let copy = JwksCache {
            keys: vec![create_test_jwk_ec()],
            fetched_at: 1_000,
        };
        shared_cache::set(&key, &copy, config.cache_ttl());

        for state in [
            FetchState::Running,
            FetchState::Failed {
                reason: "earlier".to_string(),
            },
        ] {
            let expected = serde_json::to_string(&state).unwrap();
            shared_cache::set(&OidcAuth::fetch_key(&key), &state, RETRY_SECS);
            let mut request = discovered_config().0;
            request.ensure_jwks().expect("the copy serves");
            assert_eq!(request.jwks_cache.map(|c| c.fetched_at), Some(1_000));
            let after = serde_json::to_string(&fetch_state(&key)).unwrap();
            assert_eq!(after, expected, "no fetch was made");
        }

        // Once the last fetch succeeded, an expired copy is fetched again.
        shared_cache::set(&OidcAuth::fetch_key(&key), &FetchState::Done, RETRY_SECS);
        discovered_config()
            .0
            .ensure_jwks()
            .expect("the copy serves");
        assert!(matches!(
            fetch_state(&key),
            Some(FetchState::Failed { reason }) if reason == "connection failed"
        ));
    }

    /// Without a copy, a failed fetch is remembered: the requests that follow
    /// answer its reason without fetching.
    #[test]
    fn without_a_copy_a_failed_fetch_is_remembered() {
        shared_cache::host::clear();
        let (mut config, key) = discovered_config();
        let result = config.ensure_jwks();
        assert!(
            matches!(result, Err(OidcError::JwksFetchFailed(ref r)) if r == "connection failed")
        );
        assert!(matches!(fetch_state(&key), Some(FetchState::Failed { .. })));

        let remembered = FetchState::Failed {
            reason: "remembered".to_string(),
        };
        shared_cache::set(&OidcAuth::fetch_key(&key), &remembered, RETRY_SECS);
        let result = discovered_config().0.ensure_jwks();
        assert!(matches!(result, Err(OidcError::JwksFetchFailed(ref r)) if r == "remembered"));

        let mut fresh = create_test_config();
        shared_cache::set(
            &OidcAuth::fetch_key(&fresh.discovery_key()),
            &remembered,
            RETRY_SECS,
        );
        let result = fresh.ensure_discovery();
        assert!(matches!(result, Err(OidcError::DiscoveryFailed(ref r)) if r == "remembered"));

        // A kid miss does not fetch again while the failure is remembered.
        let (mut config, _) = discovered_config();
        config.jwks_cache = Some(JwksCache {
            keys: vec![],
            fetched_at: 0,
        });
        mock_time::set_mock_timestamp(1_000);
        let result = config.refresh_jwks_on_miss();
        assert!(matches!(result, Err(OidcError::JwksFetchFailed(ref r)) if r == "remembered"));
    }

    /// A copy twice jwks_refresh_seconds old does not serve.
    #[test]
    fn a_copy_past_the_stale_window_does_not_serve() {
        shared_cache::host::clear();
        let (mut config, key) = discovered_config();
        let copy = JwksCache {
            keys: vec![create_test_jwk_ec()],
            fetched_at: 1_000,
        };
        shared_cache::set(&key, &copy, config.cache_ttl());
        mock_time::set_mock_timestamp(1_000 + 2 * config.jwks_refresh_seconds - 1);
        discovered_config()
            .0
            .ensure_jwks()
            .expect("still within the window");
        shared_cache::host::clear();
        shared_cache::set(&key, &copy, config.cache_ttl());
        mock_time::set_mock_timestamp(1_000 + 2 * config.jwks_refresh_seconds);
        assert!(config.ensure_jwks().is_err(), "past the window");
    }

    #[test]
    fn a_discovery_document_naming_another_issuer_is_refused() {
        let mut config = create_test_config();
        assert!(config
            .check_discovered_issuer("https://auth.example.com")
            .is_ok());
        assert!(config
            .check_discovered_issuer("https://auth.example.com/")
            .is_ok());
        assert!(config
            .check_discovered_issuer("https://evil.example.com")
            .is_err());
        assert!(config
            .check_discovered_issuer("https://auth.example.com/other")
            .is_err());

        // A provider reached at `issuer_url` from the gateway names either the
        // URL it was reached by or the one its tokens carry, `issuer_override`.
        config.issuer_override = Some("http://localhost:8080/realms/x".to_string());
        assert!(config
            .check_discovered_issuer("http://localhost:8080/realms/x")
            .is_ok());
        assert!(config
            .check_discovered_issuer("https://auth.example.com")
            .is_ok());
        assert!(config
            .check_discovered_issuer("https://evil.example.com")
            .is_err());
    }

    fn create_test_config() -> OidcAuth {
        OidcAuth {
            issuer_url: "https://auth.example.com".to_string(),
            audience: None,
            required_scopes: None,
            clock_skew_seconds: 60,
            jwks_refresh_seconds: 300,
            issuer_override: None,
            timeout: 5.0,
            allow_query_token: false,
            groups_claim: None,
            groups_claim_separator: None,
            discovery: None,
            jwks_cache: None,
        }
    }

    fn create_test_jwt(header: &str, claims: &str) -> String {
        let header_b64 = URL_SAFE_NO_PAD.encode(header.as_bytes());
        let claims_b64 = URL_SAFE_NO_PAD.encode(claims.as_bytes());
        format!("{}.{}.sig", header_b64, claims_b64)
    }

    fn create_test_request(auth_value: Option<&str>) -> Request {
        let mut headers = BTreeMap::new();
        if let Some(value) = auth_value {
            headers.insert("authorization".to_string(), value.to_string());
        }
        Request::new("GET", "/test")
            .with_client_ip("127.0.0.1")
            .with_headers(headers)
    }

    fn create_test_jwk_rsa() -> Jwk {
        Jwk {
            kty: "RSA".to_string(),
            kid: Some("test-key-1".to_string()),
            alg: Some("RS256".to_string()),
            use_: Some("sig".to_string()),
            n: Some("0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6WeZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw".to_string()),
            e: Some("AQAB".to_string()),
            x: None,
            y: None,
            crv: None,
            public: None,
        }
    }

    fn create_test_jwk_ec() -> Jwk {
        Jwk {
            kty: "EC".to_string(),
            kid: Some("ec-key-1".to_string()),
            alg: Some("ES256".to_string()),
            use_: Some("sig".to_string()),
            n: None,
            e: None,
            x: Some("f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU".to_string()),
            y: Some("x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0".to_string()),
            crv: Some("P-256".to_string()),
            public: None,
        }
    }

    fn create_test_jwk_akp(kid: &str, alg: Option<&str>) -> Jwk {
        Jwk {
            kty: "AKP".to_string(),
            kid: Some(kid.to_string()),
            alg: alg.map(str::to_string),
            use_: Some("sig".to_string()),
            n: None,
            e: None,
            x: None,
            y: None,
            crv: None,
            public: Some("AAAA".to_string()),
        }
    }

    fn create_test_jwk_okp(kid: &str, crv: &str) -> Jwk {
        Jwk {
            kty: "OKP".to_string(),
            kid: Some(kid.to_string()),
            alg: None,
            use_: Some("sig".to_string()),
            n: None,
            e: None,
            x: Some("11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo".to_string()),
            y: None,
            crv: Some(crv.to_string()),
            public: None,
        }
    }

    /// An Ed25519 or EdDSA token selects an OKP key whose `crv` is Ed25519,
    /// never an Ed448 or X25519 key, nor another key type.
    #[test]
    fn find_key_selects_only_an_ed25519_okp_key() {
        let mut config = create_test_config();
        config.jwks_cache = Some(JwksCache {
            keys: vec![
                create_test_jwk_rsa(),
                create_test_jwk_okp("ed448", "Ed448"),
                create_test_jwk_okp("x25519", "X25519"),
                create_test_jwk_okp("ed25519", "Ed25519"),
            ],
            fetched_at: 1000,
        });
        for alg in ["Ed25519", "EdDSA"] {
            assert!(config.validate_algorithm(alg).is_ok(), "{alg}");
            assert_eq!(
                config.find_key(None, alg).unwrap().kid.as_deref(),
                Some("ed25519"),
                "{alg}"
            );
            for kid in ["ed448", "x25519", "test-key-1"] {
                assert!(config.find_key(Some(kid), alg).is_err(), "{alg} {kid}");
            }
        }
    }

    // --- Token extraction tests ---

    #[test]
    fn extract_token_valid_bearer() {
        let config = create_test_config();
        let req = create_test_request(Some("Bearer my.jwt.token"));
        let token = config.extract_token(&req).unwrap();
        assert_eq!(token, "my.jwt.token");
    }

    #[test]
    fn extract_token_case_insensitive() {
        let config = create_test_config();
        let req = create_test_request(Some("bearer my.jwt.token"));
        let token = config.extract_token(&req).unwrap();
        assert_eq!(token, "my.jwt.token");
    }

    #[test]
    fn extract_token_with_whitespace() {
        let config = create_test_config();
        let req = create_test_request(Some("Bearer  my.jwt.token  "));
        let token = config.extract_token(&req).unwrap();
        assert_eq!(token, "my.jwt.token");
    }

    #[test]
    fn extract_token_missing_header() {
        let config = create_test_config();
        let req = create_test_request(None);
        let result = config.extract_token(&req);
        assert!(matches!(result, Err(OidcError::MissingToken)));
    }

    #[test]
    fn extract_token_non_bearer_scheme() {
        let config = create_test_config();
        let req = create_test_request(Some("Basic dXNlcjpwYXNz"));
        let result = config.extract_token(&req);
        assert!(matches!(result, Err(OidcError::InvalidAuthHeader)));
    }

    #[test]
    fn extract_token_capitalized_header() {
        let config = create_test_config();
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            "Bearer cap.token.here".to_string(),
        );
        let req = Request::new("GET", "/test")
            .with_client_ip("127.0.0.1")
            .with_headers(headers);
        let token = config.extract_token(&req).unwrap();
        assert_eq!(token, "cap.token.here");
    }

    // --- Query parameter token tests (RFC 6750 §2.3) ---

    fn create_query_request(query: Option<&str>) -> Request {
        {
            let mut req = Request::new("GET", "/test").with_client_ip("127.0.0.1");
            req.query = query.map(|q| q.to_string());
            req
        }
    }

    #[test]
    fn extract_token_query_param_when_enabled() {
        let mut config = create_test_config();
        config.allow_query_token = true;
        let req = create_query_request(Some("access_token=my.jwt.token&foo=bar"));
        let token = config.extract_token(&req).unwrap();
        assert_eq!(token, "my.jwt.token");
    }

    #[test]
    fn extract_token_query_param_disabled_by_default() {
        let config = create_test_config();
        let req = create_query_request(Some("access_token=my.jwt.token"));
        let result = config.extract_token(&req);
        assert!(matches!(result, Err(OidcError::MissingToken)));
    }

    #[test]
    fn extract_token_header_takes_precedence_over_query() {
        let mut config = create_test_config();
        config.allow_query_token = true;
        let mut headers = BTreeMap::new();
        headers.insert(
            "authorization".to_string(),
            "Bearer header.token.here".to_string(),
        );
        let req = Request::new("GET", "/test")
            .with_query("access_token=query.token.here")
            .with_client_ip("127.0.0.1")
            .with_headers(headers);
        let token = config.extract_token(&req).unwrap();
        assert_eq!(token, "header.token.here");
    }

    #[test]
    fn extract_token_query_param_percent_encoded() {
        let mut config = create_test_config();
        config.allow_query_token = true;
        let req = create_query_request(Some("access_token=eyJ%2Btoken%3D"));
        let token = config.extract_token(&req).unwrap();
        assert_eq!(token, "eyJ+token=");
    }

    #[test]
    fn extract_token_query_param_empty_value() {
        let mut config = create_test_config();
        config.allow_query_token = true;
        let req = create_query_request(Some("access_token="));
        let result = config.extract_token(&req);
        assert!(matches!(result, Err(OidcError::MissingToken)));
    }

    #[test]
    fn extract_token_query_param_missing() {
        let mut config = create_test_config();
        config.allow_query_token = true;
        let req = create_query_request(Some("foo=bar&baz=qux"));
        let result = config.extract_token(&req);
        assert!(matches!(result, Err(OidcError::MissingToken)));
    }

    #[test]
    fn extract_token_query_param_no_query_string() {
        let mut config = create_test_config();
        config.allow_query_token = true;
        let req = create_query_request(None);
        let result = config.extract_token(&req);
        assert!(matches!(result, Err(OidcError::MissingToken)));
    }

    // --- JWT parsing tests ---

    #[test]
    fn parse_jwt_valid() {
        let config = create_test_config();
        let token = create_test_jwt(
            r#"{"alg":"RS256","typ":"JWT"}"#,
            r#"{"sub":"user123","iss":"test-issuer"}"#,
        );
        let parsed = config.parse_jwt(&token).unwrap();
        assert_eq!(parsed.header.alg, "RS256");
        assert_eq!(parsed.claims.sub, Some("user123".to_string()));
        assert_eq!(parsed.claims.iss, Some("test-issuer".to_string()));
    }

    /// A `scope` claim given as an array reads as the space-separated string,
    /// so the scope checks, the scope header and the groups see the same
    /// scopes; an array holding a token that is not one is refused.
    #[test]
    fn a_scope_claim_may_be_an_array_of_tokens() {
        let plugin = create_test_config();
        let token = create_test_jwt(
            r#"{"alg":"RS256","typ":"JWT"}"#,
            r#"{"sub":"alice","scope":["read","write","admin"]}"#,
        );
        let claims = plugin.parse_jwt(&token).unwrap().claims;
        assert_eq!(claims.scope.as_deref(), Some("read write admin"));
        assert!(plugin.check_scopes(&claims, "read write").is_ok());
        let req = plugin.admit(create_query_request(None), &claims);
        assert_eq!(req.headers["x-auth-scope"], "read write admin");
        assert_eq!(req.headers["x-auth-consumer-groups"], "read,write,admin");

        for scope in [r#"["read write"]"#, r#"["read",""]"#, r#"["read",1]"#] {
            let token = create_test_jwt(
                r#"{"alg":"RS256","typ":"JWT"}"#,
                &format!(r#"{{"sub":"alice","scope":{scope}}}"#),
            );
            assert!(
                matches!(plugin.parse_jwt(&token), Err(OidcError::InvalidJson)),
                "{scope}"
            );
        }
    }

    #[test]
    fn parse_jwt_wrong_number_of_parts() {
        let config = create_test_config();
        let result = config.parse_jwt("header.payload");
        assert!(matches!(result, Err(OidcError::MalformedToken)));
    }

    #[test]
    fn parse_jwt_invalid_base64() {
        let config = create_test_config();
        let result = config.parse_jwt("invalid!!!.payload.sig");
        assert!(matches!(result, Err(OidcError::InvalidBase64)));
    }

    #[test]
    fn parse_jwt_invalid_json() {
        let config = create_test_config();
        let header_b64 = URL_SAFE_NO_PAD.encode(b"not json");
        let claims_b64 = URL_SAFE_NO_PAD.encode(b"{}");
        let token = format!("{}.{}.sig", header_b64, claims_b64);
        let result = config.parse_jwt(&token);
        assert!(matches!(result, Err(OidcError::InvalidJson)));
    }

    // --- Algorithm validation tests ---

    #[test]
    fn validate_algorithm_rs256_allowed() {
        let config = create_test_config();
        assert!(config.validate_algorithm("RS256").is_ok());
    }

    #[test]
    fn validate_algorithm_es256_allowed() {
        let config = create_test_config();
        assert!(config.validate_algorithm("ES256").is_ok());
    }

    #[test]
    fn validate_algorithm_none_rejected() {
        let config = create_test_config();
        assert!(matches!(
            config.validate_algorithm("none"),
            Err(OidcError::UnsupportedAlgorithm(_))
        ));
    }

    #[test]
    fn validate_algorithm_hs256_rejected() {
        let config = create_test_config();
        assert!(matches!(
            config.validate_algorithm("HS256"),
            Err(OidcError::UnsupportedAlgorithm(_))
        ));
    }

    // --- Claims validation tests ---

    fn no_audience_warnings() -> u32 {
        NO_AUDIENCE_WARNINGS.with(|count| count.get())
    }

    /// A configuration without `audience` is warned about when `init` reads
    /// it, not on each request it validates.
    #[test]
    fn a_missing_audience_is_warned_about_once_per_configuration() {
        mock_time::set_mock_timestamp(1000);
        let before = no_audience_warnings();
        let _: OidcAuth =
            serde_json::from_str(r#"{"issuer_url": "https://auth.example.com"}"#).unwrap();
        let _: OidcAuth = serde_json::from_str(
            r#"{"issuer_url": "https://auth.example.com", "audience": "api"}"#,
        )
        .unwrap();
        assert_eq!(no_audience_warnings(), before + 1);

        let mut config = create_test_config();
        config.discovery = Some(DiscoveryDoc {
            issuer: "https://auth.example.com".to_string(),
            jwks_uri: "https://auth.example.com/.well-known/jwks.json".to_string(),
            fetched_at: 0,
        });
        let claims = JwtClaims {
            sub: Some("user123".to_string()),
            iss: Some("https://auth.example.com".to_string()),
            aud: Some(Audience::Single("any".to_string())),
            exp: Some(2000),
            nbf: Some(500),
            iat: Some(500),
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        for _ in 0..3 {
            assert!(config.validate_claims(&claims).is_ok());
        }
        assert_eq!(no_audience_warnings(), before + 1);
    }

    /// A provider whose discovery document or keys cannot be fetched is
    /// unavailable (503, no challenge), as the other auth plugins answer.
    #[test]
    fn an_unreachable_provider_is_503() {
        let config = create_test_config();
        for error in [
            OidcError::DiscoveryFailed("timeout".into()),
            OidcError::JwksFetchFailed("502".into()),
        ] {
            let response = config.error_response(&error);
            assert_eq!(response.status, 503);
            assert!(response.header("www-authenticate").is_none());
            let body: serde_json::Value =
                serde_json::from_slice(response.body.as_ref().unwrap()).unwrap();
            assert_eq!(body["type"], "urn:barbacane:error:oidc-unavailable");
        }
        let response = config.error_response(&OidcError::MissingToken);
        assert_eq!(response.status, 401);
        assert!(response.header("www-authenticate").is_some());
    }

    #[test]
    fn validate_claims_valid() {
        mock_time::set_mock_timestamp(1000);
        let mut config = create_test_config();
        config.discovery = Some(DiscoveryDoc {
            issuer: "https://auth.example.com".to_string(),
            jwks_uri: "https://auth.example.com/.well-known/jwks.json".to_string(),
            fetched_at: 0,
        });
        config.audience = Some("my-api".to_string());

        let claims = JwtClaims {
            sub: Some("user123".to_string()),
            iss: Some("https://auth.example.com".to_string()),
            aud: Some(Audience::Single("my-api".to_string())),
            exp: Some(2000),
            nbf: Some(500),
            iat: Some(500),
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(config.validate_claims(&claims).is_ok());
    }

    #[test]
    fn validate_claims_expired() {
        mock_time::set_mock_timestamp(2100);
        let config = create_test_config();

        let claims = JwtClaims {
            sub: None,
            iss: None,
            aud: None,
            exp: Some(2000),
            nbf: None,
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(matches!(
            config.validate_claims(&claims),
            Err(OidcError::TokenExpired)
        ));
    }

    #[test]
    fn validate_claims_not_yet_valid() {
        mock_time::set_mock_timestamp(400);
        let config = create_test_config();

        let claims = JwtClaims {
            sub: None,
            iss: None,
            aud: None,
            exp: Some(u64::MAX / 2),
            nbf: Some(500),
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(matches!(
            config.validate_claims(&claims),
            Err(OidcError::TokenNotYetValid)
        ));
    }

    #[test]
    fn validate_claims_issuer_override() {
        mock_time::set_mock_timestamp(1000);
        let mut config = create_test_config();
        // Discovery says internal URL, but override matches external URL
        config.discovery = Some(DiscoveryDoc {
            issuer: "http://mock-oauth:8080/barbacane".to_string(),
            jwks_uri: "http://mock-oauth:8080/barbacane/jwks".to_string(),
            fetched_at: 0,
        });
        config.issuer_override = Some("http://localhost:9099/barbacane".to_string());

        let claims = JwtClaims {
            sub: Some("user123".to_string()),
            iss: Some("http://localhost:9099/barbacane".to_string()),
            aud: None,
            exp: Some(2000),
            nbf: None,
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(config.validate_claims(&claims).is_ok());
    }

    #[test]
    fn validate_claims_wrong_issuer() {
        mock_time::set_mock_timestamp(1000);
        let mut config = create_test_config();
        config.discovery = Some(DiscoveryDoc {
            issuer: "https://auth.example.com".to_string(),
            jwks_uri: "https://auth.example.com/.well-known/jwks.json".to_string(),
            fetched_at: 0,
        });

        let claims = JwtClaims {
            sub: None,
            iss: Some("https://evil.example.com".to_string()),
            aud: None,
            exp: Some(u64::MAX / 2),
            nbf: None,
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(matches!(
            config.validate_claims(&claims),
            Err(OidcError::InvalidIssuer)
        ));
    }

    #[test]
    fn validate_claims_wrong_audience() {
        mock_time::set_mock_timestamp(1000);
        let mut config = create_test_config();
        config.audience = Some("my-api".to_string());

        let claims = JwtClaims {
            sub: None,
            iss: None,
            aud: Some(Audience::Single("other-api".to_string())),
            exp: Some(u64::MAX / 2),
            nbf: None,
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(matches!(
            config.validate_claims(&claims),
            Err(OidcError::InvalidAudience)
        ));
    }

    #[test]
    fn validate_claims_clock_skew() {
        mock_time::set_mock_timestamp(2050);
        let config = create_test_config();

        let claims = JwtClaims {
            sub: None,
            iss: None,
            aud: None,
            exp: Some(2000),
            nbf: None,
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        // 2050 > 2000 but 2050 <= 2000 + 60 (clock_skew) => still valid
        assert!(config.validate_claims(&claims).is_ok());
    }

    // --- Scope checking tests ---

    #[test]
    fn check_scopes_all_present() {
        let config = create_test_config();
        let claims = JwtClaims {
            sub: None,
            iss: None,
            aud: None,
            exp: None,
            nbf: None,
            iat: None,
            jti: None,
            scope: Some("read write admin".to_string()),
            extra: BTreeMap::new(),
        };
        assert!(config.check_scopes(&claims, "read write").is_ok());
    }

    #[test]
    fn check_scopes_missing_scope() {
        let config = create_test_config();
        let claims = JwtClaims {
            sub: None,
            iss: None,
            aud: None,
            exp: None,
            nbf: None,
            iat: None,
            jti: None,
            scope: Some("read".to_string()),
            extra: BTreeMap::new(),
        };
        assert!(matches!(
            config.check_scopes(&claims, "read write"),
            Err(OidcError::InsufficientScope)
        ));
    }

    #[test]
    fn check_scopes_no_scopes_on_token() {
        let config = create_test_config();
        let claims = JwtClaims {
            sub: None,
            iss: None,
            aud: None,
            exp: None,
            nbf: None,
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(matches!(
            config.check_scopes(&claims, "read"),
            Err(OidcError::InsufficientScope)
        ));
    }

    // --- Error response tests ---

    #[test]
    fn error_response_401() {
        let config = create_test_config();
        let error = OidcError::MissingToken;
        let response = config.error_response(&error);

        assert_eq!(response.status, 401);
        assert_eq!(
            response.header("content-type"),
            Some("application/problem+json")
        );
        assert!(response.headers.contains_key("www-authenticate"));

        let www_auth = response.header("www-authenticate").unwrap();
        assert!(www_auth.contains("error=\"missing_token\""));

        let body = response.body.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], 401);
        assert_eq!(json["type"], "urn:barbacane:error:authentication-failed");
    }

    #[test]
    fn error_response_403() {
        let config = create_test_config();
        let error = OidcError::InsufficientScope;
        let response = config.error_response(&error);

        assert_eq!(response.status, 403);
        let body = response.body.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["status"], 403);
        assert_eq!(json["type"], "urn:barbacane:error:authorization-failed");
    }

    #[test]
    fn token_content_never_reaches_the_challenge() {
        let config = create_test_config();
        let injected = "k\", error=\"none\", scope=\"admin";
        for error in [
            OidcError::KeyNotFound(injected.to_string()),
            OidcError::UnsupportedAlgorithm(injected.to_string()),
            OidcError::SignatureVerificationFailed(injected.to_string()),
        ] {
            let response = config.error_response(&error);
            let www_auth = &response.header("www-authenticate").unwrap();
            assert_eq!(
                www_auth,
                &format!(
                    "Bearer realm=\"api\", error=\"invalid_token\", error_description=\"{}\"",
                    error.description()
                )
            );
            let body = String::from_utf8(response.body.unwrap()).unwrap();
            assert!(!body.contains("admin"), "{body}");
        }
    }

    #[test]
    fn error_response_www_authenticate_header() {
        let config = create_test_config();
        let error = OidcError::TokenExpired;
        let response = config.error_response(&error);
        let www_auth = response.header("www-authenticate").unwrap();
        assert!(www_auth.contains("Bearer realm=\"api\""));
        assert!(www_auth.contains("error=\"invalid_token\""));
        assert!(www_auth.contains("Token has expired"));
    }

    // --- Config deserialization tests ---

    #[test]
    fn config_minimal() {
        let json = r#"{"issuer_url": "https://auth.example.com"}"#;
        let config: OidcAuth = serde_json::from_str(json).unwrap();
        assert_eq!(config.issuer_url, "https://auth.example.com");
        assert_eq!(config.clock_skew_seconds, 60);
        assert_eq!(config.jwks_refresh_seconds, 300);
        assert_eq!(config.timeout, 5.0);
        assert!(config.audience.is_none());
        assert!(config.required_scopes.is_none());
    }

    #[test]
    fn config_full() {
        let json = r#"{
            "issuer_url": "https://auth.example.com",
            "audience": "my-api",
            "required_scopes": "read write",
            "clock_skew_seconds": 120,
            "jwks_refresh_seconds": 600,
            "timeout": 10.0
        }"#;
        let config: OidcAuth = serde_json::from_str(json).unwrap();
        assert_eq!(config.audience, Some("my-api".to_string()));
        assert_eq!(config.required_scopes, Some("read write".to_string()));
        assert_eq!(config.clock_skew_seconds, 120);
        assert_eq!(config.jwks_refresh_seconds, 600);
        assert_eq!(config.timeout, 10.0);
    }

    #[test]
    fn config_empty_issuer_override_is_unset() {
        let json = r#"{"issuer_url": "https://auth.example.com", "issuer_override": ""}"#;
        let config: OidcAuth = serde_json::from_str(json).unwrap();
        assert!(config.issuer_override.is_none());
    }

    #[test]
    fn config_null_or_missing_issuer_override_is_unset() {
        for json in [
            r#"{"issuer_url": "https://auth.example.com", "issuer_override": null}"#,
            r#"{"issuer_url": "https://auth.example.com"}"#,
        ] {
            let config: OidcAuth = serde_json::from_str(json).unwrap();
            assert!(config.issuer_override.is_none(), "{json}");
        }
    }

    #[test]
    fn config_issuer_override_is_kept() {
        let json = r#"{"issuer_url": "https://auth.example.com", "issuer_override": "http://localhost:9099/x"}"#;
        let config: OidcAuth = serde_json::from_str(json).unwrap();
        assert_eq!(
            config.issuer_override.as_deref(),
            Some("http://localhost:9099/x")
        );
    }

    #[test]
    fn empty_issuer_override_checks_the_discovery_issuer() {
        mock_time::set_mock_timestamp(1000);
        let json = r#"{"issuer_url": "http://idp/realm", "issuer_override": ""}"#;
        let mut config: OidcAuth = serde_json::from_str(json).unwrap();
        config.discovery = Some(DiscoveryDoc {
            issuer: "http://idp/realm".to_string(),
            jwks_uri: "http://idp/realm/jwks".to_string(),
            fetched_at: 0,
        });
        let claims = |iss: &str| JwtClaims {
            sub: Some("user123".to_string()),
            iss: Some(iss.to_string()),
            aud: None,
            exp: Some(2000),
            nbf: None,
            iat: None,
            jti: None,
            scope: None,
            extra: BTreeMap::new(),
        };
        assert!(config.validate_claims(&claims("http://idp/realm")).is_ok());
        assert!(matches!(
            config.validate_claims(&claims("http://elsewhere/realm")),
            Err(OidcError::InvalidIssuer)
        ));
    }

    #[test]
    fn config_missing_required_field() {
        let json = r#"{"audience": "my-api"}"#;
        let result: Result<OidcAuth, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    // --- JWKS cache tests ---

    #[test]
    fn find_key_by_kid() {
        let mut config = create_test_config();
        config.jwks_cache = Some(JwksCache {
            keys: vec![create_test_jwk_rsa(), create_test_jwk_ec()],
            fetched_at: 1000,
        });

        let key = config.find_key(Some("test-key-1"), "RS256").unwrap();
        assert_eq!(key.kty, "RSA");
        assert_eq!(key.kid, Some("test-key-1".to_string()));
    }

    #[test]
    fn find_key_by_algorithm_no_kid() {
        let mut config = create_test_config();
        config.jwks_cache = Some(JwksCache {
            keys: vec![create_test_jwk_rsa(), create_test_jwk_ec()],
            fetched_at: 1000,
        });

        let key = config.find_key(None, "ES256").unwrap();
        assert_eq!(key.kty, "EC");
    }

    #[test]
    fn find_key_not_found() {
        let mut config = create_test_config();
        config.jwks_cache = Some(JwksCache {
            keys: vec![create_test_jwk_rsa()],
            fetched_at: 1000,
        });

        let result = config.find_key(Some("nonexistent-kid"), "RS256");
        assert!(matches!(result, Err(OidcError::KeyNotFound(_))));
    }

    // CR-3: a key whose declared `alg` differs from the token's `alg` must not
    // be selected, even when kty + kid would otherwise match.
    #[test]
    fn find_key_rejects_declared_alg_mismatch() {
        let mut config = create_test_config();
        let mut key = create_test_jwk_rsa(); // kid "test-key-1", alg RS256
        key.alg = Some("RS512".to_string());
        config.jwks_cache = Some(JwksCache {
            keys: vec![key],
            fetched_at: 1000,
        });
        // Token claims RS256 but the only key is declared for RS512 -> no match.
        assert!(matches!(
            config.find_key(Some("test-key-1"), "RS256"),
            Err(OidcError::KeyNotFound(_))
        ));
    }

    // CR-3: with no kid and more than one compatible key, selection is ambiguous
    // and must fail rather than pick the first.
    #[test]
    fn find_key_no_kid_ambiguous_is_rejected() {
        let mut config = create_test_config();
        let mut k1 = create_test_jwk_rsa();
        k1.kid = Some("a".to_string());
        let mut k2 = create_test_jwk_rsa();
        k2.kid = Some("b".to_string());
        config.jwks_cache = Some(JwksCache {
            keys: vec![k1, k2],
            fetched_at: 1000,
        });
        assert!(matches!(
            config.find_key(None, "RS256"),
            Err(OidcError::KeyNotFound(_))
        ));
    }

    /// A token without `exp` would be valid forever, so it is refused.
    #[test]
    fn a_token_without_an_expiration_is_refused() {
        let config = create_test_config();
        let claims: JwtClaims = serde_json::from_str(r#"{"sub": "alice"}"#).unwrap();
        assert!(matches!(
            config.validate_claims(&claims),
            Err(OidcError::MissingExpiration)
        ));
    }

    /// A header listing critical extensions is refused.
    #[test]
    fn a_critical_extension_is_refused() {
        let config = create_test_config();
        let header: JwtHeader =
            serde_json::from_str(r#"{"alg": "RS256", "crit": ["b64"]}"#).unwrap();
        assert!(matches!(
            config.validate_header(&header),
            Err(OidcError::UnsupportedCritical)
        ));
        let plain: JwtHeader = serde_json::from_str(r#"{"alg": "RS256"}"#).unwrap();
        assert!(config.validate_header(&plain).is_ok());
    }

    /// A token typed for another use (a logout token, a security event, a DPoP
    /// proof) is refused; an access token, typed or not, is not.
    #[test]
    fn a_token_typed_for_another_use_is_refused() {
        let config = create_test_config();
        for typ in [
            "logout+jwt",
            "secevent+jwt",
            "dpop+jwt",
            "application/token-introspection+jwt",
            "Logout+JWT",
        ] {
            let header: JwtHeader =
                serde_json::from_str(&format!(r#"{{"alg": "RS256", "typ": "{typ}"}}"#)).unwrap();
            assert!(
                matches!(
                    config.validate_header(&header),
                    Err(OidcError::WrongTokenType)
                ),
                "{typ}"
            );
        }
        for header in [
            r#"{"alg": "RS256"}"#,
            r#"{"alg": "RS256", "typ": "JWT"}"#,
            r#"{"alg": "RS256", "typ": "at+jwt"}"#,
            r#"{"alg": "RS256", "typ": "application/at+jwt"}"#,
        ] {
            let header: JwtHeader = serde_json::from_str(header).unwrap();
            assert!(config.validate_header(&header).is_ok(), "{header:?}");
        }
    }

    #[test]
    fn ml_dsa_algorithms_are_accepted() {
        let config = create_test_config();
        for alg in ["ML-DSA-44", "ML-DSA-65", "ML-DSA-87"] {
            assert!(config.validate_algorithm(alg).is_ok(), "{alg}");
        }
        assert!(config.validate_algorithm("ml-dsa-65").is_err());
    }

    /// An AKP key verifies only the ML-DSA parameter set its `alg` names, and
    /// one without `alg` verifies nothing (RFC 9964).
    #[test]
    fn find_key_selects_an_akp_key_by_its_alg() {
        let mut config = create_test_config();
        config.jwks_cache = Some(JwksCache {
            keys: vec![
                create_test_jwk_rsa(),
                create_test_jwk_akp("mldsa-44", Some("ML-DSA-44")),
                create_test_jwk_akp("mldsa-65", Some("ML-DSA-65")),
                create_test_jwk_akp("no-alg", None),
            ],
            fetched_at: 1000,
        });
        assert_eq!(
            config.find_key(None, "ML-DSA-65").unwrap().kid.as_deref(),
            Some("mldsa-65")
        );
        assert_eq!(
            config
                .find_key(Some("mldsa-44"), "ML-DSA-44")
                .unwrap()
                .kid
                .as_deref(),
            Some("mldsa-44")
        );
        for (kid, alg) in [
            (Some("mldsa-65"), "ML-DSA-87"),
            (Some("no-alg"), "ML-DSA-65"),
            (Some("test-key-1"), "ML-DSA-65"),
            (None, "ML-DSA-87"),
        ] {
            assert!(
                matches!(config.find_key(kid, alg), Err(OidcError::KeyNotFound(_))),
                "{kid:?} {alg}"
            );
        }
    }

    // --- Discovery URL test ---

    #[test]
    fn discovery_url_construction() {
        let config = create_test_config();
        assert_eq!(
            config.discovery_url(),
            "https://auth.example.com/.well-known/openid-configuration"
        );
    }

    #[test]
    fn discovery_url_strips_trailing_slash() {
        let mut config = create_test_config();
        config.issuer_url = "https://auth.example.com/".to_string();
        assert_eq!(
            config.discovery_url(),
            "https://auth.example.com/.well-known/openid-configuration"
        );
    }

    // --- Audience tests ---

    #[test]
    fn audience_single_contains() {
        let aud = Audience::Single("api.example.com".to_string());
        assert!(aud.contains("api.example.com"));
        assert!(!aud.contains("other.example.com"));
    }

    #[test]
    fn audience_multiple_contains() {
        let aud = Audience::Multiple(vec![
            "api.example.com".to_string(),
            "admin.example.com".to_string(),
        ]);
        assert!(aud.contains("api.example.com"));
        assert!(aud.contains("admin.example.com"));
        assert!(!aud.contains("other.example.com"));
    }

    // --- Response passthrough test ---

    #[test]
    fn on_response_passthrough() {
        let mut config = create_test_config();
        let response = Response::new(200).with_body(b"test body".to_vec());

        let result = config.on_response(response.clone());
        assert_eq!(result.status, response.status);
        assert_eq!(result.body, response.body);
    }

    // --- Error type tests ---

    #[test]
    fn error_status_codes() {
        assert_eq!(OidcError::MissingToken.status_code(), 401);
        assert_eq!(OidcError::InvalidAuthHeader.status_code(), 401);
        assert_eq!(OidcError::TokenExpired.status_code(), 401);
        assert_eq!(OidcError::SignatureInvalid.status_code(), 401);
        assert_eq!(OidcError::InsufficientScope.status_code(), 403);
    }

    #[test]
    fn error_as_str() {
        assert_eq!(OidcError::MissingToken.as_str(), "missing_token");
        assert_eq!(OidcError::InvalidAuthHeader.as_str(), "invalid_request");
        assert_eq!(OidcError::TokenExpired.as_str(), "invalid_token");
        assert_eq!(OidcError::InsufficientScope.as_str(), "insufficient_scope");
        assert_eq!(
            OidcError::DiscoveryFailed("test".to_string()).as_str(),
            "server_error"
        );
    }

    // --- groups_claim tests ---

    /// Claims with a subject, a scope and the extra claims given.
    fn claims_of(scope: Option<&str>, extra: serde_json::Value) -> JwtClaims {
        JwtClaims {
            sub: Some("alice".to_string()),
            iss: None,
            aud: None,
            exp: None,
            nbf: None,
            iat: None,
            jti: None,
            scope: scope.map(str::to_string),
            extra: serde_json::from_value(extra).expect("an object"),
        }
    }

    /// An admitted request carries the subject as the consumer, the scope,
    /// and the groups: from the scope by default.
    #[test]
    fn an_admitted_request_carries_the_identity_and_the_scope_groups() {
        let plugin = create_test_config_with_groups_claim(None, None);
        // An identity an earlier plugin set does not survive.
        let mut earlier = Request::new("GET", "/");
        earlier.headers.insert(
            "x-auth-key-id".to_string(),
            "another-plugins-key".to_string(),
        );
        let req = plugin.admit(
            earlier,
            &claims_of(Some("read write admin"), serde_json::json!({})),
        );
        assert!(!req.headers.contains_key("x-auth-key-id"));
        assert_eq!(req.headers["x-auth-sub"], "alice");
        assert_eq!(req.headers["x-auth-consumer"], "alice");
        assert_eq!(req.headers["x-auth-scope"], "read write admin");
        assert_eq!(req.headers["x-auth-consumer-groups"], "read,write,admin");
    }

    /// With `allow_query_token`, the query token is not forwarded upstream.
    #[test]
    fn the_query_token_is_not_forwarded() {
        let mut plugin = create_test_config();
        let claims = claims_of(None, serde_json::json!({}));
        let req = plugin.admit(create_query_request(Some("access_token=t&page=2")), &claims);
        assert_eq!(req.query.as_deref(), Some("access_token=t&page=2"));

        plugin.allow_query_token = true;
        for (query, forwarded) in [
            ("access_token=t", None),
            ("page=2&access_token=t&sort=asc", Some("page=2&sort=asc")),
            ("access%5Ftoken=t&page=2", Some("page=2")),
        ] {
            let req = plugin.admit(create_query_request(Some(query)), &claims);
            assert_eq!(req.query.as_deref(), forwarded, "{query}");
        }
    }

    /// `groups_claim` replaces the scope's groups; the scope header stays.
    #[test]
    fn groups_claim_replaces_the_scope_groups() {
        let plugin = create_test_config_with_groups_claim(Some("roles"), None);
        let req = plugin.admit(
            Request::new("GET", "/"),
            &claims_of(
                Some("read write"),
                serde_json::json!({"roles": ["admin", "moderator"]}),
            ),
        );
        assert_eq!(req.headers["x-auth-scope"], "read write");
        assert_eq!(req.headers["x-auth-consumer-groups"], "admin,moderator");
    }

    fn create_test_config_with_groups_claim(
        groups_claim: Option<&str>,
        groups_claim_separator: Option<&str>,
    ) -> OidcAuth {
        OidcAuth {
            issuer_url: "https://auth.example.com".to_string(),
            audience: None,
            required_scopes: None,
            clock_skew_seconds: 60,
            jwks_refresh_seconds: 300,
            issuer_override: None,
            timeout: 5.0,
            allow_query_token: false,
            groups_claim: groups_claim.map(|s| s.to_string()),
            groups_claim_separator: groups_claim_separator.map(|s| s.to_string()),
            discovery: None,
            jwks_cache: None,
        }
    }

    #[test]
    fn groups_claim_from_array() {
        let config = create_test_config_with_groups_claim(Some("roles"), None);
        let claims_value = serde_json::json!({"sub": "user1", "roles": ["admin", "editor"]});
        let groups = config.extract_groups_from_claim(&claims_value);
        assert_eq!(groups.as_deref(), Some("admin,editor"));
    }

    #[test]
    fn groups_claim_nested_pointer() {
        let config = create_test_config_with_groups_claim(Some("/realm_access/roles"), None);
        let claims_value =
            serde_json::json!({"sub": "user1", "realm_access": {"roles": ["admin"]}});
        let groups = config.extract_groups_from_claim(&claims_value);
        assert_eq!(groups.as_deref(), Some("admin"));
    }

    #[test]
    fn groups_claim_string_with_separator() {
        let config = create_test_config_with_groups_claim(Some("roles"), Some("|"));
        let claims_value = serde_json::json!({"sub": "user1", "roles": "admin|editor"});
        let groups = config.extract_groups_from_claim(&claims_value);
        assert_eq!(groups.as_deref(), Some("admin,editor"));
    }

    #[test]
    fn groups_claim_string_no_separator() {
        let config = create_test_config_with_groups_claim(Some("roles"), None);
        let claims_value = serde_json::json!({"sub": "user1", "roles": "admin"});
        let groups = config.extract_groups_from_claim(&claims_value);
        assert_eq!(groups.as_deref(), Some("admin"));
    }

    #[test]
    fn groups_claim_names_with_commas_stay_one_group() {
        let config = create_test_config_with_groups_claim(Some("roles"), None);
        let dn = "cn=ops,ou=groups,dc=example,dc=org";
        for claim in [serde_json::json!(dn), serde_json::json!([dn, "viewer"])] {
            let claims_value = serde_json::json!({"sub": "user1", "roles": claim});
            let groups = config.extract_groups_from_claim(&claims_value).unwrap();
            assert_eq!(groups::decode(&groups)[0], dn);
        }
    }

    #[test]
    fn groups_claim_missing_claim_no_header() {
        let config = create_test_config_with_groups_claim(Some("roles"), None);
        let claims_value = serde_json::json!({"sub": "user1", "scope": "read"});
        let groups = config.extract_groups_from_claim(&claims_value);
        assert!(groups.is_none());
    }
}
