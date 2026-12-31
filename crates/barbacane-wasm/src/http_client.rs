//! HTTP client for outbound requests from WASM plugins.
//!
//! Provides connection pooling, TLS, timeouts, and endpoint pools with
//! per-endpoint health (ADR-0035).

use std::collections::HashMap;

use barbacane_plugin_sdk::types::ResponseHeaders;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use reqwest::{Certificate, Client, Identity};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::balancer::{endpoint_id, Balancer, Endpoint};
use crate::circuit_breaker::CircuitState;
use barbacane_plugin_sdk::types::base64_body;

/// TLS configuration for upstream mTLS connections.
///
/// An empty path, such as an `env://` reference to an empty variable, is no
/// path, so one artifact can leave a setting to the deployment.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TlsConfig {
    /// Path to PEM-encoded client certificate.
    #[serde(default, deserialize_with = "non_empty_path")]
    pub client_cert: Option<PathBuf>,
    /// Path to PEM-encoded client private key.
    #[serde(default, deserialize_with = "non_empty_path")]
    pub client_key: Option<PathBuf>,
    /// Path to PEM-encoded CA certificate for server verification.
    #[serde(default, deserialize_with = "non_empty_path")]
    pub ca: Option<PathBuf>,
}

fn non_empty_path<'de, D>(deserializer: D) -> Result<Option<PathBuf>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let path = Option::<PathBuf>::deserialize(deserializer)?;
    Ok(path.filter(|p| !p.as_os_str().is_empty()))
}

impl TlsConfig {
    /// Returns true if any TLS configuration is specified.
    pub fn is_configured(&self) -> bool {
        self.client_cert.is_some() || self.client_key.is_some() || self.ca.is_some()
    }

    /// Validate that if client_cert is set, client_key must also be set (and vice versa).
    pub fn validate(&self) -> Result<(), TlsConfigError> {
        match (&self.client_cert, &self.client_key) {
            (Some(_), None) => Err(TlsConfigError::MissingClientKey),
            (None, Some(_)) => Err(TlsConfigError::MissingClientCert),
            _ => Ok(()),
        }
    }

    /// Create a cache key for this TLS configuration.
    fn cache_key(&self) -> TlsCacheKey {
        TlsCacheKey {
            client_cert: self.client_cert.clone(),
            client_key: self.client_key.clone(),
            ca: self.ca.clone(),
        }
    }
}

/// TLS configuration errors.
#[derive(Debug, Error)]
pub enum TlsConfigError {
    #[error("client_cert specified but client_key is missing")]
    MissingClientKey,
    #[error("client_key specified but client_cert is missing")]
    MissingClientCert,
    #[error("failed to read certificate file: {0}")]
    ReadCertificate(#[source] std::io::Error),
    #[error("failed to read key file: {0}")]
    ReadKey(#[source] std::io::Error),
    #[error("failed to read CA file: {0}")]
    ReadCa(#[source] std::io::Error),
    #[error("failed to parse PEM identity: {0}")]
    ParseIdentity(#[source] reqwest::Error),
    #[error("failed to parse CA certificate: {0}")]
    ParseCaCert(#[source] reqwest::Error),
    #[error("TLS file {path}: {reason}")]
    Path { path: String, reason: String },
}

/// Cache key for TLS-configured clients.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TlsCacheKey {
    client_cert: Option<PathBuf>,
    client_key: Option<PathBuf>,
    ca: Option<PathBuf>,
}

impl Hash for TlsCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.client_cert.hash(state);
        self.client_key.hash(state);
        self.ca.hash(state);
    }
}

/// The runtime plugin HTTP calls run on, shared by every clone of a client.
/// A connection's task runs on the runtime that opened it, so the pooled
/// connections live as long as this runtime does.
struct CallRuntime(Option<tokio::runtime::Runtime>);

impl Drop for CallRuntime {
    /// Hand the runtime to tokio's background shutdown: dropping it blocks
    /// until its workers stop, which tokio refuses in an async context, and
    /// the last clone of a client can be dropped anywhere.
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

/// Worker threads of a client's runtime. They run the connections' socket
/// I/O; each call's own future runs on the thread that waits for it.
fn call_runtime_workers() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4))
}

/// The longest a streamed response may last in all. Each wait for its
/// headers and for its body data is bounded by the call's timeout; this bounds
/// a stream that keeps sending.
pub const STREAM_MAX_DURATION: Duration = Duration::from_secs(24 * 60 * 60);

/// HTTP client with connection pooling and endpoint pools.
#[derive(Clone)]
pub struct HttpClient {
    /// Default client (no mTLS).
    client: Client,
    runtime: Arc<CallRuntime>,
    /// Cached clients with specific TLS configurations.
    tls_clients: Arc<RwLock<HashMap<TlsCacheKey, Client>>>,
    /// Base config for creating new clients.
    base_config: HttpClientConfig,
    /// Rotation and health of endpoint pools, shared across artifact reloads.
    balancer: Arc<Balancer>,
    default_timeout: Duration,
    allow_plaintext: bool,
}

impl HttpClient {
    /// Create a new HTTP client.
    pub fn new(config: HttpClientConfig) -> Result<Self, HttpClientError> {
        Self::with_balancer(config, Arc::new(Balancer::default()))
    }

    /// Create a client that keeps pool state in `balancer`, which a gateway
    /// hands from one artifact to the next.
    pub fn with_balancer(
        config: HttpClientConfig,
        balancer: Arc<Balancer>,
    ) -> Result<Self, HttpClientError> {
        let client = Client::builder()
            .pool_max_idle_per_host(config.pool_max_idle_per_host)
            .pool_idle_timeout(config.pool_idle_timeout)
            .connect_timeout(config.connect_timeout)
            .timeout(config.default_timeout)
            // Disable redirect following: a permitted host could otherwise 3xx
            // to an internal/metadata target, bypassing the SSRF guard below.
            .redirect(reqwest::redirect::Policy::none())
            // No proxy from the environment: through a proxy, the resolver
            // below would vet only the proxy's address, not the target's.
            .no_proxy()
            // Enforce the SSRF guard at connect-time resolution to close the
            // DNS-rebinding TOCTOU window.
            .dns_resolver(Arc::new(GuardedResolver {
                allow_internal: config.allow_internal_egress,
            }))
            .build()
            .map_err(HttpClientError::BuildError)?;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(call_runtime_workers())
            .thread_name("plugin-http")
            .enable_all()
            .build()
            .map_err(HttpClientError::Runtime)?;

        let default_timeout = config.default_timeout;
        let allow_plaintext = config.allow_plaintext;

        Ok(Self {
            client,
            runtime: Arc::new(CallRuntime(Some(runtime))),
            tls_clients: Arc::new(RwLock::new(HashMap::new())),
            base_config: config,
            balancer,
            default_timeout,
            allow_plaintext,
        })
    }

