//! The listener's certificate from an ACME CA (RFC 8555), validated with
//! TLS-ALPN-01 (RFC 8737) on the listener itself, kept on disk and renewed.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use arc_swap::ArcSwapOption;
use barbacane_telemetry::MetricsRegistry;
use bytes::Bytes;
use http_body_util::BodyExt;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse,
    CertificateIdentifier, ChallengeType, HttpClient, Identifier, NewAccount, NewOrder,
    OrderStatus, RetryPolicy,
};
use parking_lot::RwLock;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use sha2::Digest;

/// The ALPN protocol of a TLS-ALPN-01 validation handshake (RFC 8737).
pub const ACME_TLS_ALPN: &[u8] = b"acme-tls/1";

/// Let's Encrypt's production directory, the default CA.
pub const LETS_ENCRYPT_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";

/// The first wait after a failed order; each failure doubles it.
const FIRST_BACKOFF: Duration = Duration::from_secs(10 * 60);

/// The longest wait between failed orders.
const MAX_BACKOFF: Duration = Duration::from_secs(6 * 60 * 60);

/// Bounds on how long the CA's renewal information is trusted before it is
/// asked again.
const ARI_RECHECK: (Duration, Duration) = (
    Duration::from_secs(60 * 60),
    Duration::from_secs(24 * 60 * 60),
);

/// Set while the listener has no certificate yet: the admin listener reports
/// the gateway not ready.
pub static AWAITING_CERTIFICATE: AtomicBool = AtomicBool::new(false);

/// What `--acme-*` configure.
#[derive(Debug, Clone)]
pub struct AcmeSettings {
    /// The names the certificate covers, lowercase, without duplicates.
    pub domains: Vec<String>,
    /// The CA's directory URL.
    pub directory: String,
    /// A CA certificate the directory's HTTPS certificate chains to, beside
    /// the built-in roots.
    pub directory_ca: Option<PathBuf>,
    /// A `mailto:` contact for the account.
    pub contact: Option<String>,
    /// Where the account and the certificate are kept.
    pub dir: PathBuf,
}

/// Parse `--acme-domain`: comma-separated DNS names. A wildcard, an IP
/// address, a malformed name or a repeated one is refused: TLS-ALPN-01
/// validates none of them.
pub fn parse_domains(value: &str) -> Result<Vec<String>, String> {
    let mut domains = Vec::new();
    for name in value.split(',').map(str::trim) {
        let name = name.trim_end_matches('.').to_ascii_lowercase();
        if name.is_empty() {
            return Err("--acme-domain lists an empty name".to_string());
        }
        if name.contains('*') {
            return Err(format!(
                "--acme-domain {name}: a wildcard needs DNS-01 validation, which the gateway does not do"
            ));
        }
        if name.parse::<IpAddr>().is_ok() {
            return Err(format!(
                "--acme-domain {name}: an IP address is not a DNS name"
            ));
        }
        let valid_label = |label: &str| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        };
        if name.len() > 253 || !name.split('.').all(valid_label) {
            return Err(format!("--acme-domain {name}: not a valid DNS name"));
        }
        if domains.contains(&name) {
            return Err(format!("--acme-domain lists {name} twice"));
        }
        domains.push(name);
    }
    Ok(domains)
}

/// The listener's certificate: none until the first is issued, then the
/// latest, which a renewal replaces for the handshakes that follow.
#[derive(Debug, Default)]
pub struct CertSlot(ArcSwapOption<CertifiedKey>);

impl ResolvesServerCert for CertSlot {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.0.load_full()
    }
}

/// The challenge certificates of the authorizations in progress, by name.
#[derive(Debug, Default)]
pub struct Challenges(RwLock<HashMap<String, Arc<CertifiedKey>>>);

impl Challenges {
    /// Install a challenge certificate outside an order, for tests.
    #[doc(hidden)]
    pub fn insert_for_test(&self, name: &str, key: Arc<CertifiedKey>) {
        self.0.write().insert(name.to_string(), key);
    }
}

impl ResolvesServerCert for Challenges {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = client_hello.server_name()?.to_ascii_lowercase();
        self.0.read().get(&name).cloned()
    }
}

/// Removes the challenge certificates it installed when the order that
/// installed them ends, however it ends.
struct InstalledChallenges<'a> {
    challenges: &'a Challenges,
    names: Vec<String>,
}

