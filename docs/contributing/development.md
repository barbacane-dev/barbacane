# Development setup

This guide helps you set up a development environment for contributing to Barbacane.

## Prerequisites

- **Rust 1.95+** - Install via [rustup](https://rustup.rs/). This is the project MSRV (enforced by CI); the dependency floor (wasmtime/cranelift) requires it.

CI builds with a pinned toolchain, so a new Rust release cannot change a build without a commit: Rust 1.100.0 (`dtolnay/rust-toolchain@1.100.0`) for every job but the MSRV check (1.95) and the fuzz workflows (`nightly-2026-11-13`), and for the images, whose Dockerfiles pin `rust:1.100.0-slim-bookworm` by digest. To move to a new release, replace the version in every file under `.github/workflows/` and in the three Dockerfiles, with the new image's digest, in one pull request; the coverage cache is keyed on the toolchain, so it starts clean.
- **Git** - For version control
- **PostgreSQL 14+** - For the control plane (or use Docker)
- **Docker** - For running PostgreSQL locally (optional)

Optional:
- **cargo-watch** - For auto-rebuild on file changes
- **wasm32-unknown-unknown target** - For building WASM plugins (`rustup target add wasm32-unknown-unknown`)
- **tmux** - For running multiple services in one terminal

## Quick Start with Makefile

The easiest way to get started is using the Makefile:

```bash
# Start PostgreSQL in Docker
make db-up

# Build all WASM plugins and seed them into the database
make seed-plugins

# Start the control plane (port 9090)
make control-plane
```

### Makefile Targets

| Target | Description |
|--------|-------------|
| **Build & Test** | |
| `make` | Run check + test (default) |
| `make test` | Run all workspace tests |
| `make test-verbose` | Run tests with output |
| `make test-one TEST=name` | Run specific test |
| `make security-test` | Run the adversarial security suite |
| `make clippy` | Run clippy lints |
| `make fmt` | Format all code |
| `make check` | Run fmt-check + clippy |
| `make gate` | Run the local gate on the change (`scripts/local-gate.sh`) |
| `make gate-full` | Run the whole local gate with its services, before pushing |
| `make build` | Build debug |
| `make release` | Build release |
| `make plugins` | Build all WASM plugins |
| `make compile` | Compile spec to artifact.bca |
| `make seed-plugins` | Build plugins and seed registry |
| `make clean` | Clean all build artifacts |
| `make coverage` | Line coverage of the unit tests |
| `make coverage-integration` | Coverage including the integration suite |
| `make coverage-html` | Coverage as a browsable HTML report |
| `make coverage-lcov` | Coverage as `lcov.info` |
| **Development** | |
| `make control-plane` | Start control plane server (port 9090) |
| `make dev` | Show instructions to start the database and control plane |
| **Docker** | |
| `make docker-build` | Build both Docker images |
| `make docker-build-gateway` | Build data plane image |
| `make docker-build-control` | Build control plane image |
| `make docker-build-standalone` | Build the standalone image (gateway plus every official plugin) |
| `make docker-up` | Start full stack (compose) |
| `make docker-down` | Stop full stack |
| `make docker-run` | Run data plane standalone |
| `make docker-run-control` | Run control plane only |
| **Database** | |
| `make db-up` | Start PostgreSQL container |
| `make db-down` | Stop PostgreSQL container |
| `make db-reset` | Reset database (removes all data) |

Override the database URL:
```bash
make control-plane DATABASE_URL=postgres://user:pass@host/db
```

## Getting Started

### Clone the Repository

```bash
git clone https://github.com/barbacane-dev/barbacane.git
cd barbacane
```

### Build

```bash
# Build all crates
cargo build --workspace

# Build in release mode
cargo build --workspace --release
```

### Test

```bash
# Run all tests
cargo test --workspace

# Run tests for a specific crate
cargo test -p barbacane-compiler

# Run tests with output
cargo test --workspace -- --nocapture

# Run a specific test (routing trie lives in the barbacane crate)
cargo test -p barbacane router::trie::tests::static_takes_precedence_over_param
```

### Coverage

Coverage uses [cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov),
which instruments the build rather than sampling, so a line is covered only if
it actually executed.

```bash
cargo install cargo-llvm-cov
rustup component add llvm-tools-preview

# Unit tests only: fast, needs no services
make coverage

# Adds the integration suite, which boots the gateway as a child process
make coverage-integration

# Browsable report at target/llvm-cov/html/index.html
make coverage-html
```

`make coverage-integration` measures the gateway process too. `cargo llvm-cov
show-env` puts the instrumented build under `CARGO_TARGET_DIR`, and the test
harness resolves the gateway binary from there, so the process the tests drive
is the instrumented one. Set `BARBACANE_TEST_BINARY` to point the harness at a
specific binary instead.

The targets wrap `scripts/coverage.sh`, which CI calls directly, so local and
CI runs measure the same thing. The **Coverage** job of each pull request
measures the unit tests and fails under 80% line coverage; **Coverage (full)**,
on `main` and nightly, measures the whole suite and fails under 90%. Each
publishes the summary to the run page and uploads `lcov.info` as an artifact.
Raise a floor when the real number rises; do not lower it to turn a red build
green.

```bash
./scripts/coverage.sh --help
```

### Run

```bash
# Dev server (auto-compiles and hot-reloads on save)
cargo run --bin barbacane -- dev --manifest tests/fixtures/barbacane.yaml --spec tests/fixtures/minimal.yaml

# Or the manual workflow:
# Validate a spec
cargo run --bin barbacane -- validate --spec tests/fixtures/minimal.yaml

# Compile a spec
cargo run --bin barbacane -- compile --spec tests/fixtures/minimal.yaml \
  --manifest tests/fixtures/barbacane.yaml --output test.bca

# Run the gateway
cargo run --bin barbacane -- serve --artifact test.bca --listen 127.0.0.1:8080 --dev
```

## Project Structure

```
barbacane/
├── Cargo.toml              # Workspace definition
├── Makefile                # Development shortcuts
├── Dockerfile              # Data plane container image
├── Dockerfile.control      # Control plane container image
├── Dockerfile.standalone   # Gateway plus every official plugin
├── docker-compose.yml      # PostgreSQL and control plane for local dev
├── docker/
│   ├── plugins.yaml        # Plugin manifest bundled in the standalone image
│   ├── runtime.apko.yaml   # Runtime base of the data and control plane images
│   └── runtime.apko.lock.json  # The base's packages, pinned
├── LICENSE
├── CONTRIBUTING.md
├── README.md
│
├── crates/
│   ├── barbacane/          # Data-plane binary + CLI (key/compile/validate/init/dev/serve/control)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs
│   │       ├── router/     # Prefix-trie routing (trie.rs)
│   │       └── validator.rs
│   │
│   ├── barbacane-control/  # Control plane server (REST API, PostgreSQL)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs
│   │       ├── server.rs
│   │       └── db/
│   │
│   ├── barbacane-compiler/ # Spec compilation + parser + .bca format
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs
│   │       ├── artifact.rs
│   │       └── spec_parser/   # OpenAPI/AsyncAPI parsing
│   │
│   ├── barbacane-wasm/     # WASM plugin runtime (wasmtime), host functions
│   ├── barbacane-telemetry/# OpenTelemetry tracing + Prometheus metrics
│   ├── barbacane-plugin-sdk/  # Plugin SDK (types + log/http/errors/jwt helpers)
│   ├── barbacane-plugin-macros/ # #[barbacane_middleware] / #[barbacane_dispatcher]
│   ├── barbacane-sigv4/    # AWS SigV4 signing (s3 dispatcher)
│   └── barbacane-test/     # Integration tests (+ adversarial security suite)
│
├── plugins/                # The 29 official WASM plugins, one directory each
│   ├── http-upstream/      # (the plugin guide lists them all)
│   ├── mock/
│   └── ...
│
├── specs/                  # Component specifications (SPEC-00x)
│
├── tests/
│   └── fixtures/           # Test spec files
│       ├── minimal.yaml
│       ├── train-travel-3.0.yaml
│       └── ...
│
├── docs/                   # Documentation
│   ├── index.md
│   ├── guide/
│   ├── reference/
│   └── contributing/
│
└── adr/                    # Architecture Decision Records
    ├── 0001-*.md
    └── ...
```

## Development Workflow

### Making Changes

1. **Create a branch**
   ```bash
   git checkout -b feature/my-feature
   ```

2. **Make changes and test**
   ```bash
   cargo test --workspace
   ```

3. **Format code**
   ```bash
   cargo fmt --all
   ```

4. **Check lints**
   ```bash
   cargo clippy --workspace -- -D warnings
   ```

5. **Run the local gate**
   ```bash
   scripts/local-gate.sh                  # the checks and tests the change reaches
   scripts/local-gate.sh --full --services   # everything, before pushing
   ```
   It runs, with CI's toolchain, what CI runs that a change can break: fmt, clippy in both CI modes, rustdoc, `cargo deny` on the workspace and every plugin when a manifest, a lock file or `deny.toml` changes (with CI's cargo-deny version), the unit and control-plane tests (it needs PostgreSQL; `--services` starts PostgreSQL, LDAP and Kafka in containers), the plugins and gateway tests the change touches, the rulesets, and the book's internal links (with `mdbook` and `lychee` installed). Images, FIPS, coverage, MSRV, semver, the fuzz build and benchmarks run only in CI.