    /// The runtime a host function runs this client's calls on, with
    /// `block_on` from a thread outside any runtime. The connections it opens
    /// stay usable after the call.
    pub fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime
            .0
            .as_ref()
            .expect("the runtime is taken only while dropping")
    }

    /// Get or create a client with the specified TLS configuration.
    fn get_or_create_tls_client(&self, tls_config: &TlsConfig) -> Result<Client, HttpClientError> {
        let cache_key = tls_config.cache_key();

        // Check if we already have a client for this config
        {
            let clients = self.tls_clients.read();
            if let Some(client) = clients.get(&cache_key) {
                return Ok(client.clone());
            }
        }

        // Create a new client with TLS config
        let client = self.build_tls_client(tls_config)?;

        // Cache it
        {
            let mut clients = self.tls_clients.write();
            clients.insert(cache_key, client.clone());
        }

        Ok(client)
    }

    /// Build a new client with the specified TLS configuration.
    fn build_tls_client(&self, tls_config: &TlsConfig) -> Result<Client, HttpClientError> {
        tls_config.validate().map_err(HttpClientError::TlsConfig)?;

        let mut builder = Client::builder()
            .pool_max_idle_per_host(self.base_config.pool_max_idle_per_host)
            .pool_idle_timeout(self.base_config.pool_idle_timeout)
            .connect_timeout(self.base_config.connect_timeout)
            .timeout(self.base_config.default_timeout)
            .redirect(reqwest::redirect::Policy::none())
            // No proxy from the environment, as in `with_balancer`.
            .no_proxy()
            // Enforce the SSRF guard at connect-time resolution (DNS-rebinding).
            .dns_resolver(Arc::new(GuardedResolver {
                allow_internal: self.base_config.allow_internal_egress,
            }));

        // Every file is read from under BARBACANE_SECRETS_DIR, as a `file://`
        // secret is: a plugin config cannot name an arbitrary file.
        let confine = |path: &PathBuf| {
            let shown = path.display().to_string();
            crate::secrets::confine_secret_path(&shown).map_err(|e| {
                HttpClientError::TlsConfig(TlsConfigError::Path {
                    path: shown,
                    reason: e.to_string(),
                })
            })
        };

        // Add client certificate (mTLS)
        if let (Some(cert_path), Some(key_path)) = (&tls_config.client_cert, &tls_config.client_key)
        {
            let cert_path = confine(cert_path)?;
            let key_path = confine(key_path)?;
            let cert_pem = std::fs::read(cert_path)
                .map_err(|e| HttpClientError::TlsConfig(TlsConfigError::ReadCertificate(e)))?;
            let key_pem = std::fs::read(key_path)
                .map_err(|e| HttpClientError::TlsConfig(TlsConfigError::ReadKey(e)))?;

            // Combine cert and key for Identity::from_pem
            let mut pem = cert_pem;
            pem.extend_from_slice(&key_pem);

            let identity = Identity::from_pem(&pem)
                .map_err(|e| HttpClientError::TlsConfig(TlsConfigError::ParseIdentity(e)))?;

            builder = builder.identity(identity);
        }

        // A configured CA is the only one the upstream's certificate is
        // verified against: the built-in roots are not trusted alongside it.
        if let Some(ca_path) = &tls_config.ca {
            let ca_path = confine(ca_path)?;
            let ca_pem = std::fs::read(ca_path)
                .map_err(|e| HttpClientError::TlsConfig(TlsConfigError::ReadCa(e)))?;

            let ca_cert = Certificate::from_pem(&ca_pem)
                .map_err(|e| HttpClientError::TlsConfig(TlsConfigError::ParseCaCert(e)))?;

            builder = builder
                .tls_built_in_root_certs(false)
                .add_root_certificate(ca_cert);
        }

        builder.build().map_err(HttpClientError::BuildError)
    }

    /// Make an HTTP request.
    pub async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpClientError> {
        self.call_with_tls(request, None).await
    }

    /// Send a streaming HTTP request and return the raw upstream response.
    ///
    /// Applies the same URL validation and plaintext checks as `call`, but
    /// returns the `reqwest::Response` directly so the caller can stream the
    /// response body chunk by chunk (e.g. via `bytes_stream()`).
    pub async fn stream_raw(
        &self,
        request: HttpRequest,
        tls_config: Option<&TlsConfig>,
    ) -> Result<reqwest::Response, HttpClientError> {
        let url = request
            .url
            .parse::<reqwest::Url>()
            .map_err(|e| HttpClientError::InvalidUrl(e.to_string()))?;

        if url.scheme() == "http" && !self.allow_plaintext {
            return Err(HttpClientError::PlaintextNotAllowed);
        }

        let timeout = request.timeout.unwrap_or(self.default_timeout);
        let started = std::time::Instant::now();

        // SSRF guard: reject internal/loopback/link-local/metadata targets. Its
        // name resolution counts against the request's timeout.
        tokio::time::timeout(
            timeout,
            ssrf_guard(&url, self.base_config.allow_internal_egress),
        )
        .await
        .map_err(|_| HttpClientError::Timeout)??;
        let timeout = timeout.saturating_sub(started.elapsed());

        let method = request
            .method
            .parse::<reqwest::Method>()
            .map_err(|e| HttpClientError::InvalidMethod(e.to_string()))?;

        let client = match tls_config {
            Some(tls) if tls.is_configured() => self.get_or_create_tls_client(tls)?,
            _ => self.client.clone(),
        };
        // `timeout` bounds the wait for the response's headers; the caller
        // bounds each wait for body data with it, so a long stream that keeps
        // sending is not cut. The client's own timeout would cover the body,
        // so the request carries STREAM_MAX_DURATION instead.
        let mut req_builder = with_plugin_headers(
            client.request(method, url).timeout(STREAM_MAX_DURATION),
            &request.headers,
        );

        if let Some(body) = request.body {
            req_builder = req_builder.body(body);
        }

        let sent = tokio::time::timeout(timeout, req_builder.send())
            .await
            .map_err(|_| HttpClientError::Timeout)?;
        match sent {
            Ok(response) => Ok(response),
            Err(e) => {
                if e.is_timeout() {
                    Err(HttpClientError::Timeout)
                } else if e.is_connect() {
                    Err(HttpClientError::ConnectionFailed(with_causes(&e)))
                } else {
                    Err(HttpClientError::RequestFailed(with_causes(&e)))
                }
            }
        }
    }

    /// The timeout of a call that asks for none.
    pub fn default_timeout(&self) -> Duration {
        self.default_timeout
    }

    /// Make an HTTP request with optional TLS configuration for mTLS.
    pub async fn call_with_tls(
        &self,
        request: HttpRequest,
        tls_config: Option<&TlsConfig>,
    ) -> Result<HttpResponse, HttpClientError> {
        let method = request
            .method
            .parse::<reqwest::Method>()
            .map_err(|e| HttpClientError::InvalidMethod(e.to_string()))?;
        let timeout = request.timeout.unwrap_or(self.default_timeout);
        let body = request.body.map(bytes::Bytes::from);
        self.attempt(
            &method,
            &request.url,
            &request.headers,
            body,
            timeout,
            tls_config,
        )
        .await
        .map_err(|(error, _)| error)
    }

    /// Send a request to one endpoint of `pool` (ADR-0035) and return the
    /// outcome with the endpoint that produced it, as [`endpoint_id`] shows it.
    ///
    /// `request.url` holds the path and query; the selected endpoint's URL is
    /// put in front of it. A request that never reached its endpoint is sent to
    /// the next one whatever its method; one that was sent and answered `502`,
    /// `503` or `504`, or not answered in time, only when its method is
    /// idempotent. At most `retries` extra attempts are made (no more than the
    /// pool has other endpoints), all within the request's timeout.
    pub async fn pool_call(
        &self,
        request: HttpRequest,
        pool: &[Endpoint],
        retries: u32,
        tls_config: Option<&TlsConfig>,
        metrics: Option<&barbacane_telemetry::MetricsRegistry>,
    ) -> (Result<HttpResponse, HttpClientError>, Option<String>) {
        let method = match request.method.parse::<reqwest::Method>() {
            Ok(m) => m,
            Err(e) => return (Err(HttpClientError::InvalidMethod(e.to_string())), None),
        };
        let idempotent = matches!(
            method,
            reqwest::Method::GET
                | reqwest::Method::HEAD
                | reqwest::Method::OPTIONS
                | reqwest::Method::TRACE
                | reqwest::Method::PUT
                | reqwest::Method::DELETE
        );
        let deadline = Instant::now() + request.timeout.unwrap_or(self.default_timeout);
        let retries = retries.min(pool.len().saturating_sub(1) as u32);
        let body = request.body.map(bytes::Bytes::from);
        let path = if request.url.starts_with('/') {
            request.url.clone()
        } else {
            format!("/{}", request.url)
        };

        if let Some(m) = metrics {
            record_circuit_states(&self.balancer, pool, m);
        }
        let mut tried = Vec::new();
        let mut last: (Result<HttpResponse, HttpClientError>, Option<String>) = (
            Err(HttpClientError::InvalidUrl(
                "the pool has no endpoint".into(),
            )),
            None,
        );
        while tried.len() <= retries as usize {
            let Some(index) = self.balancer.select(pool, &tried) else {
                break;
            };
            let endpoint = &pool[index];
            let Some(id) = endpoint_id(&endpoint.url) else {
                return (
                    Err(HttpClientError::InvalidUrl(
                        "an endpoint URL does not parse".into(),
                    )),
                    None,
                );
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                last.0 = Err(HttpClientError::Timeout);
                break;
            }
            if !tried.is_empty() {
                if let Some(m) = metrics {
                    m.record_upstream_retry(&id);
                }
            }
            tried.push(index);

            let url = format!("{}{}", endpoint.url.trim_end_matches('/'), path);
            let outcome = self
                .attempt(
                    &method,
                    &url,
                    &request.headers,
                    body.clone(),
                    remaining,
                    tls_config,
                )
                .await;
            let (healthy, retry) = match &outcome {
                Ok(response) => {
                    let unavailable = matches!(response.status, 502..=504);
                    (!unavailable, unavailable && idempotent)
                }
                Err((_, AttemptFailure::Refused)) => (true, true),
                Err((_, AttemptFailure::Unreached)) => (false, true),
                Err((_, AttemptFailure::Unanswered)) => (false, idempotent),
                Err((_, AttemptFailure::Failed | AttemptFailure::Unsendable)) => (true, false),
            };
            // A refusal or an unsendable request says nothing about the
            // endpoint, so it is not recorded.
            if !matches!(
                outcome,
                Err((_, AttemptFailure::Refused | AttemptFailure::Unsendable))
            ) {
                let breaker = self.balancer.breaker(&id);
                if healthy {
                    breaker.record_success();
                } else {
                    breaker.record_failure();
                }
                if let Some(m) = metrics {
                    m.record_upstream_endpoint(&id, healthy);
                    m.set_upstream_circuit_state(&id, circuit_state_value(breaker.state()));
                }
            }
            last = (outcome.map_err(|(error, _)| error), Some(id));
            if !retry {
                break;
            }
        }
        last
    }

    /// One attempt at `url`, with the reason it failed.
    async fn attempt(
        &self,
        method: &reqwest::Method,
        url: &str,
        headers: &HashMap<String, String>,
        body: Option<bytes::Bytes>,
        timeout: Duration,
        tls_config: Option<&TlsConfig>,
    ) -> Result<HttpResponse, (HttpClientError, AttemptFailure)> {
        let refused = |e| (e, AttemptFailure::Refused);
        let url = url
            .parse::<reqwest::Url>()
            .map_err(|e| refused(HttpClientError::InvalidUrl(e.to_string())))?;

        if url.scheme() == "http" && !self.allow_plaintext {
            return Err(refused(HttpClientError::PlaintextNotAllowed));
        }

        // SSRF guard: reject internal/loopback/link-local/metadata targets. A
        // name that does not resolve, or not within the timeout, was never
        // reached; the resolution counts against the timeout.
        let started = std::time::Instant::now();
        tokio::time::timeout(
            timeout,
            ssrf_guard(&url, self.base_config.allow_internal_egress),
        )
        .await
        .map_err(|_| (HttpClientError::Timeout, AttemptFailure::Unreached))?
        .map_err(|e| match e {
            HttpClientError::ConnectionFailed(_) => (e, AttemptFailure::Unreached),
            e => refused(e),
        })?;
        let timeout = timeout.saturating_sub(started.elapsed());

        // Get the appropriate client (default or TLS-configured)
        let client = match tls_config {
            Some(tls) if tls.is_configured() => {
                self.get_or_create_tls_client(tls).map_err(refused)?
            }
            _ => self.client.clone(),
        };

        let mut req_builder = with_plugin_headers(
            client.request(method.clone(), url).timeout(timeout),
            headers,
        );

        if let Some(body) = body {
            req_builder = req_builder.body(body);
        }

        match req_builder.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let headers = response_header_fields(response.headers());

                let body = self.read_body_capped(response).await.map_err(|e| {
                    let failure = match e {
                        HttpClientError::ResponseTooLarge { .. } => AttemptFailure::Failed,
                        _ => AttemptFailure::Unanswered,
                    };
                    (e, failure)
                })?;

                Ok(HttpResponse {
                    status,
                    headers,
                    body: Some(body),
                })
            }
            // A connect error, connect timeout or TLS handshake failure: the
            // request never reached the upstream.
            Err(e) if e.is_connect() => {
                let error = if e.is_timeout() {
                    HttpClientError::Timeout
                } else {
                    HttpClientError::ConnectionFailed(with_causes(&e))
                };
                Err((error, AttemptFailure::Unreached))
            }
            Err(e) if e.is_timeout() => Err((HttpClientError::Timeout, AttemptFailure::Unanswered)),
            Err(e) if e.is_builder() => Err((
                HttpClientError::RequestFailed(with_causes(&e)),
                AttemptFailure::Unsendable,
            )),
            Err(e) => Err((
                HttpClientError::RequestFailed(with_causes(&e)),
                AttemptFailure::Unanswered,
            )),
        }
    }

    /// Read an upstream response body into memory, refusing to buffer more than
    /// `max_response_bytes`. The upstream is plugin-chosen and untrusted, so a
    /// `Content-Length` over the cap is rejected up front and the streamed body
    /// is bounded chunk-by-chunk (covers chunked encoding with no length).
    async fn read_body_capped(
        &self,
        mut response: reqwest::Response,
    ) -> Result<Vec<u8>, HttpClientError> {
        let limit = self.base_config.max_response_bytes;

        if let Some(len) = response.content_length() {
            if len > limit as u64 {
                return Err(HttpClientError::ResponseTooLarge { limit });
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(HttpClientError::ResponseReadError)?
        {
            if body.len().saturating_add(chunk.len()) > limit {
                return Err(HttpClientError::ResponseTooLarge { limit });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// The most bytes of an upstream response body this client reads into memory.
    pub fn max_response_bytes(&self) -> usize {
        self.base_config.max_response_bytes
    }

    /// The pool state this client keeps, to hand to the next artifact's client.
    pub fn balancer(&self) -> Arc<Balancer> {
        Arc::clone(&self.balancer)
    }
}

/// Whether an IP address points at an internal / non-routable / metadata range
/// that an untrusted plugin must not be able to reach.
pub(crate) fn ip_is_internal(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local() // 169.254.0.0/16, incl. 169.254.169.254 cloud metadata
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || a == 0 // 0.0.0.0/8
                || (a == 100 && (b & 0xC0) == 64) // 100.64.0.0/10 CGNAT
                || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF protocol assignments
                || (a == 198 && (b & 0xFE) == 18) // 198.18.0.0/15 benchmarking
                || a >= 240 // 240.0.0.0/4 reserved
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = embedded_ipv4(v6) {
                return ip_is_internal(&IpAddr::V4(v4));
            }
            let seg = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00 // fc00::/7 unique-local
                || (seg[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
                || (seg[0] & 0xffc0) == 0xfec0 // fec0::/10 site-local (deprecated, still routed)
                || (seg[0] == 0x64 && seg[1] == 0xff9b && seg[2] == 1) // 64:ff9b:1::/48 local-use NAT64
                || (seg[0] == 0x2001 && seg[1] == 0) // 2001::/32 Teredo
                || seg[..4] == [0x100, 0, 0, 0] // 100::/64 discard-only
        }
    }
}

/// The IPv4 address a translator reaches for this IPv6 address: IPv4-mapped and
/// IPv4-compatible (`::ffff:a.b.c.d`, `::a.b.c.d`), IPv4-translated
/// (`::ffff:0:a.b.c.d`, RFC 2765), NAT64 (`64:ff9b::/96`) and 6to4
/// (`2002:aabb:ccdd::/48`).
fn embedded_ipv4(v6: &Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4() {
        return Some(v4);
    }
    let v4 = |hi: u16, lo: u16| Ipv4Addr::from((u32::from(hi) << 16) | u32::from(lo));
    match v6.segments() {
        [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => Some(v4(hi, lo)),
        [0, 0, 0, 0, 0xffff, 0, hi, lo] => Some(v4(hi, lo)),
        [0x2002, hi, lo, ..] => Some(v4(hi, lo)),
        _ => None,
    }
}

/// Outcome of an SSRF host check that distinguishes a policy rejection from a
/// resolution failure so callers can map each to their own error type.
#[derive(Debug)]
pub(crate) enum HostGuardError {
    /// The host resolves to an internal/non-routable/metadata address.
    Blocked(String),
    /// The host could not be resolved.
    Resolve(String),
}

/// Reject a target whose host resolves to an internal address. `host` may be an
/// IP literal (optionally bracketed for IPv6) or a name; `port` is used only for
/// DNS resolution. A name is rejected if *any* resolved address is internal,
/// defending against a public name that points at an internal IP.
///
/// The client resolves the name again when it connects, through
/// [`GuardedResolver`], which applies the same check to the addresses it
/// connects to.
pub(crate) async fn guard_external_host(
    host: &str,
    port: u16,
    allow_internal: bool,
) -> Result<(), HostGuardError> {
    if allow_internal {
        return Ok(());
    }

    let host_clean = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);

    if let Ok(ip) = host_clean.parse::<IpAddr>() {
        if ip_is_internal(&ip) {
            return Err(HostGuardError::Blocked(host.to_string()));
        }
        return Ok(());
    }

    let mut saw_any = false;
    let addrs = tokio::net::lookup_host((host_clean, port))
        .await
        .map_err(|e| HostGuardError::Resolve(e.to_string()))?;
    for addr in addrs {
        saw_any = true;
        if ip_is_internal(&addr.ip()) {
            return Err(HostGuardError::Blocked(host.to_string()));
        }
    }
    if !saw_any {
        return Err(HostGuardError::Resolve(format!(
            "no DNS records for {host}"
        )));
    }
    Ok(())
}

/// Resolve `host`:`port` to the set of addresses a plugin is permitted to
/// connect to, dropping internal/metadata addresses unless `allow_internal`.
///
/// Unlike [`guard_external_host`], which only *checks* and lets the client
/// resolve again at connect time (leaving a DNS-rebinding TOCTOU window), this
/// returns the vetted addresses so the caller can **pin** the connection to
/// them. Errors distinguish a policy block from a resolution failure.
pub(crate) async fn resolve_permitted_addrs(
    host: &str,
    port: u16,
    allow_internal: bool,
) -> Result<Vec<SocketAddr>, HostGuardError> {
    resolve_addrs_where(host, port, |addr| {
        allow_internal || !ip_is_internal(&addr.ip())
    })
    .await
}

/// Resolve `host`:`port` and keep the addresses `permit` accepts; `Blocked`
/// when it accepts none.
pub(crate) async fn resolve_addrs_where(
    host: &str,
    port: u16,
    permit: impl Fn(&SocketAddr) -> bool,
) -> Result<Vec<SocketAddr>, HostGuardError> {
    let host_clean = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);

    if let Ok(ip) = host_clean.parse::<IpAddr>() {
        let addr = SocketAddr::new(ip, port);
        if !permit(&addr) {
            return Err(HostGuardError::Blocked(host.to_string()));
        }
        return Ok(vec![addr]);
    }

    let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host_clean, port))
        .await
        .map_err(|e| HostGuardError::Resolve(e.to_string()))?
        .collect();
    if resolved.is_empty() {
        return Err(HostGuardError::Resolve(format!(
            "no DNS records for {host}"
        )));
    }
    let addrs: Vec<SocketAddr> = resolved.into_iter().filter(|a| permit(a)).collect();
    if addrs.is_empty() {
        // Records existed but every one was internal → policy block.
        return Err(HostGuardError::Blocked(host.to_string()));
    }
    Ok(addrs)
}

/// Open a TCP connection to the first reachable address in `addrs`, in order.
/// Callers pass the vetted addresses from [`resolve_permitted_addrs`] so the
/// socket lands on a checked address rather than on a fresh resolution.
pub(crate) async fn connect_pinned_tcp(
    addrs: &[SocketAddr],
) -> Result<tokio::net::TcpStream, String> {
    let mut last_err: Option<String> = None;
    for addr in addrs {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    Err(last_err.unwrap_or_else(|| "no reachable address".to_string()))
}

/// Adds a plugin's headers to an outbound request, dropping those it may not set.
fn with_plugin_headers(
    mut builder: reqwest::RequestBuilder,
    headers: &HashMap<String, String>,
) -> reqwest::RequestBuilder {
    for (key, value) in headers {
        if !is_forbidden_outbound_header(key) {
            builder = builder.header(key.as_str(), value.as_str());
        }
    }
    builder
}

/// Headers a plugin may not set on an outbound HTTP request. `host` is derived
/// from the URL; the rest are hop-by-hop / message-framing headers owned by the
/// HTTP client. Allowing a plugin to override any of these enables routing
/// confusion or request smuggling. `authorization` is deliberately absent:
/// dispatchers legitimately authenticate to their upstream.
pub(crate) fn is_forbidden_outbound_header(name: &str) -> bool {
    const FORBIDDEN: &[&str] = &[
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "keep-alive",
        "proxy-connection",
        "upgrade",
        "te",
        "trailer",
    ];
    FORBIDDEN.iter().any(|h| name.eq_ignore_ascii_case(h))
}

/// A reqwest DNS resolver that enforces the SSRF guard at the moment of
/// resolution. reqwest connects to exactly the addresses this returns and does
/// not resolve again, which closes the DNS-rebinding TOCTOU window: a hostile
/// resolver cannot answer with a public IP for the pre-flight [`ssrf_guard`]
/// check and then rebind to an internal IP when the connection is made, because
/// the connect-time resolution is this one and it filters internal addresses.
#[derive(Debug, Clone)]
struct GuardedResolver {
    allow_internal: bool,
}

/// Keep only the addresses a plugin is permitted to connect to. With egress
/// disallowed, internal/loopback/link-local/metadata addresses are dropped; an
/// empty result means every resolved address was internal (the caller treats
/// that as blocked).
fn permitted_addrs(
    resolved: impl Iterator<Item = SocketAddr>,
    allow_internal: bool,
) -> Vec<SocketAddr> {
    if allow_internal {
        resolved.collect()
    } else {
        resolved.filter(|a| !ip_is_internal(&a.ip())).collect()
    }
}

impl reqwest::dns::Resolve for GuardedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allow_internal = self.allow_internal;
        Box::pin(async move {
            let host = name.as_str().to_string();
            // The port is irrelevant to resolution; reqwest applies the real
            // target port to the returned IPs.
            let resolved = tokio::net::lookup_host((host.as_str(), 0u16)).await?;
            let addrs = permitted_addrs(resolved, allow_internal);
            if addrs.is_empty() {
                let err: Box<dyn std::error::Error + Send + Sync> = format!(
                    "no permitted address for host '{host}': all resolved \
                     addresses are internal, or none were returned"
                )
                .into();
                return Err(err);
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// SSRF guard for the HTTP client: reject requests whose target resolves to an
/// internal address.
/// Why an attempt failed, which decides whether it counts against the
/// endpoint's health and whether another endpoint is tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttemptFailure {
    /// Refused before any connection: the URL, the plaintext policy, the egress
    /// guard, the TLS settings. Says nothing about the endpoint.
    Refused,
    /// No connection: connect error or timeout, TLS handshake, name resolution.
    /// The endpoint never saw the request.
    Unreached,
    /// Sent, and no complete response came in time.
    Unanswered,
    /// Answered, but the response could not be used (too large).
    Failed,
    /// The request cannot be built, such as a header value with a line break.
    /// Says nothing about the endpoint, and every other one would refuse it too.
    Unsendable,
}

/// Set each pool endpoint's circuit-state gauge to its breaker's state now.
/// An open breaker turns half-open by time alone, which no attempt to it
/// records, since the balancer skips it while it is open.
fn record_circuit_states(
    balancer: &Balancer,
    pool: &[Endpoint],
    metrics: &barbacane_telemetry::MetricsRegistry,
) {
    for endpoint in pool {
        if let Some(id) = endpoint_id(&endpoint.url) {
            let state = circuit_state_value(balancer.breaker(&id).state());
            metrics.set_upstream_circuit_state(&id, state);
        }
    }
}

/// A breaker state as the circuit-state gauge records it.
fn circuit_state_value(state: CircuitState) -> i64 {
    match state {
        CircuitState::Closed => 0,
        CircuitState::Open => 1,
        CircuitState::HalfOpen => 2,
    }
}

async fn ssrf_guard(url: &reqwest::Url, allow_internal: bool) -> Result<(), HttpClientError> {
    let host = url
        .host_str()
        .ok_or_else(|| HttpClientError::InvalidUrl("missing host".into()))?;
    let port = url.port_or_known_default().unwrap_or(0);
    guard_external_host(host, port, allow_internal)
        .await
        .map_err(|e| match e {
            HostGuardError::Blocked(h) => HttpClientError::BlockedTarget(h),
            HostGuardError::Resolve(m) => HttpClientError::ConnectionFailed(m),
        })
}

/// Configuration for the HTTP client.
#[derive(Debug, Clone)]
pub struct HttpClientConfig {
    /// Idle connections kept per upstream host, so a burst of concurrent
    /// calls finds its connections open for the next one. Each holds a file
    /// descriptor here and a connection at the upstream until
    /// `pool_idle_timeout`.
    pub pool_max_idle_per_host: usize,
    /// Idle connection timeout.
    pub pool_idle_timeout: Duration,
    /// Connection timeout.
    pub connect_timeout: Duration,
    /// Default request timeout.
    pub default_timeout: Duration,
    /// Allow plaintext HTTP (development only).
    pub allow_plaintext: bool,
    /// Allow plugin egress to internal/loopback/link-local/metadata targets,
    /// disabling the SSRF guard. Off by default; operators opt in for trusted
    /// internal upstreams.
    pub allow_internal_egress: bool,
    /// Maximum size (bytes) of an upstream response body read into memory. A
    /// plugin-chosen upstream is untrusted, so the buffered `call` path caps the
    /// body it will read into host memory to avoid an OOM. `stream_raw` hands
    /// the response back unread; its caller forwards or caps the body.
    pub max_response_bytes: usize,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            pool_max_idle_per_host: 256,
            pool_idle_timeout: Duration::from_secs(90),
            connect_timeout: Duration::from_secs(10),
            default_timeout: Duration::from_secs(30),
            allow_plaintext: false,
            allow_internal_egress: false,
            max_response_bytes: 16 * 1024 * 1024,
        }
    }
}

/// HTTP request from WASM plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpRequest {
    /// HTTP method (GET, POST, etc.)
    pub method: String,
    /// Full URL including scheme and host.
    pub url: String,
    /// Request headers.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Request body (optional, base64-encoded in JSON for WASM transport).
    #[serde(default, with = "base64_body")]
    pub body: Option<Vec<u8>>,
    /// Request timeout (optional, uses client default).
    #[serde(default, with = "option_duration_serde")]
    pub timeout: Option<Duration>,
}

/// HTTP response to WASM plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response header fields, by lower-case name, each with its values.
    pub headers: ResponseHeaders,
    /// Response body (optional, base64-encoded in JSON for WASM transport).
    #[serde(default, with = "base64_body")]
    pub body: Option<Vec<u8>>,
}

