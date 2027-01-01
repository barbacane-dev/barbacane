//! NATS publisher for the Barbacane gateway.
//!
//! Provides a connection-caching NATS client for the `host_nats_publish` host function.
//! Connections are lazily established on first publish and cached by server URL.
//! A dedicated tokio runtime keeps NATS background tasks alive between publishes.

use crate::broker::{BrokerError, ConnectionCache, PublishResult};
use bytes::Bytes;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// Upper bound on cached NATS connections, so a plugin can't force unbounded
/// connection growth by publishing to many distinct server strings. A full
/// cache drops its least recently used connection to make room.
const MAX_NATS_CONNECTIONS: usize = 256;

/// Timeout for establishing a NATS connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Timeout for an individual publish operation.
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(10);

/// NATS publisher with connection caching.
///
/// Owns a dedicated tokio runtime so that `async_nats::Client` background tasks
/// (heartbeats, reconnection) stay alive between publish calls. Connections are
/// created lazily on first publish and reused for subsequent messages to the same server.
pub struct NatsPublisher {
    runtime: Option<tokio::runtime::Runtime>,
    connections: Mutex<ConnectionCache<async_nats::Client>>,
    /// When false, server addresses resolving to internal/metadata ranges are
    /// rejected (SSRF guard). Operators opt in for trusted internal servers.
    allow_internal_egress: bool,
}

impl NatsPublisher {
    /// Create a new NATS publisher with its own background runtime.
    pub fn new(allow_internal_egress: bool) -> Result<Self, BrokerError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("nats-runtime")
            .enable_all()
            .build()
            .map_err(|e| BrokerError::ConnectionFailed(format!("failed to create runtime: {e}")))?;
        Ok(Self {
            runtime: Some(runtime),
            connections: Mutex::new(ConnectionCache::new(MAX_NATS_CONNECTIONS)),
            allow_internal_egress,
        })
    }

    /// Blocking publish for use from sync WASM host functions, given up after
    /// `limit`.
    ///
    /// Must be called from a thread that is NOT inside a tokio runtime context
    /// (e.g. from within `std::thread::scope`).
    pub fn publish_blocking(
        &self,
        limit: Duration,
        url: &str,
        subject: &str,
        payload: Bytes,
        headers: BTreeMap<String, String>,
    ) -> Result<PublishResult, BrokerError> {
        self.runtime().block_on(async {
            tokio::time::timeout(limit, self.publish(url, subject, payload, headers))
                .await
                .map_err(|_| BrokerError::Timeout)?
        })
    }

    /// Publish a message to a NATS subject (async).
    async fn publish(
        &self,
        url: &str,
        subject: &str,
        payload: Bytes,
        headers: BTreeMap<String, String>,
    ) -> Result<PublishResult, BrokerError> {
        let client = self.get_or_connect(url).await?;

        if headers.is_empty() {
            tokio::time::timeout(
                PUBLISH_TIMEOUT,
                client.publish(subject.to_string(), payload),
            )
            .await
            .map_err(|_| BrokerError::Timeout)?
            .map_err(|e| BrokerError::PublishFailed(e.to_string()))?;
        } else {
            let mut header_map = async_nats::HeaderMap::new();
            for (k, v) in &headers {
                header_map.insert(k.as_str(), v.as_str());
            }
            tokio::time::timeout(
                PUBLISH_TIMEOUT,
                client.publish_with_headers(subject.to_string(), header_map, payload),
            )
            .await
            .map_err(|_| BrokerError::Timeout)?
            .map_err(|e| BrokerError::PublishFailed(e.to_string()))?;
        }

        Ok(PublishResult::success(subject.to_string()))
    }

    /// Get a cached connection or establish a new one.
    async fn get_or_connect(&self, url: &str) -> Result<async_nats::Client, BrokerError> {
        // Check cache (lock is held briefly, no await while locked)
        {
            if let Some(client) = self.connections.lock().get(url) {
                return Ok(client);
            }
        }

        // SSRF guard: resolve once and refuse internal/metadata targets unless the
        // operator has opted into internal egress.
        let scheme = nats_scheme(url)?;
        let configured: async_nats::ServerAddr = url
            .parse()
            .map_err(|e| BrokerError::ConnectionFailed(format!("invalid NATS URL: {e}")))?;
        let addrs = match crate::http_client::resolve_permitted_addrs(
            configured.host(),
            configured.port(),
            self.allow_internal_egress,
        )
        .await
        {
            Ok(a) => a,
            Err(crate::http_client::HostGuardError::Blocked(h)) => {
                return Err(BrokerError::Blocked(h));
            }
            Err(crate::http_client::HostGuardError::Resolve(m)) => {
                return Err(BrokerError::ConnectionFailed(m));
            }
        };

        // Servers advertised in INFO.connect_urls never pass the SSRF guard, so
        // they are refused and the pool keeps only the servers configured here.
        let mut options = async_nats::ConnectOptions::new().ignore_discovered_servers();
        let (servers, tls) = connect_plan(scheme, configured, &addrs, self.allow_internal_egress)?;
        if let Some(tls) = tls {
            options = options.tls_client_config(tls);
        }
        let client = tokio::time::timeout(CONNECT_TIMEOUT, options.connect(servers))
            .await
            .map_err(|_| BrokerError::Timeout)?
            .map_err(|e| BrokerError::ConnectionFailed(e.to_string()))?;

        tracing::info!(url = %url, "established NATS connection");

        self.connections
            .lock()
            .insert(url.to_string(), client.clone());

        Ok(client)
    }
}