impl InstalledChallenges<'_> {
    fn install(&mut self, name: &str, key: Arc<CertifiedKey>) {
        self.challenges.0.write().insert(name.to_string(), key);
        self.names.push(name.to_string());
    }
}

impl Drop for InstalledChallenges<'_> {
    fn drop(&mut self) {
        let mut map = self.challenges.0.write();
        for name in &self.names {
            map.remove(name);
        }
    }
}

/// The certificate answering a TLS-ALPN-01 validation of `name`: self-signed,
/// for `name` only, with the critical acmeIdentifier extension holding the
/// SHA-256 digest of the key authorization (RFC 8737 section 3).
pub fn challenge_certificate(
    name: &str,
    key_authorization_digest: &[u8],
    provider: &CryptoProvider,
) -> Result<Arc<CertifiedKey>, String> {
    if key_authorization_digest.len() != 32 {
        return Err("a key authorization digest is 32 bytes".to_string());
    }
    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("challenge key: {e}"))?;
    let mut params = rcgen::CertificateParams::new(vec![name.to_string()])
        .map_err(|e| format!("challenge certificate for {name}: {e}"))?;
    params.custom_extensions = vec![rcgen::CustomExtension::new_acme_identifier(
        key_authorization_digest,
    )];
    let cert = params
        .self_signed(&key)
        .map_err(|e| format!("challenge certificate for {name}: {e}"))?;
    // Built from the signing key alone: rustls's certificate checks refuse
    // the critical acmeIdentifier extension, which only the CA reads.
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let signing_key = provider
        .key_provider
        .load_private_key(key_der)
        .map_err(|e| format!("challenge key: {e}"))?;
    Ok(Arc::new(CertifiedKey::new(
        vec![cert.der().clone()],
        signing_key,
    )))
}

/// An issued certificate, as kept in the store and served.
#[derive(Debug, Clone)]
pub struct Issued {
    key: Arc<CertifiedKey>,
    leaf: CertificateDer<'static>,
    names: BTreeSet<String>,
    not_before: SystemTime,
    not_after: SystemTime,
}

