//! The listener's TLS configuration and its reload while serving.
//!
//! A reload builds a new configuration from the files and swaps it in: new
//! handshakes use it, established connections keep theirs. A configuration
//! that does not build is not swapped in.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use rustls::crypto::aws_lc_rs::{self, cipher_suite, kx_group};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};

/// The files and settings a listener's TLS configuration is built from.
#[derive(Debug, Clone)]
pub struct TlsSettings {
    /// Certificate chain, PEM.
    pub cert_path: PathBuf,
    /// Private key, PEM.
    pub key_path: PathBuf,
    /// Minimum TLS version: "1.2" or "1.3".
    pub min_version: String,
    /// The key exchange and cipher suites the listener accepts.
    pub policy: TlsPolicy,
    /// CA certificates, PEM, that client certificates must chain to. When set,
    /// every client presents one.
    pub client_ca_path: Option<PathBuf>,
}

impl TlsSettings {
    fn files(&self) -> impl Iterator<Item = &Path> {
        [self.cert_path.as_path(), self.key_path.as_path()]
            .into_iter()
            .chain(self.client_ca_path.as_deref())
    }
}

/// The key exchange and cipher suites a listener accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum TlsPolicy {
    /// Hybrid post-quantum key exchange (X25519MLKEM768) first; X25519,
    /// P-256 and P-384 for clients without it.
    PreferPostQuantum,
    /// Post-quantum key exchange only: X25519MLKEM768, SecP256r1MLKEM768,
    /// ML-KEM-1024 and ML-KEM-768. TLS 1.3 only.
    PostQuantum,
    /// CNSA 2.0: ML-KEM-1024 key exchange and the AES-256-GCM cipher suite
    /// only. TLS 1.3 only.
    Cnsa2,
}

impl TlsPolicy {
    /// The policy's name, as `--tls-policy` takes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::PreferPostQuantum => "prefer-post-quantum",
            Self::PostQuantum => "post-quantum",
            Self::Cnsa2 => "cnsa2",
        }
    }

    /// Whether the policy refuses every key exchange TLS 1.2 can negotiate.
    pub fn requires_tls13(self) -> bool {
        self != Self::PreferPostQuantum
    }

    /// The crypto provider the listener's handshakes use under this policy.
    /// A FIPS build keeps only the FIPS-approved groups.
    pub fn provider(self) -> CryptoProvider {
        let mut provider = aws_lc_rs::default_provider();
        match self {
            Self::PreferPostQuantum => {}
            Self::PostQuantum => {
                provider.kx_groups = vec![
                    kx_group::X25519MLKEM768,
                    kx_group::SECP256R1MLKEM768,
                    kx_group::MLKEM1024,
                    kx_group::MLKEM768,
                ];
            }
            Self::Cnsa2 => {
                provider.kx_groups = vec![kx_group::MLKEM1024];
                provider.cipher_suites = vec![cipher_suite::TLS13_AES_256_GCM_SHA384];
            }
        }
        if cfg!(feature = "fips") {
            provider.kx_groups.retain(|group| group.fips());
        }
        provider
    }
}

/// The `version` label of a completed handshake: `1.2` or `1.3`.
pub fn version_label(version: Option<rustls::ProtocolVersion>) -> &'static str {
    match version {
        Some(rustls::ProtocolVersion::TLSv1_3) => "1.3",
        Some(rustls::ProtocolVersion::TLSv1_2) => "1.2",
        _ => "other",
    }
}

/// The `key_exchange` label of a completed handshake: the group's TLS name.
pub fn key_exchange_label(
    group: Option<&'static dyn rustls::crypto::SupportedKxGroup>,
) -> &'static str {
    group
        .and_then(|group| group.name().as_str())
        .unwrap_or("other")
}

/// The `reason` label of a failed handshake: `incompatible` when the client
/// shares no protocol version, key exchange or cipher suite with the
/// listener, `error` otherwise.
pub fn failure_reason(error: &std::io::Error) -> &'static str {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        Some(rustls::Error::PeerIncompatible(_)) => "incompatible",
        _ => "error",
    }
}

/// The configuration a listener shares with every handshake.
pub type SharedServerConfig = Arc<ArcSwap<ServerConfig>>;