/// The URL's scheme, lowercased: `nats` (also for a bare `host:port`), `tls`,
/// `ws` or `wss`. Any other scheme is an error rather than a silent plaintext
/// connection, so a typo cannot downgrade the transport.
fn nats_scheme(url: &str) -> Result<&'static str, BrokerError> {
    let Some((scheme, _)) = url.trim_start().split_once("://") else {
        return Ok("nats");
    };
    ["nats", "tls", "ws", "wss"]
        .into_iter()
        .find(|s| scheme.eq_ignore_ascii_case(s))
        .ok_or_else(|| {
            BrokerError::ConnectionFailed(format!("unsupported NATS URL scheme '{scheme}'"))
        })
}

/// The servers to connect to, and the TLS configuration if one is needed. The
/// client resolves a name again when it connects, so with the guard on it is
/// given the vetted addresses, in the URL's scheme; a TLS server is then
/// verified against the configured name, which the address no longer carries.
/// With internal egress allowed, a `tls://`, `ws://` or `wss://` URL is used
/// as written, so a TLS handshake keeps its server name (SNI).
fn connect_plan(
    scheme: &str,
    configured: async_nats::ServerAddr,
    addrs: &[std::net::SocketAddr],
    allow_internal_egress: bool,
) -> Result<(Vec<async_nats::ServerAddr>, Option<rustls::ClientConfig>), BrokerError> {
    if scheme != "nats" && allow_internal_egress {
        return Ok((vec![configured], None));
    }
    let tls = matches!(scheme, "tls" | "wss")
        .then(|| named_server_tls_config(configured.host()))
        .transpose()?;
    Ok((pinned_servers(&configured, addrs)?, tls))
}

/// One server per vetted address: the configured URL with its host replaced by
/// the address, so the scheme, port and websocket path stay and the client has
/// no name to resolve again.
fn pinned_servers(
    configured: &async_nats::ServerAddr,
    addrs: &[std::net::SocketAddr],
) -> Result<Vec<async_nats::ServerAddr>, BrokerError> {
    addrs
        .iter()
        .map(|addr| {
            let mut url = configured.clone().into_inner();
            url.set_ip_host(addr.ip())
                .and_then(|()| url.set_port(Some(addr.port())))
                .map_err(|()| BrokerError::ConnectionFailed(format!("cannot pin {addr}")))?;
            async_nats::ServerAddr::from_url(url).map_err(|e| {
                BrokerError::ConnectionFailed(format!("invalid pinned NATS address: {e}"))
            })
        })
        .collect()
}

/// The TLS configuration of a pinned NATS server: the Mozilla root
/// certificates (webpki-roots), on aws-lc-rs, verifying the certificate against
/// `host`, the name the URL gives, while the connection goes to an address.
/// The handshake carries no server name (SNI).
fn named_server_tls_config(host: &str) -> Result<rustls::ClientConfig, BrokerError> {
    let tls_error =
        |e: String| BrokerError::ConnectionFailed(format!("NATS TLS configuration: {e}"));
    let name = rustls::pki_types::ServerName::try_from(host.trim_matches(['[', ']']).to_string())
        .map_err(|e| tls_error(e.to_string()))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let roots = Arc::new(rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    });
    let inner =
        rustls::client::WebPkiServerVerifier::builder_with_provider(roots, Arc::clone(&provider))
            .build()
            .map_err(|e| tls_error(e.to_string()))?;
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| tls_error(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NamedServerVerifier { name, inner }))
        .with_no_client_auth())
}

/// Verifies a server's certificate against a fixed name instead of the address
/// the connection went to.
#[derive(Debug)]
struct NamedServerVerifier {
    name: rustls::pki_types::ServerName<'static>,
    inner: Arc<rustls::client::WebPkiServerVerifier>,
}

