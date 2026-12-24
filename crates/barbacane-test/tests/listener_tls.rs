//! The listener's TLS: client certificates (`--tls-client-ca`), the minimum
//! version (`--tls-min-version`), the key exchange policy (`--tls-policy`),
//! and reloading the certificate, key and client CA while serving.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use barbacane_test::gateway::{LoggedChild, LISTEN_ANY_PORT, STARTUP_TIMEOUT};
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedKey, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

/// Whether the gateway under test is a FIPS build (`--features fips`), which
/// the FIPS CI job says with `BARBACANE_TEST_FIPS=1`.
fn fips_gateway() -> bool {
    std::env::var("BARBACANE_TEST_FIPS").is_ok_and(|value| value == "1")
}

fn binary() -> PathBuf {
    barbacane_test::gateway::find_barbacane_binary()
        .map(PathBuf::from)
        .expect("barbacane binary not found; run `cargo build -p barbacane` first")
}

/// One mock route, `GET /ping` answering `pong`.
fn artifact(dir: &Path) -> PathBuf {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repository root")
        .to_path_buf();
    let mock = repo.join("plugins/mock/mock.wasm");
    assert!(
        mock.exists(),
        "{} is not built; run `make plugins`",
        mock.display()
    );
    std::fs::write(
        dir.join("barbacane.yaml"),
        format!("plugins:\n  mock:\n    path: {}\n", mock.display()),
    )
    .expect("manifest");
    std::fs::write(
        dir.join("api.yaml"),
        r#"openapi: "3.0.3"
info: { title: tls, version: "1.0.0" }
paths:
  /ping:
    get:
      operationId: ping
      x-barbacane-dispatch: { name: mock, config: { status: 200, body: "pong" } }
      responses: { "200": { description: ok } }
"#,
    )
    .expect("spec");
    let out = dir.join("api.bca");
    let status = Command::new(binary())
        .args(["compile", "-s"])
        .arg(dir.join("api.yaml"))
        .arg("-m")
        .arg(dir.join("barbacane.yaml"))
        .arg("-o")
        .arg(&out)
        .env_remove("BARBACANE_SIGNING_KEY")
        .output()
        .expect("compile");
    assert!(status.status.success(), "{status:?}");
    out
}

/// A server certificate for `localhost`, self-signed.
struct ServerCert {
    cert: String,
    key: String,
    der: CertificateDer<'static>,
}

fn server_cert() -> ServerCert {
    let CertifiedKey { cert, key_pair } =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).expect("server cert");
    ServerCert {
        cert: cert.pem(),
        key: key_pair.serialize_pem(),
        der: cert.der().clone(),
    }
}

/// A self-signed ML-DSA-87 certificate for `localhost` and its key, valid
/// until 2126, from `tests/fixtures/tls` (made with OpenSSL 3.5 or later; the
/// key serves these tests only).
fn ml_dsa_87_cert() -> ServerCert {
    use rustls::pki_types::pem::PemObject;
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/tls");
    let cert = std::fs::read_to_string(dir.join("ml-dsa-87-localhost.crt")).expect("cert");
    let key = std::fs::read_to_string(dir.join("ml-dsa-87-localhost.key")).expect("key");
    let der = CertificateDer::from_pem_slice(cert.as_bytes()).expect("a PEM certificate");
    ServerCert { cert, key, der }
}

/// A CA and the client certificates it signs.
struct Ca {
    params: CertificateParams,
    key: KeyPair,
    pem: String,
}

impl Ca {
    fn new(name: &str) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        let key = KeyPair::generate().expect("ca key");
        let pem = params.clone().self_signed(&key).expect("ca cert").pem();
        Self { params, key, pem }
    }

    fn client(&self, name: &str) -> Client {
        let issuer = self.params.clone().self_signed(&self.key).expect("issuer");
        let mut params = CertificateParams::new(vec![name.to_string()]).expect("params");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        let key = KeyPair::generate().expect("client key");
        let cert = params
            .signed_by(&key, &issuer, &self.key)
            .expect("client cert");
        Client {
            cert: cert.der().clone(),
            key: PrivateKeyDer::try_from(key.serialize_der()).expect("key der"),
        }
    }
}