impl Issued {
    /// Parse the store's PEM: the chain, leaf first, then the PKCS#8 key.
    pub fn from_pem(pem: &str, provider: &CryptoProvider) -> Result<Self, String> {
        let chain = rustls_pemfile::certs(&mut pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("certificate chain: {e}"))?;
        let leaf = chain
            .first()
            .cloned()
            .ok_or("no certificate in the chain")?;
        let key = rustls_pemfile::private_key(&mut pem.as_bytes())
            .map_err(|e| format!("certificate key: {e}"))?
            .ok_or("no key beside the certificate")?;
        let (_, parsed) =
            x509_parser::parse_x509_certificate(&leaf).map_err(|e| format!("certificate: {e}"))?;
        let validity = parsed.validity();
        let time = |t: x509_parser::time::ASN1Time| {
            SystemTime::UNIX_EPOCH + Duration::from_secs(t.timestamp().max(0) as u64)
        };
        let names = parsed
            .subject_alternative_name()
            .ok()
            .flatten()
            .map(|san| {
                san.value
                    .general_names
                    .iter()
                    .filter_map(|name| match name {
                        x509_parser::extensions::GeneralName::DNSName(dns) => {
                            Some(dns.to_ascii_lowercase())
                        }
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (not_before, not_after) = (time(validity.not_before), time(validity.not_after));
        let key = CertifiedKey::from_der(chain, key, provider)
            .map_err(|e| format!("certificate and key: {e}"))?;
        Ok(Self {
            key: Arc::new(key),
            leaf,
            names,
            not_before,
            not_after,
        })
    }

    /// Whether it covers exactly `domains` and is still valid at `now`.
    pub fn serves(&self, domains: &[String], now: SystemTime) -> bool {
        self.not_after > now && self.names == domains.iter().cloned().collect::<BTreeSet<_>>()
    }

    /// When it expires.
    pub fn not_after(&self) -> SystemTime {
        self.not_after
    }

    /// Two thirds into its lifetime, when it is renewed without the CA's
    /// renewal information.
    pub fn two_thirds(&self) -> SystemTime {
        let lifetime = self
            .not_after
            .duration_since(self.not_before)
            .unwrap_or_default();
        self.not_before + lifetime * 2 / 3
    }
}

/// The wait after `failures` failed orders in a row: from ten minutes,
/// doubling, at most six hours.
pub fn backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    FIRST_BACKOFF
        .saturating_mul(1 << doublings)
        .min(MAX_BACKOFF)
}

/// A point of the window `[start, end]` chosen with `fraction` in `[0, 1]`:
/// RFC 9773 asks clients to spread their renewals over the window.
pub fn within_window(start: SystemTime, end: SystemTime, fraction: f64) -> SystemTime {
    let span = end.duration_since(start).unwrap_or_default();
    start + span.mul_f64(fraction.clamp(0.0, 1.0))
}

/// A uniform fraction in `[0, 1]`.
fn random_fraction() -> f64 {
    let mut bytes = [0u8; 4];
    if aws_lc_rs::rand::fill(&mut bytes).is_err() {
        return 0.5;
    }
    f64::from(u32::from_le_bytes(bytes)) / f64::from(u32::MAX)
}

/// The account and the certificate of one directory, under
/// `<dir>/<sha256(directory)>/`.
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Open the store of `directory` under `base`, creating it. Fails when it
    /// cannot be written: an order whose certificate cannot be kept would be
    /// ordered again at each start, against the CA's rate limits.
    pub fn open(base: &Path, directory: &str) -> Result<Self, String> {
        let dir = base.join(hex::encode(sha2::Sha256::digest(directory.as_bytes())));
        fs::create_dir_all(&dir).map_err(|e| format!("--acme-dir {}: {e}", base.display()))?;
        let probe = dir.join(".write-check");
        write_private(&probe, b"").map_err(|e| format!("--acme-dir {}: {e}", base.display()))?;
        let _ = fs::remove_file(probe);
        Ok(Self { dir })
    }

    fn account_path(&self) -> PathBuf {
        self.dir.join("account.json")
    }

    fn certificate_path(&self) -> PathBuf {
        self.dir.join("certificate.pem")
    }

    /// The stored account, if any.
    pub fn account(&self) -> Option<AccountCredentials> {
        let text = fs::read(self.account_path()).ok()?;
        serde_json::from_slice(&text).ok()
    }

    /// Keep the account.
    pub fn save_account(&self, credentials: &AccountCredentials) -> Result<(), String> {
        let json = serde_json::to_vec(credentials).map_err(|e| format!("account: {e}"))?;
        write_private(&self.account_path(), &json).map_err(|e| format!("account: {e}"))
    }

    /// The stored certificate, as PEM, if any.
    pub fn certificate(&self) -> Option<String> {
        fs::read_to_string(self.certificate_path()).ok()
    }

    /// Keep the certificate and its key, as PEM.
    pub fn save_certificate(&self, pem: &str) -> Result<(), String> {
        write_private(&self.certificate_path(), pem.as_bytes())
            .map_err(|e| format!("certificate: {e}"))
    }
}

/// Write `bytes` to `path` readable by the owner only, replacing it whole:
/// a crash leaves the previous file or the new one, never a part.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let next = path.with_extension("next");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&next)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&next, path)?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// The ACME client's HTTP transport: reqwest, on the process's crypto
/// provider, trusting `directory_ca` beside the built-in roots.
struct Transport(reqwest::Client);

impl Transport {
    fn new(directory_ca: Option<&Path>) -> Result<Self, String> {
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(path) = directory_ca {
            let pem = fs::read(path)
                .map_err(|e| format!("--acme-directory-ca {}: {e}", path.display()))?;
            for cert in reqwest::Certificate::from_pem_bundle(&pem)
                .map_err(|e| format!("--acme-directory-ca {}: {e}", path.display()))?
            {
                builder = builder.add_root_certificate(cert);
            }
        }
        builder
            .build()
            .map(Self)
            .map_err(|e| format!("ACME client: {e}"))
    }
}

impl HttpClient for Transport {
    fn request(
        &self,
        req: hyper::Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>>
    {
        let client = self.0.clone();
        Box::pin(async move {
            let (parts, body) = req.into_parts();
            let body = body
                .collect()
                .await
                .map(|collected| collected.to_bytes())
                .unwrap_or_default();
            let request = reqwest::Request::try_from(hyper::Request::from_parts(parts, body))
                .map_err(|e| instant_acme::Error::Other(Box::new(e)))?;
            let response = client
                .execute(request)
                .await
                .map_err(|e| instant_acme::Error::Other(Box::new(e)))?;
            Ok(BytesResponse::from(hyper::Response::from(response)))
        })
    }
}

/// Load the stored account, or create one and store it.
async fn account(settings: &AcmeSettings, store: &Store) -> Result<Account, String> {
    let builder = || {
        Transport::new(settings.directory_ca.as_deref())
            .map(|transport| Account::builder_with_http(Box::new(transport)))
    };
    if let Some(credentials) = store.account() {
        return builder()?
            .from_credentials(credentials)
            .await
            .map_err(|e| format!("ACME account: {e}"));
    }
    let contact: Vec<&str> = settings.contact.iter().map(String::as_str).collect();
    let (account, credentials) = builder()?
        .create(
            &NewAccount {
                contact: &contact,
                terms_of_service_agreed: true,
                only_return_existing: false,
            },
            settings.directory.clone(),
            None,
        )
        .await
        .map_err(|e| format!("ACME account: {e}"))?;
    store.save_account(&credentials)?;
    Ok(account)
}

/// Order a certificate for `settings.domains`, answering each authorization's
/// TLS-ALPN-01 challenge from `challenges`, and store it.
async fn order(
    settings: &AcmeSettings,
    account: &Account,
    store: &Store,
    challenges: &Challenges,
    provider: &CryptoProvider,
) -> Result<Issued, String> {
    let identifiers: Vec<Identifier> = settings
        .domains
        .iter()
        .map(|name| Identifier::Dns(name.clone()))
        .collect();
    let mut order = account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(|e| format!("new order: {e}"))?;

    let mut installed = InstalledChallenges {
        challenges,
        names: Vec::new(),
    };
    let mut authorizations = order.authorizations();
    while let Some(authorization) = authorizations.next().await {
        let mut authorization = authorization.map_err(|e| format!("authorization: {e}"))?;
        match authorization.status {
            AuthorizationStatus::Pending => {}
            AuthorizationStatus::Valid => continue,
            status => return Err(format!("authorization is {status:?}")),
        }
        let mut challenge = authorization
            .challenge(ChallengeType::TlsAlpn01)
            .ok_or("the CA offers no tls-alpn-01 challenge")?;
        let name = challenge.identifier().to_string();
        let digest = challenge.key_authorization().digest();
        installed.install(
            &name,
            challenge_certificate(&name, digest.as_ref(), provider)?,
        );
        challenge
            .set_ready()
            .await
            .map_err(|e| format!("challenge for {name}: {e}"))?;
    }

    let status = order
        .poll_ready(&RetryPolicy::default())
        .await
        .map_err(|e| format!("order: {e}"))?;
    drop(installed);
    if status != OrderStatus::Ready {
        return Err(format!("the order is {status:?}, not ready"));
    }

    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| format!("certificate key: {e}"))?;
    let csr = rcgen::CertificateParams::new(settings.domains.clone())
        .and_then(|params| params.serialize_request(&key))
        .map_err(|e| format!("certificate request: {e}"))?;
    order
        .finalize_csr(csr.der())
        .await
        .map_err(|e| format!("finalize: {e}"))?;
    let chain = order
        .poll_certificate(&RetryPolicy::default())
        .await
        .map_err(|e| format!("certificate: {e}"))?;
    let pem = format!("{}\n{}", chain.trim_end(), key.serialize_pem());
    let issued = Issued::from_pem(&pem, provider)?;
    store.save_certificate(&pem)?;
    Ok(issued)
}

/// When to renew `issued`: in the CA's suggested window when it gives one
/// (RFC 9773), else two thirds into its lifetime; and when to ask the CA
/// again.
async fn renewal_time(
    account: Option<&Account>,
    issued: &Issued,
) -> (SystemTime, Option<SystemTime>) {
    let fallback = issued.two_thirds();
    let Some(account) = account else {
        return (fallback, None);
    };
    let Ok(id) = CertificateIdentifier::try_from(&issued.leaf) else {
        return (fallback, None);
    };
    match account.renewal_info(&id).await {
        Ok((info, retry_after)) => {
            let to_system =
                |secs: i64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs.max(0) as u64);
            let at = within_window(
                to_system(info.suggested_window.start.unix_timestamp()),
                to_system(info.suggested_window.end.unix_timestamp()),
                random_fraction(),
            );
            let recheck = SystemTime::now() + retry_after.clamp(ARI_RECHECK.0, ARI_RECHECK.1);
            (at, Some(recheck))
        }
        Err(e) => {
            tracing::debug!(error = %e, "no ACME renewal information; renewing at two thirds of the lifetime");
            (fallback, None)
        }
    }
}

/// Serve `issued` from `slot`.
fn install(slot: &CertSlot, issued: &Issued, metrics: &MetricsRegistry) {
    slot.0.store(Some(Arc::clone(&issued.key)));
    AWAITING_CERTIFICATE.store(false, Ordering::SeqCst);
    let expiry = issued
        .not_after
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    metrics.set_tls_certificate_expiry(expiry);
}

/// Keep the listener's certificate: serve the stored one when it covers the
/// names and has not expired, order one otherwise, and renew it. A failed
/// order is retried with backoff while the current certificate is served.
pub async fn run(
    settings: AcmeSettings,
    store: Store,
    provider: Arc<CryptoProvider>,
    slot: Arc<CertSlot>,
    challenges: Arc<Challenges>,
    metrics: Arc<MetricsRegistry>,
) {
    let now = SystemTime::now();
    let mut current = store
        .certificate()
        .and_then(|pem| Issued::from_pem(&pem, &provider).ok())
        .filter(|issued| issued.serves(&settings.domains, now));
    match &current {
        Some(issued) => {
            install(&slot, issued, &metrics);
            tracing::info!(domains = ?settings.domains, "serving the stored ACME certificate");
        }
        None => AWAITING_CERTIFICATE.store(true, Ordering::SeqCst),
    }

    let mut account_handle: Option<Account> = None;
    let mut failures: u32 = 0;
    loop {
        if account_handle.is_none() {
            match account(&settings, &store).await {
                Ok(account) => account_handle = Some(account),
                Err(e) => tracing::warn!(error = %e, "ACME account unavailable"),
            }
        }

        // Wait until the current certificate is due, asking the CA again when
        // its renewal information says to.
        if let Some(issued) = &current {
            let (at, recheck) = renewal_time(account_handle.as_ref(), issued).await;
            let now = SystemTime::now();
            if at > now {
                let wake = recheck.map_or(at, |recheck| at.min(recheck));
                tokio::time::sleep(wake.duration_since(now).unwrap_or_default()).await;
                continue;
            }
        }

        let Some(account) = account_handle.as_ref() else {
            failures += 1;
            metrics.record_acme_order("failed");
            tokio::time::sleep(backoff(failures)).await;
            continue;
        };
        match order(&settings, account, &store, &challenges, &provider).await {
            Ok(issued) => {
                failures = 0;
                metrics.record_acme_order("issued");
                install(&slot, &issued, &metrics);
                tracing::info!(domains = ?settings.domains, "ACME certificate issued");
                current = Some(issued);
            }
            Err(e) => {
                failures += 1;
                metrics.record_acme_order("failed");
                let wait = backoff(failures);
                tracing::error!(error = %e, retry_in_secs = wait.as_secs(), "ACME order failed; the current certificate is still served");
                tokio::time::sleep(wait).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> CryptoProvider {
        rustls::crypto::aws_lc_rs::default_provider()
    }

    #[test]
    fn domains_are_dns_names_listed_once() {
        assert_eq!(
            parse_domains("API.example.com, www.example.com.").unwrap(),
            ["api.example.com", "www.example.com"]
        );
        for refused in [
            "",
            "a.example,",
            "*.example.com",
            "192.0.2.1",
            "::1",
            "a.example,A.example",
            "-a.example",
            "a_b.example",
            &format!("{}.example", "a".repeat(64)),
        ] {
            assert!(parse_domains(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_failed_order_waits_from_ten_minutes_doubling_to_six_hours() {
        let minutes = |n: u32| backoff(n).as_secs() / 60;
        assert_eq!([1, 2, 3, 4].map(minutes), [10, 20, 40, 80]);
        assert_eq!(minutes(6), 320);
        assert_eq!(minutes(7), 360);
        assert_eq!(minutes(1000), 360);
    }

    #[test]
    fn a_renewal_falls_within_its_window() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let end = start + Duration::from_secs(100);
        assert_eq!(within_window(start, end, 0.0), start);
        assert_eq!(within_window(start, end, 1.0), end);
        assert_eq!(
            within_window(start, end, 0.5),
            start + Duration::from_secs(50)
        );
        assert_eq!(within_window(start, end, 7.0), end);
        assert_eq!(within_window(end, start, 0.5), end);
    }

    /// RFC 8737 section 3: one SAN, the name, and a critical acmeIdentifier
    /// extension holding the key authorization's digest.
    #[test]
    fn a_challenge_certificate_carries_the_key_authorization_digest() {
        let digest = [0xab_u8; 32];
        let key = challenge_certificate("acme.test", &digest, &provider()).expect("cert");
        let (_, cert) = x509_parser::parse_x509_certificate(&key.cert[0]).expect("x509");
        let san = cert.subject_alternative_name().unwrap().unwrap();
        assert_eq!(
            san.value.general_names,
            [x509_parser::extensions::GeneralName::DNSName("acme.test")]
        );
        let acme_identifier = cert
            .extensions()
            .iter()
            .find(|ext| ext.oid.to_id_string() == "1.3.6.1.5.5.7.1.31")
            .expect("acmeIdentifier");
        assert!(acme_identifier.critical);
        // An OCTET STRING of 32 bytes: tag, length, digest.
        assert_eq!(acme_identifier.value[..2], [0x04, 32]);
        assert_eq!(acme_identifier.value[2..], digest);

        assert!(challenge_certificate("acme.test", &[0; 31], &provider()).is_err());
    }

    /// A store PEM: a chain for `names` valid from now for `days`, then its key.
    fn issued_pem(names: &[&str], days: u64) -> String {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params =
            rcgen::CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
                .unwrap();
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::minutes(1);
        params.not_after = now + time::Duration::days(days as i64);
        let cert = params.self_signed(&key).unwrap();
        format!("{}\n{}", cert.pem(), key.serialize_pem())
    }

    #[test]
    fn a_stored_certificate_serves_its_names_until_it_expires() {
        let pem = issued_pem(&["b.example", "a.example"], 90);
        let issued = Issued::from_pem(&pem, &provider()).expect("issued");
        let now = SystemTime::now();
        let domains = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert!(issued.serves(&domains(&["a.example", "b.example"]), now));
        assert!(!issued.serves(&domains(&["a.example"]), now));
        assert!(!issued.serves(&domains(&["a.example", "b.example", "c.example"]), now));
        assert!(!issued.serves(
            &domains(&["a.example", "b.example"]),
            issued.not_after() + Duration::from_secs(1)
        ));
        let two_thirds = issued.two_thirds();
        let sixty_days = Duration::from_secs(60 * 24 * 3600);
        assert!(two_thirds > now + sixty_days - Duration::from_secs(3600));
        assert!(two_thirds < now + sixty_days + Duration::from_secs(3600));
        assert!(Issued::from_pem("not a certificate", &provider()).is_err());
    }

    #[test]
    fn the_store_keeps_the_certificate_readable_by_its_owner_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path(), LETS_ENCRYPT_DIRECTORY).unwrap();
        assert!(store.certificate().is_none());
        store.save_certificate("pem").unwrap();
        assert_eq!(store.certificate().as_deref(), Some("pem"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.certificate_path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let other = Store::open(dir.path(), "https://other.example/directory").unwrap();
        assert!(other.certificate().is_none(), "one store per directory");

        let file = dir.path().join("a-file");
        fs::write(&file, b"").unwrap();
        assert!(Store::open(&file, LETS_ENCRYPT_DIRECTORY).is_err());
    }

    #[test]
    fn challenge_certificates_leave_with_their_order() {
        let challenges = Challenges::default();
        let key = challenge_certificate("acme.test", &[1; 32], &provider()).unwrap();
        {
            let mut installed = InstalledChallenges {
                challenges: &challenges,
                names: Vec::new(),
            };
            installed.install("acme.test", key);
            assert!(challenges.0.read().contains_key("acme.test"));
        }
        assert!(challenges.0.read().is_empty());
    }
}