/// Build the server configuration `settings` describe.
pub fn server_config(settings: &TlsSettings) -> Result<Arc<ServerConfig>, String> {
    let certs = read_certs(&settings.cert_path, "certificate")?;
    let key_file = File::open(&settings.key_path).map_err(|e| {
        format!(
            "failed to open key file '{}': {e}",
            settings.key_path.display()
        )
    })?;
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut BufReader::new(key_file))
        .map_err(|e| {
            format!(
                "failed to parse key file '{}': {e}",
                settings.key_path.display()
            )
        })?
        .ok_or_else(|| format!("no private key found in '{}'", settings.key_path.display()))?;

    let versions: Vec<&'static rustls::SupportedProtocolVersion> =
        match settings.min_version.as_str() {
            "1.3" => vec![&rustls::version::TLS13],
            _ if settings.policy.requires_tls13() => {
                return Err(format!(
                    "--tls-policy {} needs TLS 1.3: remove --tls-min-version 1.2",
                    settings.policy.name()
                ))
            }
            _ => vec![&rustls::version::TLS13, &rustls::version::TLS12],
        };
    let provider = Arc::new(settings.policy.provider());
    let builder = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&versions)
        .map_err(|e| format!("failed to build TLS config: {e}"))?;
    let builder = match &settings.client_ca_path {
        Some(path) => {
            let mut roots = RootCertStore::empty();
            for cert in read_certs(path, "client CA")? {
                roots.add(cert).map_err(|e| {
                    format!("invalid client CA certificate in '{}': {e}", path.display())
                })?;
            }
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|e| format!("client CA '{}': {e}", path.display()))?;
            builder.with_client_cert_verifier(verifier)
        }
        None => builder.with_no_client_auth(),
    };
    let mut config = builder
        .with_single_cert(certs, key)
        .map_err(|e| format!("failed to build TLS config: {e}"))?;
    // Prefer HTTP/2, fall back to HTTP/1.1.
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

fn read_certs(path: &Path, what: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let file = File::open(path)
        .map_err(|e| format!("failed to open {what} file '{}': {e}", path.display()))?;
    let certs = rustls_pemfile::certs(&mut BufReader::new(file))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("failed to parse {what} file '{}': {e}", path.display()))?;
    if certs.is_empty() {
        return Err(format!("no certificates found in '{}'", path.display()));
    }
    Ok(certs)
}

/// A digest of the files `settings` names; `None` while one cannot be read.
pub fn fingerprint(settings: &TlsSettings) -> Option<[u8; 32]> {
    let mut digest = ::aws_lc_rs::digest::Context::new(&::aws_lc_rs::digest::SHA256);
    for path in settings.files() {
        let content = std::fs::read(path).ok()?;
        digest.update(&(content.len() as u64).to_le_bytes());
        digest.update(&content);
    }
    digest.finish().as_ref().try_into().ok()
}

/// Rebuild `config` from `settings` on SIGHUP, and when the files change,
/// checked every `interval` (never when it is zero). The SIGHUP handler and
/// the files' fingerprint are taken when this is called, so a signal or a
/// change after the call is not missed; the future runs until it is dropped.
pub fn reload(
    settings: TlsSettings,
    config: SharedServerConfig,
    interval: Duration,
) -> impl std::future::Future<Output = ()> + Send + 'static {
    let last = fingerprint(&settings);
    let hangup = hangup_signal();
    watch(settings, config, interval, last, hangup)
}

async fn watch(
    settings: TlsSettings,
    config: SharedServerConfig,
    interval: Duration,
    mut last: Option<[u8; 32]>,
    mut hangup: Hangup,
) {
    let mut ticker = (!interval.is_zero()).then(|| {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker
    });
    loop {
        let signalled = tokio::select! {
            () = next_hangup(&mut hangup) => true,
            () = next_tick(&mut ticker) => false,
        };
        let current = fingerprint(&settings);
        if !signalled && current == last {
            continue;
        }
        // The same files are not tried twice: a broken set is reported once,
        // and retried when it changes or on SIGHUP.
        last = current;
        let rebuilt = {
            let settings = settings.clone();
            tokio::task::spawn_blocking(move || server_config(&settings)).await
        };
        match rebuilt {
            Ok(Ok(new)) => {
                config.store(new);
                tracing::info!(
                    cert = %settings.cert_path.display(),
                    trigger = if signalled { "SIGHUP" } else { "file change" },
                    "TLS configuration reloaded"
                );
            }
            Ok(Err(e)) => tracing::error!(
                error = %e,
                "TLS configuration not reloaded; serving the previous one"
            ),
            Err(e) => tracing::error!(
                error = %e,
                "TLS configuration not reloaded; serving the previous one"
            ),
        }
    }
}

#[cfg(unix)]
type Hangup = Option<tokio::signal::unix::Signal>;
#[cfg(not(unix))]
type Hangup = ();

#[cfg(unix)]
fn hangup_signal() -> Hangup {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
        Ok(signal) => Some(signal),
        Err(e) => {
            tracing::warn!(error = %e, "SIGHUP does not reload TLS: no handler");
            None
        }
    }
}

#[cfg(not(unix))]
fn hangup_signal() -> Hangup {}

#[cfg(unix)]
async fn next_hangup(hangup: &mut Hangup) {
    if let Some(signal) = hangup {
        if signal.recv().await.is_some() {
            return;
        }
    }
    std::future::pending().await
}