impl HttpResponse {
    /// Create an error response.
    pub fn error(status: u16, error_type: &str, title: &str, detail: &str) -> Self {
        let body = serde_json::json!({
            "type": error_type,
            "title": title,
            "status": status,
            "detail": detail
        });

        let mut headers = ResponseHeaders::new();
        headers.insert(
            "content-type".to_string(),
            vec!["application/problem+json".to_string()],
        );

        Self {
            status,
            headers,
            body: Some(body.to_string().into_bytes()),
        }
    }
}

/// The header fields of an upstream response, by lower-case name, each with
/// its values in order. A value that is not visible ASCII is left out, and so
/// are the hop-by-hop fields and those the response's `Connection` names
/// (RFC 9110 7.6.1), which belong to the upstream connection only.
pub(crate) fn response_header_fields(headers: &reqwest::header::HeaderMap) -> ResponseHeaders {
    const HOP_BY_HOP: &[&str] = &[
        "connection",
        "keep-alive",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ];
    let named: Vec<String> = headers
        .get_all(reqwest::header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect();
    let mut fields = ResponseHeaders::new();
    for (name, value) in headers {
        if HOP_BY_HOP.contains(&name.as_str()) || named.iter().any(|n| n == name.as_str()) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            fields
                .entry(name.as_str().to_string())
                .or_default()
                .push(value.to_string());
        }
    }
    fields
}

