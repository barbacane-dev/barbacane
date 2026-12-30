# Barbacane Documentation

**Barbacane** is the light, zero-trust API gateway. Define your API in OpenAPI or AsyncAPI, add Barbacane extensions for routing and middleware, compile it to an artifact, and deploy it.

## Why Barbacane?

- **Spec as config** — Your OpenAPI 3.x or AsyncAPI 3.x specification is the single source of truth. No separate gateway DSL to maintain.
- **Compile-time safety** — Misconfigurations, ambiguous routes, and missing plugins are caught at compile time, not at 3 AM.
- **Fast and predictable** — Built on Rust, Tokio, and Hyper. No garbage collector, no latency surprises.
- **Secure by default** — Memory-safe runtime, TLS via Rustls, sandboxed WASM plugins, secrets referenced with `env://` and `file://` and resolved at runtime instead of baked into artifacts.
- **Extensible** — Write plugins in Rust with the plugin SDK, compiled to WebAssembly. They run in a sandbox, so a buggy plugin can't take down the gateway.
- **Observable** — Prometheus metrics, structured JSON logging, and distributed tracing with W3C Trace Context and OTLP export.

## Quick Start

### With Docker

The standalone image bundles the binary and all official plugins:

```bash
# Compile your OpenAPI spec (all plugins are pre-bundled)
docker run --rm -v $(pwd):/work ghcr.io/barbacane-dev/barbacane-standalone \
  compile --spec /work/api.yaml --manifest /etc/barbacane/plugins.yaml --output /work/api.bca

# Run the gateway (--allow-unsigned for a first try; sign artifacts in production)
docker run --rm -p 8080:8080 -v $(pwd)/api.bca:/config/api.bca ghcr.io/barbacane-dev/barbacane-standalone \
  serve --artifact /config/api.bca --listen 0.0.0.0:8080 --allow-unsigned
```

Also available on Docker Hub as `barbacane/barbacane-standalone`. To build locally:

```bash
git clone https://github.com/barbacane-dev/barbacane.git
cd barbacane
make docker-build-standalone
```

### Playground

Full demo environment with an observability stack (Prometheus, Grafana, Loki, Tempo) and the control plane:

```bash
git clone https://github.com/barbacane-dev/playground
cd playground
docker-compose up -d

# Gateway: http://localhost:8080
# Grafana: http://localhost:3000 (admin/admin)
```

### From source

```bash
git clone https://github.com/barbacane-dev/barbacane.git
cd barbacane
cargo build --release
make plugins

# Initialize a project and start the dev server
./target/release/barbacane init my-api --fetch-plugins
cd my-api
../target/release/barbacane dev
```

For production, use the explicit compile-and-serve workflow:

```bash
# Once: generate the key that signs your artifacts, and keep it secret
barbacane key generate --out signing.pk8

BARBACANE_SIGNING_KEY=signing.pk8 barbacane compile -m barbacane.yaml -o api.bca
BARBACANE_TRUSTED_PUBKEY=$(barbacane key public --key signing.pk8) \
  barbacane serve --artifact api.bca --listen 0.0.0.0:8080
```

The gateway serves only artifacts signed by the key it pins; see [artifact signing](reference/configuration.md#artifact-signing-quickstart).

## Documentation

### User Guide

- [Installation](guide/installation.md) - Release binaries, container images, crates.io and source
- [Getting Started](guide/getting-started.md) - First steps with Barbacane
- [Migrating from 0.12 to 1.0](guide/migrating-to-1.0.md) - What changes, what to do, in which order
- [Spec Configuration](guide/spec-configuration.md) - Configure routing and middleware in your OpenAPI spec
- [Dispatchers](guide/dispatchers.md) - Route requests to backends
- [Middlewares](guide/middlewares/index.md) - Add authentication, rate limiting, and more
- [Secrets](guide/secrets.md) - Manage secrets in plugin configurations
- [Web application firewall](guide/waf.md) - Run OWASP CRS as a native pipeline stage
- [Observability](guide/observability.md) - Metrics, logging, and distributed tracing
- [Control Plane](guide/control-plane.md) - REST API for spec and artifact management
- [Linting with Vacuum](guide/vacuum.md) - Lint specs against the Barbacane ruleset
- [Cryptography](guide/cryptography.md) - The algorithms each part uses, and their post-quantum status
- [FIPS 140-3](guide/fips.md) - Cryptography with the FIPS-validated module

### Reference

- [CLI Reference](reference/cli.md) - Command-line tools
- [Configuration & environment variables](reference/configuration.md) - Environment variables and secure defaults
- [Spec Extensions](reference/extensions.md) - Complete `x-barbacane-*` reference
- [Artifact Format](reference/artifact.md) - `.bca` file format
- [Reserved Endpoints](reference/endpoints.md) - `/__barbacane/*` endpoints
- [Stability Policy](reference/stability.md) - What 1.x keeps compatible, deprecations, security fixes

### Contributing

- [Architecture](contributing/architecture.md) - System design and crate structure
- [Development Guide](contributing/development.md) - Setting up and building
- [Plugin Development](contributing/plugins.md) - Creating WASM plugins
- [Security testing](contributing/security-testing.md) - Adversarial suite and fuzz targets

## Supported Spec Versions

| Format | Version | Status |
|--------|---------|--------|
| OpenAPI | 3.0.x | Supported |
| OpenAPI | 3.1.x | Supported |
| OpenAPI | 3.2.x | Supported |
| AsyncAPI | 3.0.x | Supported |
| AsyncAPI | 3.1.x | Supported |

### AsyncAPI Support

Barbacane supports AsyncAPI 3.x for event-driven APIs. AsyncAPI `send` operations are accessible via HTTP POST requests, enabling a sync-to-async bridge pattern where HTTP clients can publish messages to Kafka or NATS brokers.

## License

GNU AGPLv3 (with a commercial license option for AGPL-incompatible use) - See [LICENSING.md](https://github.com/barbacane-dev/barbacane/blob/main/LICENSING.md)
