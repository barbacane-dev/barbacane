# Configuration & environment variables

Barbacane is configured through CLI flags (see the [CLI reference](cli.md)) and a
small set of environment variables. Barbacane fails closed rather than running
insecurely: where a variable is required, the component refuses to start
without it.

## Security environment variables

| Variable | Component | Default | Effect |
|----------|-----------|---------|--------|
| `BARBACANE_CONTROL_ADMIN_TOKEN` | Control plane | _unset_ | **Required.** Bearer token that must accompany every control-plane API request, except `GET /health`, `GET /ready`, `GET /openapi` and `GET /docs`, which take none, and the data-plane WebSocket, which takes a data-plane API key; `GET /artifacts/{id}/download` and `GET /projects/{id}/deployment` take it or a data-plane API key of the project, and `GET /metrics` takes it or `BARBACANE_CONTROL_METRICS_TOKEN`. At least 32 bytes, such as `openssl rand -hex 32`; the server refuses to start if unset or shorter. |
| `DATABASE_URL` | Control plane | _unset_ | **Required by `barbacane-control serve` and `seed-plugins`**, unless `--database-url` is passed. The PostgreSQL connection URL, with libpq's TLS parameters (`sslmode`, `sslrootcert`, `sslcert`, `sslkey`): see [PostgreSQL over TLS](../guide/control-plane.md#postgresql-over-tls). Use `sslmode=verify-full` in production. |
| `BARBACANE_CONTROL_ADMIN_TOKEN_PREVIOUS` | Control plane | _unset_ | The token being replaced, accepted alongside the current one while clients move to it. At least 32 bytes. Unset it once the rotation is done. |
| `BARBACANE_CONTROL_METRICS_TOKEN` | Control plane | _unset_ | A bearer token that reads `GET /metrics` and nothing else, for a scraper that should not hold the admin token. At least 32 bytes. Unset, `/metrics` takes the admin token only. |
| `BARBACANE_CONTROL_ALLOWED_ORIGINS` | Control plane | _unset (no cross-origin)_ | Comma-separated CORS allowlist of browser origins permitted to call the API, e.g. `https://ui.example.com`. |
| `BARBACANE_CONTROL_MAX_SESSIONS` | Control plane | `1024` | Most data-plane WebSocket sessions served at once, registered or still registering, as `barbacane-control serve --max-sessions` sets it. |
| `BARBACANE_CONTROL_MAX_SESSIONS_PER_PROJECT` | Control plane | `64` | Most data-plane sessions one project's data planes hold at once, as `barbacane-control serve --max-sessions-per-project` sets it; at most `BARBACANE_CONTROL_MAX_SESSIONS`. A connection past it is closed before it registers. |
| `BARBACANE_TRUSTED_PUBKEY` | Data plane | _unset_ | **Required by `barbacane serve`**, unless `--dev` or `--allow-unsigned` is passed. The public key whose private key signs your artifacts, as `barbacane key public` prints it: 64 hex characters for Ed25519, `ml-dsa-87:` and 5184 hex characters for ML-DSA-87. Every artifact the gateway loads, hot reloads included, must carry a valid signature by it; an unsigned or differently signed artifact is refused, whatever the flags. Without a pinned key, `--dev` and `--allow-unsigned` load artifacts unsigned, and each load logs a warning; content hashes are checked either way. |
| `BARBACANE_SIGNING_KEY` | Compiler, control plane | _unset_ | Path to a PKCS#8 Ed25519 or ML-DSA-87 private key, DER or PEM, from `barbacane key generate` or `openssl genpkey -algorithm ed25519` (or `ML-DSA-87`, OpenSSL 3.5 and later). When set, `barbacane compile` and the control plane's compilations sign the artifact's content hash. When unset or empty, artifacts are built unsigned. |
| `BARBACANE_WAF_RULESET_ROOT` | Compiler, control plane | _unset (the folder of `barbacane.yaml`; on the control plane, none)_ | The folder an `x-barbacane-waf` rule set must be in, symbolic links followed, as `barbacane compile --waf-ruleset-root` sets it. A rule set elsewhere fails compilation with `E1080`. The control plane compiles specs from a temporary folder, so without it a spec that names a rule set does not compile there. |
| `BARBACANE_SECRETS_DIR` | Data plane | _unset_ | Base directory that `file://` secret references are confined to. **Required to use `file://` secrets** — references are rejected when it is unset, and any path resolving outside this directory (after symlink/`..` resolution) is rejected. |
| `BARBACANE_ALLOW_INTERNAL_EGRESS` | Data plane | `false` | Set to `1`/`true` to disable the plugin SSRF guard and allow plugin egress (HTTP calls, Kafka/NATS broker connections, LDAP directory connections **and** WebSocket upstreams) to internal/loopback/link-local/cloud-metadata addresses. Guarded clients connect to the address vetted by the guard rather than resolving again (DNS-rebinding safe), and the guard's name resolution counts against the call's timeout, and plugin HTTP calls ignore `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY`, through which the guard would vet only the proxy. A NATS `tls://` or `wss://` server is verified against the name in its URL, and the handshake carries no server name (SNI). Kafka connections, to the brokers a cluster advertises as well, go through a SOCKS5 relay the gateway runs on a loopback port, which resolves and checks each one. Leave off unless you have legitimate internal upstreams or brokers. |
| `BARBACANE_MAX_UPSTREAM_RESPONSE_BYTES` | Data plane | `16777216` (16 MiB) | Maximum size of an upstream response body that the buffered plugin HTTP-call path will read into host memory. Bodies larger than this are rejected, bounding host memory against a hostile or compromised upstream. Streaming dispatchers are unaffected. A plugin that holds responses gets memory for one this size besides its request body and working memory. A value that is not a whole number from 1 stops the gateway at start; an empty value is the default. |
| `BARBACANE_MAX_CONNECTIONS` | Data plane | `10000` | Maximum number of concurrently served ingress connections, as `barbacane serve --max-connections` sets it (the flag takes precedence). Beyond this, new connections are dropped (load shed) rather than letting file descriptors and tasks grow without bound under a connection flood. A value that is not a whole number from 1 up stops the gateway at start; an empty value is the default. Keep it below the open-file limit; see [Connection cap](cli.md#connection-cap). |
| `BARBACANE_INTROSPECTION_CORS_ORIGINS` | Data plane | _unset (no cross-origin)_ | Comma-separated origins whose pages may read `/__barbacane/*` from a browser, or `*`, as `--introspection-cors-origins` sets it (the flag takes precedence). |
| `BARBACANE_ADMIN_ALLOWED_HOSTS` | Data plane | _unset_ | Comma-separated names, besides IP addresses and `localhost`, the admin listener answers for, as `--admin-allowed-hosts` sets it (the flag takes precedence); any other host is answered `421`. |
| `BARBACANE_DEV_ALLOWED_HOSTS` | `barbacane dev` | _unset_ | Comma-separated names, besides IP addresses and `localhost`, the dev server answers for, as `--allowed-hosts` sets it. |
| `BARBACANE_MAX_REQUESTS_IN_FLIGHT` | Data plane | `1024` | Maximum number of requests handled at once, across connections and HTTP/2 streams, as `barbacane serve --max-requests-in-flight` sets it (the flag takes precedence); a request past it is answered `503` (`urn:barbacane:error:overloaded`). See [Requests in flight](cli.md#requests-in-flight). |
| `BARBACANE_PLUGIN_INSTANCE_POOL` | Data plane | `1000` | Plugin instances alive at once that the gateway keeps memory set up for, as `barbacane serve --plugin-instance-pool` sets it (the flag takes precedence); `0` turns the pool off. A value that is not a whole number stops the gateway at start; an empty value is the default. See [Plugin instance pool](cli.md#plugin-instance-pool). |
| `BARBACANE_TRUSTED_PROXIES` | Data plane | _unset_ | Proxies whose connections report the client address, as `barbacane serve --trusted-proxies` sets it (the flag takes precedence): comma-separated addresses or CIDR ranges. An empty value trusts no proxy. See [Client address](cli.md#client-address). |
| `BARBACANE_CLIENT_IP_HEADER` | Data plane | `x-forwarded-for` | The header trusted proxies report the client in, as `barbacane serve --client-ip-header` sets it: `x-forwarded-for` or `forwarded`. |
| `BARBACANE_CONTROL_API_KEY` | Data plane | _unset_ | The API key a data plane presents to the control plane (`barbacane serve --api-key`), created with the project's data plane API keys. Required with `--control-plane`. |
| `BARBACANE_CONTROL_PLANE_CA` | Data plane | _unset (public CAs)_ | PEM file of the CAs the control plane's certificate is checked against, for the WebSocket and the artifact downloads (`barbacane serve --control-plane-ca`). When set, only these CAs are trusted for the control plane. |
| `BARBACANE_ACME_DIR` | Data plane | `/var/lib/barbacane/acme` | Where `serve --acme-domain` keeps the ACME account and certificate, as `--acme-dir` sets it (the flag takes precedence); one directory per CA, readable by the gateway's user only. The gateway does not start with `--acme-domain` when it cannot write there. See [ACME certificates](cli.md#acme-certificates). |
| `BARBACANE_ARTIFACT_DIR` | Data plane | _unset (the directory of `--artifact`)_; `/var/lib/barbacane` in the image | Where a connected data plane keeps the deployed artifact (`current.bca`) and its id (`current.id`), as `barbacane serve --artifact-dir` sets it. Must be writable by the user the data plane runs as. Connected mode without `--artifact` needs it. |
| `BARBACANE_CONTROL_URL` | CLI | `http://localhost:9090` | Base URL of the control-plane API for `barbacane control` (`--url`). |
| `BARBACANE_CONTROL_CA` | CLI | _unset (public CAs)_ | PEM file of the CAs the control plane's certificate is checked against, for `barbacane control` (`--ca`). When set, only these CAs are trusted. |

## Secure defaults

These defaults are deliberate. Adopt them as follows:

1. **The control plane will not start without `BARBACANE_CONTROL_ADMIN_TOKEN`.**
   Generate a strong random token and pass it to every client as
   `Authorization: Bearer <token>`.

2. **`file://` secrets require `BARBACANE_SECRETS_DIR`.** If you reference
   secrets like `file:///run/secrets/api-key`, set
   `BARBACANE_SECRETS_DIR=/run/secrets`. `env://` references are unaffected.

3. **Plugin egress to internal addresses is blocked by default.** This covers
   plugin HTTP calls, Kafka/NATS broker connections, and WebSocket upstreams.
   Blocked: loopback, unspecified, broadcast and multicast addresses;
   `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10`,
   `169.254.0.0/16` (cloud metadata), `0.0.0.0/8`, `192.0.0.0/24`,
   `198.18.0.0/15` and `240.0.0.0/4`; `fc00::/7`, `fe80::/10`, `fec0::/10`,
   `100::/64`, `2001::/32` (Teredo) and `64:ff9b:1::/48`. An IPv6 address that
   carries an IPv4 address (IPv4-mapped, IPv4-compatible, IPv4-translated
   `::ffff:0:0/96`, NAT64 `64:ff9b::/96`, 6to4 `2002::/16`) is judged by the IPv4
   address. If
   a plugin legitimately reaches an internal upstream or broker, set
   `BARBACANE_ALLOW_INTERNAL_EGRESS=1`, which turns the guard off for every
   plugin and every client at once: there is no list of internal addresses to
   allow one by one.

4. **The data plane serves only signed artifacts.** `barbacane serve` refuses
   to start until `BARBACANE_TRUSTED_PUBKEY` pins the key your artifacts are
   signed with. Generate one with `barbacane key generate`, compile with
   `BARBACANE_SIGNING_KEY` set to it, and pin the public key it prints (see the
   quickstart below). `barbacane dev` and `serve --dev` are unaffected;
   `serve --allow-unsigned` loads unsigned artifacts outside development, with
   a warning at every load.

5. **Plugins may only use their declared capabilities.** A plugin whose WASM
   imports a host function outside the capabilities declared in its
   `plugin.toml` fails to load, whether the artifact was compiled with
   `barbacane compile` or by the control plane. Official plugins already declare
   the correct capabilities; custom plugins must list theirs under
   `[capabilities] host_functions = [...]`.

## Request headers reaching your upstream

A request carries only the headers its operation admits. Everything else is
dropped at ingress, before any plugin or the dispatcher sees it, so the spec
describes what an upstream receives and not merely what a client may send.

An operation admits:

| Source | Headers |
|---|---|
| Baseline, on every operation | framing and negotiation (`host`, `content-type`, `content-length`, `content-encoding`, `transfer-encoding`, `accept`, `accept-encoding`, `accept-language`, `accept-charset`, `user-agent`, `range`, the `if-*` conditionals, `cache-control`, `pragma`, `expect`), CORS (`origin`, `access-control-request-method`, `access-control-request-headers`), browser metadata a browser sends unasked (`referer`, the `sec-fetch-*` set, the `sec-ch-ua*` client hints, `dnt`, `sec-gpc`, `priority`), tracing (`traceparent`, `tracestate`, `x-request-id`), the WebSocket handshake (`upgrade`, `connection`, `sec-websocket-*`), and the proxy chain (`x-forwarded-for`, `x-forwarded-proto`, `x-forwarded-host`, `x-real-ip`, `forwarded`; `x-forwarded-proto` and `x-forwarded-host` hold the scheme and host the gateway resolved, see [Client address](cli.md#client-address)) |
| Declared parameters | every `in: header` parameter, and `cookie` when the operation declares an `in: cookie` parameter |
| Security schemes | the credential header the operation's `security` requirement names: an `apiKey` scheme's own name, or `authorization` for `http`, `oauth2` and `openIdConnect`. An AsyncAPI operation takes its requirement from the servers its channel is reached through and from its own `security`, the two places AsyncAPI declares one |
| Plugins in the chain | the headers a plugin's own configuration names, such as `apikey-auth`'s `header_name`, a `rate-limit` `header:` partition, or `cache`'s `vary` list |

`authorization` is deliberately not in the baseline. It travels because the
operation says it is authenticated, and for no other reason. An operation that
runs an authentication middleware must therefore declare a `security`
requirement naming a scheme defined under `components.securitySchemes`.
Compiling one that does not is an error (`E1057`), since the credential would
be dropped and the middleware would reject every request. The scheme must also
be one the middleware reads: pairing `jwt-auth` with an `apiKey` scheme is an
error too (`E1032`). The other way round, an operation requiring a credential
with no authentication middleware in its chain compiles with a warning
(`E1033`), since the upstream may be the one checking it.
Scopes the requirement names are enforced only through a middleware's
`required_scopes`: when no middleware in the chain lists them, the operation
compiles with a warning (`E1074`).

The `x-auth-*` namespace is never accepted from a client. It carries what an
auth plugin tells `acl` and the upstream about the caller, and declaring one in
a spec is a compile error (`E1056`).

The WAF is not filtered this way. It inspects what the client actually sent,
which is the point of it.

### Finding what to declare

`barbacane_request_headers_dropped_total` counts what was dropped. It carries no
header name, since a name is attacker-controlled and would let a caller grow the
series set without bound. To see the names, run with `--dev`, which logs each
dropped header at warn level on the request that carried it; without `--dev` the
same goes to debug.

## Admin endpoints (loopback by default)

The data plane serves `/health`, `/metrics`, and `/provenance` on a dedicated
admin port (`--admin-bind`). These endpoints are **unauthenticated** so metrics
scrapers can reach them; `/provenance` and `/metrics` expose build and
operational metadata. Keep the admin port bound to loopback (the default) or
behind a trusted network boundary. Binding it to a non-loopback address (e.g.
`--admin-bind 0.0.0.0:...`) logs a startup warning because it exposes that
metadata off-host.

## Artifact signing quickstart

```bash
# 1. Generate a signing key. It is written owner-readable only, never over an
#    existing file; the public key is printed.
barbacane key generate --out signing.pk8

# 2. Sign at compile time:
BARBACANE_SIGNING_KEY=signing.pk8 \
  barbacane compile -m barbacane.yaml -o api.bca

# 3. Pin the public key on the data plane:
BARBACANE_TRUSTED_PUBKEY=$(barbacane key public --key signing.pk8) \
  barbacane serve --artifact api.bca --listen 0.0.0.0:8080
```

Keep the private key where your builds run (a CI secret, or the control
plane's secret store) and give data planes only the public key. Each data plane
pins the key itself rather than learning it from the control plane, so whoever
can send it artifacts cannot also choose the key that vouches for them.

To rotate the key, generate a new one, sign new artifacts with it, and update
`BARBACANE_TRUSTED_PUBKEY` on each data plane as you deploy them: a data plane
pins one key at a time, so restart it with the new key and the newly signed
artifact together. In connected mode, deploy the newly signed artifact first:
a data plane restarted with the new key finds that the `current.bca` it kept
no longer loads, and starts from the project's deployment instead.

For a signature a quantum computer cannot forge, generate an ML-DSA-87 key
(FIPS 204) instead: `barbacane key generate --algorithm ml-dsa-87 --out
signing.pk8`. Nothing else changes: the compiler signs with whichever key
`BARBACANE_SIGNING_KEY` holds, and the data plane verifies with the algorithm
of the key it pins. The public key is longer (`ml-dsa-87:` and 5184 hex
characters), and the signature and the public key add about 14 KB to the manifest. Moving from
Ed25519 to ML-DSA-87 is a key rotation, as above.

When a data plane refuses an artifact, the error says which case it is: no key
pinned (`no trusted signing key`), an unsigned artifact (`the artifact is
unsigned, but a trusted key is pinned`), or a signature by another key (`the
artifact is not signed by the key BARBACANE_TRUSTED_PUBKEY pins`).

The signature covers the artifact's content hash (`artifact_hash`), which binds
every spec, route, and plugin WASM checksum **plus the capability-enforcement
surface** (`capabilities_enforced`, each plugin's declared `host_functions` /
`body_access`), so any tampering with the artifact (including
attempts to weaken the sandbox) fails verification on load.

## Verifying release container images

Release images are signed keylessly with [Sigstore cosign](https://docs.sigstore.dev/)
using the GitHub Actions OIDC identity (no long-lived signing keys), and each image
carries a CycloneDX SBOM as a cosign attestation. Verify a published image before
running it:

```bash
VERSION=1.0.0
IDENTITY="https://github.com/barbacane-dev/barbacane/.github/workflows/sign-and-sbom.yml@refs/tags/v$VERSION"

# Signature
cosign verify \
  --certificate-identity "$IDENTITY" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  "ghcr.io/barbacane-dev/barbacane:$VERSION"

# SBOM attestation (CycloneDX)
cosign verify-attestation --type cyclonedx \
  --certificate-identity "$IDENTITY" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  "ghcr.io/barbacane-dev/barbacane:$VERSION"
```

The same commands work against Docker Hub (`docker.io/barbacane/barbacane:$VERSION`),
the other images (`barbacane-control`, `barbacane-standalone`), the tag of one
platform (`$VERSION-amd64`, `$VERSION-arm64`), and the image of one platform by its
digest (`ghcr.io/barbacane-dev/barbacane@sha256:…`, as a runtime pulls it): the
multi-arch index, each platform's index and each platform's image are signed, and each
platform's CycloneDX SBOM is attested to its image, to its platform's index and to the
multi-arch index. A version's tags are pushed only once its images are scanned and
signed, so every tag of a release names a signed image. The identity
is exact: the one workflow that signs, `sign-and-sbom.yml`, run from the tag of
the version you verify. A signature made by any other workflow, from a branch,
or from another tag does not verify. A successful verification
confirms the signature was checked against the Rekor transparency log and a
trusted Fulcio certificate authority.

## Verifying release binaries and plugins

Every file attached to a GitHub release (the binaries, the plugin `.wasm` files,
the checksum files and the image SBOMs) carries a build provenance attestation
signed by the release workflow run that produced it. Verify a download before
using it:

```bash
gh attestation verify barbacane-x86_64-unknown-linux-gnu \
  --repo barbacane-dev/barbacane
```

The command checks the Sigstore signature and that the attested subject digest
matches the file; it fails on a file that was altered or did not come from a
release run of this repository.
