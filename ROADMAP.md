# Roadmap

Forward-looking priorities for Barbacane. See [CHANGELOG.md](CHANGELOG.md) for what has shipped.

Barbacane is the light, robust, zero-trust API gateway: the OpenAPI or AsyncAPI spec is the configuration, it compiles into a signed artifact, and plugins run sandboxed with only the capabilities they declare. 1.0 makes that surface a compatibility promise, so the roadmap favours fewer, finished features over a long list.

---

## Now

### 1.0.0-rc.1

The release candidate ([milestone](https://github.com/barbacane-dev/barbacane/milestone/1)). Done:

- [x] **Stability policy** ([#280](https://github.com/barbacane-dev/barbacane/issues/280)): what 1.0 guarantees (spec extensions, artifact format, plugin interface, control-plane API and CLI, environment variables, metrics, error codes), how deprecations work, and which versions get security fixes.
- [x] **Getting started and installation** ([#283](https://github.com/barbacane-dev/barbacane/issues/283)): from an empty directory to a running gateway with `barbacane dev`, and every install path (release binaries, images, source), each command run as written.
- [x] **Per-plugin resource limits** ([#274](https://github.com/barbacane-dev/barbacane/issues/274)): a `[limits]` table in `plugin.toml`, enforced per instance and covered by the artifact signature.
- [x] **Instance reuse** ([#273](https://github.com/barbacane-dev/barbacane/issues/273)): `init` once per plugin and config, each request in a fresh instance started from that state.
- [x] **YAML in safe Rust** ([#254](https://github.com/barbacane-dev/barbacane/issues/254)): serde-saphyr, held to libyaml by a differential test and nightly fuzzing.
- [x] **Pre-release review** ([#321](https://github.com/barbacane-dev/barbacane/issues/321) to [#336](https://github.com/barbacane-dev/barbacane/issues/336)): the deploy path end to end, artifact integrity, the plugin ABI version, the public API surface, and data plane and control plane hardening (connection cap, client address behind trusted proxies, listener mTLS and certificate reload, a drain that covers WebSockets and streams, `barbacane check`, control-plane recovery, pagination and metrics).

Released on 2026-11-17.

### 1.0.0-rc.2

- [x] **Container images on a runtime base of our own** ([#397](https://github.com/barbacane-dev/barbacane/issues/397)): Wolfi packages pinned by checksum and installed with apko, no shell and no package manager, scanned every night.
- [x] **Plugin HTTP calls reuse their connections** ([#408](https://github.com/barbacane-dev/barbacane/issues/408)), with up to 256 idle connections per upstream ([#416](https://github.com/barbacane-dev/barbacane/issues/416)).
- [x] **The control plane connects to PostgreSQL over TLS** ([#398](https://github.com/barbacane-dev/barbacane/issues/398)).
- [x] **The plugin API checked against plugins written for 1.0** on every change ([#401](https://github.com/barbacane-dev/barbacane/issues/401)).

Released on 2026-11-19.

### 1.0.0-rc.3

- [x] **Plugin instances from Wasmtime's pooling allocator**: 2.0x the requests on a mock route and 1.5x on a proxied one under load (1.7x and 1.4x on kernels before Linux 6.7), with a soak run watching memory and tests that a cancelled request gives its slot back ([#422](https://github.com/barbacane-dev/barbacane/issues/422)).
- [x] **Security fixes from the pre-release review**: the whole repository read crate by crate; the vulnerabilities it found are fixed in this release and published as security advisories.

Released on 2026-11-24.

### 1.0.0-rc.4

- [x] **The pre-release review's other findings** ([milestone](https://github.com/barbacane-dev/barbacane/milestone/2)): request validation ([#431](https://github.com/barbacane-dev/barbacane/issues/431)), connected mode and the control plane ([#432](https://github.com/barbacane-dev/barbacane/issues/432)), OpenTelemetry tracing, metrics and logs ([#433](https://github.com/barbacane-dev/barbacane/issues/433)), the data plane and the plugin runtime ([#434](https://github.com/barbacane-dev/barbacane/issues/434)), the official plugins and plugin ABI 2 ([#435](https://github.com/barbacane-dev/barbacane/issues/435)), release and CI ([#436](https://github.com/barbacane-dev/barbacane/issues/436)), tests ([#437](https://github.com/barbacane-dev/barbacane/issues/437)) and docs ([#438](https://github.com/barbacane-dev/barbacane/issues/438)).

Released on 2026-11-30.

### 1.0.0-rc.5

- [x] **The second pre-release review's findings**: request validation and the compiler ([#501](https://github.com/barbacane-dev/barbacane/issues/501)), connected mode and the control plane ([#502](https://github.com/barbacane-dev/barbacane/issues/502)), observability ([#503](https://github.com/barbacane-dev/barbacane/issues/503)), the official plugins ([#504](https://github.com/barbacane-dev/barbacane/issues/504)), docs ([#505](https://github.com/barbacane-dev/barbacane/issues/505)) and tests ([#506](https://github.com/barbacane-dev/barbacane/issues/506)), and two security advisories.

Released on 2026-12-02.

### 1.0.0-rc.6

- [x] **Post-quantum cryptography**: `--tls-policy` can require post-quantum key exchange (`post-quantum`, `cnsa2`), TLS listeners accept TLS 1.3 only by default, TLS handshakes are counted by key exchange group, and artifacts can be signed with ML-DSA-87 ([#521](https://github.com/barbacane-dev/barbacane/pull/521)).

Released on 2026-12-04.

### 1.0.0-rc.7

- [x] **What 1.0 keeps** ([#541](https://github.com/barbacane-dev/barbacane/issues/541)): artifact format 9 and later, SDK enums that can gain variants, the [problem types](docs/reference/problem-types.md) list, dispatcher entries checked as middleware entries are, TLS options that need a certificate, and `validate --format`.
- [x] **The pre-rc.7 review's security findings**: three security advisories.
- [x] **Post-quantum JWT signatures**: `jwt-auth` and `oidc-auth` verify ML-DSA-44, ML-DSA-65 and ML-DSA-87 tokens ([#530](https://github.com/barbacane-dev/barbacane/pull/530)).

Released on 2026-12-09.

### 1.0.0-rc.8

- [x] **The pre-1.0 penetration test's findings**: five security advisories, each fix with a test that fails without it.

Released on 2026-12-11.

### 1.0.0-rc.9

- [x] **The penetration test's second round**: the web application firewall, artifacts, the plugin sandbox, every outbound client, the control-plane link and the plugins the first round left out; five security advisories, each fix with a test that fails without it.

Released on 2026-12-13.

### 1.0.0-rc.10

- [x] **The penetration test's third round and an independent code audit**: request bodies and connections, the control-plane link and deployments, artifacts, compilation and the plugins; eleven security advisories, each fix with a test that fails without it.

Released on 2026-12-14.

### 1.0.0-rc.11

- [x] **The penetration test's run against rc.10**: a denial of service rc.10's cap on requests in flight introduced, a header fix rc.10 left incomplete, and an `oidc-auth` regression; one security advisory.

Released on 2026-12-14.

### 1.0.0-rc.12

- [x] **The penetration test's remaining scenarios**: the admin listener's names, the built-in endpoints' CORS, client trace context, plugin metric labels, remote plugin downloads, `barbacane init` and WebSocket relays across a reload; one security advisory.

Released on 2026-12-15.

### 1.0.0-rc.13

- [x] **The review before 1.0.0**: path escapes, the in-flight cap, control-plane connections, `ldap-auth` group names and transformer pointers, with five security advisories; what 1.0 accepts in specs, plugin manifests and artifacts, the data plane's statuses and exit codes, the control plane's error codes, and Linux binaries for glibc 2.34.

Released on 2026-12-21.

### 1.0.0

- [x] **The stable release**: the [stability policy](docs/reference/stability.md) applies and `latest` moves to 1.0; specs are read by serde-saphyr 3.1, plugins run on Wasmtime 48.0.12, and the plugin SDK is licensed under MIT or Apache-2.0.

Released on 2026-12-22.

### 1.0.1

- [x] **Fixes that break nothing working with 1.0.0** ([milestone](https://github.com/barbacane-dev/barbacane/milestone/4)): two security advisories, and the fixes from the review of 1.0.0 that change no output, metric label or API contract; those that do wait for 1.1.0 ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).

Released on 2026-12-29.

### 1.1.0

- [x] **The listener's certificate from an ACME CA** ([#623](https://github.com/barbacane-dev/barbacane/issues/623)): `serve --acme-domain` obtains it from Let's Encrypt or another ACME CA, validated with TLS-ALPN-01 on the listener, keeps it and renews it.
- [x] **Ed25519 tokens** in `jwt-auth` and `oidc-auth` ([#618](https://github.com/barbacane-dev/barbacane/issues/618)).
- [x] **`s3` behind a private CA**, with mutual TLS ([#630](https://github.com/barbacane-dev/barbacane/pull/630)).
- [x] **The behaviour changes held from 1.0.1** ([#599](https://github.com/barbacane-dev/barbacane/issues/599)), each with an upgrade note: a structured WAF audit record at every log level, response-phase WAF metrics, declared plugin limits as caps, a rate-limit entry counted per operation, `s3` range and conditional requests and its fallback on a 403, typed control-plane input, the docs site deployed on release.
- [x] **Security fixes**: one advisory, low severity.

Released on 2026-12-31.

---

## Next

After 1.1, prioritised roughly top to bottom. 1.2.0 ([milestone](https://github.com/barbacane-dev/barbacane/milestone/5)), in order:

- [ ] Large `http-upstream` and `s3` responses sent to the client as they arrive, `s3` objects over 16 MiB included ([#616](https://github.com/barbacane-dev/barbacane/issues/616))
- [ ] JWT validation: several trusted issuers, an algorithm allowlist, required claims and the spec's scopes ([#497](https://github.com/barbacane-dev/barbacane/issues/497))
- [ ] Security requirements as alternatives: a request that satisfies any one of an operation's requirements is admitted ([#587](https://github.com/barbacane-dev/barbacane/issues/587))
- [ ] SDK wrappers for the host functions plugins still call directly ([#329](https://github.com/barbacane-dev/barbacane/issues/329))
- [ ] The test categories still missing: proc-macro, property, chaos and snapshot tests, coverage floors ([#334](https://github.com/barbacane-dev/barbacane/issues/334))
- [ ] Date and time code on `time` instead of the unmaintained `chrono` ([#400](https://github.com/barbacane-dev/barbacane/issues/400))
- [ ] Fewer thread crossings per request under load ([#426](https://github.com/barbacane-dev/barbacane/issues/426))
- [ ] Host cache eviction, DNS per plugin call and spec parsing on the control plane, from the pre-rc.7 review ([#542](https://github.com/barbacane-dev/barbacane/issues/542))
- [ ] A bound on the plugin memory of all requests in flight together

Then:

- [ ] Official plugin limits: measure each official plugin's memory and fuel under realistic configs, and declare `[limits]` that fit
- [ ] Spec pointers in compile errors: a JSON Pointer (`#/paths/~1users/get`) on every error, and an E-code catalog with examples and remediation
- [ ] `barbacane plugin init`, with a plugin template repository
- [ ] `idempotency` middleware: `Idempotency-Key` through the cache capability
- [ ] Rollback: redeploy a project's previous artifact from the control plane and the CLI
- [ ] Integration guides for `http-log` (Datadog, Splunk, ELK) and the structured log format

---

## Later

Committed but not yet scheduled.

### Data plane

| Feature | Priority | Notes |
|---|---|---|
| gRPC support | P2 | Native gRPC proxying |
| Active health checks | P2 | Probe `http-upstream` pool endpoints, beside the passive circuit breakers |
| HTTP/3 support | P3 | QUIC-based ingress |
| HTTP/2 stream limits | P3 | Expose the stream limits, which are fixed |

### Control plane

| Feature | Priority | Notes |
|---|---|---|
| Audit log | P2 | Every spec, artifact and deployment change |
| RBAC | P2 | Roles on the control-plane API, beyond the admin token |
| Data plane groups | P2 | Deploy to a subset of a project's data planes |
| Health metrics collection | P2 | Aggregate request rates and resource use from data planes |
| Transparency log | P3 | Record artifact signatures in a transparency log (Sigstore) |

### Plugins

| Plugin | Type | Priority | Notes |
|---|---|---|---|
| `hmac-auth` | Middleware | P2 | Signature-based auth (AWS SigV4 style) |
| `grpc-web` | Middleware | P2 | gRPC-Web to gRPC translation |
| `mtls-auth` | Middleware | P3 | Client certificate authentication |
| `canary` | Middleware | P3 | Split traffic between operations or upstreams by percentage |
| `vault-auth` | Middleware | P3 | HashiCorp Vault integration |

### Secrets and integrations

| Feature | Priority | Notes |
|---|---|---|
| Vault secrets | P1 | `vault://` secret references |
| AWS Secrets Manager | P2 | `aws-sm://` |
| Kubernetes secrets | P2 | `k8s://` |
| Terraform provider | P2 | Control-plane resources as code, on the control plane's OpenAPI spec |

### Packaging and distribution

| Feature | Priority | Notes |
|---|---|---|
| Helm charts | P2 | Data plane and control plane |
| Homebrew formula | P3 | macOS |
| APT/RPM packages | P3 | Linux package managers |

### Engineering

| Item | Priority | Notes |
|---|---|---|
| Schema composition analysis | P2 | Interpret `allOf`/`oneOf`/`anyOf`/`discriminator` at compile time |
| Plugin SDK helpers | P2 | Constant-time compare, trusted-proxy client IP, RFC 9457 errors, CRLF-safe headers |
| Single-pass YAML reads | P2 | Bound alias expansion with the parser's own limits instead of a second pass |
| Deterministic builds | P2 | Verify that the same inputs compile to the same artifact in CI |
| Trace volume guidance | P2 | Sampling and volume at scale |
| OCI and SBOM | P3 | Carry the spec fingerprint in SBOMs and image labels |

---

## Someday / maybe

Ideas worth tracking but not committed. Items flagged **`[competitive]`** appear on competitors' feature matrices (see Competitive watch).

- **`[competitive]`** OpenAPI Overlay support: environment-specific config as overlays on one base spec
- **`[competitive]`** Developer portal generated from the compiled spec
- GraphQL proxying, SAML authentication

---

## Open questions

| Question | Context |
|---|---|
| Hot-reload semantics | What in-flight requests should see while an artifact reloads |
| Control plane scaling | Data planes per control plane, WebSocket limits |
| Library embedding | Whether to support embedding the data plane as a library, which would put more crates under the 1.0 promise |
| Nightly builds | Whether users want nightly binaries, or images only |

---

## Non-goals

| Item | Reason |
|---|---|
| AI gateway, MCP server | Removed for 1.0: a gateway that does less, and does it well |
| Web UI | The control plane is an API, with the CLI and the interactive reference at `/docs` |
| Native Gateway API controller | Complementary positioning: Barbacane routes from specs, not cluster resources |
| Version negotiation, cross-version transformation | The spec author's and the backend's concern |
| Fan-out / scatter-gather | One upstream per dispatch |
| Windows containers | No demand identified |

---

## Competitive watch

What competitors ship that we might copy. Signal only: absence from Barbacane is not a bug. Landscape refresh: **2026-04-20**.

### Protocol & routing

| Feature | Who | Barbacane status |
|---|---|---|
| gRPC proxying / `GRPCRoute` | Envoy Gateway (GA), Kong, Traefik | ➜ Later/P2 (gRPC support) |
| gRPC-Web ↔ gRPC translation | Envoy Gateway, Kong | ➜ Later/P2 (`grpc-web` middleware) |
| GraphQL Federation | Apollo, Kong | ➜ Someday/maybe (GraphQL proxying) |
| WebSocket proxy | Envoy Gateway, Kong, Tyk | ✅ `ws-upstream` (ADR-0026) |
| HTTP/3 (QUIC) ingress | Envoy, Cloudflare, NGINX | ➜ Later/P3 |
| Weighted / canary routing | Kong (plugin), Envoy (Gateway API native) | ✅ Weights across `http-upstream` endpoints (ADR-0035); percentage splits ➜ Later/P3 (`canary`) |

### Traffic management

| Feature | Who | Barbacane status |
|---|---|---|
| Sliding-window rate limiting | Kong (Rate Limiting Advanced, enterprise, for the advanced window), Tyk, Envoy local ratelimit | ✅ `rate-limit` |
| Multi-tier / layered rate limits | Kong, Tyk | ✅ via stacking (cf. `docs/guide/middlewares/traffic-control.md`) |
| Response caching | Kong, Tyk, Cloudflare | ✅ `cache` |
| Circuit breaker | Kong, Istio | ✅ Per endpoint in `http-upstream` pools (ADR-0035) |
| Idempotency | Some gateways via custom code | ➜ Next (`idempotency` middleware) |
| Request/response transformation | Kong, Tyk (core) | ✅ `request-transformer`, `response-transformer` |

### Authentication & security

| Feature | Who | Barbacane status |
|---|---|---|
| JWT / OIDC / OAuth2 | Kong, Tyk, Apigee, Zuplo | ✅ `jwt-auth`, `oidc-auth`, `oauth2-auth` |
| API keys | Kong, Tyk, Zuplo | ✅ `apikey-auth` |
| mTLS client auth | Kong (enterprise), Envoy | ➜ Later/P3 (`mtls-auth`) |
| Upstream mTLS | Kong, Envoy, Tyk | ✅ `http-upstream` `tls` |
| HMAC / SigV4-style auth | Kong, AWS API Gateway | ➜ Later/P2 (`hmac-auth`) |
| LDAP | Kong (CE), Tyk | ✅ `ldap-auth` on native host functions (ADR-0032) |
| CEL / inline policy | Kong (lua), Envoy (CEL), Barbacane | ✅ `cel` with routing mode |
| OPA integration | Kong, Envoy (ext-authz), Istio | ✅ `opa-authz` |
| IP restriction / bot detection | Kong, Cloudflare, AWS WAF | ✅ `ip-restriction`, `bot-detection` |

### Observability & developer experience

| Feature | Who | Barbacane status |
|---|---|---|
| OpenTelemetry export | Kong (native since 3.x), Envoy, Tyk Pump | ✅ OTLP + Prometheus + structured logs |
| **Self-service developer portal** | Kong, Tyk (integrated portal), Apigee, Zuplo (auto-generated from spec) | ➜ Someday/maybe |
| **Analytics dashboard** | Kong (Konnect), Tyk Dashboard, Apigee | Delegated to Prometheus and Grafana; no built-in dashboard planned |
| Spec linting | Stoplight Spectral, Redocly CLI, Vacuum, Barbacane | ✅ `vacuum:barbacane` ruleset |
| Local dev / hot-reload loop | Few competitors; most require external compose or operator setups | ✅ `barbacane dev` |

### Spec-driven gateways (closest philosophical cohort)

| Feature | Who | Barbacane status |
|---|---|---|
| OpenAPI-native config (spec = source of truth) | Zuplo, Bump.sh, Barbacane | ✅ Core identity |
| GitOps / PR-driven deploy | Zuplo (PR is the deploy) | ✅ Compile-to-artifact + control plane |
| **OpenAPI Overlay support** | Zuplo (env-specific overlays on one base spec) | ➜ Someday/maybe |
| Edge-deployed (300+ POPs) | Zuplo, Cloudflare | ⛔ Non-goal: Barbacane is self-hosted |

### Kubernetes & service mesh

| Feature | Who | Barbacane status |
|---|---|---|
| Gateway API controller (full conformance) | Envoy Gateway, Kong Gateway Operator, Cilium, Traefik | ⛔ Non-goal (complementary positioning); tracking as the ecosystem standardises |
| Multi-cluster routing | Kong, Traefik, Istio Ambient Multicluster (Beta) | ➜ Later (control-plane "data plane groups") |
| Sidecarless service mesh | Istio Ambient (GA since 1.24, Nov 2024) | ⛔ Out of scope |
| Service mesh (sidecar) | Istio, Linkerd | ⛔ Out of scope |