struct Client {
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
}

/// `GET /ping` over TLS, trusting `roots`, presenting `client` when given.
/// Returns the response and the certificate the server presented.
fn ping(
    port: u16,
    roots: &[&CertificateDer<'static>],
    client: Option<&Client>,
) -> Result<(String, CertificateDer<'static>), String> {
    let mut store = rustls::RootCertStore::empty();
    for root in roots {
        store.add((*root).clone()).map_err(|e| e.to_string())?;
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(store);
    let config = match client {
        Some(client) => builder
            .with_client_auth_cert(vec![client.cert.clone()], client.key.clone_key())
            .map_err(|e| e.to_string())?,
        None => builder.with_no_client_auth(),
    };
    let mut conn = rustls::ClientConnection::new(
        Arc::new(config),
        "localhost".try_into().expect("server name"),
    )
    .map_err(|e| e.to_string())?;
    let mut socket =
        std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let mut stream = rustls::Stream::new(&mut conn, &mut socket);
    stream
        .write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut response = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => response.extend_from_slice(&buf[..n]),
            Err(_) if !response.is_empty() => break,
            Err(e) => return Err(e.to_string()),
        }
    }
    let response = String::from_utf8_lossy(&response).into_owned();
    if !response.starts_with("HTTP/1.1 200") || !response.contains("pong") {
        return Err(format!("unexpected response: {response}"));
    }
    let presented = conn
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or("no server certificate")?
        .clone()
        .into_owned();
    Ok((response, presented))
}

struct Files {
    cert: PathBuf,
    key: PathBuf,
    ca: PathBuf,
}

impl Files {
    fn new(dir: &Path) -> Self {
        Self {
            cert: dir.join("server.crt"),
            key: dir.join("server.key"),
            ca: dir.join("clients.crt"),
        }
    }

    fn serve(&self, cert: &ServerCert) {
        std::fs::write(&self.cert, &cert.cert).expect("write cert");
        std::fs::write(&self.key, &cert.key).expect("write key");
    }
}

/// `serve` over TLS from `files`, with `args`; returns the process and its port.
fn spawn(artifact: &Path, files: &Files, args: &[&str]) -> (LoggedChild, u16) {
    let mut cmd = Command::new(binary());
    cmd.arg("serve")
        .arg("--artifact")
        .arg(artifact)
        .args([
            "--listen",
            LISTEN_ANY_PORT,
            "--admin-bind",
            "off",
            "--allow-unsigned",
        ])
        .arg("--tls-cert")
        .arg(&files.cert)
        .arg("--tls-key")
        .arg(&files.key)
        .args(args)
        .env_remove("BARBACANE_TRUSTED_PUBKEY");
    let mut process = LoggedChild::spawn(&mut cmd).expect("spawn the gateway");
    let port = process
        .announced_port("barbacane: listening on", STARTUP_TIMEOUT)
        .unwrap_or_else(|| panic!("the gateway did not start:\n{}", process.log().text()));
    (process, port)
}

fn sighup(process: &LoggedChild) {
    let pid = process.id().expect("running") as i32;
    // SAFETY: signalling a child this test spawned and still owns.
    let sent = unsafe { libc::kill(pid, libc::SIGHUP) };
    assert_eq!(sent, 0, "send SIGHUP");
}