#[cfg(not(unix))]
async fn next_hangup(_: &mut Hangup) {
    std::future::pending().await
}

async fn next_tick(ticker: &mut Option<tokio::time::Interval>) {
    match ticker {
        Some(ticker) => {
            ticker.tick().await;
        }
        None => std::future::pending().await,
    }
}

/// The HTTP/2 connection preface (RFC 9113 3.4).
const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// A TLS stream whose first bytes must fit the protocol ALPN negotiated: the
/// HTTP/2 preface after `h2`, anything else after `http/1.1` or no protocol.
/// The connection's protocol is otherwise told by its first bytes, so a client
/// could speak one protocol to the gateway and announce another to an
/// intermediary that reads ALPN. A read that shows the mismatch fails, which
/// closes the connection; the bytes read pass through unchanged.
pub struct PrefaceGate<T> {
    inner: T,
    h2: bool,
    /// Bytes of the preface matched so far; `None` once the protocol is settled.
    matched: Option<usize>,
}

impl<T> PrefaceGate<T> {
    pub fn new(inner: T, h2: bool) -> Self {
        Self {
            inner,
            h2,
            matched: Some(0),
        }
    }
}

impl<T: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for PrefaceGate<T> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = std::pin::Pin::new(&mut this.inner).poll_read(cx, buf);
        if let (std::task::Poll::Ready(Ok(())), Some(matched)) = (&result, this.matched) {
            let read = &buf.filled()[before..];
            let expected = &H2_PREFACE[matched..];
            let n = read.len().min(expected.len());
            let is_preface = read[..n] == expected[..n];
            let mismatch = if !is_preface {
                this.matched = None;
                this.h2
            } else if matched + n == H2_PREFACE.len() {
                this.matched = None;
                !this.h2
            } else {
                this.matched = Some(matched + n);
                false
            };
            if mismatch {
                buf.set_filled(before);
                return std::task::Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the connection does not speak the protocol ALPN negotiated",
                )));
            }
        }
        result
    }
}