/// `error` and each error it was caused by, joined by `: `. A reqwest error's
/// own message stops at "error sending request for url (...)"; the reason
/// (refused, reset, closed before the response) is in its sources.
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        text.push_str(": ");
        text.push_str(&next.to_string());
        cause = next.source();
    }
    text
}

/// HTTP client errors.
#[derive(Debug, Error)]
pub enum HttpClientError {
    #[error("failed to build HTTP client: {0}")]
    BuildError(#[source] reqwest::Error),

    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    #[error("invalid HTTP method: {0}")]
    InvalidMethod(String),

    #[error("plaintext HTTP not allowed")]
    PlaintextNotAllowed,

    #[error("target blocked by SSRF policy: {0}")]
    BlockedTarget(String),

    #[error("request timeout")]
    Timeout,

    #[error("failed to start the HTTP client's runtime: {0}")]
    Runtime(#[source] std::io::Error),

    #[error("connection failed: {0}")]
    ConnectionFailed(String),

    #[error("request failed: {0}")]
    RequestFailed(String),

    #[error("failed to read response: {0}")]
    ResponseReadError(#[source] reqwest::Error),

    #[error("upstream response exceeds the {limit}-byte buffer limit")]
    ResponseTooLarge { limit: usize },

    #[error("TLS configuration error: {0}")]
    TlsConfig(#[source] TlsConfigError),
}

/// Custom serde for `Option<Duration>` in seconds.
mod option_duration_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match duration {
            Some(d) => d.as_secs_f64().serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<Duration>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt: Option<f64> = Option::deserialize(deserializer)?;
        Ok(opt.map(Duration::from_secs_f64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fields an upstream's `Connection` names, and the hop-by-hop
    /// fields, stay with the upstream connection; the others reach the plugin.
    #[test]
    fn an_upstream_responses_connection_fields_do_not_reach_the_plugin() {
        let mut headers = reqwest::header::HeaderMap::new();
        for (name, value) in [
            ("connection", "keep-alive, X-Internal-Route"),
            ("x-internal-route", "db-7"),
            ("keep-alive", "timeout=5"),
            ("proxy-connection", "keep-alive"),
            ("upgrade", "h2c"),
            ("content-type", "text/plain"),
            ("x-request-id", "r1"),
        ] {
            headers.append(
                reqwest::header::HeaderName::from_static(name),
                reqwest::header::HeaderValue::from_static(value),
            );
        }
        let fields = response_header_fields(&headers);
        let mut names: Vec<&str> = fields.keys().map(String::as_str).collect();
        names.sort();
        assert_eq!(names, ["content-type", "x-request-id"]);
    }

    #[test]
    fn with_causes_appends_every_source() {
        #[derive(Debug, Error)]
        #[error("error sending request")]
        struct Sending(#[source] Client);

        #[derive(Debug, Error)]
        #[error("client error (SendRequest)")]
        struct Client(#[source] std::io::Error);

        let error = Sending(Client(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset by peer",
        )));
        assert_eq!(
            with_causes(&error),
            "error sending request: client error (SendRequest): connection reset by peer"
        );
    }

    #[tokio::test]
    async fn resolve_permitted_addrs_pins_public_literal_and_blocks_internal() {
        // Public IP literal → returned as a pinnable address with the given port.
        let addrs = resolve_permitted_addrs("8.8.8.8", 443, false)
            .await
            .expect("public literal permitted");
        assert_eq!(addrs, vec!["8.8.8.8:443".parse().unwrap()]);

        // Internal literal → blocked when egress is disallowed...
        assert!(matches!(
            resolve_permitted_addrs("169.254.169.254", 80, false).await,
            Err(HostGuardError::Blocked(_))
        ));
        // ...but permitted (and pinned) once internal egress is allowed.
        let addrs = resolve_permitted_addrs("10.0.0.5", 9092, true)
            .await
            .expect("internal permitted when egress allowed");
        assert_eq!(addrs, vec!["10.0.0.5:9092".parse().unwrap()]);
    }

    /// A request to a pool records each endpoint's breaker as it is now: an
    /// open one whose reset time has passed reads half-open, though no
    /// attempt reached it.
    #[test]
    fn a_pool_request_records_each_breaker_as_it_is_now() {
        use crate::circuit_breaker::CircuitBreakerConfig;
        let balancer = Balancer::with_breaker_config(CircuitBreakerConfig {
            failure_threshold: 1,
            failure_window: Duration::from_secs(60),
            reset_timeout: Duration::ZERO,
            success_threshold: 1,
        });
        let pool = vec![Endpoint {
            url: "https://a.example:8443".into(),
            weight: 1,
        }];
        let id = endpoint_id(&pool[0].url).expect("an endpoint id");
        balancer.breaker(&id).record_failure();
        std::thread::sleep(Duration::from_millis(5));
        let metrics = barbacane_telemetry::MetricsRegistry::new();
        record_circuit_states(&balancer, &pool, &metrics);
        let state = metrics
            .upstream_endpoint_circuit_state
            .get_or_create(&barbacane_telemetry::metrics::EndpointLabels { endpoint: id })
            .get();
        assert_eq!(state, 2, "half-open");
    }

    /// A request that cannot be built (a header value with a line break, as a
    /// middleware may copy from a decoded parameter) reaches no endpoint,
    /// counts against none and is not retried.
    #[tokio::test]
    async fn an_unsendable_request_counts_against_no_endpoint() {
        use crate::circuit_breaker::CircuitBreakerConfig;
        let first = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let second = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let pool: Vec<Endpoint> = [&first, &second]
            .iter()
            .map(|listener| Endpoint {
                url: format!("http://{}", listener.local_addr().expect("addr")),
                weight: 1,
            })
            .collect();
        let balancer = Arc::new(Balancer::with_breaker_config(CircuitBreakerConfig {
            failure_threshold: 1,
            failure_window: Duration::from_secs(60),
            reset_timeout: Duration::from_secs(60),
            success_threshold: 1,
        }));
        let config = HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..Default::default()
        };
        let client = HttpClient::with_balancer(config, Arc::clone(&balancer)).expect("client");
        let metrics = barbacane_telemetry::MetricsRegistry::new();

        for value in ["a\r\nx-injected: 1", "a\nb", "a\0b"] {
            let request = HttpRequest {
                method: "GET".into(),
                url: "/items/a".into(),
                headers: HashMap::from([("x-from-path".to_string(), value.to_string())]),
                body: None,
                timeout: Some(Duration::from_secs(2)),
            };
            let (result, _) = client
                .pool_call(request, &pool, 1, None, Some(&metrics))
                .await;
            assert!(result.is_err(), "{value:?}: the request was sent");
        }

        for endpoint in &pool {
            let id = endpoint_id(&endpoint.url).expect("an endpoint id");
            assert_eq!(
                balancer.breaker(&id).state(),
                CircuitState::Closed,
                "{id} counted an unsendable request as its failure"
            );
            let retries = metrics
                .upstream_endpoint_retries_total
                .get_or_create(&barbacane_telemetry::metrics::EndpointLabels {
                    endpoint: id.clone(),
                })
                .get();
            assert_eq!(retries, 0, "{id}: an unsendable request was retried");
        }
    }

    #[tokio::test]
    async fn connect_pinned_tcp_uses_first_reachable_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let reachable = listener.local_addr().expect("local addr");
        // A port bound then released, so the first connect is refused and the
        // helper moves on to the next address.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind")
            .local_addr()
            .expect("local addr");

        let stream = connect_pinned_tcp(&[closed, reachable])
            .await
            .expect("second address reachable");
        assert_eq!(stream.peer_addr().expect("peer addr"), reachable);

        assert_eq!(
            connect_pinned_tcp(&[]).await.expect_err("no addresses"),
            "no reachable address"
        );
    }

    #[test]
    fn ssrf_classifier_blocks_internal_targets() {
        let blocked = [
            "127.0.0.1",
            "169.254.169.254", // cloud metadata
            "10.0.0.5",
            "192.168.1.1",
            "172.16.0.1",
            "0.0.0.0",
            "100.64.0.1",       // CGNAT
            "::1",              // IPv6 loopback
            "fc00::1",          // IPv6 ULA
            "fe80::1",          // IPv6 link-local
            "::ffff:127.0.0.1", // IPv4-mapped loopback
            "::ffff:169.254.169.254",
            "192.0.0.170",                          // IETF protocol assignments
            "198.18.0.1",                           // benchmarking
            "198.19.255.254",                       // benchmarking
            "240.0.0.1",                            // reserved
            "64:ff9b::a00:5",                       // NAT64 of 10.0.0.5
            "64:ff9b::a9fe:a9fe",                   // NAT64 of 169.254.169.254
            "64:ff9b:1::8.8.8.8",                   // local-use NAT64
            "2002:a00:5::1",                        // 6to4 of 10.0.0.5
            "2002:7f00:1::",                        // 6to4 of 127.0.0.1
            "2001:0:4136:e378:8000:63bf:f5ff:fffa", // Teredo, client 10.0.0.5
            "100::1",                               // discard-only
            "::ffff:0:a00:5",                       // IPv4-translated 10.0.0.5
            "::ffff:0:7f00:1",                      // IPv4-translated 127.0.0.1
            "fec0::1",                              // site-local (deprecated)
        ];
        for s in blocked {
            let ip: IpAddr = s.parse().unwrap();
            assert!(ip_is_internal(&ip), "{s} should be classified internal");
        }

        let allowed = [
            "8.8.8.8",
            "1.1.1.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "198.20.0.1",
            "64:ff9b::808:808", // NAT64 of 8.8.8.8
            "2002:808:808::1",  // 6to4 of 8.8.8.8
            "::ffff:0:808:808", // IPv4-translated 8.8.8.8
        ];
        for s in allowed {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!ip_is_internal(&ip), "{s} should be classified external");
        }
    }

    #[tokio::test]
    async fn ssrf_guard_rejects_ip_literals_to_metadata_and_loopback() {
        for url in [
            "http://169.254.169.254/latest/meta-data/",
            "http://127.0.0.1:8081/",
            "https://[::1]/",
            "http://10.1.2.3/",
        ] {
            let parsed = url.parse::<reqwest::Url>().unwrap();
            let err = ssrf_guard(&parsed, false).await.unwrap_err();
            assert!(
                matches!(err, HttpClientError::BlockedTarget(_)),
                "{url} should be blocked, got {err:?}"
            );
        }
        // With internal egress allowed, the same targets pass the guard.
        let parsed = "http://127.0.0.1:8081/".parse::<reqwest::Url>().unwrap();
        assert!(ssrf_guard(&parsed, true).await.is_ok());
    }

    #[test]
    fn test_config_default() {
        let config = HttpClientConfig::default();
        assert_eq!(config.pool_max_idle_per_host, 256);
        assert_eq!(config.default_timeout, Duration::from_secs(30));
        assert!(!config.allow_plaintext);
    }

    #[test]
    fn test_error_response() {
        let resp = HttpResponse::error(
            502,
            "urn:barbacane:error:upstream-unavailable",
            "Bad Gateway",
            "Failed to connect to upstream",
        );

        assert_eq!(resp.status, 502);
        assert_eq!(
            resp.headers.get("content-type"),
            Some(&vec!["application/problem+json".to_string()])
        );
    }

    #[test]
    fn test_tls_config_default() {
        let tls = TlsConfig::default();
        assert!(tls.client_cert.is_none());
        assert!(tls.client_key.is_none());
        assert!(tls.ca.is_none());
        assert!(!tls.is_configured());
    }

    #[test]
    fn test_tls_config_is_configured() {
        let mut tls = TlsConfig::default();
        assert!(!tls.is_configured());

        tls.client_cert = Some(PathBuf::from("/path/to/cert.pem"));
        assert!(tls.is_configured());

        tls.client_cert = None;
        tls.ca = Some(PathBuf::from("/path/to/ca.pem"));
        assert!(tls.is_configured());
    }

    #[test]
    fn test_tls_config_validate_success() {
        // Empty config is valid
        let tls = TlsConfig::default();
        assert!(tls.validate().is_ok());

        // CA only is valid
        let tls = TlsConfig {
            client_cert: None,
            client_key: None,
            ca: Some(PathBuf::from("/path/to/ca.pem")),
        };
        assert!(tls.validate().is_ok());

        // Both cert and key is valid
        let tls = TlsConfig {
            client_cert: Some(PathBuf::from("/path/to/cert.pem")),
            client_key: Some(PathBuf::from("/path/to/key.pem")),
            ca: None,
        };
        assert!(tls.validate().is_ok());
    }

    #[test]
    fn test_tls_config_validate_missing_key() {
        let tls = TlsConfig {
            client_cert: Some(PathBuf::from("/path/to/cert.pem")),
            client_key: None,
            ca: None,
        };
        let err = tls.validate().unwrap_err();
        assert!(matches!(err, TlsConfigError::MissingClientKey));
    }

    #[test]
    fn test_tls_config_validate_missing_cert() {
        let tls = TlsConfig {
            client_cert: None,
            client_key: Some(PathBuf::from("/path/to/key.pem")),
            ca: None,
        };
        let err = tls.validate().unwrap_err();
        assert!(matches!(err, TlsConfigError::MissingClientCert));
    }

    #[test]
    fn test_tls_config_serde() {
        let json = r#"{
            "client_cert": "/etc/certs/client.crt",
            "client_key": "/etc/certs/client.key",
            "ca": "/etc/certs/ca.crt"
        }"#;

        let tls: TlsConfig = serde_json::from_str(json).unwrap();
        assert_eq!(
            tls.client_cert,
            Some(PathBuf::from("/etc/certs/client.crt"))
        );
        assert_eq!(tls.client_key, Some(PathBuf::from("/etc/certs/client.key")));
        assert_eq!(tls.ca, Some(PathBuf::from("/etc/certs/ca.crt")));
    }

    #[test]
    fn an_empty_tls_path_is_no_setting() {
        let json = r#"{"client_cert": "", "client_key": "", "ca": ""}"#;
        let tls: TlsConfig = serde_json::from_str(json).unwrap();
        assert!(tls.client_cert.is_none());
        assert!(tls.client_key.is_none());
        assert!(tls.ca.is_none());
        assert!(!tls.is_configured());
    }

    #[test]
    fn a_client_certificate_with_an_empty_key_is_refused() {
        let json = r#"{"client_cert": "client.pem", "client_key": ""}"#;
        let tls: TlsConfig = serde_json::from_str(json).unwrap();
        assert!(matches!(
            tls.validate(),
            Err(TlsConfigError::MissingClientKey)
        ));
    }

    #[test]
    fn test_tls_config_serde_partial() {
        let json = r#"{"ca": "/etc/certs/ca.crt"}"#;

        let tls: TlsConfig = serde_json::from_str(json).unwrap();
        assert!(tls.client_cert.is_none());
        assert!(tls.client_key.is_none());
        assert_eq!(tls.ca, Some(PathBuf::from("/etc/certs/ca.crt")));
    }

    // ── stream_raw validation ─────────────────────────────────────────────────

    #[tokio::test]
    async fn stream_raw_rejects_invalid_url() {
        let client = HttpClient::new(HttpClientConfig::default()).expect("client");
        let req = HttpRequest {
            method: "GET".into(),
            url: "not a url".into(),
            headers: Default::default(),
            body: None,
            timeout: None,
        };
        assert!(matches!(
            client.stream_raw(req, None).await,
            Err(HttpClientError::InvalidUrl(_))
        ));
    }

    #[tokio::test]
    async fn stream_raw_rejects_plaintext_when_disallowed() {
        let config = HttpClientConfig {
            allow_plaintext: false,
            ..Default::default()
        };
        let client = HttpClient::new(config).expect("client");
        let req = HttpRequest {
            method: "GET".into(),
            url: "http://example.com/api".into(),
            headers: Default::default(),
            body: None,
            timeout: None,
        };
        assert!(matches!(
            client.stream_raw(req, None).await,
            Err(HttpClientError::PlaintextNotAllowed)
        ));
    }

    #[tokio::test]
    async fn stream_raw_rejects_invalid_method() {
        let config = HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..Default::default()
        };
        let client = HttpClient::new(config).expect("client");
        let req = HttpRequest {
            method: "NOT A METHOD!!!".into(),
            url: "http://127.0.0.1:1/".into(),
            headers: Default::default(),
            body: None,
            timeout: None,
        };
        assert!(matches!(
            client.stream_raw(req, None).await,
            Err(HttpClientError::InvalidMethod(_))
        ));
    }

    #[tokio::test]
    async fn stream_raw_connection_refused() {
        let config = HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..Default::default()
        };
        let client = HttpClient::new(config).expect("client");
        let req = HttpRequest {
            method: "GET".into(),
            url: "http://127.0.0.1:1/".into(), // port 1: connection refused
            headers: Default::default(),
            body: None,
            timeout: None,
        };
        let err = client.stream_raw(req, None).await.unwrap_err();
        assert!(
            matches!(
                err,
                HttpClientError::ConnectionFailed(_) | HttpClientError::RequestFailed(_)
            ),
            "expected network error, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn stream_raw_timeout() {
        use tokio::net::TcpListener;

        // Bind a listener but never accept — the client will time out.
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        let config = HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..Default::default()
        };
        let client = HttpClient::new(config).expect("client");
        let req = HttpRequest {
            method: "GET".into(),
            url: format!("http://{addr}/slow"),
            headers: Default::default(),
            body: None,
            timeout: Some(Duration::from_millis(50)),
        };
        let err = client.stream_raw(req, None).await.unwrap_err();
        assert!(
            matches!(err, HttpClientError::Timeout),
            "expected Timeout, got: {err:?}"
        );

        drop(listener);
    }

    #[tokio::test]
    async fn stream_raw_successful_request() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        // Spawn a minimal HTTP server that returns a 200.
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
            let response = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
            socket.write_all(response.as_bytes()).await.expect("write");
            socket.shutdown().await.expect("shutdown");
        });

        let config = HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..Default::default()
        };
        let client = HttpClient::new(config).expect("client");
        let req = HttpRequest {
            method: "GET".into(),
            url: format!("http://{addr}/"),
            headers: Default::default(),
            body: None,
            timeout: None,
        };
        let resp = client
            .stream_raw(req, None)
            .await
            .expect("stream_raw should succeed");
        assert_eq!(resp.status(), 200);
        let body = resp.text().await.expect("body");
        assert_eq!(body, "ok");
    }

    #[tokio::test]
    async fn call_rejects_oversized_response_body() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        // Server returns a 10-byte body but advertises it; the client cap is 4.
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
            let response = "HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n0123456789";
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });

        let config = HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            max_response_bytes: 4,
            ..Default::default()
        };
        let client = HttpClient::new(config).expect("client");
        let req = HttpRequest {
            method: "GET".into(),
            url: format!("http://{addr}/"),
            headers: Default::default(),
            body: None,
            timeout: None,
        };
        let err = client.call(req).await.unwrap_err();
        assert!(
            matches!(err, HttpClientError::ResponseTooLarge { limit: 4 }),
            "expected ResponseTooLarge, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn call_allows_response_within_limit() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 1024];
            let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await;
            let response = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        });

        let config = HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            max_response_bytes: 1024,
            ..Default::default()
        };
        let client = HttpClient::new(config).expect("client");
        let req = HttpRequest {
            method: "GET".into(),
            url: format!("http://{addr}/"),
            headers: Default::default(),
            body: None,
            timeout: None,
        };
        let resp = client.call(req).await.expect("call should succeed");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body.as_deref(), Some(b"ok".as_slice()));
    }

    #[test]
    fn test_tls_cache_key_equality() {
        let tls1 = TlsConfig {
            client_cert: Some(PathBuf::from("/path/to/cert.pem")),
            client_key: Some(PathBuf::from("/path/to/key.pem")),
            ca: None,
        };
        let tls2 = TlsConfig {
            client_cert: Some(PathBuf::from("/path/to/cert.pem")),
            client_key: Some(PathBuf::from("/path/to/key.pem")),
            ca: None,
        };
        let tls3 = TlsConfig {
            client_cert: Some(PathBuf::from("/other/cert.pem")),
            client_key: Some(PathBuf::from("/path/to/key.pem")),
            ca: None,
        };

        assert_eq!(tls1.cache_key(), tls2.cache_key());
        assert_ne!(tls1.cache_key(), tls3.cache_key());
    }

    #[test]
    fn permitted_addrs_filters_internal_unless_egress_allowed() {
        let internal: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let link_local: SocketAddr = "169.254.169.254:0".parse().unwrap();
        let external: SocketAddr = "8.8.8.8:0".parse().unwrap();

        // Egress disallowed: internal + link-local (cloud metadata) dropped.
        assert_eq!(
            permitted_addrs(vec![internal, link_local, external].into_iter(), false),
            vec![external]
        );

        // Disallowed and every address internal -> empty (caller blocks).
        assert!(permitted_addrs(vec![internal, link_local].into_iter(), false).is_empty());

        // Egress allowed: everything passes through.
        assert_eq!(
            permitted_addrs(vec![internal, external].into_iter(), true),
            vec![internal, external]
        );
    }

    #[test]
    fn forbidden_outbound_headers_are_denied_case_insensitively() {
        for h in [
            "host",
            "Host",
            "HOST",
            "content-length",
            "Transfer-Encoding",
            "connection",
            "keep-alive",
            "proxy-connection",
            "upgrade",
            "te",
            "trailer",
        ] {
            assert!(is_forbidden_outbound_header(h), "{h} should be denied");
        }
    }

    #[test]
    fn legitimate_outbound_headers_are_allowed() {
        // Authorization is intentionally allowed (dispatchers authenticate to
        // their upstream); custom and content-type headers pass through.
        for h in [
            "authorization",
            "Authorization",
            "content-type",
            "x-api-key",
            "x-custom-header",
        ] {
            assert!(!is_forbidden_outbound_header(h), "{h} should be allowed");
        }
    }

    /// Accepts one connection, answers 200 and sends back the request head it read.
    async fn capture_request_head() -> (std::net::SocketAddr, tokio::sync::oneshot::Receiver<String>)
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.expect("read");
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..n]);
            }
            let response = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
            socket.write_all(response.as_bytes()).await.expect("write");
            let _ = tx.send(String::from_utf8_lossy(&head).to_lowercase());
        });
        (addr, rx)
    }

    /// Headers a plugin sets, including ones it may not control.
    fn plugin_headers() -> HashMap<String, String> {
        [
            ("Host", "evil.example"),
            ("Transfer-Encoding", "chunked"),
            ("Connection", "close"),
            ("Upgrade", "websocket"),
            ("X-Plugin", "kept"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    fn assert_forbidden_headers_dropped(head: &str, addr: std::net::SocketAddr) {
        assert!(head.contains(&format!("\r\nhost: {addr}\r\n")), "{head}");
        assert!(head.contains("\r\nx-plugin: kept\r\n"), "{head}");
        for dropped in [
            "evil.example",
            "transfer-encoding:",
            "connection: close",
            "upgrade:",
        ] {
            assert!(
                !head.contains(dropped),
                "{dropped} reached the upstream: {head}"
            );
        }
    }

    fn local_client() -> HttpClient {
        HttpClient::new(HttpClientConfig {
            allow_plaintext: true,
            allow_internal_egress: true,
            ..Default::default()
        })
        .expect("client")
    }

    #[tokio::test]
    async fn a_call_drops_the_headers_a_plugin_may_not_set() {
        let (addr, head) = capture_request_head().await;
        let request = HttpRequest {
            method: "GET".into(),
            url: format!("http://{addr}/"),
            headers: plugin_headers(),
            body: None,
            timeout: None,
        };
        local_client().call(request).await.expect("call");
        assert_forbidden_headers_dropped(&head.await.expect("head"), addr);
    }

    #[tokio::test]
    async fn a_streamed_call_drops_the_headers_a_plugin_may_not_set() {
        let (addr, head) = capture_request_head().await;
        let request = HttpRequest {
            method: "GET".into(),
            url: format!("http://{addr}/"),
            headers: plugin_headers(),
            body: None,
            timeout: None,
        };
        local_client()
            .stream_raw(request, None)
            .await
            .expect("stream_raw");
        assert_forbidden_headers_dropped(&head.await.expect("head"), addr);
    }

    // ── base64 body serde (host ↔ WASM plugin compatibility) ─────────────

    /// Verify that HttpRequest serialized by a WASM plugin (base64 body)
    /// deserializes correctly on the host side.
    #[test]
    fn http_request_base64_body_roundtrip() {
        let binary_body: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0xFF, 0xFE, 0x00, 0x01];
        let req = HttpRequest {
            method: "POST".into(),
            url: "https://example.com/upload".into(),
            headers: Default::default(),
            body: Some(binary_body.clone()),
            timeout: None,
        };

        let json = serde_json::to_string(&req).unwrap();
        // Body must be base64-encoded in JSON, not raw bytes
        assert!(
            !json.contains("\\u0089"),
            "body should be base64-encoded, not escaped unicode"
        );

        let decoded: HttpRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.body.unwrap(), binary_body);
    }

    /// Verify that HttpResponse serialized by the host (base64 body)
    /// deserializes correctly on the plugin side.
    #[test]
    fn http_response_base64_body_roundtrip() {
        let binary_body: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0xFF, 0xFE, 0x00, 0x01];
        let resp = HttpResponse {
            status: 200,
            headers: Default::default(),
            body: Some(binary_body.clone()),
        };

        let json = serde_json::to_string(&resp).unwrap();
        let decoded: HttpResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.body.unwrap(), binary_body);
    }

    /// Verify None body serializes as null and deserializes back.
    #[test]
    fn http_request_null_body_roundtrip() {
        let req = HttpRequest {
            method: "GET".into(),
            url: "https://example.com".into(),
            headers: Default::default(),
            body: None,
            timeout: None,
        };

        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains(r#""body":null"#));

        let decoded: HttpRequest = serde_json::from_str(&json).unwrap();
        assert!(decoded.body.is_none());
    }

    /// Simulate what a WASM plugin sends: manually construct the JSON with
    /// a base64 string body and verify the host deserializes it correctly.
    #[test]
    fn http_request_deserialize_from_plugin_json() {
        use base64::Engine;
        let raw_bytes: Vec<u8> = vec![0x00, 0x01, 0x80, 0xFF];
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);

        let json = format!(
            r#"{{
                "method": "POST",
                "url": "https://example.com/api",
                "body": "{b64}"
            }}"#
        );

        let req: HttpRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(req.body.unwrap(), raw_bytes);
    }

    /// Simulate what the host sends back: manually construct JSON with
    /// base64 body and verify plugin-side deserialization.
    #[test]
    fn http_response_deserialize_from_host_json() {
        use base64::Engine;
        let raw_bytes: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A];
        let b64 = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);

        let json = format!(
            r#"{{
                "status": 200,
                "headers": {{}},
                "body": "{b64}"
            }}"#
        );

        let resp: HttpResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(resp.body.unwrap(), raw_bytes);
    }
}