6. **Commit**
   ```bash
   git commit -m "feat: add my feature"
   ```

### Code Duplication

CI fails when copy-paste duplication across `crates/` and `plugins/` exceeds the
threshold in the `duplication` job of `.github/workflows/ci.yml`. Reproduce it
locally with the same settings:

```bash
cargo install jscpd --locked
jscpd crates plugins \
  --format rust \
  --ignore "**/target/**,crates/barbacane-test/**" \
  --min-lines 10 --min-tokens 70 \
  --threshold 3.5
```

`crates/barbacane-test` is excluded because repeated setup across integration
tests says nothing about the shipped code. Unit tests in `#[cfg(test)]` modules
are counted, as they cannot be separated by path.

The threshold guards against growth rather than demanding a cleanup. Lower it
when a change reduces duplication, so the reduction is kept. Raising it needs a
reason in the pull request.

### Commit Messages

Follow [Conventional Commits](https://www.conventionalcommits.org/):

- `feat:` - New feature
- `fix:` - Bug fix
- `docs:` - Documentation
- `refactor:` - Code refactoring
- `test:` - Adding tests
- `chore:` - Maintenance

Examples:
```
feat: add cache middleware
fix: handle empty path in router
docs: add middleware configuration guide
refactor: extract trie traversal logic
test: add integration tests for 405 responses
```

## Adding a New Crate

1. Create the crate directory:
   ```bash
   mkdir -p crates/barbacane-mycrate/src
   ```

2. Create `Cargo.toml`:
   ```toml
   [package]
   name = "barbacane-mycrate"
   description = "Description here"
   version.workspace = true
   edition.workspace = true
   license.workspace = true

   [dependencies]
   # Use workspace dependencies
   serde = { workspace = true }
   ```

3. Add to workspace in root `Cargo.toml`:
   ```toml
   [workspace]
   members = [
       # ...existing crates...
       "crates/barbacane-mycrate",
   ]

   [workspace.dependencies]
   barbacane-mycrate = { path = "crates/barbacane-mycrate" }
   ```

4. Create `src/lib.rs`:
   ```rust
   //! Brief description of the crate.
   //!
   //! More detailed explanation.
   ```

## Testing

### Unit Tests

Place unit tests in the same file:

```rust
// src/parser.rs

pub fn parse(input: &str) -> Result<Spec, Error> {
    // implementation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_minimal() {
        let result = parse("openapi: 3.1.0...");
        assert!(result.is_ok());
    }
}
```

### Integration Tests

Use `barbacane-test` crate for full-stack tests:

```rust
use barbacane_test::TestGateway;

#[tokio::test]
async fn test_my_feature() {
    let gateway = TestGateway::from_spec("tests/fixtures/my-fixture.yaml")
        .await
        .expect("failed to start gateway");

    let resp = gateway.get("/my-endpoint").await.unwrap();
    assert_eq!(resp.status(), 200);
}
```

### Test Fixtures

Add test spec files to `tests/fixtures/`:

```yaml
# tests/fixtures/my-feature.yaml
openapi: "3.1.0"
info:
  title: Test
  version: "1.0.0"
paths:
  /test:
    get:
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
```

## Debugging

### Logging

Use `eprintln!` for development logging:

```rust
if cfg!(debug_assertions) {
    eprintln!("debug: processing request to {}", path);
}
```

### Running with Verbose Output

```bash
# Gateway with dev mode
cargo run --bin barbacane -- serve --artifact test.bca --dev

# Compile with output
cargo run --bin barbacane -- compile --spec api.yaml --output api.bca
```

### Integration Test Debugging

```bash
# Run single test with output
cargo test -p barbacane-test test_gateway_health -- --nocapture
```

## Performance Profiling

### Benchmarks

Criterion benchmarks are available for performance-critical components:

```bash
# Run all benchmarks
cargo bench --workspace

# Run router + validator benchmarks (both live in the barbacane crate)
cargo bench -p barbacane --bench routing
cargo bench -p barbacane --bench validation
```

**Router benchmarks** (`crates/barbacane/benches/routing.rs`):
- `router_lookup` - Measures lookup performance for static paths, parameterized paths, and not-found cases
- `router_insert` - Measures route insertion performance at various route counts (10-1000 routes)

**Validator benchmarks** (`crates/barbacane/benches/validation.rs`):
- `validator_creation` - Measures schema compilation time
- `path_param_validation` - Validates path parameters against schemas
- `query_param_validation` - Validates query parameters
- `body_validation` - Validates JSON request bodies
- `full_request_validation` - End-to-end request validation

Benchmark results are saved to `target/criterion/` with HTML reports.

### Flamegraph

```bash
cargo install flamegraph
cargo flamegraph -p barbacane -- --artifact test.bca
```

## Documentation

### Doc Comments

All public APIs should have doc comments:

```rust
/// Parse an OpenAPI specification from a string.
///
/// # Arguments
///
/// * `input` - YAML or JSON string containing the spec
///
/// # Returns
///
/// Parsed `ApiSpec` or error if parsing fails.
///
/// # Example
///
/// ```
/// let spec = parse_spec("openapi: 3.1.0...")?;
/// println!("Found {} operations", spec.operations.len());
/// ```
pub fn parse_spec(input: &str) -> Result<ApiSpec, ParseError> {
    // ...
}
```

### Generate Docs

```bash
cargo doc --workspace --open
```

## Container Images

`barbacane` and `barbacane-control` run on a base of Wolfi packages: glibc and its loader, libgcc, the CA bundle and the base layout, with the `nonroot` user (65532), and no shell or package manager. `docker/runtime.apko.yaml` lists the packages and `docker/runtime.apko.lock.json` pins each one by version and checksum. The Dockerfiles install exactly those with [apko](https://github.com/chainguard-dev/apko), so the same lock gives the same files on every build. `barbacane-standalone` stays on Debian and keeps a shell.

The `Runtime base` workflow scans the base every night and locks the packages again. When Wolfi has newer ones, it pushes the new lock to the `deps/runtime-base` branch: open a pull request from it, and CI builds and scans both images on the new base. To lock by hand, install apko (`go install chainguard.dev/apko@v1.4.15`) and run `apko lock docker/runtime.apko.yaml`.

A failed run that no pull request shows (a scheduled workflow, or `CI`, `Coverage (full)` or the docs deploy on `main`) opens an issue labelled `ci` titled after the workflow, or adds the run to the one already open; close it once the workflow passes again.

## Release Process

1. Update version in workspace `Cargo.toml`
2. Update CHANGELOG.md
3. Create git tag: `git tag v1.0.0`
4. Push: `git push origin main --tags`
5. Approve the run's Approve Release job; CI then builds and publishes

Both macOS binaries build in one job, on one macOS runner. A job that waits too long for a runner is cancelled, and the jobs after it are skipped: run `gh run rerun <run id> --failed` once the run has stopped. The rerun keeps the release's approval.

The `Release` workflow publishes only a tag on a commit that is on `main` and passed CI there: its Preflight job waits up to an hour for the `CI` run of that commit to finish, and fails when it did not pass. Preflight also runs `cargo deny` on the workspace and every plugin, since an advisory may have been published since CI ran. The jobs that push images, sign them and publish crates wait for the Approve Release job, which runs in the `release-approval` environment: its required reviewer approves each release once. They then run in the `release` environment, the place for `CARGO_REGISTRY_TOKEN`, `DOCKERHUB_USERNAME` and `DOCKERHUB_TOKEN`. Both environments accept only `v*` tags. Images are signed by `sign-and-sbom.yml`, which only `release.yml` calls; to sign a release again, re-run its Sign & SBOM job. The images are pushed by digest, then scanned and signed by digest. Tag Images pushes the version's tags (`X` for the multi-arch index, `X-amd64` and `X-arm64` for each platform's index) once the scans pass, the signatures are made and the binaries, plugins and licenses are built; the crates are published after it. Package Crates builds each crate from its packaged sources on a runner that holds no secret; Publish Crates then publishes them with `--no-verify`, so no code of a dependency runs where the crates.io token is. `latest`, `X.Y` and `X` move in Move Aliases, the last job, once the GitHub release is created. A 0.12 release moves `0.12` and `0` only. The Move Latest workflow points `latest` at another published stable release, such as a 0.12 release before 1.0.0: run it by hand from `main` with the version.

Release images are built without a build cache, and release plugins without a dependency cache. The release binaries are built by `release-binaries.yml`, on a runner of each target's architecture with `cargo auditable` (the musl targets with `musl-gcc` from `musl-tools`); it checks that each binary records its crates, that the musl ones are static, and that those for the runner's architecture run. A pull request that changes the workflow runs it.

## Getting Help

- Open an issue on GitHub
- Check existing ADRs for design decisions
- Read the architecture docs
