# Security testing

Barbacane ships a dedicated security testing framework with three layers:

1. an **adversarial integration suite** that both regression-locks known
   findings and helps discover new ones,
2. a set of **cargo-fuzz targets** for the highest-value parser / loader /
   memory surfaces, and
3. this documentation plus a `make security-test` entry point.

Every test asserts the *secure* (hardened) behaviour, so a failing test is a
real security gap. The suite passes, and CI runs it in the **Security Suite**
job on every pull request. A test that needs a code change before it can
assert anything is `#[ignore]`d with a `BLOCKED: ...` reason.

## Threat model categories

| Finding      | Category              | What it locks down |
|--------------|-----------------------|--------------------|
| BARB-SEC-001 | Authz / IDOR          | Every mutating control-plane route requires an admin Bearer token (`BARBACANE_CONTROL_ADMIN_TOKEN`); `/health` and `/ws/data-plane` are exempt. Project A cannot read/mutate project B's resources. |
| BARB-SEC-002 | SSRF                  | The WASM host HTTP client refuses to connect to loopback / link-local / private / metadata IPs, including after redirects (resolve-then-check). |
| BARB-SEC-003 | DoS / resource limits | Oversized chunked bodies → 413 without full buffering; slowloris read-timeout; 404 floods do not create one Prometheus series per raw path (sentinel `<not_found>`). |
| BARB-SEC-004 | Sandbox / capability  | A plugin granted only `log` cannot call other host functions: the data plane refuses a plugin whose imports its declared capabilities do not cover. |
| BARB-SEC-005 | Crypto / auth         | JWT `alg:none`, expired `exp`, tampered signature, and wrong `aud` are rejected; a forged `X-Forwarded-For` does not bypass `ip-restriction` or reset rate-limit buckets. |
| BARB-SEC-006 | Artifact integrity    | The `.bca` load path verifies per-entry SHA-256 against the manifest and an Ed25519 signature against `BARBACANE_TRUSTED_PUBKEY`; a single flipped byte fails the load. |

## Layer 1 — Adversarial integration suite

The suite lives under `crates/barbacane-test/tests/`:

```
crates/barbacane-test/tests/
  security.rs                       # test-binary root + shared helpers
  security/
    authz.rs                        # BARB-SEC-001
    ssrf.rs                         # BARB-SEC-002
    dos.rs                          # BARB-SEC-003
    sandbox.rs                      # BARB-SEC-004
    crypto_auth.rs                  # BARB-SEC-005
    artifact_integrity.rs           # BARB-SEC-006
    artifact_signing.rs             # BARB-SEC-006: Ed25519 signature checks
```

Fixtures specific to security tests live in `tests/fixtures/security/` (with
their own `barbacane.yaml` manifest).

### Running it

```bash
# Build the binaries the harness drives as subprocesses.
cargo build -p barbacane        # data plane (most categories)
cargo build -p barbacane-control # control plane (BARB-SEC-001)

# Build WASM plugins (the data-plane fixtures bundle them).
make plugins

# Run just the security suite.
cargo test -p barbacane-test --test security
```

**Docker / service requirements** (the same as the rest of the integration
suite — see [Development setup](development.md)):

- Most categories boot the **data plane** (`barbacane serve`) as a subprocess.
  They need the `barbacane` binary built and the fixture WASM plugins present.
- **BARB-SEC-001** boots the **control plane** (`barbacane-control serve`),
  which needs PostgreSQL. Start it with `make db-up` and export `DATABASE_URL`.
  When PostgreSQL or a binary is unavailable, a local run **skips** those tests
  (they print a `skip:` line and return) and a CI run **fails** them, since a
  CI job without what its tests need is broken. `barbacane_test::require` and
  `barbacane_test::required` apply that rule; every integration test that needs
  a service or a binary goes through them.

The suite must pass: a red test blocks the merge, and no test is `#[ignore]`d.
The admin API is single-tenant by design: one operator token reaches every
project, so there is no cross-project access within it to test; data-plane API
keys are scoped to their project and `authz.rs` tests that scope.