/// Wait until `line` has been logged `count` times.
fn wait_for_count(process: &LoggedChild, line: &str, count: usize, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if process.log().text().matches(line).count() >= count {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

const RELOADED: &str = "TLS configuration reloaded";
const NOT_RELOADED: &str = "TLS configuration not reloaded";

/// Sends `bytes` over TLS after offering `alpn`, trusting `root`; returns the
/// protocol negotiated and what the server sent within two seconds.
fn exchange(
    port: u16,
    root: &CertificateDer<'static>,
    alpn: &[&[u8]],
    bytes: &[u8],
) -> (Option<Vec<u8>>, Vec<u8>) {
    let mut store = rustls::RootCertStore::empty();
    store.add(root.clone()).expect("root");
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(store)
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    let mut conn =
        rustls::ClientConnection::new(Arc::new(config), "localhost".try_into().expect("name"))
            .expect("client");
    let mut socket = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("timeout");
    let mut stream = rustls::Stream::new(&mut conn, &mut socket);
    stream.write_all(bytes).expect("send");
    let mut received = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        received.extend_from_slice(&buf[..n]);
    }
    (conn.alpn_protocol().map(<[u8]>::to_vec), received)
}

/// A connection speaks the protocol ALPN negotiated (RFC 7301, RFC 9113 3.2):
/// one that negotiated http/1.1, or nothing, is not served HTTP/2, and one that
/// negotiated h2 is not served HTTP/1.1, so an intermediary that parses by
/// ALPN reads what the gateway reads.
#[test]
fn a_connection_speaks_the_protocol_alpn_negotiated() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let server = server_cert();
    files.serve(&server);
    let (mut process, port) = spawn(&artifact, &files, &[]);

    let preface = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04\x00\x00\x00\x00\x00";
    let settings = |received: &[u8]| received.len() >= 9 && received[3] == 0x04;
    for alpn in [&[b"http/1.1".as_slice()][..], &[]] {
        let (negotiated, received) = exchange(port, &server.der, alpn, preface);
        assert!(
            !settings(&received),
            "negotiated {negotiated:?} and was answered in HTTP/2"
        );
    }
    let (negotiated, received) = exchange(port, &server.der, &[b"h2"], preface);
    assert_eq!(negotiated.as_deref(), Some(b"h2".as_slice()));
    assert!(settings(&received), "h2 was negotiated and not spoken");

    let request = b"GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
    let (_, received) = exchange(port, &server.der, &[b"h2"], request);
    assert!(
        !received.starts_with(b"HTTP/1.1 200"),
        "h2 was negotiated and HTTP/1.1 served"
    );
    let (_, received) = exchange(port, &server.der, &[b"http/1.1"], request);
    assert!(
        received.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&received)
    );
    process.kill_and_reap();
}

#[test]
fn with_a_client_ca_every_client_presents_a_certificate_from_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let server = server_cert();
    files.serve(&server);
    let ca = Ca::new("clients");
    std::fs::write(&files.ca, &ca.pem).expect("write ca");
    let ca_arg = files.ca.to_string_lossy().into_owned();

    let (mut process, port) = spawn(&artifact, &files, &["--tls-client-ca", &ca_arg]);
    let roots = [&server.der];

    let trusted = ca.client("trusted");
    assert!(
        ping(port, &roots, Some(&trusted)).is_ok(),
        "a certificate from the CA is accepted: {:?}",
        ping(port, &roots, Some(&trusted))
    );
    assert!(
        ping(port, &roots, None).is_err(),
        "no certificate is refused"
    );
    let other = Ca::new("other").client("stranger");
    assert!(
        ping(port, &roots, Some(&other)).is_err(),
        "a certificate from another CA is refused"
    );
    process.kill_and_reap();

    // Without --tls-client-ca, no certificate is asked for.
    let (mut process, port) = spawn(&artifact, &files, &[]);
    assert!(ping(port, &roots, None).is_ok());
    process.kill_and_reap();
}

#[test]
fn sighup_loads_a_new_certificate_for_new_connections() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let (first, second) = (server_cert(), server_cert());
    files.serve(&first);
    let (mut process, port) = spawn(&artifact, &files, &["--tls-reload-interval", "0"]);
    let roots = [&first.der, &second.der];

    let (_, presented) = ping(port, &roots, None).expect("served");
    assert_eq!(presented, first.der);

    files.serve(&second);
    sighup(&process);
    assert!(
        wait_for_count(&process, RELOADED, 1, Duration::from_secs(10)),
        "the reload is logged:\n{}",
        process.log().text()
    );
    let (_, presented) = ping(port, &roots, None).expect("served after the reload");
    assert_eq!(
        presented, second.der,
        "new connections get the new certificate"
    );
    assert!(!process.has_exited(), "SIGHUP does not stop the gateway");
    process.kill_and_reap();
}

