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
use rustls::server::WantsServerCert;
use rustls::server::{ResolvesServerCert, WebPkiClientVerifier};
use rustls::{ConfigBuilder, RootCertStore, ServerConfig};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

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
    let builder = config_builder(
        &settings.min_version,
        settings.policy,
        settings.client_ca_path.as_deref(),
    )?;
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

    let mut config = builder
        .with_single_cert(certs, key)
        .map_err(|e| format!("failed to build TLS config: {e}"))?;
    config.alpn_protocols = http_alpn();
    Ok(Arc::new(config))
}

/// The listener's configuration with the certificate `resolver` serves, which
/// an ACME client keeps.
pub fn resolver_config(
    min_version: &str,
    policy: TlsPolicy,
    client_ca_path: Option<&Path>,
    resolver: Arc<dyn ResolvesServerCert>,
) -> Result<Arc<ServerConfig>, String> {
    let mut config =
        config_builder(min_version, policy, client_ca_path)?.with_cert_resolver(resolver);
    config.alpn_protocols = http_alpn();
    Ok(Arc::new(config))
}

/// The configuration a TLS-ALPN-01 validation handshake completes with
/// (RFC 8737): the challenge certificates `challenges` serve, ALPN
/// `acme-tls/1` only, and no client certificate, whatever the listener
/// requires of other clients.
pub fn challenge_config(
    min_version: &str,
    policy: TlsPolicy,
    challenges: Arc<dyn ResolvesServerCert>,
) -> Result<Arc<ServerConfig>, String> {
    let mut config = config_builder(min_version, policy, None)?.with_cert_resolver(challenges);
    config.alpn_protocols = vec![crate::acme::ACME_TLS_ALPN.to_vec()];
    Ok(Arc::new(config))
}

/// HTTP/2 preferred, HTTP/1.1 as the fallback.
fn http_alpn() -> Vec<Vec<u8>> {
    vec![b"h2".to_vec(), b"http/1.1".to_vec()]
}

/// The protocol versions, crypto provider and client authentication shared by
/// every configuration of the listener.
fn config_builder(
    min_version: &str,
    policy: TlsPolicy,
    client_ca_path: Option<&Path>,
) -> Result<ConfigBuilder<ServerConfig, WantsServerCert>, String> {
    let versions: Vec<&'static rustls::SupportedProtocolVersion> = match min_version {
        "1.3" => vec![&rustls::version::TLS13],
        _ if policy.requires_tls13() => {
            return Err(format!(
                "--tls-policy {} needs TLS 1.3: remove --tls-min-version 1.2",
                policy.name()
            ))
        }
        _ => vec![&rustls::version::TLS13, &rustls::version::TLS12],
    };
    let provider = Arc::new(policy.provider());
    let builder = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&versions)
        .map_err(|e| format!("failed to build TLS config: {e}"))?;
    Ok(match client_ca_path {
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
    })
}

/// The server side of a connection's TLS handshake. A ClientHello offering
/// ALPN `acme-tls/1` is an ACME CA validating the listener (RFC 8737): with a
/// `challenge` configuration it completes with that one and the connection is
/// closed, `None`, so it never reaches the gateway. Every other handshake
/// completes with `config`.
pub async fn accept<IO>(
    stream: IO,
    config: Arc<ServerConfig>,
    challenge: Option<Arc<ServerConfig>>,
) -> std::io::Result<Option<tokio_rustls::server::TlsStream<IO>>>
where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    let start =
        tokio_rustls::LazyConfigAcceptor::new(rustls::server::Acceptor::default(), stream).await?;
    if let Some(challenge) = challenge {
        let validation = start
            .client_hello()
            .alpn()
            .is_some_and(|mut protocols| protocols.any(|p| p == crate::acme::ACME_TLS_ALPN));
        if validation {
            let mut tls = start.into_stream(challenge).await?;
            let _ = tls.shutdown().await;
            return Ok(None);
        }
    }
    start.into_stream(config).await.map(Some)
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

    /// Accepts any server certificate and keeps the leaf it was shown.
    #[derive(Debug, Default)]
    struct RecordingVerifier(parking_lot::Mutex<Option<CertificateDer<'static>>>);

    impl rustls::client::danger::ServerCertVerifier for RecordingVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &rustls::pki_types::ServerName<'_>,
            _ocsp_response: &[u8],
            _now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            *self.0.lock() = Some(end_entity.clone().into_owned());
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            aws_lc_rs::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    /// A handshake to `config` and `challenge` through [`accept`] from a client
    /// offering `alpn` for `acme.test`: whether `accept` handed the connection
    /// on, and the certificate the client was shown.
    async fn handshake(
        config: Arc<ServerConfig>,
        challenge: Option<Arc<ServerConfig>>,
        alpn: &[u8],
    ) -> (std::io::Result<bool>, Option<CertificateDer<'static>>) {
        let verifier = Arc::new(RecordingVerifier::default());
        let mut client =
            rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("versions")
                .dangerous()
                .with_custom_certificate_verifier(Arc::clone(&verifier) as _)
                .with_no_client_auth();
        client.alpn_protocols = vec![alpn.to_vec()];
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let name = rustls::pki_types::ServerName::try_from("acme.test").expect("name");
        let (server, _client) = tokio::join!(
            accept(server_io, config, challenge),
            connector.connect(name, client_io)
        );
        let handed_on = server.map(|stream| stream.is_some());
        let shown = verifier.0.lock().clone();
        (handed_on, shown)
    }

    /// A ClientHello offering `acme-tls/1` completes with the challenge
    /// certificate and stops there, without a client certificate even when
    /// the listener requires one; any other completes with the listener's.
    #[tokio::test]
    async fn a_validation_handshake_completes_with_the_challenge_certificate() {
        let dir = tempfile::TempDir::new().expect("dir");
        let listener = server_config(&settings(dir.path(), false)).expect("config");
        let mtls = server_config(&settings(dir.path(), true)).expect("mtls config");
        let provider = TlsPolicy::PreferPostQuantum.provider();
        let challenges = Arc::new(crate::acme::Challenges::default());
        let challenge_cert =
            crate::acme::challenge_certificate("acme.test", &[7u8; 32], &provider).expect("cert");
        challenges.insert_for_test("acme.test", Arc::clone(&challenge_cert));
        let challenge = challenge_config(
            "1.3",
            TlsPolicy::PreferPostQuantum,
            challenges as Arc<dyn ResolvesServerCert>,
        )
        .expect("challenge config");

        for config in [&listener, &mtls] {
            let (handed_on, shown) = handshake(
                Arc::clone(config),
                Some(Arc::clone(&challenge)),
                crate::acme::ACME_TLS_ALPN,
            )
            .await;
            assert!(
                !handed_on.expect("handshake"),
                "a validation never reaches the gateway"
            );
            assert_eq!(shown.as_ref(), challenge_cert.cert.first());
        }

        let (handed_on, shown) =
            handshake(Arc::clone(&listener), Some(Arc::clone(&challenge)), b"h2").await;
        assert!(handed_on.expect("handshake"));
        assert_ne!(shown.as_ref(), challenge_cert.cert.first());

        let (handed_on, _) = handshake(listener, None, crate::acme::ACME_TLS_ALPN).await;
        assert!(
            handed_on.is_err(),
            "without ACME, acme-tls/1 matches no protocol of the listener"
        );
    }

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
        let rcgen::CertifiedKey {
            cert,
            signing_key: key_pair,
        } = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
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