The slowloris test (BARB-SEC-003) runs: `--keepalive-timeout` is the deadline
for a request's headers and body, and the test asserts the connection is closed.

## Layer 2 — Fuzz targets (cargo-fuzz)

The fuzz crate is a **standalone** crate at the repo root (`fuzz/`). It uses the
empty-`[workspace]`-table trick so it is *not* part of the parent Cargo
workspace — no edit to the root `Cargo.toml` `exclude` list is needed, and
`cargo build` at the repo root never pulls it in.

```
fuzz/
  Cargo.toml
  fuzz_targets/
    spec_parser.rs       # barbacane_compiler::parse_spec  — hostile OpenAPI/AsyncAPI
    artifact_loader.rs   # .bca gzip/tar loaders — decompression bombs / malformed archives
    validator.rs         # OperationValidator::validate_request (+ percent-decoder)
    yaml_differential.rs # barbacane_compiler::yaml against a reference YAML parser
    wasm_host_memory.rs  # guest-slice bounds — BLOCKED, see below
```

### Prerequisites and running

```bash
rustup toolchain install nightly
cargo install cargo-fuzz

# From the fuzz/ directory:
cd fuzz
cargo +nightly fuzz run spec_parser
cargo +nightly fuzz run artifact_loader
cargo +nightly fuzz run validator
cargo +nightly fuzz run yaml_differential
# cargo +nightly fuzz run wasm_host_memory   # currently inert — see below
```

> Note: `cargo-fuzz` and a nightly toolchain are required to actually *fuzz*.
> The targets also build on stable (`cd fuzz && cargo build --bins`), which is
> what CI / pre-push uses to ensure they don't bit-rot.

### Maintainer actions to sharpen the targets

- **`validator`** reaches the percent-decoder *indirectly* through
  `validate_request` because `urlencoding_decode` is private in
  `crates/barbacane/src/validator.rs`. For a tighter, faster target, expose a
  thin wrapper:
  ```rust
  pub fn fuzz_urldecode(s: &str) -> String { urlencoding_decode(s) }
  ```
- **`artifact_loader`** writes fuzz bytes to a temp file because the loaders take
  `&Path`. A `pub fn load_*_from_reader<R: Read>(r: R)` (or a
  `decompress_artifact<R: Read>(r) -> …`) in
  `crates/barbacane-compiler/src/artifact.rs` would let the target fuzz
  in-memory. Its first input byte picks the form of the rest: odd, a `.bca`
  file; even, the tar stream inside one, which the target compresses. The
  nightly run seeds it with the released artifacts of `tests/fixtures/artifacts`
  in both forms.
- **`wasm_host_memory`** is currently an inert stub. The guest-slice bounds
  check is duplicated inline in every host-function closure in
  `crates/barbacane-wasm/src/instance.rs` and is not reachable as a pure
  function. Extract it, e.g.:
  ```rust
  pub fn guest_slice_bounds(ptr: i32, len: i32, mem_len: usize)
      -> Result<(usize, usize), GuestMemoryError>;
  ```
  then add `barbacane-wasm` to `fuzz/Cargo.toml` and call it from the target
  (the intended body is sketched in the target's module docs).

## Adding a new security test

1. Pick (or open) a finding ID, e.g. `BARB-SEC-007`.
2. Add the test to the matching category file under
   `crates/barbacane-test/tests/security/`, or create a new category module and
   register it in the `mod security { … }` block in `tests/security.rs`.
3. Assert the **secure** behaviour. The test must pass on `main`: fix the
   finding in the same pull request, or park the test (next step).
4. If the test cannot compile/run against current APIs, mark it
   `#[ignore = "BLOCKED: needs <X>"]` rather than leaving it broken.
5. Put any new fixtures under `tests/fixtures/security/` and declare the plugins
   they use in `tests/fixtures/security/barbacane.yaml`.
6. Keep tests deterministic — avoid wall-clock sleeps; note any that are
   unavoidable.
7. Update the threat-model table above.