#[test]
fn changed_files_are_loaded_without_a_signal() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let (first, second) = (server_cert(), server_cert());
    files.serve(&first);
    let (mut process, port) = spawn(&artifact, &files, &["--tls-reload-interval", "1"]);
    let roots = [&first.der, &second.der];
    assert_eq!(ping(port, &roots, None).expect("served").1, first.der);

    files.serve(&second);
    assert!(
        wait_for_count(&process, RELOADED, 1, Duration::from_secs(15)),
        "the change is picked up:\n{}",
        process.log().text()
    );
    assert_eq!(ping(port, &roots, None).expect("served").1, second.der);
    process.kill_and_reap();
}

#[test]
fn files_that_do_not_load_leave_the_previous_configuration() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let (first, second) = (server_cert(), server_cert());
    files.serve(&first);
    let (mut process, port) = spawn(&artifact, &files, &["--tls-reload-interval", "0"]);
    let roots = [&first.der, &second.der];

    // The new certificate with the old key: they do not match.
    std::fs::write(&files.cert, &second.cert).expect("write cert");
    sighup(&process);
    assert!(
        wait_for_count(&process, NOT_RELOADED, 1, Duration::from_secs(10)),
        "the failure is logged:\n{}",
        process.log().text()
    );
    assert_eq!(
        ping(port, &roots, None).expect("still served").1,
        first.der,
        "the previous certificate is kept"
    );

    // Not a certificate at all.
    std::fs::write(&files.cert, "not a certificate").expect("write cert");
    sighup(&process);
    assert!(wait_for_count(
        &process,
        NOT_RELOADED,
        2,
        Duration::from_secs(10)
    ));
    assert_eq!(ping(port, &roots, None).expect("still served").1, first.der);

    // Fixed: the next reload takes.
    files.serve(&second);
    sighup(&process);
    assert!(wait_for_count(
        &process,
        RELOADED,
        1,
        Duration::from_secs(10)
    ));
    assert_eq!(ping(port, &roots, None).expect("served").1, second.der);
    process.kill_and_reap();
}

#[test]
fn the_client_ca_is_reloaded_too() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let server = server_cert();
    files.serve(&server);
    let (old_ca, new_ca) = (Ca::new("old"), Ca::new("new"));
    std::fs::write(&files.ca, &old_ca.pem).expect("write ca");
    let ca_arg = files.ca.to_string_lossy().into_owned();
    let (mut process, port) = spawn(
        &artifact,
        &files,
        &["--tls-client-ca", &ca_arg, "--tls-reload-interval", "0"],
    );
    let roots = [&server.der];
    let (old_client, new_client) = (old_ca.client("old"), new_ca.client("new"));
    assert!(ping(port, &roots, Some(&old_client)).is_ok());
    assert!(ping(port, &roots, Some(&new_client)).is_err());

    std::fs::write(&files.ca, &new_ca.pem).expect("write ca");
    sighup(&process);
    assert!(wait_for_count(
        &process,
        RELOADED,
        1,
        Duration::from_secs(10)
    ));
    assert!(ping(port, &roots, Some(&new_client)).is_ok());
    assert!(ping(port, &roots, Some(&old_client)).is_err());
    process.kill_and_reap();
}

/// `serve` with `args`, expected to exit at startup; returns its exit code and
/// log. A gateway that starts anyway serves until killed: bounded, so that is
/// a failure rather than a hang.
fn run_to_exit(artifact: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut cmd = Command::new(binary());
    cmd.arg("serve")
        .arg("--artifact")
        .arg(artifact)
        .args([
            "--listen",
            LISTEN_ANY_PORT,
            "--admin-bind",
            "off",
            "--allow-unsigned",
        ])
        .args(args)
        .env_remove("BARBACANE_TRUSTED_PUBKEY");
    let mut process = LoggedChild::spawn(&mut cmd).expect("spawn the gateway");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !process.has_exited() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let exited = process.has_exited();
    process.kill_and_reap();
    let log = process.log().text();
    assert!(exited, "{args:?}: the gateway started:\n{log}");
    let (mut child, _) = process.into_parts();
    (child.wait().expect("wait").code(), log)
}