impl<T: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for PrefaceGate<T> {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn through_gate(h2: bool, sent: &[u8]) -> std::io::Result<Vec<u8>> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut client, server) = tokio::io::duplex(256);
        client.write_all(sent).await.expect("write");
        drop(client);
        let mut gate = PrefaceGate::new(server, h2);
        let mut out = Vec::new();
        gate.read_to_end(&mut out).await.map(|_| out)
    }

    #[tokio::test]
    async fn a_connection_must_speak_the_protocol_alpn_negotiated() {
        let preface = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04";
        let request = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n";
        assert!(through_gate(false, preface).await.is_err());
        assert!(through_gate(true, request).await.is_err());
        assert_eq!(through_gate(true, preface).await.expect("h2"), preface);
        assert_eq!(
            through_gate(false, request).await.expect("http/1.1"),
            request
        );
        // A method that starts like the preface is HTTP/1.1.
        let pri = b"PRIX / HTTP/1.1\r\n\r\n";
        assert_eq!(through_gate(false, pri).await.expect("http/1.1"), pri);
    }

    fn settings(dir: &Path, client_ca: bool) -> TlsSettings {
        let rcgen::CertifiedKey { cert, key_pair } =
            rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        std::fs::write(dir.join("server.crt"), cert.pem()).unwrap();
        std::fs::write(dir.join("server.key"), key_pair.serialize_pem()).unwrap();
        if client_ca {
            std::fs::write(dir.join("ca.crt"), cert.pem()).unwrap();
        }
        TlsSettings {
            cert_path: dir.join("server.crt"),
            key_path: dir.join("server.key"),
            min_version: "1.2".to_string(),
            policy: TlsPolicy::PreferPostQuantum,
            client_ca_path: client_ca.then(|| dir.join("ca.crt")),
        }
    }

    fn group_names(policy: TlsPolicy) -> Vec<String> {
        policy
            .provider()
            .kx_groups
            .iter()
            .map(|group| format!("{:?}", group.name()))
            .collect()
    }

    #[test]
    fn each_policy_offers_its_key_exchange_groups() {
        // X25519 alone is not FIPS-approved, so a FIPS build leaves it out.
        let prefer_post_quantum: &[&str] = if cfg!(feature = "fips") {
            &["X25519MLKEM768", "secp256r1", "secp384r1"]
        } else {
            &["X25519MLKEM768", "X25519", "secp256r1", "secp384r1"]
        };
        assert_eq!(
            group_names(TlsPolicy::PreferPostQuantum),
            prefer_post_quantum
        );
        assert_eq!(
            group_names(TlsPolicy::PostQuantum),
            [
                "X25519MLKEM768",
                "secp256r1MLKEM768",
                "MLKEM1024",
                "MLKEM768"
            ]
        );
        assert_eq!(group_names(TlsPolicy::Cnsa2), ["MLKEM1024"]);
        let suites: Vec<_> = TlsPolicy::Cnsa2
            .provider()
            .cipher_suites
            .iter()
            .map(|suite| format!("{:?}", suite.suite()))
            .collect();
        assert_eq!(suites, ["TLS13_AES_256_GCM_SHA384"]);
    }

    /// A FIPS build runs aws-lc-rs on its FIPS module, for TLS and for the
    /// signatures and random bytes Barbacane computes itself.
    #[cfg(feature = "fips")]
    #[test]
    fn a_fips_build_runs_aws_lc_in_fips_mode() {
        ::aws_lc_rs::try_fips_mode().expect("aws-lc-rs runs in FIPS mode");
    }

    #[cfg(feature = "fips")]
    #[test]
    fn every_policy_builds_a_fips_server_config() {
        let dir = tempfile::TempDir::new().unwrap();
        let tls12 = settings(dir.path(), false);
        assert!(server_config(&tls12).unwrap().fips(), "TLS 1.2");
        for policy in [
            TlsPolicy::PreferPostQuantum,
            TlsPolicy::PostQuantum,
            TlsPolicy::Cnsa2,
        ] {
            let settings = TlsSettings {
                policy,
                min_version: "1.3".to_string(),
                ..settings(dir.path(), false)
            };
            assert!(
                server_config(&settings).unwrap().fips(),
                "{}",
                policy.name()
            );
        }
    }

    #[test]
    fn policy_names_are_the_flag_values() {
        use clap::ValueEnum as _;
        for policy in TlsPolicy::value_variants() {
            let value = policy.to_possible_value().unwrap();
            assert_eq!(value.get_name(), policy.name());
        }
    }

    #[test]
    fn a_post_quantum_policy_refuses_tls_1_2() {
        let dir = tempfile::TempDir::new().unwrap();
        for policy in [TlsPolicy::PostQuantum, TlsPolicy::Cnsa2] {
            let settings = TlsSettings {
                policy,
                ..settings(dir.path(), false)
            };
            let err = server_config(&settings).unwrap_err();
            assert!(err.contains("needs TLS 1.3"), "{err}");
            let tls13 = TlsSettings {
                min_version: "1.3".to_string(),
                ..settings
            };
            assert!(server_config(&tls13).is_ok());
        }
    }

    #[test]
    fn the_fingerprint_follows_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), true);
        let first = fingerprint(&settings).expect("readable");
        assert_eq!(fingerprint(&settings), Some(first));

        for path in [&settings.cert_path, &settings.key_path] {
            let before = fingerprint(&settings);
            let mut content = std::fs::read(path).unwrap();
            content.push(b'\n');
            std::fs::write(path, content).unwrap();
            assert_ne!(fingerprint(&settings), before, "{}", path.display());
        }
        let ca = settings.client_ca_path.clone().unwrap();
        let before = fingerprint(&settings);
        std::fs::write(&ca, b"changed").unwrap();
        assert_ne!(fingerprint(&settings), before);

        std::fs::remove_file(&ca).unwrap();
        assert_eq!(fingerprint(&settings), None);
    }

    #[test]
    fn a_client_ca_without_certificates_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = settings(dir.path(), true);
        assert!(server_config(&settings).is_ok());

        let ca = settings.client_ca_path.clone().unwrap();
        std::fs::write(&ca, b"").unwrap();
        let error = server_config(&settings).unwrap_err();
        assert!(error.contains("no certificates found"), "{error}");

        settings.client_ca_path = Some(dir.path().join("absent.crt"));
        let error = server_config(&settings).unwrap_err();
        assert!(error.contains("failed to open client CA file"), "{error}");
    }

    #[test]
    fn a_key_that_does_not_match_the_certificate_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), false);
        let other = rcgen::KeyPair::generate().unwrap();
        std::fs::write(&settings.key_path, other.serialize_pem()).unwrap();
        assert!(server_config(&settings).is_err());
    }

    /// A SIGHUP that arrives after `reload` returns, before its future first
    /// runs, reloads the configuration.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_sighup_before_the_first_poll_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), false);
        let shared: SharedServerConfig = Arc::new(ArcSwap::new(server_config(&settings).unwrap()));
        let before = shared.load_full();
        let watcher = reload(settings, Arc::clone(&shared), Duration::ZERO);

        let sent = std::process::Command::new("kill")
            .args(["-HUP", &std::process::id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        tokio::time::sleep(Duration::from_millis(200)).await;

        let task = tokio::spawn(watcher);
        let reloaded = tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::ptr_eq(&shared.load_full(), &before) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        task.abort();
        assert!(reloaded.is_ok(), "the SIGHUP was lost");
    }
}
