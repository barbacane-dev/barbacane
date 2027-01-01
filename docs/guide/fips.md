# FIPS 140-3 Compliance

FIPS 140-3 is a US federal standard for cryptographic modules. Government agencies and their contractors are required to use FIPS-validated cryptography. Many large enterprises — especially in finance, healthcare, and defense — enforce FIPS compliance as a baseline security requirement.

Barbacane uses [rustls](https://github.com/rustls/rustls) with the [aws-lc-rs](https://github.com/aws/aws-lc-rs) cryptographic backend — no OpenSSL dependency. AWS-LC has received [FIPS 140-3 Level 1 certification](https://aws.amazon.com/blogs/security/aws-lc-is-now-fips-140-3-certified/) from NIST, making it straightforward to run Barbacane in FIPS-compliant mode.

## How It Works

By default, Barbacane links against `aws-lc-sys` (the non-FIPS build of AWS-LC). Enabling the `fips` feature switches aws-lc-rs to `aws-lc-fips-sys`, which is the FIPS-validated module. Everything the data plane does through aws-lc-rs then runs in that module:

- TLS on every connection, inbound and outbound
- JWT signature verification for `jwt-auth` and `oidc-auth` (RSA, ECDSA, Ed25519 and ML-DSA)
- Artifact signing and signature verification (Ed25519 and ML-DSA-87)
- The random bytes plugins get from `random_get`
- SHA-256: artifact hashes and checksums, and the `hash` capability plugins call

Some cryptography stays outside the module:

- UUIDs come from the `uuid` crate.
- What a plugin computes itself, such as SigV4 signing in `s3`, runs inside WebAssembly.
- The control plane has no `fips` feature: its TLS, its API key hashes, the artifact signatures it makes and the SHA-256 hashes of the specs, plugins and artifacts it stores use the default build.

CI builds the data plane with `--features fips` on every code change and runs the unit tests of `barbacane`, `barbacane-compiler` and `barbacane-wasm`, and the plugin runtime's `random_get` and `host_sha256` tests, against the FIPS module: they check FIPS mode is on and every `--tls-policy` gives a FIPS-approved server configuration. It then starts the FIPS build and runs the gateway tests of the TLS listener, of TLS upstreams and of the `s3` dispatcher against it; under the default policy a client without ML-KEM connects over P-256, and one offering X25519 alone is refused.

When FIPS mode is enabled:

- Only FIPS-approved cipher suites and key exchange algorithms are available
- TLS Extended Master Secret (EMS) is **required** for TLS 1.2 connections
- The aws-lc-fips-sys crate performs a power-on self-test at startup to verify cryptographic integrity

## Enabling FIPS Mode

### 1. Install Additional Build Dependencies

The FIPS build of AWS-LC requires **Go** in addition to the standard build tools:

| Tool | Standard Build | FIPS Build |
|------|---------------|------------|
| cmake | Required | Required |
| clang | Required | Required |
| Go 1.18+ | Not required | **Required** |

On Debian/Ubuntu:

```bash
apt-get install -y cmake clang golang
```

On macOS:

```bash
brew install cmake go
```

### 2. Build with the FIPS Feature Flag

The `barbacane` crate exposes a `fips` Cargo feature. Pass it at build time:

```bash
cargo build -p barbacane --release --features fips
```

This enables `rustls/fips`, which transitively pulls in `aws-lc-fips-sys` instead of `aws-lc-sys`. No source edits required.

### 3. Use the FIPS Crypto Provider

No code change is needed — the startup code in `main.rs` already installs the aws-lc-rs default provider:

```rust
let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
```

When built with the `fips` feature, this provider automatically uses the FIPS-validated module.

### 4. Verify FIPS Mode (Optional)

A FIPS build checks itself in its unit tests: `a_fips_build_runs_aws_lc_in_fips_mode` asserts that AWS-LC runs in FIPS mode, and `every_policy_builds_a_fips_server_config` that every `--tls-policy` gives a FIPS-approved TLS configuration. CI runs them on every code change; run them against your own build with:

```bash
cargo test -p barbacane --features fips --lib tls::
```

### 5. Build

```bash
cargo build -p barbacane --release --features fips
```

The first FIPS build takes longer because `aws-lc-fips-sys` compiles AWS-LC from source with FIPS self-tests enabled.

## Docker

Update the Dockerfile to install Go for the FIPS build:

```dockerfile
FROM rust:1.100.0-slim-bookworm AS builder

# Build dependencies — Go required for aws-lc-fips-sys
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake \
    clang \
    golang \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*
```

The runtime base (`docker/runtime.apko.yaml`) does not need changes: the FIPS module is statically linked.

## FIPS Cipher Suites

When FIPS mode is active, rustls restricts the available cipher suites to FIPS-approved algorithms:

**TLS 1.3:**
- `TLS_AES_256_GCM_SHA384`
- `TLS_AES_128_GCM_SHA256`

**TLS 1.2:**
- `TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384`
- `TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256`
- `TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384`
- `TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256`

> **Note:** ChaCha20-Poly1305 cipher suites are **not** available in FIPS mode, as ChaCha20 is not FIPS-approved.

TLS 1.2 suites apply only with `--tls-min-version 1.2`.

## Post-Quantum Key Exchange

A FIPS build keeps the key exchange groups FIPS mode approves. Under the default `--tls-policy prefer-post-quantum` the listener offers X25519MLKEM768, then P-256 and P-384; X25519 alone is not approved and is left out. X25519MLKEM768 counts as approved because its ML-KEM share comes first, the order SP 800-56C Rev. 2 requires of a hybrid shared secret. `--tls-policy post-quantum` offers X25519MLKEM768, SecP256r1MLKEM768, ML-KEM-1024 and ML-KEM-768, and `cnsa2` ML-KEM-1024 alone.

rustls treats the ML-KEM groups as approved whenever AWS-LC runs in FIPS mode. If your assessor requires a validated ML-KEM implementation, check that the AWS-LC module's certificate covers ML-KEM.

## Platform Support

| Platform | FIPS Build | Notes |
|----------|-----------|-------|
| Linux (glibc) | Supported | Primary target |
| Linux (musl) | Supported | Needs a musl C toolchain, such as `musl-gcc` from `musl-tools` |
| macOS | Supported | Development only — not FIPS-certified |
| Windows | Supported | Static build used automatically |

> **Important:** FIPS 140-3 validation only covers the specific certified platforms. For production FIPS compliance, deploy on Linux. macOS and Windows builds use the same code but are not covered by the NIST certificate.

## Downstream Dependencies

The `reqwest` and `tokio-tungstenite` crates also use rustls for outbound TLS. Since they share the same workspace-level rustls dependency, enabling the `fips` feature applies to **all** TLS connections — both ingress and egress.

| Crate | TLS Usage | FIPS Coverage |
|-------|-----------|---------------|
| `barbacane` | Ingress TLS termination | Covered |
| `barbacane-wasm` | Outbound HTTP (plugin `host_http_call`) | Covered via `reqwest` |
| `barbacane-control` | TLS of its API and the data-plane WebSocket | Not covered: the control plane has no `fips` feature |

## References

- [rustls FIPS documentation](https://rustls.dev/docs/manual/_06_fips/index.html)
- [aws-lc-rs GitHub](https://github.com/aws/aws-lc-rs)
- [AWS-LC FIPS 140-3 certification announcement](https://aws.amazon.com/blogs/security/aws-lc-is-now-fips-140-3-certified/)
- [ADR-0019: Packaging and Release Strategy](https://github.com/barbacane-dev/barbacane/blob/main/adr/0019-packaging-and-release-strategy.md) — documents the aws-lc-rs backend choice