impl rustls::client::danger::ServerCertVerifier for NamedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        self.inner
            .verify_server_cert(end_entity, intermediates, &self.name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

impl NatsPublisher {
    /// The runtime, which is present for the whole life of the value and taken
    /// only by `Drop`.
    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime
            .as_ref()
            .expect("the runtime is taken only while dropping")
    }
}

impl Drop for NatsPublisher {
    /// Hand the runtime to tokio's background shutdown instead of waiting for
    /// it here.
    ///
    /// Dropping a runtime blocks until its workers stop, which tokio refuses
    /// inside an async context. This type is reachable from tasks running on
    /// the gateway's runtime, so the last reference can fall anywhere, and
    /// `shutdown_background` is safe wherever that happens.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(test)]
mod drop_safety_tests {
    use super::*;

    /// The gateway holds this behind an `Arc` that background tasks clone, so
    /// the last reference can fall on a tokio worker. Dropping a runtime there
    /// blocks, which tokio refuses, and the process died on an ordinary
    /// shutdown because of it.
    #[test]
    fn dropping_inside_a_runtime_does_not_panic() {
        let outer = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("outer runtime");

        outer.block_on(async {
            let publisher = NatsPublisher::new(true).expect("publisher");
            drop(publisher);
        });
    }

    /// And from a spawned task, which is where the gateway's eviction and
    /// hot-reload tasks would drop it.
    #[test]
    fn dropping_inside_a_spawned_task_does_not_panic() {
        let outer = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("outer runtime");

        outer.block_on(async {
            let shared = std::sync::Arc::new(NatsPublisher::new(true).expect("publisher"));
            let held = shared.clone();
            let task = tokio::spawn(async move {
                // The task outlives the local reference, so its drop is last.
                drop(held);
            });
            drop(shared);
            task.await.expect("task");
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publisher_starts_empty() {
        let publisher = NatsPublisher::new(true).expect("nats publisher");
        let conns = publisher.connections.lock();
        assert!(conns.is_empty());
    }

    fn vetted() -> Vec<std::net::SocketAddr> {
        vec![
            "203.0.113.7:4222".parse().expect("addr"),
            "[2001:db8::7]:4222".parse().expect("addr"),
        ]
    }

    /// Every scheme's server list carries the vetted addresses, never the
    /// hostname the client could resolve again, and keeps the scheme and a
    /// websocket path.
    #[test]
    fn pinned_servers_use_vetted_addresses_in_the_urls_scheme() {
        for (url, rendered) in [
            (
                "nats://broker.example.com:4222",
                ["nats://203.0.113.7:4222", "nats://[2001:db8::7]:4222"],
            ),
            (
                "broker.example.com:4222",
                ["nats://203.0.113.7:4222", "nats://[2001:db8::7]:4222"],
            ),
            (
                "TLS://broker.example.com:4222",
                ["tls://203.0.113.7:4222", "tls://[2001:db8::7]:4222"],
            ),
            (
                "ws://broker.example.com:4222/nats",
                ["ws://203.0.113.7:4222/nats", "ws://[2001:db8::7]:4222/nats"],
            ),
            (
                "wss://broker.example.com:4222/nats",
                [
                    "wss://203.0.113.7:4222/nats",
                    "wss://[2001:db8::7]:4222/nats",
                ],
            ),
        ] {
            let configured: async_nats::ServerAddr = url.parse().expect("url");
            let servers = pinned_servers(&configured, &vetted()).expect("servers");
            let got: Vec<&str> = servers
                .iter()
                .map(async_nats::ServerAddr::as_url_str)
                .collect();
            assert_eq!(got, rendered, "{url}");
            assert!(servers
                .iter()
                .all(|s| !s.as_url_str().contains("broker.example.com")));
            assert_eq!(
                servers.iter().all(async_nats::ServerAddr::tls_required),
                url.to_ascii_lowercase().starts_with("tls://"),
                "{url}: TLS is kept and never added"
            );
        }
    }

    /// With the guard on, every scheme connects to the vetted addresses, and a
    /// TLS one carries its own TLS configuration; with internal egress allowed,
    /// a TLS or websocket URL is used as written.
    #[test]
    fn with_the_guard_on_every_scheme_connects_to_the_vetted_addresses() {
        for url in [
            "nats://broker.example.com:4222",
            "tls://broker.example.com:4222",
            "ws://broker.example.com:4222/nats",
            "wss://broker.example.com:4222/nats",
        ] {
            let scheme = nats_scheme(url).expect("scheme");
            let configured: async_nats::ServerAddr = url.parse().expect("url");
            let (servers, tls) =
                connect_plan(scheme, configured.clone(), &vetted(), false).expect("plan");
            assert!(
                servers
                    .iter()
                    .all(|s| !s.as_url_str().contains("broker.example.com")),
                "{url}: {servers:?}"
            );
            assert_eq!(tls.is_some(), matches!(scheme, "tls" | "wss"), "{url}");
            let (servers, tls) = connect_plan(scheme, configured, &vetted(), true).expect("plan");
            if scheme != "nats" {
                assert_eq!(servers.len(), 1);
                assert!(
                    servers[0].as_url_str().contains("broker.example.com"),
                    "{url}"
                );
                assert!(tls.is_none());
            }
        }
    }

    /// A pinned TLS server is verified against the configured name.
    #[test]
    fn a_pinned_tls_server_is_verified_against_its_name() {
        assert!(named_server_tls_config("broker.example.com").is_ok());
        assert!(named_server_tls_config("[2001:db8::7]").is_ok());
        assert!(named_server_tls_config("not a name").is_err());
    }

    /// A scheme async_nats does not accept fails instead of quietly becoming a
    /// plaintext NATS connection, so a typo cannot downgrade the transport.
    #[test]
    fn unsupported_scheme_is_refused() {
        for url in ["tsl://broker.example.com:4222", "http://broker.example.com"] {
            let err = nats_scheme(url).expect_err("unsupported scheme must fail");
            assert!(
                matches!(err, BrokerError::ConnectionFailed(ref m) if m.contains("unsupported")),
                "{url}: {err}"
            );
        }
        assert_eq!(
            nats_scheme("WSS://broker.example.com").expect("scheme"),
            "wss"
        );
        assert_eq!(
            nats_scheme("broker.example.com:4222").expect("scheme"),
            "nats"
        );
    }

    #[test]
    fn blocks_internal_server_when_egress_disallowed() {
        let publisher = NatsPublisher::new(false).expect("nats publisher");
        let result = publisher.publish_blocking(
            Duration::MAX,
            "nats://169.254.169.254:4222",
            "test.subject",
            Bytes::from_static(b"hello"),
            BTreeMap::new(),
        );
        assert!(matches!(result, Err(BrokerError::Blocked(_))));
    }

    #[test]
    fn publish_blocking_connection_refused() {
        let publisher = NatsPublisher::new(true).expect("nats publisher");
        let result = publisher.publish_blocking(
            Duration::MAX,
            "nats://127.0.0.1:19999",
            "test.subject",
            Bytes::from_static(b"hello"),
            BTreeMap::new(),
        );
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, BrokerError::ConnectionFailed(_)));
    }

    /// A TCP listener that accepts connections and never answers.
    fn silent_server() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });
        port
    }

    /// A publish to a server that never answers gives up at its limit, not
    /// at the connect timeout.
    #[test]
    fn a_publish_gives_up_at_its_limit() {
        let port = silent_server();
        let publisher = NatsPublisher::new(true).expect("nats publisher");
        let started = std::time::Instant::now();
        let result = publisher.publish_blocking(
            Duration::from_millis(200),
            &format!("nats://127.0.0.1:{port}"),
            "test.subject",
            Bytes::from_static(b"hello"),
            BTreeMap::new(),
        );
        assert!(matches!(result, Err(BrokerError::Timeout)), "{result:?}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn publish_blocking_from_thread_scope() {
        let publisher = NatsPublisher::new(true).expect("nats publisher");
        let result = std::thread::scope(|s| {
            s.spawn(|| {
                publisher.publish_blocking(
                    Duration::MAX,
                    "nats://127.0.0.1:19999",
                    "test.subject",
                    Bytes::from_static(b"hello"),
                    BTreeMap::new(),
                )
            })
            .join()
            .unwrap()
        });
        assert!(matches!(result, Err(BrokerError::ConnectionFailed(_))));
    }

    #[test]
    fn publish_blocking_with_headers() {
        let publisher = NatsPublisher::new(true).expect("nats publisher");
        let mut headers = BTreeMap::new();
        headers.insert("x-request-id".to_string(), "req-123".to_string());
        headers.insert("x-trace-id".to_string(), "trace-456".to_string());

        let result = publisher.publish_blocking(
            Duration::MAX,
            "nats://127.0.0.1:19999",
            "events.orders",
            Bytes::from_static(b"hello"),
            headers,
        );
        // Connection refused, but validates the headers code path
        assert!(matches!(result, Err(BrokerError::ConnectionFailed(_))));
    }
}