#[test]
fn a_client_ca_needs_tls_and_certificates() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    files.serve(&server_cert());
    std::fs::write(&files.ca, "").expect("write ca");

    let run = |args: &[&str]| run_to_exit(&artifact, args);
    let ca = files.ca.to_string_lossy().into_owned();
    let (code, stderr) = run(&["--tls-client-ca", &ca]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(stderr.contains("--tls-cert"), "{stderr}");

    let (cert, key) = (
        files.cert.to_string_lossy().into_owned(),
        files.key.to_string_lossy().into_owned(),
    );
    let (code, stderr) = run(&[
        "--tls-cert",
        &cert,
        "--tls-key",
        &key,
        "--tls-client-ca",
        &ca,
    ]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("no certificates found"), "{stderr}");
}

/// The TLS version a handshake with the listener on `port` settles on, the
/// client offering only `versions` and trusting `root`.
fn handshake(
    port: u16,
    root: &CertificateDer<'static>,
    versions: &[&'static rustls::SupportedProtocolVersion],
) -> Result<rustls::ProtocolVersion, String> {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    handshake_with(port, root, versions, provider).map(|(version, _)| version)
}

/// The TLS version and key exchange group a TLS 1.3 handshake with the
/// listener on `port` settles on, the client offering only `groups`.
fn key_exchange(
    port: u16,
    root: &CertificateDer<'static>,
    groups: &[&'static dyn rustls::crypto::SupportedKxGroup],
) -> Result<String, String> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = groups.to_vec();
    handshake_with(port, root, &[&rustls::version::TLS13], provider).map(|(_, group)| group)
}

/// The TLS version and key exchange group a handshake with the listener on
/// `port` settles on, the client offering only `versions` and what `provider`
/// holds, and trusting `root`.
fn handshake_with(
    port: u16,
    root: &CertificateDer<'static>,
    versions: &[&'static rustls::SupportedProtocolVersion],
    provider: rustls::crypto::CryptoProvider,
) -> Result<(rustls::ProtocolVersion, String), String> {
    let mut store = rustls::RootCertStore::empty();
    store.add(root.clone()).map_err(|e| e.to_string())?;
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)
        .map_err(|e| e.to_string())?
        .with_root_certificates(store)
        .with_no_client_auth();
    let mut conn = rustls::ClientConnection::new(
        Arc::new(config),
        "localhost".try_into().expect("server name"),
    )
    .map_err(|e| e.to_string())?;
    let mut socket =
        std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    while conn.is_handshaking() {
        conn.complete_io(&mut socket).map_err(|e| e.to_string())?;
    }
    let version = conn
        .protocol_version()
        .ok_or_else(|| "no version".to_string())?;
    let group = conn
        .negotiated_key_exchange_group()
        .map(|group| format!("{:?}", group.name()))
        .ok_or_else(|| "no key exchange".to_string())?;
    Ok((version, group))
}

#[test]
fn tls_1_2_is_refused_unless_tls_min_version_admits_it() {
    let dir = tempfile::TempDir::new().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let cert = server_cert();
    files.serve(&cert);
    let tls12 = [&rustls::version::TLS12];
    let tls13 = [&rustls::version::TLS13];

    let (mut default, port) = spawn(&artifact, &files, &[]);
    assert_eq!(
        handshake(port, &cert.der, &tls13),
        Ok(rustls::ProtocolVersion::TLSv1_3)
    );
    let refused = handshake(port, &cert.der, &tls12);
    assert!(
        refused.is_err(),
        "TLS 1.2 is refused by default: {refused:?}"
    );
    default.kill_and_reap();

    let (mut lenient, port) = spawn(&artifact, &files, &["--tls-min-version", "1.2"]);
    assert_eq!(
        handshake(port, &cert.der, &tls12),
        Ok(rustls::ProtocolVersion::TLSv1_2)
    );
    lenient.kill_and_reap();
}

/// `spawn`, with the admin API on a port of its own; returns the process, its
/// port and the admin port.
fn spawn_with_admin(artifact: &Path, files: &Files, args: &[&str]) -> (LoggedChild, u16, u16) {
    let mut cmd = Command::new(binary());
    cmd.arg("serve")
        .arg("--artifact")
        .arg(artifact)
        .args([
            "--listen",
            LISTEN_ANY_PORT,
            "--admin-bind",
            LISTEN_ANY_PORT,
            "--allow-unsigned",
        ])
        .arg("--tls-cert")
        .arg(&files.cert)
        .arg("--tls-key")
        .arg(&files.key)
        .args(args)
        .env_remove("BARBACANE_TRUSTED_PUBKEY");
    let mut process = LoggedChild::spawn(&mut cmd).expect("spawn the gateway");
    let port = process
        .announced_port("barbacane: listening on", STARTUP_TIMEOUT)
        .unwrap_or_else(|| panic!("the gateway did not start:\n{}", process.log().text()));
    let admin = process
        .announced_port("barbacane: admin API on", STARTUP_TIMEOUT)
        .unwrap_or_else(|| panic!("no admin API:\n{}", process.log().text()));
    (process, port, admin)
}

/// The sorted lines of `/metrics` that start with `name`, once they are
/// `expected` or after 10 seconds. A handshake is counted just after the
/// client's side of it completes.
fn settled_metric_lines(admin: u16, name: &str, expected: &[&str]) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut lines = metric_lines(admin, name);
        lines.sort();
        if lines == expected || Instant::now() >= deadline {
            return lines;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The lines of the admin API's `/metrics` on `admin` that start with `name`.
fn metric_lines(admin: u16, name: &str) -> Vec<String> {
    let mut socket = std::net::TcpStream::connect(("127.0.0.1", admin)).expect("connect admin");
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    socket
        .write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .expect("send");
    let mut response = String::new();
    socket.read_to_string(&mut response).expect("read");
    response
        .lines()
        .filter(|line| line.starts_with(name))
        .map(str::to_string)
        .collect()
}

#[test]
fn the_default_policy_prefers_hybrid_post_quantum_key_exchange() {
    use rustls::crypto::aws_lc_rs::kx_group;
    let dir = tempfile::TempDir::new().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let cert = server_cert();
    files.serve(&cert);

    let (mut gateway, port, admin) = spawn_with_admin(&artifact, &files, &[]);
    let client_default = handshake_with(
        port,
        &cert.der,
        &[&rustls::version::TLS13],
        rustls::crypto::aws_lc_rs::default_provider(),
    );
    assert_eq!(
        client_default,
        Ok((
            rustls::ProtocolVersion::TLSv1_3,
            "X25519MLKEM768".to_string()
        ))
    );
    // A FIPS build leaves X25519 out, since FIPS mode does not approve it: a
    // client without ML-KEM connects over P-256 instead.
    let fips = fips_gateway();
    let classical = if fips {
        let refused = key_exchange(port, &cert.der, &[kx_group::X25519]);
        assert!(refused.is_err(), "X25519 from a FIPS build: {refused:?}");
        kx_group::SECP256R1
    } else {
        kx_group::X25519
    };
    let name = format!("{:?}", classical.name());
    assert_eq!(
        key_exchange(port, &cert.der, &[classical]),
        Ok(name.clone()),
        "a client without ML-KEM still connects"
    );
    let mut expected = vec![
        format!(r#"barbacane_tls_handshakes_total{{version="1.3",key_exchange="{name}"}} 1"#),
        r#"barbacane_tls_handshakes_total{version="1.3",key_exchange="X25519MLKEM768"} 1"#
            .to_string(),
    ];
    if fips {
        // The X25519 handshake it refused.
        expected
            .push(r#"barbacane_tls_handshake_failures_total{reason="incompatible"} 1"#.to_string());
    }
    expected.sort();
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    assert_eq!(
        settled_metric_lines(admin, "barbacane_tls_handshake", &expected),
        expected
    );
    gateway.kill_and_reap();
}

#[test]
fn the_post_quantum_policy_refuses_classical_key_exchange() {
    use rustls::crypto::aws_lc_rs::kx_group;
    let dir = tempfile::TempDir::new().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let cert = server_cert();
    files.serve(&cert);

    let (mut gateway, port, admin) =
        spawn_with_admin(&artifact, &files, &["--tls-policy", "post-quantum"]);
    for group in [
        kx_group::X25519MLKEM768,
        kx_group::SECP256R1MLKEM768,
        kx_group::MLKEM1024,
    ] {
        assert_eq!(
            key_exchange(port, &cert.der, &[group]),
            Ok(format!("{:?}", group.name()))
        );
    }
    for classical in [kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1] {
        let refused = key_exchange(port, &cert.der, &[classical]);
        assert!(refused.is_err(), "{:?}: {refused:?}", classical.name());
    }
    let expected = [r#"barbacane_tls_handshake_failures_total{reason="incompatible"} 3"#];
    assert_eq!(
        settled_metric_lines(admin, "barbacane_tls_handshake_failures_total", &expected),
        expected
    );
    gateway.kill_and_reap();
}

#[test]
fn the_cnsa2_policy_accepts_only_ml_kem_1024_and_aes_256() {
    use rustls::crypto::aws_lc_rs::{cipher_suite, kx_group};
    let dir = tempfile::TempDir::new().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let cert = server_cert();
    files.serve(&cert);
    let tls13 = [&rustls::version::TLS13];

    let (mut gateway, port) = spawn(&artifact, &files, &["--tls-policy", "cnsa2"]);
    assert_eq!(
        key_exchange(port, &cert.der, &[kx_group::MLKEM1024]),
        Ok("MLKEM1024".to_string())
    );
    let hybrid = key_exchange(port, &cert.der, &[kx_group::X25519MLKEM768]);
    assert!(hybrid.is_err(), "{hybrid:?}");

    let mut aes128 = rustls::crypto::aws_lc_rs::default_provider();
    aes128.kx_groups = vec![kx_group::MLKEM1024];
    aes128.cipher_suites = vec![cipher_suite::TLS13_AES_128_GCM_SHA256];
    let refused = handshake_with(port, &cert.der, &tls13, aes128);
    assert!(refused.is_err(), "AES-128: {refused:?}");
    gateway.kill_and_reap();
}

#[test]
fn the_cnsa2_policy_serves_an_ml_dsa_87_certificate() {
    use rustls::crypto::aws_lc_rs::kx_group;
    let dir = tempfile::TempDir::new().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    let cert = ml_dsa_87_cert();
    files.serve(&cert);

    let (mut gateway, port) = spawn(&artifact, &files, &["--tls-policy", "cnsa2"]);
    assert_eq!(
        key_exchange(port, &cert.der, &[kx_group::MLKEM1024]),
        Ok("MLKEM1024".to_string())
    );
    gateway.kill_and_reap();
}

#[test]
fn a_post_quantum_policy_does_not_start_with_tls_1_2() {
    let dir = tempfile::tempdir().expect("temp dir");
    let artifact = artifact(dir.path());
    let files = Files::new(dir.path());
    files.serve(&server_cert());
    let (cert, key) = (
        files.cert.to_string_lossy().into_owned(),
        files.key.to_string_lossy().into_owned(),
    );
    for policy in ["post-quantum", "cnsa2"] {
        let (code, log) = run_to_exit(
            &artifact,
            &[
                "--tls-cert",
                &cert,
                "--tls-key",
                &key,
                "--tls-policy",
                policy,
                "--tls-min-version",
                "1.2",
            ],
        );
        assert_eq!(code, Some(1), "{log}");
        assert!(log.contains("needs TLS 1.3"), "{log}");
    }
}
