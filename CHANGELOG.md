# Changelog

All notable changes to Barbacane are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.1.0] - 2027-01-01

A minor release of 1.x: certificates from an ACME CA, Ed25519 tokens, `s3` behind a private CA, the behaviour changes held from 1.0.1 ([#599](https://github.com/barbacane-dev/barbacane/issues/599)), each with its upgrade note, and the fixes of one advisory: [GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g) (low). Security fixes are released for the latest minor release only, so 1.0.x users upgrade to 1.1.0.

### Security

- **jwt-auth**, **oidc-auth**: a token whose `typ` is a `<use>+jwt` type other than `at+jwt` is refused with `401` `invalid_token`; a token typed `JWT` or `at+jwt`, or without `typ`, is not refused for its type. A JWT the issuer signed for another use (a back-channel logout token, a security event token, a DPoP proof) passed as an access token ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
- **opa-authz**: the OPA input's `headers` leave out `Authorization`, `Proxy-Authorization`, `Cookie` and `X-Api-Key` by default; `exclude_headers` sets the list. Every admitted header was sent, so client credentials reached OPA's decision logs and policy bundles ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
  > **Upgrade note:** a policy reads the caller's identity from `claims`. Set `exclude_headers` to send a header the default leaves out, `[]` for every header.
- **oidc-auth**: query escapes are decoded by bytes. With `allow_query_token`, a `%` followed by one ASCII byte and a multi-byte character made the plugin trap, and the request answered `500` ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
- **request-transformer**: `querystring.remove` and `add` also take `name[]`, `name[0]` and `name[key]`, which Express (qs) and PHP read as the parameter the rule removes or overwrites. They stayed in the forwarded query ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
- **plugin runtime**: `env://` refuses `OTEL_*`, the data plane's OpenTelemetry settings, as it refuses `BARBACANE_*`. A spec could send the collector's credentials in `OTEL_EXPORTER_OTLP_HEADERS` to an upstream it names ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
  > **Upgrade note:** a configuration that reads an `OTEL_*` variable through `env://` reads a variable of its own instead.
- **compiler**: a spec the manifest's `specs` folder holds is read only when it resolves inside that folder; a link out of it fails compilation unread. A link to a file outside the project was compiled into the artifact, or had its lines quoted by the parse error ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
  > **Upgrade note:** copy a spec kept elsewhere into the specs folder, or name it with `--spec`.
- **control plane**: reads of a spec's source, an artifact, a deployment and a project's API keys are logged with the credential that made them, a data-plane key by its id (`data-plane-key:<id>`). Only mutations were logged ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
- **images**: `/tmp` and `/var/tmp` are mode 1777 in the `barbacane` and `barbacane-control` images. `/var/tmp` was 0777, without the sticky bit ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).
- **docs**: the CLI reference and the plugin guides give the memory the requests in flight may take, plugin limits included, and how to size `--max-requests-in-flight` and the container for it ([GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g)).

### Added

- **data plane**: `serve --acme-domain` obtains the listener's certificate from an ACME CA (RFC 8555), Let's Encrypt by default, validated with TLS-ALPN-01 (RFC 8737) on the listener itself, keeps it under `--acme-dir` and renews it, in the window the CA suggests (RFC 9773) or two thirds into its lifetime. Until the first certificate is issued, the admin API's `/health` answers `503` with `awaiting_certificate`. `barbacane_tls_certificate_expiry_timestamp_seconds` and `barbacane_acme_orders_total` report on it ([#623](https://github.com/barbacane-dev/barbacane/issues/623)).
- **jwt-auth**, **oidc-auth**: tokens signed with Ed25519 verify, under the `alg` `Ed25519` (RFC 9864) or `EdDSA` (RFC 8037), against an `OKP` key whose `crv` is `Ed25519`; `oidc-auth` selects only such keys from a JWKS, and `jwt-auth`'s `public_key_jwk` takes `kty: OKP` with `crv` and `x` ([#618](https://github.com/barbacane-dev/barbacane/issues/618)).
- **s3**: `tls` sets a CA the endpoint's certificate is verified against, and a client certificate for mutual TLS, with the settings and rules of `http-upstream`'s `tls`. An S3-compatible store whose certificate a private CA issued (MinIO, RustFS, StorageGRID) was unreachable.

### Changed

- **waf**: the audit record is an INFO event on `waf.audit` with one field per part (`request_id`, `client_ip`, `method`, `path`, `response_status`, `blocked`, `blocking_rule_id`, `inbound_score`, `outbound_score`, `matches`), `matches` a JSON array in JSON logs, and it is written at every log level unless a `RUST_LOG` directive names `waf.audit`. The record was one `audit` field holding a JSON string, dropped at `--log-level warn` while `barbacane_waf_audit_total` still counted it ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** read the record's fields at the top level of the line instead of parsing `audit`.
- **waf**: `barbacane_waf_allowed_total` and `barbacane_waf_duration_seconds` have a `phase` label, `request` or `response`, and count and time the response phases too. They covered the request phase only ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** add `phase="request"` to a query that should keep counting requests only.
- **waf**: a request or response the WAF blocks is counted in `barbacane_waf_blocked_total` only. It was also counted in `barbacane_validation_failures_total` with reason `waf_blocked` ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** count WAF blocks with `barbacane_waf_blocked_total`.
- **plugin runtime**: a `fuel` or `timeout_ms` a plugin declares in `plugin.toml`, or a spec sets in its `limits`, is the call's budget whatever its payload; the defaults still grow with a large payload. A declared value grew with the payload up to the gateway's ceilings, so a plugin could run longer than it declared ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** a plugin that declares `fuel` or `timeout_ms` and handles large bodies may now run out of it: raise the value, or remove it to get the default that grows with the payload.
- **rate-limit**: an entry in an operation's own `x-barbacane-middlewares` counts that operation only, unless it names a `policy_name`; an entry at the document root still counts every operation it applies to. Entries with the same configuration shared their buckets, so requests to one operation spent another's quota ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** give the entries a common `policy_name` to keep counting several operations together. An artifact compiled before 1.1.0 keeps the shared counts until it is compiled again.
- **s3**: `fallback_key` answers a 403 as it does a 404, which S3 sends for a missing key when the credentials lack `s3:ListBucket`. The fallback fired on a 404 only ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** with `fallback_key`, a GET or HEAD that S3 refuses with 403 is answered with the fallback object.
- **s3**: a GET or HEAD forwards the client's `Range`, `If-Match`, `If-None-Match`, `If-Modified-Since` and `If-Unmodified-Since`, signed, and S3's 206, 304 or 412 reaches the client. Only `Content-Type` was forwarded, so every read returned the whole object ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
- **control plane**: `POST /projects/{id}/api-keys` answers `400` to an empty `scopes`. A key with no scope was created, and could do nothing ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** leave `scopes` out to get `data-plane:connect`, or list it.
- **control plane**: `POST /plugins` answers `400` to `capabilities` that is not a JSON array of strings, and a data plane registration whose `metadata` is not a JSON object is answered `registration_failed` with `invalid registration`. Both stored any JSON value ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
  > **Upgrade note:** send `capabilities` as `["log", "http_call"]` and `metadata` as an object.
- **plugin runtime**: each network wait of a host function (HTTP, LDAP, Kafka, NATS) lasts no longer than the plugin call has left of its 120 seconds; an HTTP call cut short answers `504`. A wait that began near the end could run up to 60 seconds past it ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
- **plugin runtime**: a TLS path (`client_cert`, `client_key`, `ca`) that resolves to an empty string is no setting, for `http-upstream`, `s3` and any plugin whose HTTP calls carry `tls`. With `ca: env://UPSTREAM_CA` and `UPSTREAM_CA` set to an empty string, the upstream is verified against the built-in roots, so one artifact serves deployments with and without a private CA. Such a call failed with `502`, the gateway reading the secrets directory as the CA file.
- **docs**: docs.barbacane.dev is deployed when a release is tagged, so it describes the latest release. It was deployed on every change merged to main, describing changes before they were released ([#599](https://github.com/barbacane-dev/barbacane/issues/599)).
- **docs**: every page of docs.barbacane.dev is also served as Markdown at the same path ending in `.md` (`guide/getting-started.md`), and the site root has `llms.txt` (each page and each plugin's configuration schema, with a one-line description) and `llms-full.txt` (every page in one file), for AI agents and coding assistants. Each HTML page has its own description, a canonical link, and links to its Markdown and to `llms.txt`. The docs call Barbacane the light, zero-trust API gateway, as the website does.

## [1.0.1] - 2026-12-28

A patch release of 1.0. It carries the fixes of 1.0.1-rc.2 (see its section, including its upgrade notes), the ones below, and the fixes of two advisories: [GHSA-cv55-5hgx-x42f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cv55-5hgx-x42f) (medium) and [GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg) (low). One weakness of GHSA-5wmp stays: the Kafka egress relay accepts connections from any local process without authentication, until the Kafka client can send SOCKS5 credentials. Run nothing but the gateway on its host or in its container.

The changes since 1.0.1-rc.2 follow.

### Security

- **control plane**: `barbacane_control_requests_total` counts a method outside the standard ones as `OTHER`. A client with no token could add a label series for each made-up method ([GHSA-cv55-5hgx-x42f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cv55-5hgx-x42f)).
- **compiler**: `E1036` refuses a cache on an operation whose `security` names a credential in a header or a cookie that no authentication middleware verifies, unless the cache varies on that header. The cache stored one client's response and served it to every client of the URL ([GHSA-cv55-5hgx-x42f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cv55-5hgx-x42f)).
  > **Upgrade note:** add the authentication plugin that reads the credential, or list its header in the cache's `vary`.
- **data plane**, **response-transformer**: a route whose chain has a middleware that reads bodies no longer forwards the client's `Accept-Encoding`, so the upstream answers in an encoding the gateway decodes. `response-transformer` refuses a body still encoded when it has fields to remove, with `allow_non_json` or not. A `br` or `zstd` body reached it compressed: a `502`, or with `allow_non_json` the fields it was set to remove passed through ([GHSA-cv55-5hgx-x42f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cv55-5hgx-x42f)).
- **plugin runtime**: a response streamed with `host_http_stream` ends when its client takes no data for 30 seconds. A client that stopped reading held the dispatch's thread, its plugin instance and its place under `--max-requests-in-flight` ([GHSA-cv55-5hgx-x42f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cv55-5hgx-x42f)).
- **release**: the crates are built from their packaged sources on a runner that holds no secret, then published with `cargo publish --no-verify`. The verification build ran with the crates.io token in its environment ([GHSA-cv55-5hgx-x42f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cv55-5hgx-x42f)).
- **control plane**: a deployment's send to a data plane that stops reading gives up after 5 seconds and ends the session; the data plane gets the deployment when it registers again. Such a data plane held the project's deploy lock, and every later deployment of the project ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **control plane**: `BARBACANE_CONTROL_METRICS_TOKEN`, at least 32 bytes, reads `/metrics` and nothing else. `/metrics` took only the admin token, so every scraper held a credential that can deploy ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **cli**: `barbacane control` replaces the control characters of the text it prints, other than line breaks and tabs. A data plane's name or deploy error could carry escape sequences to the terminal ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **data plane**: the guard on a plaintext (`ws://`) control-plane link checks the host the client connects to. `ws://localhost:1@cp.example.com/ws/data-plane` passed as loopback and sent the API key in plaintext to `cp.example.com` ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **waf**: the WAF reads gzip and deflate request bodies decoded, up to `--max-body-size`; the upstream still gets the body as sent. A body in another encoding, one that does not decode, or one that decodes past the limit is unreadable: refused when blocking (rule 200002), recorded in detection-only mode. A compressed body reached the rules undecoded ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **compiler**: a NATS URL with no scheme (`nats.internal:4222`) is plaintext and fails `E1031` without `--allow-plaintext`, as `nats://` does ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
  > **Upgrade note:** write such a server `tls://`, or compile with `--allow-plaintext`.
- **plugin runtime**: span names, attribute keys, and the names logged for a plugin (a secret reference, a topic, a subject, a file path) are cut at 256 bytes, and attribute values at 4096, with control characters replaced, as `host_log` writes a message ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **plugin runtime**: a full Kafka or NATS connection cache drops its least recently used connection to make room. It refused every new connection, so one plugin publishing to 256 brokers made the others' publishes to a new broker fail ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **plugin runtime**: `host_get_secret` resolves only the references of the calling instance's own configuration. It resolved those of every configuration of the same plugin, other routes' included ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **cors**: for an allowed origin, every CORS header of the response comes from the policy, and the upstream's are dropped. An upstream's `Access-Control-Allow-Credentials` reached the client whatever `allow_credentials` said ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **mock**: `{{...}}` values are encoded for the `Content-Type` the response is sent with, including one set in `headers`. A body encoded for JSON could be served as `text/html`, with a reflected value running as script ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).
- **docs**: the plugin guide says that randomness drawn in `init` is the same in every instance, and the `s3` guide that `bucket_param` serves every bucket the credentials reach ([GHSA-5wmp-97wx-gxpg](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5wmp-97wx-gxpg)).

### Changed

- **ci**: a CI run that passes deletes its build artifacts (the gateway binary and the plugins, about 150 MB), and image builds upload no build record, so CI keeps within the organization's Actions storage. A failed run keeps its build artifacts until they expire, a day later, so its jobs can be rerun.
- **ci**: the FIPS job starts a gateway built with `--features fips` and runs the listener TLS, upstream TLS and `s3` gateway tests against it, and runs the plugin runtime's `random_get` and `host_sha256` tests against the FIPS module; it ran the library unit tests only.
- **ci**: the `wasm_host_memory` fuzz target, which did nothing, calls each host function a plugin can import with the pointers, lengths and other integers the fuzzer picks, and runs every night with the other targets.
- **ci**: the nightly `artifact_loader` fuzz run starts from the released artifacts of `tests/fixtures/artifacts`, as `.bca` files and as the tar streams inside them, which the target compresses so that mutations reach the archive's entries; it started from an empty corpus.
- **ci**: Coverage (full) fails under 90% line coverage of the whole suite, which measures 91.83%; its floor was 85%.
- **release**: the two macOS binaries build in one job, so a release needs one macOS runner. A job left waiting too long for a runner is cancelled: the release run of 1.0.1-rc.2 needed three attempts.

### Fixed

- **tests**: the control plane's key revocation test authenticates with the key before and after the revoke, which answers `401` at once; it checked the `204` only (#506).
- **tests**: the `s3` dispatcher's tests answer its S3 calls and read the requests it sends, so the SPA fallback, the query it drops in SPA mode and the bucket it picks are checked; they asserted the native stub's `502`, which every case returned. The `kafka` and `nats` header tests read the message the dispatcher builds (#506).
- **tests**: every property a configuration table of a plugin's section names must be in the plugin's config schema, the reverse of the check that every schema property is documented (#506).
- **release**: `plugin-checksums.txt` lists each official plugin's `.plugin.toml` beside its `.wasm`, so a manifest can take both of its pins, `sha256` and `plugin_toml_sha256`, from the release. It listed the `.wasm` files only.

## [1.0.1-rc.2] - 2026-12-23

The first published release candidate of 1.0.1, with the fixes the review of 1.0.0 found in the compiler, the data and control planes, the plugin runtime, the CLI and the official plugins, and a release workflow that tags images only once they are scanned and signed. A spec that compiles with 1.0.0 compiles as it is, unless its configuration compiled and then refused or failed requests: `E1023`, `E1035`, `E1043` and `E1045` refuse those now. `E1072` warns in more cases, and `E1077` is a new warning. An artifact compiled by 1.0.0 loads as it is, unless it holds a plugin that failed every request it handled. The `v1.0.1-rc.1` tag has no release: its release run stopped before tagging an image or publishing anything.

### Added

- **plugin schemas**: the formats `credential-location` (a field saying `header` or `query`) and `query-param-name` mark where an authentication plugin reads its credential, so the compiler compares that place with the security scheme's. `apikey-auth` declares them on `key_location` and `query_param`.
- **cli**: `barbacane control --ca` (`BARBACANE_CONTROL_CA`) names the CAs a control plane's private certificate is checked against, for a control plane whose certificate no public CA signs.
- **compiler**: `E1077` warns when a `rate-limit` partitioned by `context:auth.*` runs before every authentication middleware of its chain: the key is unset there, so every request counts in one bucket. The traffic-control guide says where such an entry must run and that a request without the key's source counts in a shared `unknown` bucket.

### Fixed

- **compiler**: `E1072` compares where the security scheme says the credential travels with where the authentication plugin reads it, a header or a query parameter, in both directions. A header scheme with `apikey-auth` on `key_location: query`, a query scheme with a plugin reading a header, and a query scheme naming another parameter than the plugin's now warn, since every request is refused; the message names both places.
- **oidc-auth**, **oauth2-auth**: a `scope` given as a JSON array of scope tokens, as some issuers send it, reads as the space-separated list. `oidc-auth` refused such a token with `401` and `oauth2-auth` answered `503` to such an introspection response. An array holding an empty token or one with whitespace is still refused.
- **kafka**: when the cluster's metadata cannot be read, a publish uses the topic's last partition count read, however old, and refuses a record with a key (`502`) when there is none. A metadata error sent keyed records to partition 0, so the records of one key could land on two partitions.
- **cli**: `barbacane dev` prints the compiler's warnings, at start and after each reload, as `compile` does; it printed none.
- **cli**: `barbacane validate` refuses an operation under `/__barbacane/` with `E1010`, as `compile` does and the CLI reference says.
- **cli**: `barbacane compile` prints the warnings the compiler logs besides the coded ones: the digests to pin for a remote plugin, a plugin bundled without a manifest, and a cached plugin that no longer matches its pin. It prints a note when the artifact is unsigned, and its help names `BARBACANE_SIGNING_KEY`.
- **compiler**: a `$ref` is read as a percent-decoded JSON Pointer (RFC 6901 section 6), so it may index an array (`#/paths/~1users/get/parameters/0`) or be percent-encoded (`#/components/schemas/Order%20Id`); both failed with `E1003`. An AsyncAPI operation given as a reference to one under `components/operations` reads as that operation; it failed with `E1004`.
- **compiler**: `E1071` warns of a plugin bundled without its manifest or config schema, not of a manifest that declares no `category`, which is optional.
- **compiler**: each spec file is read once, so the routes and the spec embedded in the artifact come from the same text; a spec that is not UTF-8 fails with `E1002` rather than an uncoded I/O error.
- **compiler**: an artifact that would expand past 256 MiB, the most a data plane loads, fails compilation and leaves no file; it was written and then refused at load.
- **control plane**: a compilation records the compiler's warnings, with their location, as `barbacane compile` prints them; it recorded none. Its artifact is linked to every spec compiled into it, the bundled ones included, at the revision compiled, and the artifact is stored, linked and the compilation marked succeeded in one transaction, so no artifact is left behind a compilation that did not succeed.
- **control plane**: a heartbeat brings back online a data plane the stale sweep took offline while its session stayed open, so deployments reach it again. The stale sweep and the retention of offline data planes compare `last_seen` with the database's clock, which wrote it.
- **control plane**: `RUST_LOG` sets the global log level (`RUST_LOG=warn` logged at `info`).
- **cli**: `barbacane control deploy --wait` fails as soon as a data plane reports refusing the deployment, naming it and why, as the control-plane guide says; it waited until `--timeout`. The control plane clears a data plane's `deploy_error` when it sends it a new deployment, so an earlier refusal does not end the wait.
- **cli**: `barbacane control` gives up on a connection that does not open within 10 seconds or a response that sends nothing for 30, and each poll of `push` and `deploy --wait` ends at `--timeout`; a stalled control plane held them past it. A token sent over plain `http://` to another host prints a warning.
- **data plane**: a `--data-plane-name` longer than the 128 characters the control plane stores is a usage error; the control plane refused the registration and the data plane retried it forever.
- **docs**: corrections across the guides and references. The FIPS guide checks FIPS mode with the build's own tests rather than a function that does not exist, and says the control plane's TLS, signatures and hashes stay outside the module, as the cryptography guide now lists. The `plugin.toml` example names capabilities, the data-plane WebSocket takes an API key on its upgrade, a missed header deadline closes the connection without a `408`, and the `--dev` and `--control-plane` help texts say what they do. The plugin guide shows how to read a secret, `request-size-limit` can only lower `--max-body-size`, `http-upstream` answers no `503` for an open breaker, `fire-and-forget` and `http-log` make the client wait for their call, `http-log` sends no credentials, `ws-upstream` keeps the request path, the `cel`, `cors` and `opa-authz` examples compile, and the extensions reference lists `lambda`.
- **waf**: detection-only mode records a request body its parser cannot read as a match of rule 200002, in `barbacane_waf_matched_total` and the audit record, as the WAF guide says; it recorded nothing. With `unsupported_rules: skip`, a chain whose starter this build cannot compile is dropped with its links; the links were kept and ran as rules of their own.
- **data plane**: `barbacane_validation_failures_total` counts the refusals made before routing: a URI too long (`414`), too many or too large headers (`431`) and a declared `Content-Length` over `--max-body-size` (`413`); the observability guide lists the reasons. `barbacane_active_connections` keeps a connection that became a WebSocket relay until the relay ends; it dropped it at the upgrade.
- **plugin runtime**: a streamed response (`host_http_stream`) whose upstream fails or sends nothing for the call's `timeout_ms` before its body ends aborts the client's response; it was ended as if complete. The call's timeout bounds the wait for the headers and each wait for body data, not the stream, which lasts up to 24 hours: a server-sent event stream was cut after at most 60 seconds.
- **plugin runtime**: after a blocking host call, a call keeps the deadline its payload raised; it went back to the plugin's `max_execution_ms`, so a call with a large payload could trap. WASI's `clock_time_get` reads the clock asked for: monotonic for the monotonic and CPU-time clocks, and `EINVAL` for an unknown id; it read the wall clock for every id.
- **data plane**: a relayed WebSocket's Close frame keeps its code and reason in both directions; the other side got a Close with no code. `SIGHUP` on a gateway without TLS is logged and ignored; it ended the process without draining, so a service manager's reload stopped the gateway.
- **cors**: a response that carries no CORS headers, to a request without an `Origin` or from one the policy refuses, carries `Vary: Origin`, so a cache in front does not serve it to an allowed origin.
- **oauth2-auth**: the client id and secret are form-urlencoded before the Basic encoding of the introspection request (RFC 6749 section 2.3.1), so a secret holding `%`, `+` or `:` reaches the server as written.
- **request-transformer**: `querystring.rename` renames every copy of a repeated parameter, where it stands; it renamed the first and moved it last.
- **basic-auth**: a `realm` holding `"` or `\` is escaped in the challenge.
- **s3**: the SPA fallback (`fallback_key`) answers a `HEAD` as it answers a `GET`. The `session_token` documentation says the token is read once at load and not refreshed; it named STS, AssumeRole and IRSA as if they were.
- **ip-restriction**, **bot-detection**, **jwt-auth**: configurations that compiled and then failed every request are refused with `E1023`: an IPv6 entry that is not an address (`1::2::3`), an empty or blank pattern (which in `allow` turned the plugin off), and a key missing a member its type needs (RSA `n` and `e`, EC `crv`, `x` and `y`, AKP `alg` and `pub`).
- **control plane**: a data-plane message the control plane cannot read, or a heartbeat whose `artifact_hash` is over the limit, is answered with an `error` message and the session goes on; it ended the session without a reply.
- **control plane**: the compliance warnings `W1002` and `W1004` check the plugin version that compiles: the spec's `@version` pin, else the version the project enables, else the highest registered. They read whichever version the registry listed last.
- **control plane**: a revoked API key's name can be given to a new key of the project (migration `013`); a key name was taken for good.
- **control plane**: the OpenAPI spec describes the `application/json` answer of `/specs/{id}/content`, the `registration_failed` reasons, the `error` message, `Artifact.project_id` and the problem `type` URNs.
- **plugin runtime**: `E1045` refuses a plugin whose table starts with more than 10,000 elements, at compile and at load; it compiled, then failed every instantiation, so every request it handled answered `500`. The data plane refuses at load a plugin that imports a host function with another signature than the host's; it loaded and answered `500` to every request it handled.
- **docs**: a `cel` expression is parsed when the plugin starts; the guide says so, and that `barbacane check` reports one that does not parse.
- **compiler**: an AsyncAPI operation's own `security` applies as well as its server's (AsyncAPI 3.0): its requirement pairs each of the server's alternatives with each of the operation's schemes. It was ignored, so an operation declaring a credential only there compiled as requiring nothing; `E1032`, `E1033` and `E1035` now apply to it.
- **compiler**: `E1035` refuses an operation whose `security` alternatives send their credentials in a place two authentication middlewares of the chain read, such as an identity provider's token and an application's token in `Authorization` with `oidc-auth` and `oauth2-auth`: both ran on the one token, each refused the other's, and only a token both accepted passed. One middleware reading the place for every alternative, and one requirement chained through two middlewares, still compile; AsyncAPI server alternatives get the same check.
- **oidc-auth**: once `jwks_refresh_seconds` has passed, a provider that cannot be reached leaves the discovery document and the JWKS held serving until they are twice `jwks_refresh_seconds` old, with a warning in the log; every request answered `503`. While one request fetches them again the others use the copy, and a failed fetch is remembered for 10 seconds, so the requests during an outage no longer each wait on the provider.
- **cache**: a response the dispatcher streams to the client is not stored. The response chain sees such a response without its body, so `cache` stored it empty, and every hit until `ttl` answered the status and headers with no body.
- **plugin runtime**: a plugin that holds bodies gets memory for its largest request and response body together, plus 4 MiB: a dispatcher or a `body_access` middleware holds both, a middleware with `http_call` or `http_pool` the responses it reads. It got room for a request body only, so `http-upstream` answered `500` to an upstream response near the 16 MiB `BARBACANE_MAX_UPSTREAM_RESPONSE_BYTES`; such a response now reaches the client, and one over it is answered `502`.
- **plugin runtime**: a large result a host function hands a plugin (a cached entry, a body read through `host_body_read`) adds fuel and time to the call as a large payload does, and encoding a cached entry no longer counts against the plugin's deadline.
- **cache**: a cacheable response up to 8 MiB is stored and served whole, and a larger one passes through unstored, as the caching guide says; a response over a few MiB answered `500`.
- **compiler**: a relative WAF `ruleset` is read from the folder of the spec that declares `x-barbacane-waf`; in a build of several specs it was read from the first spec's folder, whichever spec declared it.
- **compiler**: `E1043` refuses a `barbacane` import that is not one of the gateway's host functions, such as a misspelled name; it compiled, and the data plane refused the artifact when it loaded it.
- **compiler**, **data plane**: a property one `allOf` member marks `readOnly` is not required of a request when the `required` list is in a definition another member reaches by `$ref`; only `required` lists written in the composition were pruned. The definition keeps its requirement for its other uses.
- **vacuum ruleset**: `barbacane-dispatch-has-config` is removed: it refused a dispatch without `config`, which the compiler accepts, and `barbacane-dispatch-config-valid` already reports a missing `config` a plugin needs. `barbacane-no-plaintext-upstream` reports what the compiler refuses with `E1031`: the URL fields of every dispatcher and middleware entry, global ones included, in any letter case, `nats://` URLs, and `kafka` brokers without `tls: true`; it checked only `http-upstream` and `ws-upstream` URLs.
- **plugin runtime**: a field a later 1.x SDK adds to `Request` or `Response` keeps its value through a middleware built with an earlier SDK, which leaves it out of the JSON it returns; the gateway took a middleware's output whole. The compatibility tests also run the 1.0 plugin fixtures as 1.0.0 built them, not only rebuilt with the current SDK.
- **ci**: a change to `docs/guide` or `docs/reference` runs the tests that compare them with the code; a page `SUMMARY.md` names that does not exist fails the book build; the pull-request coverage job fails under 80% unit line coverage; a failing benchmark run fails its step; a newer push to a pull request cancels its running CI; and `barbacane-test` rebuilds a fixture plugin when its sources change, not only when it is missing.
- **ci**: the book's links between its pages, and their anchors, are checked (lychee, offline) after the book is built.
- **ci**: the fixture plugins' unit tests run, in CI and in the local gate, when a fixture or the SDK changes; they were never run.
- **plugin SDK**: the `barbacane-plugin-macros` crate example derives `serde::Deserialize`, which a plugin needs for the macros to read its configuration; the crate examples of the SDK and the macros are compiled as doctests, where they were ignored.
- **ci**: Coverage (full) measures the gateways the integration tests start: under coverage the test harness stops each with SIGTERM, so it exits and writes its profile, where a SIGKILL left none. Its floor rises from 63% to 85% (87.75% measured without them).
- **release**: Preflight requires the tagged commit's CI run to have run and passed Clippy, Build, the unit, control-plane, plugin, integration and security tests; it accepted a run that skipped them. `checksums.txt` lists each binary once (each `barbacane-control` binary was listed twice), a plugin that builds no `.wasm` fails the release, and the build artifacts are kept for 7 days, so a release approved a day after its tag still finds them.
- **supply chain**: `cargo deny` allows AGPL-3.0-only for Barbacane's own crates only, so a third-party crate under it is refused, and it refuses a yanked crate. `pin-project-lite` moves from the yanked 0.2.17 to 0.2.19, and `ldap-auth` from the yanked serde 1.0.229 to 1.0.228. The official plugins are marked `publish = false`: they ship as WebAssembly release assets, not on crates.io.
- **release**: Move Aliases moves `latest`, `X` and `X.Y` only to the newest stable release each covers, so a patch of an older line leaves `latest` where it is; Move Latest waits for a release approver.
- **release**: a version's image tags (`X`, `X-amd64`, `X-arm64`) are pushed only once its images are scanned and signed and its binaries, plugins and licenses are built, and before its crates are published; until then its images exist only by digest, so a failed scan or signature leaves no tag behind. The per-platform tags are signed and carry the SBOM attestation; they were not signed.
- **release**: the nightly scan covers the newest stable release and the newest pre-release of a later version; it scanned only the most recently created release, so a 0.12 patch moved it off 1.0.

## [1.0.0] - 2026-12-22

The first stable release of Barbacane. From this release on, the [stability policy](https://github.com/barbacane-dev/barbacane/blob/v1.0.0/docs/reference/stability.md) applies: a spec, a plugin, an artifact, a script or a dashboard built against 1.x keeps working on a later 1.x, except where the policy says otherwise. The `latest` binaries and images, and the `1` and `1.0` image tags, point to this release.

Coming from 0.12, the changes are in the release-candidate sections of the [changelog](https://github.com/barbacane-dev/barbacane/blob/v1.0.0/CHANGELOG.md), and the [migration guide](https://github.com/barbacane-dev/barbacane/blob/v1.0.0/docs/guide/migrating-to-1.0.md) gathers the breaking ones with what to do and in which order. 0.12 receives no security fixes; 45 advisories are fixed in 1.0 only, and the stability policy lists them.

The changes since 1.0.0-rc.13 follow.

### Changed

- **compiler**: an operation whose `security` list offers alternatives compiles only when every authentication middleware of its chain reads a credential of each alternative; otherwise it fails with the new code `E1035`. OpenAPI makes the list's requirements alternatives, any one of which authorizes the request, while the chain runs every middleware, so the gateway refused a request that carried only one of them. The empty alternative `{}` fails the same way when the chain authenticates, and so do an alternative naming only connection-level schemes (`mutualTLS`, an AsyncAPI broker mechanism such as SASL), which carries no credential a middleware reads, and an `apiKey` alternative in a header or query parameter the middleware is not configured to read. An AsyncAPI operation's alternatives are the schemes of the servers its channel reaches, a server declaring no security or only a broker mechanism included.
  > **Upgrade note (breaking):** put credentials that are all required in one requirement (`- { bearerAuth: [], apiKeyAuth: [] }`), remove an alternative the chain does not verify, or, in AsyncAPI, list the channel's `servers` so it reaches only the ones the chain authenticates.

### Fixed

- **compiler**: `E1072` no longer compares the security scheme's header with the default `header_name` of an `apikey-auth` configured with `key_location: query`, which reads the query string.
- **data plane**: `serve` and `dev` register SIGTERM and SIGINT before they bind the listener, so a signal sent once the `listening on` line is out drains the gateway and exits 0; during startup, until the handler was registered, the signal ended the process at once.

## [1.0.0-rc.13] - 2026-12-21

A review of the whole repository before 1.0.0 found five security issues, fixed here: [GHSA-qhx3-m732-qm49](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qhx3-m732-qm49) (critical), [GHSA-c23x-g2cp-ff5v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c23x-g2cp-ff5v) and [GHSA-c3v7-4ch6-v78m](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c3v7-4ch6-v78m) (high), [GHSA-xhhr-gp2x-234j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-xhhr-gp2x-234j) (medium) and [GHSA-vp4x-q6vv-m42h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-vp4x-q6vv-m42h) (low). It also settles parts of the surface the [stability policy](https://github.com/barbacane-dev/barbacane/blob/v1.0.0-rc.13/docs/reference/stability.md) freezes at 1.0: what the compiler accepts in specs, plugin manifests and artifacts, the data plane's statuses and exit codes, and the control plane's error codes. The upgrade notes below say what to change. The Linux glibc binaries now run on glibc 2.34 or later. Artifacts compiled by rc.12 load as they are.

### Security

- **data plane**: a `%` that starts no escape is data in the canonical path, written `%25`, and the dot-segment check runs on the canonical path as well as the raw one. The canonical form decoded the escapes after such a `%` and so assembled new ones: `/orders/%6%35xport` ran `/orders/{id}` with `id = export` past the static `/orders/export` operation, and an upstream that decodes the path served `/orders/export`; `/public/%2%65%2%65/admin/users` reached a wildcard template as `../admin/users` ([GHSA-qhx3-m732-qm49](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qhx3-m732-qm49)).
- **data plane**: a request keeps its place under `--max-requests-in-flight` until its dispatch, and a streamed response's `on_response`, have ended. A client that reset an HTTP/2 stream or closed its connection freed the place while the dispatch went on, so resetting requests ran any number of dispatches past the cap ([GHSA-c23x-g2cp-ff5v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c23x-g2cp-ff5v)).
- **control plane**: a connection with no request in flight for 30 s is closed, whatever it has sent, and HTTP/2 connections send keep-alive pings with the same timeout. A client that sent one byte, or the HTTP/2 preface, held its connection and its place under the 4,096-connection cap for good, so enough of them locked out the API and every data-plane link without authentication ([GHSA-c3v7-4ch6-v78m](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c3v7-4ch6-v78m)).
- **ldap-auth**: in group-search mode (`group_base_dn` set), a group is its DN unless `group_name_attr` is set. `group_name_attr` defaulted to `cn`, so whoever could create a group under the search base and join it passed `required_groups` and `acl` by naming it like a required group ([GHSA-xhhr-gp2x-234j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-xhhr-gp2x-234j)).
  > **Upgrade note (breaking):** write `required_groups` and `acl` entries as group DNs, or set `group_name_attr: cn` to keep names, where only trusted parties can create groups under `group_base_dn`.
- **request-transformer**, **response-transformer**: every body pointer (`add` and `rename` keys, `rename` values, `remove` items) must be an RFC 6901 JSON Pointer, or compilation fails with `E1023`. `remove: ["password"]` compiled and removed nothing, so the field reached the upstream on every request; `response-transformer` checked only the leading `/` ([GHSA-vp4x-q6vv-m42h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-vp4x-q6vv-m42h)).
  > **Upgrade note (breaking):** write each pointer with a leading `/`, and `~0` and `~1` for `~` and `/` in a key.
- **wasm runtime**: Wasmtime 48.0.12, for RUSTSEC-2026-0691 to RUSTSEC-2026-0693. None of them reaches the gateway: one needs the component model on an async fiber, and the gateway loads core modules and runs them without fibers; one is in the Winch compiler, which it does not build; one needs a host function that moves its `Caller` or `Store` to another thread during a call, and none does.

### Changed

- **problem types**: the reference no longer lists `kafka-unavailable`, `nats-unavailable`, `lambda-unavailable` and `lambda-timeout`, which no plugin produces: `kafka` and `nats` answer `502` (`kafka-publish-failed`, `nats-publish-failed`) for every publish that fails, and `lambda` answers the host's `502` (`upstream-unavailable`) and `504` (`upstream-timeout`) when the function cannot be reached or does not answer in time.
- **mock**: `status` is from 200 to 599 in the plugin's schema; a 1xx status failed every request.
- **docs**: corrections across the guides and references, among them the `BARBACANE_SECRETS_DIR` that `file://` secrets need, the outbound guard on private upstream addresses and `BARBACANE_ALLOW_INTERNAL_EGRESS`, the control plane's admin token in the quick start, a warning that a Lambda Function URL with `--auth-type NONE` is public, the stability policy's place for `barbacane-sigv4` and the lifecycle extensions, and links that pointed outside the book.
- **control plane**: a stored spec that no longer parses fails its compilation with the parser's code and the spec's file name, where it was reported as `E1040` with the path of a temporary copy; other failures to prepare a compilation are `E1000`. The control-plane code table lists what `E1000` and `E1040` mean there.
- **control plane**: the `/ws/data-plane` contract lists every field of `artifact_available` (`sequence`, `signature`), and its test compares each message's fields, not only its type. `PUT /projects/{projectId}` documents its `409`, and the error table the `503` of an unverifiable data-plane key.
- **control plane**: the project `POST /init` generates declares the `mock` plugin its spec uses, and its next steps download it and run `barbacane dev`.
- **data plane**: a request whose path and query exceed `--max-uri-length` answers `414` (`urn:barbacane:error:uri-too-long`), and a body of a media type the operation's `content` does not declare answers `415` (`urn:barbacane:error:unsupported-media-type`), as RFC 9110 assigns them.
  > **Upgrade note (breaking):** both answered `400` with `urn:barbacane:error:validation-failed`; a client or dashboard matching them reads the new statuses and types.
- **data plane**: a `HEAD` request served by a `GET` operation reaches plugins and the upstream as `HEAD`, where they saw `GET`: a policy can tell them apart, and `http-upstream` asks the upstream for no body.
- **data plane**: a command line the gateway cannot use exits with code 2, as for any other usage error: `--tls-cert` without `--tls-key` and the reverse, a `--tls-min-version` other than `1.2` or `1.3`, a `--project-id` that is not a UUID, a `--listen` that is not an address and port, and `--control-plane`, `--project-id` and `--api-key` not given together. They exited with 1.
- **WAF**: an HTTP/2 request's host, from `:authority`, reaches the rules as a `Host` header, as on HTTP/1.1, so a rule on a missing Host (CRS 920280) no longer scores every HTTP/2 request.
- **release binaries**: the Linux glibc builds run on glibc 2.34 or later (RHEL 9, Amazon Linux 2023, Debian 12, Ubuntu 22.04); they are built on Ubuntu 22.04, and the release checks the newest glibc symbol each needs. The 1.0.0 release candidates' glibc builds needed glibc 2.38.
- **compiler**: malformed declarations that were read as no check are refused. A `parameters` that is not a list, a `required` that is not a boolean, and a `requestBody` that is not an object, has no `content` map or holds a media type entry that is not an object are `E1004`; a middleware or dispatcher `config` that is not an object is `E1011` or `E1019`; an AsyncAPI operation on a channel without an `address` is `E1004`, where it was routed at the channel's key or at `/`.
  > **Upgrade note (breaking):** correct each declaration the error names; a YAML `yes` is a string, so write `required: true`.
- **compiler**: the request schema limits (`E1051` depth, `E1052` properties) count under every keyword that holds a subschema, `not`, `if`, `then`, `else`, `prefixItems`, `patternProperties`, `dependentSchemas` and the `unevaluated` keywords included.
- **compiler**: `x-barbacane-waf` `mode` takes `blocking` or `detection-only` only; `enabled` is documented.
  > **Upgrade note (breaking):** `detection_only` and `detectiononly` fail with `E1080`; write `detection-only`.
- **compiler**: a plugin's `plugin.toml` is read strictly, with the new code `E1049`: a table or key the format does not have, a `host_functions` name that is not a capability, or a file that is not TOML fails compilation, where it was ignored.
  > **Upgrade note (breaking):** move or correct each key the error names (`body_access` belongs under `[capabilities]`).
- **artifacts**: the data plane reads the artifact format version before the rest of the manifest, so an artifact from a newer compiler is refused with the message to upgrade the data plane, whatever else its format changed.
- **YAML**: serde-saphyr 3.1.0, on granit-parser 3.1.1. Three constructs now read as libyaml reads them: `1000` and `1_000` are two mapping keys; a flow sequence entry `? :` is a pair whose key and value are empty (`[? :]` reads as `[{"": null}]`); and a local tag on a mapping key is ignored (`!seq x: 1`, `!null a: 1`). An integer between 2^64 and 2^128 refuses the document, as libyaml does, and so does `!!int 1_000`, as YAML 1.2 requires. Twenty-six kinds of construct read differently from libyaml, listed in `barbacane_compiler::yaml::differential`; the [migration guide](https://github.com/barbacane-dev/barbacane/blob/v1.0.0-rc.13/docs/guide/migrating-to-1.0.md#yaml-is-read-by-a-different-parser) lists those a spec can meet.
- **plugin SDK**: `barbacane-plugin-sdk`, `barbacane-plugin-macros` and `barbacane-sigv4` are licensed under the MIT License or the Apache License 2.0, at your option, and the AGPLv3 text carries an additional permission for plugins: a WebAssembly module that interacts with Barbacane only through its plugin interface may use any license, including a proprietary one. The gateway, the control plane and the official plugins stay under the AGPLv3 ([LICENSING.md](https://github.com/barbacane-dev/barbacane/blob/v1.0.0-rc.13/LICENSING.md#plugins)).

## [1.0.0-rc.12] - 2026-12-15

The penetration test's replay of its remaining scenarios against 1.0.0-rc.11 found seven issues, all low and all covered by [GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9). Three of the fixes change a default: the admin listener answers only for an address, `localhost` and the names `--admin-allowed-hosts` lists; `/__barbacane/health` and `/__barbacane/specs*` allow no other origin unless `--introspection-cors-origins` lists it; and a client's trace context is continued only from a trusted proxy or with `--trust-client-trace-context`. The [migration guide](docs/guide/migrating-to-1.0.md) says what to set. Artifacts compiled by rc.11 load as they are.

### Security

- **cli**: `barbacane init` creates only the files that do not exist and keeps the rest, never writes through a symlink, and refuses a `plugins` or `specs` entry that is a symlink; it wrote `barbacane.yaml`, `specs/api.yaml` and `.gitignore` over an existing project's, and through a symlink to wherever it pointed ([GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)).
- **compiler**: a remote plugin is downloaded over HTTPS only, redirects included, and read from the cache only when `barbacane.yaml` pins it: its `.wasm` with `sha256`, and its `plugin.toml`, which declares its capabilities and limits, with the new `plugin_toml_sha256`. A redirect could lead a download to plain HTTP, the `plugin.toml` was never checked, and an unpinned plugin was taken from the cache as found, so whoever could write `~/.barbacane/cache/plugins` chose it. Anything unpinned is downloaded on every compile, with a warning naming the digests to pin. `barbacane init --fetch-plugins` downloads over HTTPS only too ([GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)).
- **telemetry**: `/metrics` escapes a plugin's label values (`\\`, `\"`, `\n`), as the text format requires. A plugin with the `telemetry` capability wrote a value holding a quote and a newline as given, which ended its series and added lines: a forged series of the gateway's own families, or an exposition Prometheus could not parse and dropped whole ([GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)).
- **data plane**: `/__barbacane/health` and `/__barbacane/specs*` allow no other origin by default; the new `--introspection-cors-origins` (`BARBACANE_INTROSPECTION_CORS_ORIGINS`), on `serve` and `dev`, lists the origins that may read them from a browser, or `*`. They answered every origin with `Access-Control-Allow-Origin: *`, so a page on any site read an internal gateway's specs, or a developer's `barbacane dev` on loopback, through a visitor's browser. Swagger UI or Redoc served from another origin needs that origin listed ([GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)).
- **data plane**: the admin listener answers only for an IP address, `localhost` or a name under it, and the names the new `--admin-allowed-hosts` (`BARBACANE_ADMIN_ALLOWED_HOSTS`) lists; any other host gets `421`. It answered `/metrics` and `/provenance` for any `Host`, so a web page whose name an attacker rebinds to the listener's address read them through a browser on that host. `barbacane dev` answers its traffic port the same way, with `--allowed-hosts` for other names, so such a page reaches neither it nor the upstreams it calls. A scraper that reaches the admin listener by a name, such as `barbacane:8081` in Docker Compose, needs that name listed ([GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)).
- **data plane**: a request continues the trace its `traceparent` names only when its TCP peer is a trusted proxy (`--trusted-proxies`), or from any client with the new `--trust-client-trace-context`. Any other request starts a trace of its own, sampled at `--trace-sampling` and linked to the client's, and the client's `traceparent` and `tracestate` reach no plugin or upstream. A client chose the trace id its request was recorded under, merging its requests into another client's trace, and its sampled flag forced every request into traces or kept them out ([GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)).
- **data plane**: a reload ends, with a Close 1001, the WebSocket relays of an operation the new artifact removes or changes, its middlewares included; the relays of an unchanged operation keep running. A relay ran until either side closed it or it idled, so a route a deployment took out, or one it put authentication on, kept the relays opened before ([GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)).

## [1.0.0-rc.11] - 2026-12-14

The penetration test's run against 1.0.0-rc.10 found that its new cap on requests in flight could be held by request bodies a client never finished ([GHSA-58w5-gx6v-fx8q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-58w5-gx6v-fx8q), high, 1.0.0-rc.10 only), and that the fields an upstream's `Connection` header names still reached the client through `http-upstream` and `s3` ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)). This release fixes both, and an `oidc-auth` regression of rc.10 for providers reached at an internal URL. Artifacts compiled by rc.10 load as they are.

### Security

- **data plane**: a request takes its place under `--max-requests-in-flight` once its body has been read, and keeps it until its response is sent, so request bodies a client never finishes hold no place; in 1.0.0-rc.10 a client opening 1,024 HTTP/2 streams with unfinished bodies held every place, and every other request was answered 503 ([GHSA-58w5-gx6v-fx8q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-58w5-gx6v-fx8q)).
- **wasm runtime**: the host leaves out an upstream response's hop-by-hop fields, and the fields its `Connection` header names, before any dispatcher sees them, so they no longer reach the client through `http-upstream` or `s3`, which dropped `Connection` itself ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).

### Fixed

- **oidc-auth**: with `issuer_override` set, a discovery document naming `issuer_url` is used again, as OpenID Connect Discovery requires, besides one naming the override. 1.0.0-rc.10 accepted only the override, so a provider reached at an internal URL whose document names that URL (Docker setups, mock providers) refused every token; any other issuer is still refused.

## [1.0.0-rc.10] - 2026-12-14

Eleven security advisories are fixed, found by the third round of an in-house penetration test of a running gateway and by an independent code audit before 1.0.0: [GHSA-9qgp-xh7p-qhm3](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-9qgp-xh7p-qhm3) (high), [GHSA-7rg6-pxcw-rg3q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7rg6-pxcw-rg3q) (high), [GHSA-c6w5-r37p-c7qr](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c6w5-r37p-c7qr) (medium), [GHSA-8gvm-jw4v-ph5f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-8gvm-jw4v-ph5f) (medium), [GHSA-7fc4-4x8g-76q8](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7fc4-4x8g-76q8) (medium), [GHSA-5f7g-jf26-v583](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5f7g-jf26-v583) (medium), [GHSA-7g76-p75w-qw77](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7g76-p75w-qw77) (medium), [GHSA-5x95-rqrf-qx4r](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5x95-rqrf-qx4r) (medium), [GHSA-q53c-vjv4-pm54](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-q53c-vjv4-pm54) (medium), [GHSA-qgc6-f488-hm32](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qgc6-f488-hm32) (medium) and [GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j) (low). Artifacts must be recompiled (format 10), and a connected data plane that pins a key loads only signed deployments, so deploy again once the control plane is upgraded. Specs that compiled before can fail: an unknown `x-barbacane-*` extension (`E1015`), a secret reference in a field the client receives (`E1076`), and the checks listed below. Each breaking change has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) covers them.

### Security

- **data plane**: a raw `\` in a request path is escaped as `%5C` in the path plugins and the upstream receive, as other bytes a path segment may not hold unescaped are, and a path parameter holding one answers 400 unless `x-barbacane-allow-encoded-slashes` is set, so the upstream's URL parser can no longer turn it into a `/` that reaches another operation ([GHSA-9qgp-xh7p-qhm3](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-9qgp-xh7p-qhm3)).
  > **Upgrade note (breaking):** a path parameter holding a raw `\` answers 400 where it was forwarded; an API whose identifiers hold one sets `x-barbacane-allow-encoded-slashes` and receives it as `%5C`.
- **data plane**: a connection that sends nothing is closed after `--keepalive-timeout`, and so is an HTTP/2 connection with no request in flight, with `GOAWAY`; the admin listener does the same ([GHSA-7rg6-pxcw-rg3q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7rg6-pxcw-rg3q)).
  > **Upgrade note:** an idle HTTP/2 connection is closed after the keep-alive timeout, where it stayed open while the client answered pings.
- **data plane**: a JSON request body whose object names a member twice answers 400, escaped spellings and nested objects included ([GHSA-c6w5-r37p-c7qr](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c6w5-r37p-c7qr)).
  > **Upgrade note (breaking):** a client sending such a body sends each member once.
- **data plane**: a form body field named after a property followed by `[` (`role[]`, `role[0]`, `role[x]`, encoded or not) answers 400, in urlencoded and multipart bodies, as it does in a query ([GHSA-c6w5-r37p-c7qr](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c6w5-r37p-c7qr)).
  > **Upgrade note (breaking):** a client that sends arrays as `name[]` declares the property under that name, or repeats `name`.
- **data plane**: a `multipart/form-data` part whose header block ends with a bare LF, or that holds two `Content-Disposition` headers, answers 400 ([GHSA-c6w5-r37p-c7qr](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c6w5-r37p-c7qr)).
- **cel**: `request.body` holds a body that is not valid UTF-8, its invalid bytes replaced, where it was empty, and `request.body_json` reads JSON after a byte order mark ([GHSA-8gvm-jw4v-ph5f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-8gvm-jw4v-ph5f)).
- **request-transformer**: with body `remove` or `rename` rules, a non-empty body that is not JSON, by its content type or because it does not parse (a byte order mark is skipped), answers 400 where it was forwarded unchanged; a configuration that only adds still passes such a body through ([GHSA-7fc4-4x8g-76q8](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7fc4-4x8g-76q8)).
  > **Upgrade note (breaking):** a route that sends non-JSON bodies through `request-transformer` with `remove` or `rename` rules splits them onto another operation.
- **data plane**: `--max-requests-in-flight` (`BARBACANE_MAX_REQUESTS_IN_FLIGHT`, default 1024) caps the requests handled at once across connections and HTTP/2 streams; one past it is answered 503 `urn:barbacane:error:overloaded` with `Retry-After: 1`, counted in `barbacane_requests_shed_total`, and every admitted request keeps a thread for its dispatch ([GHSA-5f7g-jf26-v583](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5f7g-jf26-v583)).
  > **Upgrade note (breaking):** a gateway that handles more than 1,024 requests at once raises `--max-requests-in-flight`.
- **kafka**: a publish, connecting to the broker and reading the topic's metadata included, answers 502 (`kafka-publish-failed`) after 15 seconds where a silent broker held it without bound ([GHSA-7g76-p75w-qw77](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7g76-p75w-qw77)).
- **compiler**: an `env://` or `file://` reference in a plugin config field whose value reaches the client fails compilation with `E1076`; plugin schemas mark such fields with `x-barbacane-client-visible`, which the vacuum ruleset reads too ([GHSA-5x95-rqrf-qx4r](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5x95-rqrf-qx4r)).
  > **Upgrade note (breaking):** a `mock` body, a response header, a `redirect` target or a deny message written as a reference holds the value itself; the [secrets guide](docs/guide/secrets.md#fields-the-client-receives) lists the fields.
- **compiler**: an artifact member that is not a regular file is refused, and each member is read against the expansion limit, so a sparse member cannot expand past it ([GHSA-q53c-vjv4-pm54](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-q53c-vjv4-pm54)).
- **control plane, data plane**: each deploy of a project takes the next number, and with `BARBACANE_SIGNING_KEY` the control plane signs the project, the number, the artifact id and its checksum; a data plane that pins a key refuses a deployment without that signature, for another project, or numbered at or below the one it runs, before downloading it ([GHSA-q53c-vjv4-pm54](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-q53c-vjv4-pm54)).
  > **Upgrade note (breaking):** upgrade the control plane, then deploy again so the deployment is signed; a data plane that pins a key refuses a deployment made before. A rollback is a new deploy of the older artifact.
- **compiler**: specs compiled together that set different `x-barbacane-waf` blocks fail compilation with `E1080`, where the first spec's applied to all ([GHSA-qgc6-f488-hm32](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qgc6-f488-hm32)).
  > **Upgrade note (breaking):** set the block in one spec, or the same block in each.
- **compiler**: `artifact_hash` covers every field of the manifest but itself and the signature, `compiled_at`, `signing_public_key`, spec types and versions and the WAF paths included; this is artifact format 10, the oldest the data plane reads ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note (breaking):** recompile every artifact: the data plane refuses those of 1.0.0-rc.4 to rc.9 (format 9).
- **compiler**: an unknown `x-barbacane-*` extension fails compilation with `E1015`, which names each one, where it was a warning and a misspelled `x-barbacane-middlewares` left its operations without their middlewares ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note (breaking):** remove or correct each extension the error names.
- **compiler**: a WAF rule set must be in the rule set folder, symbolic links followed: `--waf-ruleset-root` or `BARBACANE_WAF_RULESET_ROOT`, else the folder of `barbacane.yaml` ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note (breaking):** name the folder of a rule set outside the project with `--waf-ruleset-root`; the control plane compiles rule sets only from the folder `BARBACANE_WAF_RULESET_ROOT` names.
- **compiler**: a cache before `ip-restriction` or `bot-detection` fails compilation with `E1034`, as before an authorization middleware; `request-transformer` writing an `x-auth-*` header fails with `E1056`; an operation under `/__barbacane/` fails with `E1010`; and a `kafka` dispatcher without `tls: true` or a `nats://` URL fails with `E1031` unless `--allow-plaintext` is given ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note (breaking):** move the cache after those middlewares, rename the operation, and give Kafka and NATS TLS or compile with `--allow-plaintext`.
- **data plane**: a deployment's artifact is downloaded with the data plane's key only from the control plane's origin ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **control plane**: the control plane serves at most 4,096 connections, and a connection's first byte and each request's headers must arrive within 30 seconds; a project keeps at most 256 offline data-plane records ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **control plane**: `--max-sessions` (`BARBACANE_CONTROL_MAX_SESSIONS`, default 1024) and `--max-sessions-per-project` (`BARBACANE_CONTROL_MAX_SESSIONS_PER_PROJECT`, default 64, was 256) set the data-plane sessions it holds ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note (breaking):** a project running more than 64 data planes raises `--max-sessions-per-project`.
- **control plane**: the log of each request that changes something names the credential it was made with (`actor`: `admin`, `admin-previous-token` or `none`) ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **wasm runtime**: an outbound call's name resolution counts against its timeout (`http-upstream`, `ldap-auth`, `opa-authz`, `lambda`, `s3`, WebSocket upstreams), and the egress guard counts `fec0::/10` and IPv4-translated addresses as internal ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **data plane**: behind a trusted proxy, an `X-Forwarded-Host` that is not `host[:port]` gives way to the request's host, and with `--client-ip-header forwarded` the proxy's `X-Forwarded-Proto` and `X-Forwarded-Host` are not read ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **data plane**: a dispatcher's response reaches the client without the fields its `Connection` header names, nor `Proxy-Connection`, `TE` or `Upgrade` ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **data plane**: over TLS a connection speaks the protocol ALPN negotiated; one that negotiated `http/1.1` or nothing and sends the HTTP/2 preface, or one that negotiated `h2` and sends HTTP/1.1, is closed ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **data plane (WAF)**: a response compressed with `deflate` is inflated for the outbound rules, and one in an encoding the gateway cannot read is counted as skipped ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **oidc-auth**: a discovery document is used only when its `issuer` is the configured `issuer_url`, or `issuer_override` when set ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note (breaking):** a provider reached at an internal URL whose document names its external one sets `issuer_override`.
- **correlation-id**: an incoming id is kept only when it is at most 128 bytes of visible ASCII, and is otherwise treated as missing. **bot-detection**: a blank `User-Agent` counts as missing ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **http-log**: `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie` and `X-API-Key` are always redacted, and `redact_headers` (default empty) adds headers, where it replaced the list ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
- **rate-limit**: each partition is counted in two windows, the previous one weighted by how much of it the last `window` seconds cover, so its memory and the cost of a check no longer grow with `quota` ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note:** a burst at the start of a window holds the quota a little longer than an exact count would.
- **cli**: `barbacane dev` listens on `127.0.0.1:8080` by default; `barbacane init --fetch-plugins` checks each plugin against the release's checksums, within a size and time limit; a connected data plane syncs a downloaded artifact to disk before it becomes current ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).
  > **Upgrade note (breaking):** pass `--listen 0.0.0.0:8080` to serve other hosts from `barbacane dev`, such as from a container.
- **docs**: the configuration reference no longer promises an egress allowlist, the WAF guide checks the Core Rule Set download against its digest, and the example Compose file publishes its ports on loopback ([GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)).

## [1.0.0-rc.9] - 2026-12-13

Five security advisories are fixed, all found by the second round of an in-house penetration test of a running gateway before 1.0.0: [GHSA-4fqm-wx6g-mh6v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-4fqm-wx6g-mh6v) (medium), [GHSA-cvwm-578m-cm5x](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cvwm-578m-cm5x) (medium), [GHSA-88jc-f29m-97wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-88jc-f29m-97wp) (medium), [GHSA-mx34-f547-2vv9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mx34-f547-2vv9) (medium) and [GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g) (low). With the WAF blocking, the Core Rule Set's content type, charset and extension policies now apply, and a body the WAF cannot parse or holding more than 1,000 arguments answers 400; an `env://` reference may not name a `BARBACANE_*` variable. Each breaking change has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) covers them. The WAF engine fixes ship in barbacane-waf 0.1.2 and barbacane-libinjection 0.1.4.

### Security

- **data plane**: behind `--trusted-proxies`, a forwarding header line holding a byte outside visible ASCII no longer hides the hops to its right ([GHSA-88jc-f29m-97wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-88jc-f29m-97wp)). The whole line was read as empty and the request attributed to the proxy, so a client sending `X-Forwarded-For: \xff` to a proxy that appends the client to the same line escaped an `ip-restriction` denial and its own `rate-limit` bucket, and passed an allow rule covering the proxy. Each hop is read on its own; an unreadable one still ends the walk at the trusted hop to its right.
- **rate-limit**: an entry whose table holds 100,000 partitions makes room for a new one by dropping the partitions used least recently, instead of refusing it ([GHSA-mx34-f547-2vv9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mx34-f547-2vv9)). While the table was full of partitions still counting, every request with a new partition value was answered 429 until one expired: one client sending 104,000 values of a `header:` partition key in 43 seconds locked every new client out, and with `client_ip` a client holding an IPv6 /64 could do the same.
- **control plane**: one project holds at most 256 of the 1,024 data-plane sessions the control plane serves at once ([GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g)). The cap was for all projects together, so one project's data-plane key, the credential every edge host holds, opened all 1,024 and no data plane of any other project could register or receive a deployment.
- **data plane**: an `env://` reference may not name the data plane's own settings (`BARBACANE_*`); a configuration that does is refused at load ([GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g)). A spec that added a response header `env://BARBACANE_CONTROL_API_KEY` returned the data plane's control-plane key to clients.
  > **Upgrade note (breaking):** a configuration reading a `BARBACANE_*` variable through `env://` names another variable holding the value.
- **http-log**: a header or query parameter whose name contains `key`, `token`, `secret`, `password` or `signature` is logged as `[REDACTED]`, and `redact_query_params` names more query parameters to redact ([GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g)). The plugin redacted a fixed list of header names and logged the query string as received, so an `apikey-auth` key in a custom header or in the query reached the log sink in clear.
- **nats**: with the egress guard on, a `tls://`, `ws://` or `wss://` server is connected at the addresses the guard checked, and a TLS one is verified against the name in the URL ([GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g)). Only `nats://` servers were pinned: for the others the NATS client resolved the name again when it connected, so a name whose DNS answered a public address and then an internal one reached the internal address.
  > **Upgrade note:** with the egress guard on, a `tls://` or `wss://` NATS connection sends no server name (SNI); a server behind a proxy that routes on SNI is reached only with internal egress allowed (`BARBACANE_ALLOW_INTERNAL_EGRESS`), which turns the guard off for every plugin.
- **data plane (WAF)**: the WAF engine (barbacane-waf 0.1.2) runs a chained rule's actions when that rule matches, so CRS 920420 (content type not allowed), 920480 (charset not allowed) and 920440 (restricted extension) fire; it reads a multipart body as applications do, with a delimiter only at the start of a line and a part's headers ending at the first blank line; and a part with two `Content-Disposition` lines, or an XML body with a document type declaration, is a body it cannot parse, which a blocking stage refuses with 400 ([GHSA-4fqm-wx6g-mh6v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-4fqm-wx6g-mh6v)). An `application/cloudevents+json` body (read as JSON by Flask and Spring), an IBM037 form body (decoded by Tomcat), a field after a value holding the boundary string, a field named twice, and an entity declared in a DTD all carried payloads past the rules.
  > **Upgrade note (breaking):** with the WAF blocking, CRS's content type, charset and extension policies apply as configured, and a multipart body with a part named twice, or an XML body with a DTD, is answered 400.
- **data plane (WAF)**: a request yielding more than 1,000 arguments (query arguments, form fields, JSON leaves, XML values) is refused with 400 by a blocking WAF, as ModSecurity's `SecArgumentsLimit` default bounds it ([GHSA-cvwm-578m-cm5x](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cvwm-578m-cm5x)).
  > **Upgrade note (breaking):** with the WAF blocking, a request holding more than 1,000 arguments is answered 400.
- **data plane (WAF)**: barbacane-libinjection 0.1.4 tracks libinjection 4.0.3: the MySQL charset introducers (`_utf8mb4`, `_utf16`, `_utf32`, `_gb18030` and others) are SQL keywords, so `' OR NOT _utf8mb4''#` is SQL injection to CRS 942100, and a `javascript:` URL with a TAB or CR inside is cross-site scripting ([GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g)).
- **data plane (WAF)**: WAF inspection runs off the async worker that serves the request, so other connections are served meanwhile ([GHSA-cvwm-578m-cm5x](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cvwm-578m-cm5x)). Inspection ran on the worker, and its cost grows with the request: eight urlencoded bodies of 100,000 arguments each held a small request for 14.6 seconds on every route of the gateway.
- **data plane (WAF)**: in blocking mode, a request body its media type's parser cannot read is refused with 400, reported under rule id 200002 ([GHSA-4fqm-wx6g-mh6v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-4fqm-wx6g-mh6v)). The rules had not inspected it and the request went on: a JSON body with a byte order mark, `NaN` or nesting past 128 levels reached Express or Flask, which read it, carrying payloads the rule set blocks, on operations that declare no schema for the media type.
  > **Upgrade note (breaking):** with the WAF blocking, a client sending a malformed body is answered 400 by the gateway instead of by the upstream.
- **data plane (WAF)**: with the WAF on, the client's `Accept-Encoding` is not passed to the upstream, which is asked for gzip, so response-phase rules read every response uncompressed ([GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g)). A client asking for deflate, br or zstd got a response the rules read as compressed bytes: a page leaking a MySQL error that CRS 951220 blocks plain or gzipped reached the client deflated.
  > **Upgrade note:** responses on gateways with the WAF on reach clients uncompressed.

## [1.0.0-rc.8] - 2026-12-11

Five security advisories are fixed, all found by an in-house penetration test of a running gateway before 1.0.0: [GHSA-67wr-365p-2h2h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-67wr-365p-2h2h) (high), [GHSA-6pwm-h92w-f6wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-6pwm-h92w-f6wp) (medium), [GHSA-wm5c-mwfg-xqc5](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-wm5c-mwfg-xqc5) (medium), [GHSA-j49x-62w6-4fxc](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-j49x-62w6-4fxc) (medium) and [GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37) (low). Three fixes are breaking: an encoded slash in a path parameter, a bracketed spelling of a declared query parameter or cookie, and a missing or malformed `Host` now answer 400. Each has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) covers them.

### Security

- **data plane, compiler**: a path parameter that holds an encoded `/` or `\` (`%2F`, `%5C`, in either case) answers 400 unless its operation, or the document root, sets `x-barbacane-allow-encoded-slashes: true` ([GHSA-67wr-365p-2h2h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-67wr-365p-2h2h)). The router keeps such a slash inside one segment, and `http-upstream` kept it encoded upstream (GHSA-gq38-frcm-29jm), but nginx, WSGI servers and other upstreams that decode `%2F` before routing read `/orders/export%2Fq4.csv`, routed to `/orders/{id}`, as `/orders/export/q4.csv`, another operation's path, past that operation's middlewares. A value of the extension other than `true` or `false` fails `compile` and `validate` with `E1021`.
  > **Upgrade note (breaking):** an API whose identifiers carry encoded slashes (npm scoped packages, `group%2Fproject`) sets `x-barbacane-allow-encoded-slashes: true` on those operations, for an upstream that reads `%2F` as data.
- **data plane**: a query key or cookie name that is a declared parameter's name followed by `[` answers 400, unless the parameter has `style: deepObject` ([GHSA-6pwm-h92w-f6wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-6pwm-h92w-f6wp)). `role=user&role[]=admin` passed the checks on a declared `role`, while qs (Express), PHP and Rack read `admin` into `role`; `role[0]` and `role[x]` did the same, and cookies in PHP.
  > **Upgrade note (breaking):** a client that sends `ids[]=1` for a parameter declared `ids` is answered 400: declare the parameter as `ids[]`, or send `ids=1&ids=2`.
- **data plane**: a request framed by both `Content-Length` and `Transfer-Encoding` closes its connection after the response, as RFC 9112 §6.1 requires ([GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37)): hyper 1.13.1 (from 1.9.0) reads it by `Transfer-Encoding` and no longer keeps the connection open, where a proxy in front that went by `Content-Length` would have the gateway read the rest as a request of its own. async-compression 0.4.54 for GHSA-5972-73qv-jqvh, which the gateway does not reach: only its gzip decoder is built.
- **data plane**: a request with no `Host` on HTTP/1.1, more than one, or one that is not `host[:port]`, and an HTTP/2 request whose `host` names another host than `:authority`, answers 400; an absolute-form target's authority is the host (RFC 9112 §3.2, §3.2.2; RFC 9113 §8.3.1) ([GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37)). The `Host` reached the upstream as `X-Forwarded-Host` as sent, so `gateway@evil.example`, `evil.example/x` or `..` turned an upstream's own links into links to another host.
  > **Upgrade note (breaking):** a client that sends no `Host` on HTTP/1.1, or a malformed one, is answered 400.
- **oauth2-auth**: an introspection answer that says `active` for a token past its `exp`, or before its `nbf`, is refused (60 seconds of clock difference allowed) ([GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37)). The plugin read both times and checked neither, so an authorization server that answered from a stale cache, or wrongly, kept an expired token working.
- **cache**: the cache key includes the scheme and host the upstream is told (`X-Forwarded-Proto`, `X-Forwarded-Host`) ([GHSA-wm5c-mwfg-xqc5](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-wm5c-mwfg-xqc5)). A request with `Host: evil.example` stored the upstream's response to it, and every client of that URL was then served it: an upstream that builds links or redirects from `X-Forwarded-Host` had its cached pages point at another host.
- **data plane**: a request whose `Upgrade` names `websocket` must be a valid handshake (RFC 6455 §4.2.1): a `GET` over HTTP/1.1 with `Connection: Upgrade`, a 16-byte `Sec-WebSocket-Key` and version 13, or it answers 400 before the upstream is contacted ([GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37)). A handshake with another version, a malformed key or over HTTP/1.0 was relayed and switched when the upstream switched, and one without a key or `Connection: Upgrade` answered 500. The ws-upstream guide says how to check `Origin` against cross-site WebSocket hijacking.
- **cache**: a request with a body is neither answered from the cache nor stored ([GHSA-j49x-62w6-4fxc](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-j49x-62w6-4fxc)). The body is not part of the key, so a `GET` with a body stored the upstream's response to it, and every client of that URL was then served it: an upstream that reads a `GET` body (Express `json()`, search APIs) had a response built from one client's body served to everyone.
- **http-upstream**: a header no HTTP message can carry (a line break, NUL or other control character a middleware such as `request-transformer` copied from a decoded `$path` or `$query` value) is answered `400` and never sent; and a request the host's HTTP client cannot build no longer counts as a failure against a pool endpoint's circuit breaker, nor is it retried on the next endpoint ([GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37)). Such a request was answered `502`, and on an `endpoints` pool every one counted against the endpoint, so a client could open the breakers of healthy endpoints.

## [1.0.0-rc.7] - 2026-12-09

Three security advisories are fixed: [GHSA-6f8p-g4x9-gcg6](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-6f8p-g4x9-gcg6) (high), [GHSA-pg33-vp2j-ph3q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-pg33-vp2j-ph3q) (medium) and [GHSA-c66g-67w6-rjh3](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c66g-67w6-rjh3) (low). The release also settles what 1.0 promises to keep ([#541](https://github.com/barbacane-dev/barbacane/issues/541)): artifact format 9 and later, SDK enums that can gain variants, the list of problem types, and dispatcher entries and TLS options checked at start. `jwt-auth` and `oidc-auth` verify ML-DSA (post-quantum) signatures, and a FIPS build verifies JWTs, signs artifacts and hashes in the FIPS module. Several changes are breaking; each has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) covers them.

### Added

- **release**: every release publishes `THIRD-PARTY-LICENSES.txt`, the license texts and copyright notices of the third-party crates in the binaries and the plugins, and each image holds the file for its own contents in `/usr/share/doc/barbacane/`, next to Barbacane's `LICENSE`. CI writes it on every pull request, and fails when a crate's license cannot be determined or `about.toml` does not accept it.
- **docs**: `LICENSING.md` says where Barbacane uses AWS-LC and under which licenses, in the released builds and in a FIPS build.
- **ci**: a FIPS Build job builds the data plane with `--features fips` and runs the unit tests of `barbacane`, `barbacane-compiler` and `barbacane-wasm` against the FIPS module; they check FIPS mode is on and every `--tls-policy` gives a FIPS-approved server configuration.

- **jwt-auth, oidc-auth**: JWTs signed with ML-DSA-44, ML-DSA-65 or ML-DSA-87 (RFC 9964), post-quantum signatures, verify. The key is a JWK of type `AKP`, its public key in `pub` and its parameter set in `alg`, which RFC 9964 requires: a token verifies only under a key whose `alg` is the token's, and an `AKP` key without `alg` verifies none. The host verifies the signature with aws-lc-rs, in the FIPS module in a FIPS build. The [JOSE post-quantum test vectors](https://github.com/barbacane-dev/jose-pq-vectors) (`tests/fixtures/jose-pq-vectors`) are the tests: the host checks every `verify` test, 70 with six tokens from Authentik, and the gateway runs the 49 signed for a `jwt-auth` key through the plugin. An ML-DSA-87 token is about 6.4 KB, within the default `--max-header-size` of 8 KB.

- **docs**: the [problem types reference](docs/reference/problem-types.md) lists every `urn:barbacane:error:*` type the gateway and the official plugins answer with, with its status and meaning. A test holds the list to the code, and refuses a type in that namespace built from a value (#541).

- **release**: a Move Latest workflow, started by hand from `main`, points the `latest` image tags on GHCR and Docker Hub at a published stable release, by digest, such as a 0.12 release before 1.0.0, which moves only `0.12` and `0`.

### Changed

- **plugin SDK**: `Action`, `log::Level`, `ldap::Scope` and `jwt::Audience` are `#[non_exhaustive]`, as the SDK's other types and enums are, so a minor release may add a variant. The middleware macro answers an action it does not know with `500` (#541).
  > **Upgrade note (breaking):** give a `match` on one of them a `_` arm, as a plugin test that matches the `Action` `on_request` returns does.
- **cel**: `on_match.deny` answers with the type `urn:barbacane:policy:<code>`. It was `urn:barbacane:error:<code>`, so a configured `code` could take the name of one of the gateway's types (#541).
  > **Upgrade note (breaking):** a client or dashboard that matches the denial's `type` matches `urn:barbacane:policy:<code>`.
- **ldap-auth**: when the user's entry has no `user_attr` attribute, `x-auth-consumer` is the entry's DN. It was the username as typed, so `Alice` and `alice` were two consumers, and a rule on the consumer (`acl`, `rate-limit`, `cel`) could be passed by changing case (#541).
  > **Upgrade note (breaking):** name such consumers by their DN, or set `user_attr` to an attribute every entry has (`sAMAccountName` on Active Directory).
- **apikey-auth, basic-auth, jwt-auth, oauth2-auth, oidc-auth**: a refused request is answered with `Content-Type: application/problem+json`, as the gateway and the other plugins answer; it was `application/json`. The body is unchanged (#541).
- **compiler, data plane**: a 1.x data plane loads artifact format 9 and later. Format 8, which 1.0.0-rc.1 and rc.2 wrote, is refused with a message to recompile, and its hash rule is gone; its artifacts bundle plugins built for plugin ABI 1, which the gateway already refused. The artifact corpus gains format-9 artifacts signed with Ed25519 and with ML-DSA-87, which CI loads with their signatures verified (#541).
- **compiler, data plane**: JWT signature verification (`jwt-auth`, `oidc-auth`), Ed25519 artifact signing and verification, and the random bytes `random_get` gives plugins run on aws-lc-rs, as TLS and ML-DSA-87 already did, so a FIPS build runs them in the FIPS module; they ran on `ring`, outside it. Keys, signatures and artifacts are unchanged: an Ed25519 key `barbacane key generate` wrote loads and signs as before. `deny.toml` bans `ring` except as a dependency of `async-nats`, `rcgen`, `rustls`, `rustls-webpki` and `tokio-websockets`. The [FIPS guide](docs/guide/fips.md) lists what a FIPS build covers and what stays outside the module (UUIDs, plugin code).
- **compiler, data plane**: SHA-256 runs on aws-lc-rs, so a FIPS build computes artifact hashes and checksums, plugin download pins and the `hash` capability in the FIPS module; it ran on the `sha2` crate. The hashes are the same: artifacts compiled before verify unchanged.

### Security

- **wasm runtime**: Wasmtime 48.0.11, for RUSTSEC-2026-0633 to RUSTSEC-2026-0643 and RUSTSEC-2026-0646 to RUSTSEC-2026-0648, as in 0.12.6. Three reach the gateway through a plugin crafted for them: two Cranelift miscompilations of very large functions (more than 2^24 spill slots, or jumps near 2 GiB of machine code), which can give the plugin the gateway process's memory, and loop-invariant code motion, which let a plugin compute more than its fuel limit counts; the per-call time limit (100 ms by default) still stopped it. The others do not: six are in the component model, which the gateway does not load; two need host call hooks, which it does not build; one needs a host function that re-enters WebAssembly on another stack, and none does; one is in the host API for GC references, which it does not call; and the missing Spectre guards on `memory.copy` and `memory.fill` concern explicit bounds checks, where the gateway uses Wasmtime's default of guard pages on 64-bit hosts.
- **dependencies**: serde_json 1.0.157, for RUSTSEC-2026-0649 and RUSTSEC-2026-0650. A JSON document that nests documents behind the key `$serde_json::private::RawValue` escapes the nesting limit and can overflow the parser's stack, aborting the process. The key is special only with serde_json's `raw_value` feature: the data plane is built without it, so no request reaches it; the control plane builds it (for axum and sqlx), and accepts JSON only from clients it has authenticated, with the admin token or a data plane's API key. RUSTSEC-2026-0649 concerns deserializing a `RawValue` from a `Map`, which Barbacane does not do.
- **data plane**: a request path is routed in one canonical form, and plugins and the upstream receive that form (GHSA-6f8p-g4x9-gcg6). A path spelled with escapes (`/orders/%65xport`) or `;` parameters (`/orders/export;x=1`) reached a parameter sibling of a static route (`/orders/{id}`) and ran its middlewares, while the upstream served the static path; doubled or trailing `/` and escapes reached an operation whose `cel` or `opa-authz` path rule saw another string. Empty segments and a trailing `/` are dropped and escaped letters, digits and `-._~!$&'()*+,=:@` decoded before routing; a `;` in a segment answers 400 unless a matrix-style parameter holds it.
  > **Upgrade note (breaking):** `http-upstream` without `path` and `lambda` send the canonical path (`/users` for `/users/`), and `redirect`, `cel`, `opa-authz` and `cache` see it.
- **cache, compiler**: `cache` keys each entry to the consumer an authentication middleware admitted (`x-auth-consumer`), and a chain that runs a caching middleware before an authentication middleware fails compilation with `E1034` (GHSA-pg33-vp2j-ph3q). Only a request carrying `Authorization` counted as authenticated, so behind `apikey-auth` one consumer's cached response was served to another, and a `cache` before the authentication middleware answered hits without authenticating.
  > **Upgrade note (breaking):** move a root-level `cache` into the operation's chain, after authentication.
- **http-upstream, lambda, request-transformer**: the upstream URL and the request's path are joined by exactly one `/`, a `request-transformer` path rewrite keeps its leading `/`, and an `http-upstream` `path` template must start with `/` (`E1023`) (GHSA-pg33-vp2j-ph3q). A path without a leading `/`, from a rewrite such as `^/api/(.*)` to `$1` or from a template, was appended to the URL as it was, so `https://api.internal` and `/api/@evil.com/x` sent the request, and its forwarded headers, to `evil.com`.
- **plugin runtime**: plugin HTTP calls ignore `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` (GHSA-pg33-vp2j-ph3q). Through a proxy, the connect-time address guard vetted only the proxy's address, so a target whose DNS changed after the first check could reach an internal address.
- **data plane**: a relayed WebSocket message, or frame, is limited to `--max-body-size` in both directions, and one over it ends the relay (GHSA-pg33-vp2j-ph3q). Both sides used tungstenite's defaults, 64 MiB per message and 16 MiB per frame, so a client or an upstream could make the gateway hold that much per direction per connection.
- **plugin runtime**: a plugin call runs at most 120 seconds in all, network waits included; past that, a host function that would wait on the network (HTTP, LDAP, Kafka, NATS) fails at once (GHSA-pg33-vp2j-ph3q). Each wait gave the call its execution budget back and only fuel bounded the number of calls, so a plugin that kept calling a slow upstream could hold a blocking thread for hours, and a few hundred such requests could stall every plugin in the gateway.
- **control plane**: `/docs` loads one pinned version of Scalar (1.85.0), which the browser runs only if it matches the page's integrity hash, and sends the CDN no referrer (GHSA-pg33-vp2j-ph3q). It loaded the latest version from jsdelivr without integrity checking, on the page where operators enter the admin token, so whatever the CDN served ran with access to it. The `scalar_api_reference` crate is no longer a dependency.
- **kafka**: `tls: true` connects to the brokers over TLS 1.2 or 1.3, the brokers the cluster advertises included, verifying their certificates against the Mozilla root certificates (GHSA-pg33-vp2j-ph3q). Kafka connections were always plaintext, so messages and their forwarded headers crossed the network in cleartext, while the documentation listed TLS for all egress. NATS takes a `tls://` URL, as before; the cryptography guide now lists both, and says which connections are plaintext. SASL and NATS credentials are not supported yet.
- **jwt-auth, oidc-auth**: a token without an `exp` claim, or whose header lists `crit` extensions, is refused with `401` (GHSA-c66g-67w6-rjh3). A token without `exp` was accepted for ever, and `crit` was ignored although RFC 7515 requires refusing extensions the verifier does not support.
  > **Upgrade note (breaking):** tokens must expire.
- **ldap-auth**: `group_name_from_dn` defaults to `false`, so a group is its full DN (GHSA-c66g-67w6-rjh3). Reducing a group DN to its first RDN by default let `cn=api-users` in any OU satisfy `required_groups` and `acl`, so anyone able to create a group anywhere in the directory could grant API access.
  > **Upgrade note (breaking):** name groups by DN, or set `group_name_from_dn: true`.
- **authentication middlewares**: an authentication middleware that admits a request removes the `x-auth-*` headers and the context identity an earlier one set (GHSA-c66g-67w6-rjh3). In a chain such as a global `apikey-auth` and an operation's `jwt-auth`, `acl` and `cel` saw one plugin's consumer with the other's groups.
- **apikey-auth, oidc-auth, http-log**: credentials stay at the gateway (GHSA-c66g-67w6-rjh3). `apikey-auth` removes the key's header or query parameter before forwarding (`forward_key: true` keeps it), `oidc-auth` with `allow_query_token` removes `access_token` from the forwarded query, and `http-log` with `include_headers` logs `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie` and `X-API-Key` as `[REDACTED]` (`redact_headers` sets the list).
  > **Upgrade note (breaking):** an upstream that checks the API key needs `forward_key: true`.
- **opa-authz, cel**: a failed policy call or an expression that cannot be evaluated is answered with a fixed `detail`, and the cause goes to the gateway log (GHSA-c66g-67w6-rjh3). The OPA status, OPA's parse error or the CEL evaluation error reached the client.
- **cors**: an origin pattern without a scheme, `*.example.com`, matches `https://` origins only, and `https://*.example.com` and `http://*.example.com` are accepted (GHSA-c66g-67w6-rjh3). A bare pattern admitted `http://` subdomains too, so with `allow_credentials`, script on a plaintext subdomain rewritten on the path could read credentialed responses.
  > **Upgrade note (breaking):** list `http://*.example.com` to keep admitting plaintext subdomains.

### Fixed

- **compiler**: `x-barbacane-dispatch` is checked as a middleware entry is: an object setting only `name` and `config`, or compilation fails with `E1019`. A misspelled key (`confg`) compiled and ran the dispatcher with its defaults, and another shape was reported as a missing dispatcher (`E1020`) (#541).
  > **Upgrade note (breaking):** fix the entry `E1019` names.
- **compiler**: a plugin whose `plugin.toml` sets a `type` other than `middleware` or `dispatcher` fails compilation with `E1048`; it compiled, skipping the checks of its exports, version pin and role (`E1045`, `E1046`, `E1047`) (#541).
- **data plane**: `--tls-min-version`, `--tls-policy`, `--tls-client-ca` and `--tls-reload-interval` need `--tls-cert`, and are a usage error (exit code 2) without it. They were ignored and the listener served plaintext; `--tls-client-ca` alone exited with code 1 (#541).
  > **Upgrade note (breaking):** remove the TLS options from a gateway that serves plaintext.
- **data plane**: an invalid `BARBACANE_MAX_UPSTREAM_RESPONSE_BYTES` stops the gateway at start and fails `barbacane check`, as the other numeric variables do; it fell back to 16 MiB. An empty value is the default (#541).
- **cli**: `barbacane validate --format` takes `text` or `json`; another value is a usage error, where it printed text. The stability policy names `validate --format json` beside `control --output json` (#541).
- **docs**: the CLI reference lists the control plane's codes, `E1041` and `W1001` to `W1004`, and `GET /specs/{id}/compliance`; the test that holds the reference to the codes produced reads the control plane too (#541).
- **ci**: Coverage (full) may run for 120 minutes, and a run that times out opens or updates the `Coverage (full) failed` issue as a failed run does. Slower runners took up to 90 minutes, the old limit, and a timed-out run reported nothing.
- **ci**: a scheduled or `main` run of Deploy Documentation, Scheduled Supply-chain Audit, Fuzz, YAML Fuzz, Spec Corpus, Runtime base or Soak that times out opens or updates the workflow's `ci` issue, as a failed run does; it reported nothing. A run cancelled by hand or by a newer run in its concurrency group reports nothing, in Coverage (full) too.
- **docs**: the [migration guide](docs/guide/migrating-to-1.0.md#yaml-is-read-by-a-different-parser) lists a line of a flow collection that starts with a tab (`tags: [` then a tab-indented `a,`), which 0.12 read and 1.0 refuses, as YAML 1.2 requires; indent it with spaces. It counts the twenty-eight classes of difference from libyaml; it said twenty-five.
- **docs**: the pages search engines still list for removed features (`guide/ai-gateway.html`, `guide/middlewares/ai-gateway.html`, `guide/mcp.html`, `guide/web-ui.html`) redirect to the migration guide's Removed features, and `guide/middlewares.html` to `guide/middlewares/`; they answered `404`. The docs sitemap leaves out those redirect pages and `toc.html`, the sidebar frame, which is `noindex`.

## [1.0.0-rc.6] - 2026-12-04

Post-quantum cryptography: a TLS policy that can require post-quantum key exchange, TLS 1.3 by default, TLS handshake metrics, and ML-DSA-87 artifact signatures. One change is breaking; it has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) covers it.

### Added

- **data plane**: `--tls-policy` sets the key exchange and cipher suites a TLS listener accepts. `prefer-post-quantum`, the default, offers hybrid post-quantum key exchange (X25519MLKEM768) first and X25519, P-256 and P-384 to clients without it, as before; `post-quantum` accepts only ML-KEM groups (X25519MLKEM768, SecP256r1MLKEM768, ML-KEM-1024, ML-KEM-768); `cnsa2` accepts only ML-KEM-1024 and AES-256-GCM, as CNSA 2.0 requires. Both strict policies need TLS 1.3, and refuse a client that offers no group they accept during the handshake.
- **data plane**: `barbacane_tls_handshakes_total{version, key_exchange}` counts completed TLS handshakes by protocol version and key exchange group, and `barbacane_tls_handshake_failures_total{reason}` those that did not complete (`incompatible`, `timeout`, `error`), so an operator sees which clients still negotiate classical key exchange before requiring post-quantum.
- **compiler, data plane**: artifacts can be signed with ML-DSA-87 (FIPS 204), a signature a quantum computer cannot forge. `barbacane key generate --algorithm ml-dsa-87` writes the key; the compiler and the control plane sign with whichever key `BARBACANE_SIGNING_KEY` holds (Ed25519 or ML-DSA-87, PKCS#8, as `openssl genpkey -algorithm ML-DSA-87` writes one too), and `BARBACANE_TRUSTED_PUBKEY` takes `ml-dsa-87:` and the key's hex. Ed25519 stays the default; a data plane pinning a key of one algorithm refuses an artifact signed with the other.
- **docs**: a [cryptography](docs/guide/cryptography.md) page lists the algorithms each part of Barbacane uses, and the FIPS guide covers post-quantum key exchange in a FIPS build.

### Changed

- **data plane**: a TLS listener accepts TLS 1.3 only by default; `--tls-min-version` defaulted to `1.2`. Post-quantum key exchange exists only in TLS 1.3, so a TLS 1.2 client got classical key exchange.
  > **Upgrade note (breaking):** a client that speaks only TLS 1.2 fails the handshake. Pass `--tls-min-version 1.2` to admit it.
- **ci**: the fuzz workflows summarise each finding by its panic location and message (the message is on the line after the location), so two panics at one line are two groups, and a panic in the YAML differential that is not a difference shows its message instead of `deadly signal`.

## [1.0.0-rc.5] - 2026-12-02

The second pre-release review's findings, fixed: request validation and the compiler ([#501](https://github.com/barbacane-dev/barbacane/issues/501)), connected mode and the control plane ([#502](https://github.com/barbacane-dev/barbacane/issues/502)), observability ([#503](https://github.com/barbacane-dev/barbacane/issues/503)), the official plugins ([#504](https://github.com/barbacane-dev/barbacane/issues/504)), docs ([#505](https://github.com/barbacane-dev/barbacane/issues/505)) and tests ([#506](https://github.com/barbacane-dev/barbacane/issues/506)); and the fixes of two security advisories published with this release. Six changes are breaking; each has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) gathers them with the other changes a client or an operator sees.

### Fixed

- **validation**: a request body's content type matches the operation's `content` keys by media type, whatever the key's parameters and case, and a range key (`text/*`) matches the types it covers, the exact key first, then the range, then `*/*`. A key such as `application/json; charset=utf-8` refused every request with `400` (#501).
- **validation**: a property an `allOf` member declares `readOnly: true` is not required of a request when another member or the composition lists it in `required`; only a `required` next to the property was relaxed (#501).
- **asyncapi**: a message without `contentType` takes the document's `defaultContentType`; it was keyed as `application/json`, so a client sending the declared default was refused with `400` (#501).
- **data plane**: `/__barbacane/*` and the admin API answer `HEAD` like `GET`; a `HEAD` health probe answered `405` (#501).
- **data plane**: `--max-uri-length` and the WAF read the request's path and query on HTTP/2 as on HTTP/1.1; on HTTP/2 they also counted and inspected the scheme and authority, so a URI within the limit could be refused (#501).
- **compiler**: `E1031` covers every URL a plugin calls: `s3`'s and `http-log`'s `endpoint`, `opa-authz`'s `opa_url`, `oidc-auth`'s `issuer_url` and `oauth2-auth`'s `introspection_endpoint`, in middlewares as in dispatchers; only a dispatcher's `url`, `upstream` and `endpoints` were checked, and the others failed only at runtime (#501).
- **compiler**: `E1015` and `E1017` cover servers, webhooks and AsyncAPI servers, channels and messages, and `E1015` path items: a misspelled extension there compiled without a word, and `x-barbacane-dispatch` on a channel or a webhook compiled and did nothing (#501).
  > **Upgrade note (breaking):** a spec with `x-barbacane-dispatch`, `x-barbacane-middlewares` or `x-barbacane-waf` on a server, a webhook, or an AsyncAPI channel, server or message fails compilation with `E1017`; remove it, as it had no effect.
- **compiler**: a plugin config schema the validator cannot build is reported as `E1075`; it shared `E1071` with a plugin bundled without its manifest (#501).
- **compiler**: an OpenAPI or AsyncAPI version other than 3.x fails with `E1001`, as the CLI reference says; it was `E1004` (#501).
- **connected mode**: a data plane whose kept `current.bca` does not load (a rotated signing key, an artifact of an earlier release candidate) starts from `--artifact`, else from the project's deployment; it exited and crash-looped. A deployment fetched at start is kept only once it loads; a refused one was kept and refused again at every start (#502).
- **control plane**: the start-up and stale sweeps take a data plane left `deploying` offline, as an `online` one; after a crash it stayed `deploying`, and every later `deploy --wait` waited on it until its timeout (#502).
- **connected mode**: a data plane registers with the artifact it runs, after a hot reload as at start; it registered with the one it started with, so every reconnect (a control plane restart, a network blip) made it download and reload the deployment it already ran (#502).
- **control plane**: `DELETE /artifacts/{id}` answers `409` for a project's deployed artifact, and the database refuses it too; the delete removed the project's deployment without a word, so a new data plane could not start and drift detection stopped. A project deleted with its deployment still takes its artifacts with it (#502).
- **control plane**: a deploy waiting for room in a busy data plane's session holds no lock while it waits; it held the connection map's guard, so the session could not end and both waited for good (#502).
- **control plane**: concurrent deploys of a project are stored and sent one at a time, so its data planes end on the stored deployment; two deploys could reach them in the other order and leave them on an artifact the project no longer deploys (#502).
- **control plane**: deleting a project ends its data planes' sessions with `project deleted` and `reconnect: false`, at once on this control plane and at the next recheck on another; they were ended with `API key revoked or expired` and `reconnect: true`, and retried with a key that no longer exists for good (#502).
- **control plane**: `/ws/data-plane` checks the API key before the WebSocket upgrade, so a request without one is `401` whatever its other headers, as the contract now says (`dataPlaneKey`); the contract described an unauthenticated upgrade, and its message list lacked `artifact_downloaded`, `registration_failed`, `error`, `drift_detected` and the heartbeat's `artifact_hash` (#502).
- **control plane**: a data plane registered without `metadata` is stored with an empty object, as the contract's `DataPlane.metadata` says; it was stored as `null` (#502).
- **connected mode**: a data plane ends a session that brings it nothing for three heartbeat intervals, and gives up a connection attempt after 10 seconds, then connects again; a control plane gone without closing the connection left it on a dead session, missing deploys, until TCP gave up (#502).
- **docs**: `BARBACANE_ARTIFACT_DIR` is in the configuration reference; the connected-mode Compose example waits for a healthy control plane and restarts the data plane when it exits (#502).
- **observability**: OTLP export reaches an `https://` collector over TLS, on gRPC and HTTP, trusting the system's CA store; the exporters were built without TLS, so a gRPC `https` endpoint stopped the gateway at start and HTTP exports to one failed. `OTEL_EXPORTER_OTLP_HEADERS` carries a collector's credentials, as documented now (#503).
- **kafka**, **nats**: a message carries `traceparent` and `tracestate`, so consumers join the request's trace; they copied an `x-trace-id` request header that plugins never receive (#503).
- **observability**: `/metrics`, on the gateway's admin API and on the control plane, is served as `application/openmetrics-text; version=1.0.0`, the format its body is in; it was labelled Prometheus 0.0.4 text, so a 0.0.4 parser read every counter's type as unknown (#503).
- **observability**: lines logged while a plugin's HTTP call, stream, WebSocket upgrade or Kafka or NATS publish runs (upstream failures, circuit-breaker transitions) carry the request's `request_id` and `trace_id`; they ran on a thread outside the request's span (#503).
- **docs**: the observability guide lists every metric the gateway registers, with its type and label names, as the stability policy keeps them; `barbacane_middleware_short_circuits_total` was documented nowhere, most label names were missing, and the WAF, dropped-header and endpoint metrics were spread over other pages. A test fails when the list and the registry differ (#503, #506).
- **data plane**: a middleware's own answer (a 401, a 429, a cache hit) goes through the on_response of the middlewares before it as a dispatched response does: with its body for those that read bodies, timed in `barbacane_middleware_duration_seconds` and traced. They ran without the body, unmeasured, and their body changes were replaced by the answer's, so `response-transformer` did not transform a cache hit and `http-log` logged no body for a 401 (#503, #504).
- **observability**: a middleware whose `on_response` fails after a streamed response is recorded as failed on its span; it was recorded as a success (#503).
- **waf**: a block is logged under its message, `WAF blocked request` or `WAF blocked response`, with the rule's message in `rule_message`; in JSON logs the rule's text replaced `message` (#503).
- **cli**: `--log-format` takes `json` or `pretty` and `--log-level` `error`, `warn`, `info`, `debug` or `trace`, in any case; another value is a usage error. An unknown format fell back silently, and an unknown level became a filter that silenced the gateway's logs (#503).
- **observability**: a plugin metric cannot take the name of the gateway's `barbacane_plugin_metrics_dropped` (a plugin `metrics` with a counter `dropped`); it is refused as `name_conflict`, where the exposition held two families of one name (#503).
- **observability**: `barbacane_upstream_endpoint_circuit_state` reads each endpoint's breaker at every request to its pool; it was set only after an attempt to that endpoint, so an open breaker read open past its move to half-open (#503).
- **docs**: the `observability` middleware is described as it is: its series are labelled by `slo_ms` and `status`, not by operation; per-route latency is `barbacane_request_duration_seconds` (#503).
- **observability**: spans carry the attributes the guide lists; the tracing layer's source file and line, thread, target, and busy and idle times are no longer exported. The guide lists `barbacane.api` and the log fields a server span carries, and shows the pretty log format as it is (#503).
- **tests**: the telemetry integration tests read the samples they claim (request counts, the connection counter, validation failures), and new tests cover `--trace-sampling` and the middleware and dispatch spans (#506).
- **rate-limit**: the `RateLimit` header's `reset` is the seconds until a request is admitted again, as the IETF draft defines it; it was a Unix timestamp. `X-RateLimit-Reset` stays a Unix timestamp. `fail_open` and its `503` are documented (#504).
- **plugins**: a `timeout` of `0` fails compilation with `E1023` in `http-upstream`, `s3`, `ldap-auth`, `oauth2-auth`, `oidc-auth` and `opa-authz`; it became a 0 ms timeout that failed every call. A test keeps every plugin's timeouts above zero (#504).
- **redirect**: a target with its own query or fragment keeps them: the request's query joins the target's with `&`, before the fragment, and a prefix rule's remainder joins the target's path; the query was appended after a second `?`, or after the fragment (#504).
- **request-transformer**: `strip_prefix` removes a prefix of whole segments: `/api/v1` strips `/api/v1/users`, not `/api/v10/users`, which it turned into `/0/users` (#504).
  > **Upgrade note (breaking):** a `strip_prefix` that relied on cutting inside a segment no longer applies there; end the prefix at a segment boundary.
- **plugin SDK**: response header names are case-insensitive: every header method takes a name in any case and keeps it lower-case, and a response read from JSON has its names lower-cased, names that differ only in case making one field list. `Cache-Control` set by `mock` was invisible to `cache`, and a configured `Content-Type` next to the plugin's `content-type` sent two fields; `mock`, `fire-and-forget`, `kafka` and `nats` keep one field per configured header (#504).
- **data plane**: `server`, `x-content-type-options` and `x-frame-options` are set where the response has none; the gateway overwrote them after the middlewares, so an upstream's `X-Frame-Options: SAMEORIGIN` became `DENY` and `response-transformer` could not set them. `x-request-id` and `x-trace-id` stay the gateway's (#504).
  > **Upgrade note (breaking):** an upstream's `Server` header now reaches clients; remove it with `response-transformer` to keep the upstream's software out of responses.
- **docs**: `oidc-auth`'s `groups_claim` and `groups_claim_separator` are in the guide, and `nats`'s schema no longer says `subject` takes wildcards, which the plugin refuses (#504).
- **kafka**: a record with a key goes to the partition Kafka's default partitioner picks for it (murmur2 of the key), and a record without one to the topic's partitions in turn; every record went to partition 0 (#504).
- **ws-upstream**: the subprotocol the upstream picks is returned in the client's `101`, so a client that offered some no longer fails the connection, and no extension is offered upstream, where an accepted `permessage-deflate` broke the relay (#504).
- **s3**: a custom `endpoint` with a path prefix keeps it in the URL and the signed path, and its signed `Host` is the authority alone, without a default port; such an endpoint was signed for another host and path than the ones sent, and refused (#504).
- **docs**: the migration guide gives one upgrade order (artifacts, then data planes, then the control plane), says where connected mode keeps `current.bca`, and gathers four breaking changes it missed: `431` for header limits, `E1052` counted through `$ref`, project plugins without `config` and `priority`, and `redirect` prefixes of whole segments. The plugin guide's quick start compiles (`Action<Request>`), and the architecture page names the body and LDAP host functions as they are (#505).
- **tests**: the oversized-body test requires a `413` (it passed on any connection error) and a chunked body over the limit is tested; `RequestLimits::validate_headers` and `validate_all`, which the gateway never called, are removed with their tests, and the per-line header limits it does apply get theirs (#506).
- **tests**: tests tie the documented surface to the code both ways: the `BARBACANE_*` variables the binaries read and the configuration reference, and the error and warning codes the compiler and the CLI produce and the CLI reference (#506).
- **tests**: plugin tests check what the plugins do: `oidc-auth` and `oauth2-auth` call the code that sets the identity headers (they re-implemented it), `http-log` reads the entry it sends, `request-size-limit` sends bodies without a matching length, `lambda` and `ws-upstream` read the request they build instead of the native stub's 502, and the snapshot test of the official plugins fails under CI when none is built (#506).
- **tests**: every property a plugin's config schema takes must appear in its section of the guides or the references; `jwt-auth`'s `kid` is documented (accepted, not matched) (#506).
- **tests**: the control plane's contract lists every WebSocket message type of the protocol, and a new message type fails to compile until the test and the contract name it (#506).

### Security

- **http-upstream**, **ws-upstream**: a `/` from an encoded `%2F` in a single-segment path parameter is sent as `%2F`, within the parameter's segment; it added segments to the upstream path, past a stricter chain on a longer route ([GHSA-gq38-frcm-29jm](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-gq38-frcm-29jm)).
  > **Upgrade note (breaking):** for plugin authors, the SDK's `Request` names its `wildcard_params`, and `path::fill_path_template` takes them as a third argument.
- **data plane**: a path segment followed by `;` path parameters (`..;`) counts as a dot segment and is refused with `400`; servlet containers resolve it as `..` ([GHSA-gq38-frcm-29jm](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-gq38-frcm-29jm)).
- **cors**: a preflight is judged by the `cors` configuration of the operation for the method it asks about; it was judged by the alphabetically first method's, so a lenient `GET` approved a strict `POST`. A response to a refused origin carries no CORS header: `cors` added `Access-Control-Allow-Credentials` and `Access-Control-Expose-Headers` and kept an upstream's `Access-Control-Allow-Origin` ([GHSA-gq38-frcm-29jm](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-gq38-frcm-29jm)).
- **cel**: expressions are evaluated as the CEL specification defines them (`cel` 0.16.1 in place of `cel-interpreter` 0.10.0): `in` takes a list or a map and `&&`, `||` and `!` take booleans, so a claim of another type is an evaluation error that refuses the request; `'admin' in request.claims.roles` admitted `"roles": "superadmin"` as a substring, and the logical operators admitted strings ([GHSA-gq38-frcm-29jm](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-gq38-frcm-29jm)).
  > **Upgrade note (breaking):** an expression that relied on `in` over a string or on a string read as a boolean refuses the request with `500`; write it for the type the claim has.
- **jwt-auth**: a string `groups_claim` value is one group unless the new `groups_claim_separator` is set, as in `oidc-auth`; it was split on `,` or whitespace, so a group named by an LDAP DN became its RDNs and could match an `acl` entry for another group. `groups_claim_separator` takes at least one character in both plugins ([GHSA-jf28-2pp6-4v74](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-jf28-2pp6-4v74)).
  > **Upgrade note (breaking):** a token whose string claim lists several groups needs `groups_claim_separator` (`" "` or `","`).
- **kafka**, **nats**, **oauth2-auth**: a failed publish answers `502`, and an unavailable introspection endpoint `503`, with a fixed `detail`; they carried the broker's error (broker addresses, the egress policy's refusal naming the host) or the introspection endpoint's status and the values of a response that did not parse. The data plane logs the cause as a warning ([GHSA-jf28-2pp6-4v74](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-jf28-2pp6-4v74)).
- **plugin runtime**: the host cache keeps the entries of each configured plugin (plugin name and configuration) apart, and a full cache evicts from the configurations holding the most, down to a common level; one table keyed by plugin name let a flood of distinct query strings on a cached route evict `ldap-auth` outcomes and `oidc-auth` keys. A hot reload drops the entries of configurations the new artifact no longer runs, and `ldap-auth` keys each outcome by username and password fingerprint, so a wrong password no longer displaces a verified one ([GHSA-jf28-2pp6-4v74](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-jf28-2pp6-4v74)).

## [1.0.0-rc.4] - 2026-11-30

The pre-release review's other findings, fixed: request validation, connected mode and the control plane, OpenTelemetry tracing, metrics and logs, the data plane and the plugin runtime, the official plugins, release and CI, tests and docs; and a cache fix published as a security advisory with this release. Nine changes are breaking; each has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) gathers them. The plugin ABI is version 2: rebuild plugins with SDK 1.0, and recompile artifacts compiled by an earlier release candidate.

### Added

- **ci**: a failed scheduled run, or a failed `CI`, `Coverage (full)` or docs deploy on `main`, opens an issue labelled `ci` (or comments on the one open for that workflow).
- **compiler**: an operation whose `security` requirement names scopes that no middleware in its chain lists in `required_scopes` compiles with a warning (`E1074`): the gateway enforces scopes only through `required_scopes`, so a token without them is admitted (#497).

### Changed

- **release**: every GitHub release binary is built with `cargo auditable`, so `cargo audit bin` and scanners read the crates it was built from. The six targets build natively, the Linux arm64 ones on an arm64 runner and the musl ones with `musl-gcc`, instead of with `cross`; each binary is checked before it is published.
- **release**: a tag is released only when its commit passed CI on `main`: the Preflight job waits for that run, and runs `cargo deny` on the workspace and every plugin. Images are pushed under the version's tag first, and `latest`, `X.Y` and `X` move in a last job, once the images are scanned and signed, the crates published and the GitHub release created.
- **release**: a release needs one approval. The Approve Release job runs in the `release-approval` environment, which has the required reviewer, and every job that pushes images, signs them or publishes crates waits for it.
- **routing**: an OpenAPI operation is served under the path of its servers' URLs, as OpenAPI defines it: `servers: [{url: https://api.example.com/v1}]` serves `/users` at `/v1/users`. The operation's own `servers`, or else its path item's, or else the document's apply; several servers with different paths serve it under each; variables take their defaults. Routing conflicts (`E1010`) are checked on the served paths, by `compile` and by `validate`, which compared only routes across specs (#431).

  > **Upgrade note (breaking):** a spec whose server URLs carry a path moves its routes under that path, and `http-upstream` without `path` forwards the base path to the upstream. Where a proxy in front of the gateway strips the base path, make the server URL the path the gateway receives.
- **ci**: a change to any file under `crates/` runs the code jobs (migrations, the control plane's `openapi.yaml` and test fixtures were skipped), a change to the workspace, its lockfile or a plugin builds and scans the images, and the WASM plugin cache and the plugin jobs follow `barbacane-plugin-macros` and `barbacane-sigv4` too.
- **lifecycle**: the `Deprecation` header follows RFC 9745: it holds the date of the deprecation, `@` and the Unix time (`Deprecation: @1782777600`), from the operation's new `x-deprecation` extension, which takes the formats `x-sunset` takes. `deprecated: true` carries no date and sends no `Deprecation` header; it sent `Deprecation: true`, the value of an early draft. An `x-sunset` earlier than the operation's `x-deprecation` fails compilation with `E1018` (#463).

  > **Upgrade note (breaking):** a deprecated operation without `x-deprecation` no longer sends `Deprecation`. Add `x-deprecation` with the date it was deprecated; clients that read `true` read a date.
- **plugins**: response headers keep every field. `Response.headers` and `HttpResponse.headers` in the SDK map each name to its values, `BTreeMap<String, Vec<String>>` (`ResponseHeaders`), one per field in the order sent, with `header`, `header_values`, `set_header`, `append_header` and `remove_header`; `with_header` keeps its signature and sets one value. The host carries an upstream's fields the same way through `host_http_call`, `host_http_stream` and the response cache, and sends each value as its own field, so two `Set-Cookie`, `Link` or `WWW-Authenticate` fields from an upstream reach the client as two; they arrived as one, the last. `cors` adds `Origin` to an upstream's `Vary` instead of replacing it, and `http-log` logs a repeated response header's values joined with `, ` (#435).

  > **Upgrade note (breaking):** the plugin ABI is version 2. A plugin built with an earlier SDK, the 1.0.0 release candidates included, is refused with `E1045`: rebuild it with SDK 1.0, and change code that reads or writes `Response.headers` to the lists or the accessors. An artifact compiled by a release candidate bundles ABI 1 plugins and is refused: recompile it.

### Fixed

- **data plane**: a SIGHUP sent once `barbacane serve` logs `listening on` reloads the TLS files, and a file change from then on is picked up. The handler was installed after that line, so a SIGHUP sent right away was lost, or ended the process where SIGHUP was not ignored.
- **control plane**: deleting a data plane, or revoking its API key, ends its session also while the data plane registers; a deletion at that moment was missed and the session went on. A session rechecks its record every heartbeat interval, as it does its key, so a data plane deleted through another control-plane instance is disconnected too (#490).
- **hot reload**: deployments are applied one at a time, the latest first. One that arrives while an earlier one downloads cancels that download, and one that arrives during a load is applied next; each deployment started its own reload, the reload lock was held through the download, and the order they finished in decided which artifact ran. A download that receives nothing for 30 seconds, or cannot connect within 10, is abandoned and reported as failed; a stalled download held the lock, so no later deployment applied. A reload keeps the rate-limit counters (scoped to each plugin configuration), the cached responses and the WASM engine with its instance pool, when the new artifact's plugins fit the same slots; it reset the counters and the cache, and reserved a second pool's address space while the old gateway drained. `barbacane dev` reloads keep them too (#432).
- **connected mode**: a session's end says why. The `disconnect` message names the reason (`API key revoked`, `API key revoked or expired`, `no message from the data plane`, `data plane removed`, `control plane shutting down`) and carries `reconnect`; every end said `API key revoked`. `DELETE /projects/{id}/data-planes/{id}` (`data-planes disconnect`) says `reconnect: false`, and the data plane keeps serving its artifact without registering again until it restarts; it registered again at once under a new id. `--control-plane-ca` (`BARBACANE_CONTROL_PLANE_CA`) names the CAs the control plane's certificate is checked against, for the WebSocket and the downloads, in place of the public ones, which were the only ones trusted. A control plane served under a path (`wss://gw.example.com/barbacane/ws/data-plane`) keeps it in the deployment and download URLs, which dropped it (#432).
- **control plane**: a compilation that fails after it starts, on a database or file error, is `failed` with `E1000`; it stayed `compiling` until a restart. `additional_specs` must name other specs of the same project: an unknown spec or another project's is `404`, the compiled spec or a repeated one `400`; unknown ids were dropped. A bundled spec deleted before the compilation runs fails it. Each spec is written to its own directory for the compiler, so specs with the same file name reach it as they are and are refused with `E1058`. Artifact lists, `GET /artifacts/{id}` and the heartbeats' artifact checks no longer read the artifact file from the database (#432).
- **control plane**: a project plugin is the registry version the project's specs may use, with its `limits`. `config` and `priority`, which were stored and never used, are removed, and a request that sends them is refused (`400`); the specs configure each plugin where they use it, and the compilation validates that configuration against the plugin's schema (`E1023`) (#432).
- **cache**: a stored response is served only to requests that match it on every header its `Vary` names, and a response with `Vary: *` is not stored.

  > **Upgrade note (breaking):** drop `config` and `priority` from `project-plugins add` and `update` requests; put the configuration in the specs.
- **control plane**: the API keeps its contract. Every error is a problem (`application/problem+json`), the refusals made before an operation runs too: a body that is not JSON (`415`), too large (`413`) or does not parse or fit the operation (`400`, which `422` was), an unknown path (`404`) or method (`405`); they were `text/plain`. In `PATCH /specs/{id}/operations`, `null` for an operation's `dispatch` removes it and `null` for its `middlewares` restores the global chain; both read as unchanged. `PUT /projects/{id}` with `description: null` clears the description. `POST /specs/{id}/compile` and `POST /projects/{id}/deploy` take no body, as the contract says, so `compilations start` and `data-planes deploy` without `--file` work; they answered `415`. An API key for an unknown project is `404`, not `409`. `seed-plugins` stores a plugin's capabilities as the array of its `host_functions`, as registration does, not as the manifest's table. `serve --migrate=false` skips migrations; it was a usage error. Projects lose `production_mode`, which nothing read; a compilation's `production` decides. The contract marks `/ready` public and the artifact download and the project's deployment as taking a data-plane key, and the configuration and CLI references list `DATABASE_URL` and the endpoints that take no admin token (#432).
- **control plane**: a deploy is stored. It makes the artifact the project's deployment (`deployed_artifact_id`, `GET /projects/{id}/deployment`), and a data plane that registers without it, a new replica, a restarted one or one that was offline, is sent it; deploys reached only the data planes connected at that moment. A data plane is `deploying` until it reports the outcome, and a failed load is kept as its `deploy_error`. Drift compares what a data plane reports with the project's deployment; it compared it with what the data plane itself reported, so it never showed. `serve --control-plane` starts without `--artifact`: it fetches the project's deployment, and keeps deployments in `--artifact-dir` (`BARBACANE_ARTIFACT_DIR`, `/var/lib/barbacane` in the image, owned by the user the image runs as) with their id, so a restarted data plane reports the artifact it runs. The control plane reads its signing key when it starts, so a key its user cannot read stops the start instead of the first compilation (#432).
- **plugins**: `proc_exit` traps, as the plugin guide's WASI table says; it returned, and the plugin ran on. An instance starts from the memory `init` left only when the module's one mutable global is its stack pointer, the global its `name` section calls `__stack_pointer`; any mutable global was accepted, so a module whose allocator keeps its heap pointer in a global restarted that pointer over the memory `init` had allocated. Such a module, and one whose `name` section is stripped, runs `init` for each instance. The stability policy says when `init` runs once per plugin and config, and the CLI reference that the first instance past a full pool waits for its plugin to compile (#434).
- **data plane**: `--max-headers` and `--max-header-size` are the limits a request meets on both protocols. The HTTP/1.1 parser stopped at 100 header lines whatever `--max-headers` said, and HTTP/2 refused a header list over 16 KB whatever `--max-header-size` said; the HTTP/2 list now holds `--max-header-size` plus 16 KB. A request over either limit answers `431 Request Header Fields Too Large` (`urn:barbacane:error:header-fields-too-large`) on both protocols; the gateway's own check answered 400 `validation-failed`, and HTTP/1.1 requests over 100 headers got hyper's 431. The CLI reference gives the body limit's actual answer, 413 `payload-too-large`, and what `--keepalive-timeout` does on HTTP/2 (#434).

  > **Upgrade note (breaking):** a request with too many or too large headers answers 431 instead of 400.
- **data plane**: a streamed response's middleware `on_response` runs on a blocking thread, as every other plugin call does. It ran on an async worker, so as many slow `on_response` calls as there are cores (an `http-log` waiting on its endpoint, for one) stalled every connection (#434).
- **plugins**: each request runs in a fresh instance, so state a plugin built while serving a request ended with it. `ldap-auth` keeps its credential cache in the gateway (`cache` capability), keyed by a fingerprint of its directory settings, the username and the password, so a cached credential does not reach the directory again, as the guide says; every request bound and searched. `jwt-auth`, `oidc-auth` and `oauth2-auth` warn about a missing `audience` once per configuration, when `init` reads it, instead of on every request. `request-transformer` compiles `path.replace.pattern` when `init` reads it, so an invalid pattern fails `init` (and `barbacane check`) instead of being logged on every request and skipped (#435).
- **plugins**: a `cors` preflight that names a CORS-safelisted header (`content-type` for a JSON body, which browsers name) is admitted without `allowed_headers` listing it, and `Access-Control-Allow-Headers` repeats every header the preflight named. With the default `allowed_headers: []` any named header answered 403, and with a list `content-type` passed the check but was not repeated, so the browser failed the preflight (#435).
- **plugins**: `kafka` and `nats` match `headers_from_request` and `$request.header.<name>` in any case; request header names are lower-case, so the documented `$request.header.X-Order-Id` never matched. A body that is not UTF-8 is published as its bytes (the host's broker message takes `payload_base64`), where it was published empty with a 202. `nats` refuses, when `init` reads it, a `subject` with a wildcard, an empty token or whitespace: NATS cannot publish to one, and the guide said wildcards were supported (#435).
- **plugins**: `http-log`'s `timestamp_ms` is Unix time in milliseconds; it was the milliseconds since the gateway started. The SDK's `clock::unix_time_ms()` reads it, with no capability. `http-log` and `fire-and-forget` log a warning for a delivery the endpoint did not accept: the host answers a failed call with a 502 or 504 status, not an error, so the warnings the guides describe were never logged, and those for transport errors were at INFO (#435).
- **plugins**: `oidc-auth` answers 503 (`urn:barbacane:error:oidc-unavailable`, no challenge) when the provider's discovery document or keys cannot be fetched, as `oauth2-auth`, `ldap-auth` and `opa-authz` do; it answered 401. `lambda` sends the request's path and query after the Function URL; they were dropped. `observability` logs request and response details at info and SLO violations as warnings; the levels were swapped. `correlation-id` with `trust_incoming: false` removes the client's header even when it generates none; the client's value reached the upstream. `request-transformer` applies body transforms to JSON bodies only, as the guide says. `cache` percent-encodes `%`, `?` and `|` inside the parts of its key, so a `|` in a query can no longer make one request's key another's; the guide gives the `cacheable_status` default the code uses, `[200, 301, 404]`. `oauth2-auth` carries every member of the introspection response in `x-auth-claims`, those the server adds included, and the guide lists `audience`. The guides say a `$cookie` or `{{headers.<name>}}` needs the operation to admit the header, and the s3 SPA example sets `key_param: path` (#435).
- **docs**: examples that did not compile (`cors` with `allow_origin`, `http-upstream` with `headers` and `"Bearer env://..."`, the README's `oidc-auth` without a `security` requirement) are corrected and checked with `compile`. The CLI reference lists every compile code (E1023, E1050, E1054, E1055, E1058, E1070, E1080, W1080 were missing), says `compile` refuses E1020 and exits 1, and says which codes `validate` reports. The migration guide carries rc.1's breaking items for custom plugins (`#[non_exhaustive]` types, `log::Level`, the `alloc` export) and for `cors` and `oauth2-auth`. The artifact reference has the formats up to 9, an `http-upstream` route and a Rust example that compiles. `barbacane init` links to `docs.barbacane.dev`. The installation guide says how to install the release candidate while `latest` is 0.12.5, and stale test counts, benchmark tables and release dates are corrected (#438).
- **observability**: JSON log lines carry `request_id` and `trace_id` at the top level, as the stability policy lists them, and `upstream_endpoint` once a dispatch used a pool endpoint; they were nested in a `span` object, which is gone. Each request ends with a `request completed` line (`method`, `path`, `status`, `duration_ms`, target `barbacane::access`), which the guide showed and the gateway did not log (#433).

  > **Upgrade note (breaking):** a log pipeline that read `span.request_id` or `span.trace_id` reads `request_id` and `trace_id`.
- **observability**: `barbacane_dispatch_duration_seconds`, `barbacane_dispatch_errors_total`, `barbacane_wasm_execution_duration_seconds`, `barbacane_wasm_traps_total` and `barbacane_deprecated_route_requests_total` are recorded; they were documented and always empty. The dispatch metrics are labelled by `dispatcher` alone (the `upstream` label is gone). The `api` label is the spec of the matched operation, and `<unmatched>` for a request that matches no route; it was the first spec's name for every request (#433).
- **observability**: distributed tracing works as the guide describes. Each request is an OpenTelemetry server span (`{method} {route}`), with a span per middleware phase and per dispatch, and the spans a plugin opens with `host_span_*`; they are exported over OTLP to `--otlp-endpoint` (`OTEL_EXPORTER_OTLP_ENDPOINT`), over gRPC or, with the new `--otlp-protocol http/protobuf` (`OTEL_EXPORTER_OTLP_PROTOCOL`), over HTTP. A client's `traceparent` names the parent and its sampling decision is kept; `--trace-sampling` applies to the traces the gateway starts and refuses a value outside 0 to 1. Plugins and upstreams receive the gateway's `traceparent` and `x-request-id`, in place of the client's values. No span was created or exported, `--otlp-endpoint` and `--trace-sampling` did nothing, `OTEL_EXPORTER_OTLP_ENDPOINT` was not read, the upstream got the client's `traceparent` and `x-request-id` as sent (a rejected request id included), and `host_span_*` only logged (#433).
- **validation**: array and object parameters are read in their `style` and `explode`: `form` (`?tag=a&tag=b`, or `?ids=1,2` with `explode: false`), `spaceDelimited`, `pipeDelimited` and `deepObject` in the query, `simple`, `label` and `matrix` in the path, and `simple` in headers. A parameter described by `content` is validated against its media type's schema, parsed as JSON under a JSON media type; an OpenAPI 3.2 `querystring` with `application/x-www-form-urlencoded` and an object schema is checked as the object its fields make. A path parameter keeps `+` as `+` (#431).

  > **Upgrade note (breaking):** a parameter without `name` or `in`, with an unknown `in`, a `style` its location does not take, both `schema` and `content`, or a `content` that names more or fewer than one media type fails compilation with `E1004`; it was skipped or checked as a string.
- **images**: the images are built with Rust 1.100.0, the toolchain CI tests with, instead of 1.95. `barbacane-standalone`'s gateway is built with `cargo auditable`, as the other images' binaries are, so scanners read its crates; a plugin that fails to build fails the standalone image (it was left out while `/etc/barbacane/plugins.yaml` named it), and so does `make plugins`. The installation guide's `cargo install` uses `--locked`.
- **compiler**: a plugin reference pinned to a version (`rate-limit@1.2.0`) reaches the artifact as the plugin's name, so the data plane finds the plugin; every request to such an operation failed with `plugin not found`. The pin must be the bundled plugin's version (`E1046`), and a plugin used as a dispatcher must be one, and a middleware one (`E1047`); a middleware named in `x-barbacane-dispatch` compiled (#431).
- **data plane**: `X-Forwarded-Proto` and `X-Forwarded-Host` hold the scheme and host the client used: `https` on a TLS listener and `http` otherwise, and the request's `Host` or HTTP/2 authority, or behind `--trusted-proxies` the values the proxy reported. Plugins see them so, and every dispatcher that passes the request's headers on sends them: `http-upstream` sent its upstream's scheme, and `ws-upstream`, `lambda` and `fire-and-forget` the client's own values (#446).
- **compiler**: a known extension set where it has no effect fails compilation with `E1017`: `x-barbacane-dispatch` at the document root, `x-barbacane-middlewares` on a path item, `x-barbacane-waf` on a path item or an operation. Each compiled and did nothing. `x-barbacane-waf` refuses an unknown key, and a value of the wrong type or out of range (`E1080`), which fell back to a default (`paranoia_level: "3"` ran at level 1). `x-sunset` is sent as a `Sunset` header whether or not the operation is deprecated; it is an HTTP-date, an RFC 3339 date-time or a date, written in the header as an HTTP-date with the day name of its date, and anything else fails with `E1018`. The README no longer claims response validation or per-operation WAF tuning, which the gateway does not do (#431).

  > **Upgrade note (breaking):** a spec with a misplaced extension, an `x-barbacane-waf` key or value the WAF does not read, or an `x-sunset` that is not a date fails compilation.
- **release**: the image of each platform is signed along with the multi-arch index, so a policy that verifies the digest a runtime pulls finds a signature; each platform gets its own CycloneDX SBOM, attested to its image and to the index (the SBOM was the amd64 one); and the release and nightly scans cover the arm64 images too.
- **validation**: in an OpenAPI 3.0 spec, `nullable: true` admits `null` in a schema that names a `type`, in operation schemas and in the components they reference. A property marked `readOnly: true` is no longer required of a request; OpenAPI applies its `required` to responses (#431).
- **compiler**: the schema limits `E1051` (depth 32) and `E1052` (properties) count the definitions a request schema references, which they skipped. The property limit is 1024 instead of 256, so the published APIs the nightly corpus compiles (Stripe, GitHub, Box, Asana, Kubernetes) stay within it; Stripe's request bodies exceeded 256 (#431).

  > **Upgrade note (breaking):** a request schema that reaches more than 1024 properties through `$ref` fails compilation with `E1052`.
- **routing**: a path parameter may share its segment with literal text (`/reports/{id}.pdf`, `/files/{id}/thumbnail.{ext}`); such a segment was matched as literal text and never answered. A segment with more than one parameter, and an `in: path` parameter the template does not name, which made every request answer 400, fail compilation with `E1054`. `E1010` compares routes as the router files them: an AsyncAPI `send` and an OpenAPI `post` on one address, or `/users` and `/users/`, compiled and the router kept one of them (#431).
- **compiler**: a path parameter name may hold any character but `{`, `}` and `/`, as OpenAPI allows: `/users/{user-id}` and `/items/{item.id}` failed compilation with `E1054` (#462).
- **images**: the standalone image installs Debian's pending security updates when it is built; it shipped the base image's packages, which lag Debian's security archive (in 1.0.0-rc.3: libpam, CVE-2025-6020; libzstd; zlib) (#493).

## [1.0.0-rc.3] - 2026-11-24

Fixes for the vulnerabilities the pre-release review found, published as security advisories with this release, and plugin instances from Wasmtime's pooling allocator. Eight changes are breaking; each has an **Upgrade note (breaking)** below, and the [migration guide](docs/guide/migrating-to-1.0.md) gathers them. Upgrade data planes before the control plane. Artifacts move to format 9; the format 8 artifacts of rc.1 and rc.2 still load.

### Added

- **data plane**: `--plugin-instance-pool` (`BARBACANE_PLUGIN_INSTANCE_POOL`, default 1000) sets how many plugin instances alive at once the gateway keeps memory set up for; `0` turns the pool off. Instances past it are allocated for their request alone. Each pool slot reserves about 4 GiB of virtual address space; where the host cannot reserve the pool, the gateway logs `cannot set up the plugin instance pool` and allocates every instance for its request (#422).
- **metrics**: `barbacane_wasm_instances`, the plugin instances alive, and `barbacane_wasm_instances_unpooled_total`, the instances allocated per request because the pool was full (#422).
- **plugin SDK**: `path::fill_path_template` fills a path template from a request's path parameters, each value percent-encoded part by part, and returns `DotSegmentParam` for a value with a `.` or `..` segment.
- **s3**: `query_params` lists the query parameters forwarded to S3, by name as the client writes them (for example `[versionId]`); they are signed with the gateway's credentials.
- **plugin SDK**: `forwarding::upstream_headers` gives a request's headers to send to a backend: without hop-by-hop headers and the client's `X-Forwarded-For`, `X-Real-IP` and `Forwarded`, and with `X-Forwarded-For` and `X-Real-IP` set to `client_ip`.
- **compiler**: `E1073` warns of a request body schema the gateway does not apply: one for a content type other than JSON, `application/x-www-form-urlencoded` and `multipart/form-data`, or an AsyncAPI message payload whose `schemaFormat` is not JSON Schema, AsyncAPI or OpenAPI.

### Changed

- **wasm runtime**: plugin instances come from Wasmtime's pooling allocator. Each instance mapped its linear memory when it was created and unmapped it when its request ended, and the kernel time that took (memory-map locks, TLB shootdowns, page faults) was over half the gateway's CPU under load. On Linux 6.7 and later, up to 256 KiB of the pages an instance wrote are cleared in place for the slot's next instance (`PAGEMAP_SCAN`), and the rest are returned to the kernel; on earlier kernels all are returned. In a benchmark (wrk, 64 connections, routes behind two middlewares, Linux 7.0), the gateway served 2.0x the requests on a mock route and 1.5x on a proxied one, and the mock route's p99 went from 43-51 ms to 26-27 ms; with every page returned, as on earlier kernels, 1.7x and 1.4x. Resident memory after the load was 126 MiB, against 80 to 117 MiB: the pool keeps the slots it used. A module whose memory or table cannot fit a pool slot is compiled for per-request allocation and logged as `plugin does not fit the instance pool` (#422).
- **s3**: a client's query parameters reach S3 only when `query_params` lists them; the others are dropped.
  > **Upgrade note (breaking):** a route whose clients send query parameters meant for S3 (`versionId`, `response-content-type`, `partNumber`) lists them in `query_params`.

### Fixed

- **data plane**: a request whose path holds a `.` or `..` segment, in any spelling (`..`, `%2e%2e`, `.%2E`, or one that a decoded `%2F` or `%5C` sets apart), answers `400` (`urn:barbacane:error:bad-request`) before routing.
- **http-upstream, ws-upstream**: a path parameter fills only its own place in the `path` template. Its value is percent-encoded part by part (a `/` stays a separator, so `{param+}` wildcards keep their segments), so `?`, `#`, `;`, `%` and `{` in it stay part of the path, and a value with a `.` or `..` segment answers `400`. Each `{name}` is filled once, so a value no longer fills another parameter's place.
- **s3**: a bucket taken from a path parameter must follow S3's naming rules (3 to 63 lowercase letters, digits, `.` or `-`, starting and ending with a letter or digit, not an IP address); another value answers `400` (`invalid bucket name`). A key with a `.` or `..` segment answers `400` (`invalid key`). The key is sent percent-encoded exactly as it is signed, so `?`, `#` and `%` in a key are part of the key.
- **request-transformer**: a body `add` value taken from the request is written as a JSON number or boolean when it reads as one, and as a string otherwise. A header, query parameter, cookie or path parameter holding `{...}`, `[...]` or `null` is written as that text, not as an object, array or null.
- **http-upstream, ws-upstream, lambda, fire-and-forget**: the backend receives `X-Forwarded-For` and `X-Real-IP` set to the client address the gateway resolved (the peer, or the address a proxy in `--trusted-proxies` reported). The client's own `X-Forwarded-For`, `X-Real-IP` and `Forwarded` are no longer sent.
  > **Upgrade note (breaking):** a backend that read the client from a chain a proxy in front of the gateway wrote gets the gateway's resolved address; list that proxy in `--trusted-proxies` so the address is the client's.
- **rate-limit**: each rate-limit entry tracks its partitions in its own table of at most 100,000, so a table filled through one entry answers `429` to new partition values of that entry only, and refuses them without scanning the table again until one of its windows can expire. A partition value over 256 bytes is tracked by its SHA-256.
- **rate-limit**: each rate-limit entry counts in its own buckets, one per partition value; entries with the same configuration share them. A request counts until it is older than its entry's `window`, whatever other entries on the same partition value do, and however long the bucket stays idle. A plugin's `host_rate_limit_check` calls are counted per configured instance and per window length.
- **compiler**: an `x-barbacane-middlewares` value that is not a list (`null` included), or an entry that is not an object of `name`, `config` and `enabled` with their types, fails `compile` and `validate` with `E1011`, which names the entry and its operation. The vacuum ruleset reports the same as `barbacane-middlewares-shape` and `barbacane-op-middlewares-shape`.
  > **Upgrade note (breaking):** a spec whose middleware entries set another key, such as a misspelled `confg`, does not compile until the key is fixed or removed.
- **cache**: a response that sets a cookie (`Set-Cookie`), or whose `Cache-Control` carries `no-cache`, is not stored.
- **oidc-auth, jwt-auth**: the `error_description` of `WWW-Authenticate` and the problem `detail` are fixed texts per error. A token's `kid` or `alg`, and the provider's or verifier's error text, go to the gateway's log (`warn`) instead.
- **redirect**: a `prefix` matches whole path segments (`/api/v1` matches `/api/v1` and `/api/v1/users`, not `/api/v10`), and the remainder is appended to `target` as a path below it, joined by exactly one `/`: with `target: /`, a request for `/legacy//evil.example/x` redirects to `/evil.example/x`.
  > **Upgrade note (breaking):** a rule whose `prefix` ends inside a segment (`/api/v` meant to match `/api/v1` and `/api/v2`) matches neither; write one rule per segment.
- **ip-restriction**: an `allow` or `deny` entry that is not an IP address or a CIDR range (`203.0.113/24`, `10.0.0.0/33`) fails compilation with `E1023`, and fails the plugin's configuration if it reaches the gateway.
- **basic-auth**: a credential entry whose password is empty, as written or as its secret reference resolves it, matches no request; the config schema requires a non-empty `password`.
- **ws-upstream**: a `ws://` upstream fails compilation with `E1031` unless `--allow-plaintext`, and the gateway refuses to connect to one unless `--allow-plaintext-upstream`, as for `http://`; E1031 also matches the schemes in upper case. The WebSocket handshake's `Host` names the upstream URL's host, and the client's `Host`, framing and upgrade headers are not sent.
  > **Upgrade note (breaking):** a spec with a `ws://` upstream compiles with `--allow-plaintext` and is served with `--allow-plaintext-upstream`, or moves to `wss://`.
- **validation**: a path, query, header or cookie parameter value is checked as the type its schema names, so `?limit=10` passes `type: integer` and `?limit=ten` fails it (#431). `in: cookie` parameters are validated, `required` included, and a declared cookie sent twice is refused. `application/x-www-form-urlencoded` and `multipart/form-data` bodies are checked against their schema as the object their fields make. An AsyncAPI `send` operation accepts a body matching any of its messages, and a Multi Format Schema Object payload in a JSON Schema format is applied as its `schema`.
- **data plane**: `Cookie` header fields, which an HTTP/2 client may send separately, are joined with `; ` for validation and plugins.
- **wasm runtime**: a plugin's outbound HTTP call waits at most 60 seconds, a longer `timeout_ms` being cut to 60,000, as 1.0.0-rc.1 stated. The `timeout` of `http-upstream`, `lambda`, `s3`, `oidc-auth`, `oauth2-auth` and `opa-authz` is at most 60 seconds, `fire-and-forget`'s `timeout_ms` at most 60,000, and `ws-upstream`'s `connect_timeout` at most 30 seconds; a larger value fails compilation with `E1023`. `host_sha256` restarts a call's wall clock only while the call has hashed at most twice the plugin's memory limit. The fuel and deadline a call gets for a large payload stop at the `E1044` ceilings (10,000,000,000 fuel, 10,000 ms).
  > **Upgrade note (breaking):** a `timeout` above 60 (`lambda` allowed 900) or a `ws-upstream` `connect_timeout` above 30 does not compile; lower it.
- **wasm runtime**: the WebAssembly features that add linear memories or heaps (multi-memory, memory64, GC, function references, exceptions) are off, and an instance holds one memory and one table, so a plugin's memory limit covers all it can hold. A module with more than one memory or table fails compilation with `E1045`.
- **wasm runtime**: the response cache holds at most 256 MiB as well as 10,000 entries, and does not store a response over 8 MiB; past a bound it evicts expired entries, then those closest to expiry. A request's context holds at most 256 values and 256 KiB; a `host_context_set` past either is not applied and is logged.
- **WebSocket**: a relayed WebSocket keeps its connection's place under `--max-connections` until the relay ends, and a relay through which no frame, pings included, crosses in either direction for 5 minutes is closed with a Close 1001 to both peers.
- **control plane**: a data plane's WebSocket upgrade carries its API key as `Authorization: Bearer`, and the control plane answers `401` to an unknown, expired or unscoped key before upgrading, so a client without a key holds no session; the registration that follows names the same key, within 10 seconds. A registered session that receives nothing for three heartbeat intervals is ended.
  > **Upgrade note (breaking):** upgrade the data planes before the control plane: a 1.0 control plane refuses a data plane that does not send its key on the upgrade, and a 1.0 data plane also registers with an older control plane.
- **data plane**: the introspection endpoints (`/__barbacane/specs` and the specs under it) are built when the artifact is loaded, each spec parsed, stripped and serialized in JSON and YAML once, so a request parses nothing.
- **plugin egress**: the internal-address guard also blocks `192.0.0.0/24`, `198.18.0.0/15`, `240.0.0.0/4`, `100::/64`, Teredo `2001::/32` and local-use NAT64 `64:ff9b:1::/48`, and judges a NAT64 (`64:ff9b::/96`) or 6to4 (`2002::/16`) address by the IPv4 address it carries.
- **kafka**: connections to the brokers a Kafka cluster advertises pass the plugin egress guard, as those to the configured brokers do. While the guard is on, the gateway relays each Kafka connection through a SOCKS5 relay on a loopback port that resolves and checks it, and a broker named by an IPv6 address is refused (`use a host name`).

  > **Upgrade note (breaking):** while the egress guard is on, a `kafka` dispatcher whose `brokers` name a broker by an IPv6 address fails to publish: name it by a host name.
- **wasm runtime**: `host_http_pool_call` takes only an endpoint list (same URLs, weights and order) that the plugin's own configuration holds; any other is refused and logged. The rotations, circuit breakers and `barbacane_upstream_endpoint_*` series kept across artifact loads are those of the pools the loaded configurations list, at any depth of any plugin's configuration, and an endpoint no configuration lists any more loses its series.
- **wasm runtime**: a plugin's HTTP call may name only TLS files (client certificate, key, CA) that the plugin's own configuration names, as `host_get_secret` serves only the references a plugin's configuration holds. A call naming another file is answered 502 without being sent (`host_http_stream` returns `-1`), and the refusal is logged.
- **artifacts**: an artifact whose manifest `signature` holds a non-ASCII character is refused as invalid hex; it stopped the gateway at load, before the signature was checked.
- **artifacts**: format 9. `artifact_hash`, and so the signature, also binds the manifest's labels: `barbacane_artifact_version`, `compiler_version`, `routes_count` and `provenance` (`--provenance-commit`, `--provenance-source`). `compiled_at` is left out, so the same inputs and compiler give the same hash. The data plane still loads format 8 artifacts, verified by their own rule.
- **cli**: `barbacane serve --help` names `BARBACANE_CONTROL_API_KEY` without printing its value, and `barbacane-control serve --help` and `seed-plugins --help` do the same for `DATABASE_URL`.
- **streamed responses**: a client that leaves a stream ends the dispatcher's read of the upstream at once. The dispatcher noticed only when the upstream sent its next chunk, so a stream the upstream had gone quiet on kept its plugin instances and a blocking thread for as long as the upstream stayed quiet (#422).

### Security

- **release**: the `Release` workflow publishes nothing unless the tagged commit is on `main`. The jobs that push images, sign them and publish crates run in the `release` environment. `sign-and-sbom.yml` can no longer be started by hand and signs only from a `v*` tag, and the documented `cosign verify` names the exact identity of the version being verified (`sign-and-sbom.yml@refs/tags/v<version>`) in place of a regular expression. Release images are built without the Actions cache. `cross` and its images are pinned by full commit and by digest, and `dtolnay/rust-toolchain` by full commit everywhere.
- **ci**: the `/bench` comment command is gone; label a pull request `run-benchmarks` instead, which runs in the pull request's own cache scope. The workflow audit runs zizmor's online checks.
- **dependencies**: url 2.5.9, for RUSTSEC-2026-0592: `Url::origin()` overflows the stack on a deeply nested `blob:` URL. Neither Barbacane nor any crate in its tree that uses `url` calls `Url::origin()`.

## [1.0.0-rc.2] - 2026-11-19

One change is breaking: the control-plane image has no shell, so a health check that runs a shell command in it fails; its **Upgrade note (breaking)** says what to use.

### Added

- **control plane**: `barbacane-control health` checks that a control plane answers `200` on `/health` (`--url`, default `http://127.0.0.1:9090`), and exits `1` with the reason otherwise. The `barbacane-control` image's `HEALTHCHECK` runs it (#397).

### Changed

- **images**: `barbacane` and `barbacane-control` run on a base of Wolfi packages that the Dockerfiles build with apko: glibc 2.44 and its loader, libgcc, the CA bundle and the base layout, with `nonroot` (uid 65532) and no shell or package manager. `docker/runtime.apko.lock.json` pins every package by version and checksum; the `Runtime base` workflow scans the base and the latest release's images every night and proposes a newer lock on the `deps/runtime-base` branch. `barbacane` was built on `cgr.dev/chainguard/glibc-dynamic`, whose free tier publishes `latest` only; it leaves `libstdc++`, which the gateway does not link. Both binaries are built with `cargo auditable`, so a scanner reads their crates and versions, and matches advisories that only GitHub publishes (#397).
- **control-plane image**: `barbacane-control` moves from Debian 12 slim to the same base. It runs as `nonroot` (uid 65532, home `/home/nonroot`) in place of the `barbacane` system user, has no shell, and its `HEALTHCHECK` runs `barbacane-control health`.

  > **Upgrade note (breaking):** a health check that runs a shell command in the control-plane container (`bash -c 'echo > /dev/tcp/localhost/9090'`) fails: use `["CMD", "/usr/local/bin/barbacane-control", "health"]`. A volume the control plane writes to must be writable by uid 65532.
- **YAML**: serde-saphyr 2.2.0. More documents read as libyaml read them, so as in 0.12: a plain `null`, `~` or empty scalar reads as its text as a mapping key or where a string is expected (a key tagged `!!null` is still refused); a quoted scalar continued on lines not indented past its node, or indented with tabs, reads; and `0X1F`, `0O17` and `0B101` are strings, and so are `-.nan` and `+.nan`. 1.0.0-rc.1 refused the null-like scalars and the under-indented quoted scalars, read the upper-case prefixes as integers, and signed `.nan` as not-a-number. Twenty-five kinds of construct read differently from libyaml, listed in `barbacane_compiler::yaml::differential`; the [migration guide](docs/guide/migrating-to-1.0.md#yaml-is-read-by-a-different-parser) lists those a spec can meet.

- **plugin HTTP calls**: the client keeps up to 256 idle connections per upstream, where it kept 10, so the connections a burst of concurrent calls opens stay open for the next burst; an idle connection still closes after 90 seconds (#416).

### Fixed

- **control plane**: it connects to PostgreSQL over TLS. sqlx was built without TLS, so a `DATABASE_URL` with `sslmode=require` failed to connect and the default `sslmode=prefer` connected in plaintext. `DATABASE_URL` takes `sslmode`, `sslrootcert`, `sslcert` and `sslkey`; TLS is rustls on aws-lc-rs, with Mozilla's CAs and the ones `sslrootcert` adds, and no OpenSSL is linked (#398).
- **plugins without `config`**: a middleware or dispatcher entry without `config` runs the plugin with its defaults, as `config: {}`. The plugin received `null`, which its `init` refuses, so every request through it answered 500, artifacts already compiled included; the data plane now passes `{}`. The compiler checks an omitted config against the plugin's schema as `{}`, so a plugin that requires a field (`cors` without `allowed_origins`) is refused at compile time (`E1023`) rather than on every request (#406).
- **plugin HTTP calls**: a plugin's HTTP calls reuse their connections. Each call ran on a runtime of its own that ended with the call and took the tasks of the connections it had opened: the next call found the pooled connection dead and opened another, so every proxied request paid for a new connection and left one in TIME_WAIT, and under load about 2% of calls failed (`dispatch task is gone`) when they took a connection whose task had just ended. The calls run on a runtime that each HTTP client keeps for its lifetime (#408).
- **host HTTP calls**: when the host cannot complete a plugin's HTTP call, the plugin receives the `502` or `504` problem+json body the host builds. It received an empty body under an `application/problem+json` content type, so `http-upstream` answered the client a `502` with no body. The body's `detail` names the kind of failure (`Failed to connect to upstream`, `Upstream request failed`, `Upstream request timed out`) and never the upstream; the gateway's `HTTP call failed` log line gives the cause with the errors behind it, such as `connection closed before message completed`, where it stopped at `error sending request for url (...)` (#408).

### Security

- **wasm runtime**: Wasmtime 48.0.9, for RUSTSEC-2026-0566 to RUSTSEC-2026-0573. None of them reaches the gateway: two are in `wasmtime-wasi` and `wasmtime-wasi-http`, which it does not build (it provides its seven WASI functions itself), and one in the component model, which it does not load; two abort builds without the `threads` or `gc` feature, and it builds both; one is a panic in `Caller::get_module_export`, which it does not call; one needs a host function that hands the guest a GC reference, and none does; one needs a GC heap reservation that is not a multiple of the page size, and it configures none.
- **dependencies**: tar 0.4.46 and rand 0.8.6. tar 0.4.45 applied a PAX header to the extension header after it rather than to the file, so a crafted archive lists different members under tar-rs than under other tar readers (GHSA-3pv8-6f4r-ffg2). Barbacane opens a `.bca` only with tar-rs, so its own readers agree; a review of the archive with another tool could miss a member. rand 0.8.5 is unsound when a custom `log` logger draws from `thread_rng` (GHSA-cq8v-f236-94qc); Barbacane builds rand 0.8 without its `log` feature. Neither advisory has a RustSec id, so `cargo deny` does not report them.

## [1.0.0-rc.1] - 2026-11-17

The breaking changes below are gathered, with what to do and in which order, in the [migration guide](docs/guide/migrating-to-1.0.md). Each is marked **Upgrade note (breaking)** here.

### Added

- **plugin ABI**: a plugin carries the ABI version it is built for, `1`, in a `barbacane_abi` custom section the SDK macros embed (`barbacane_plugin_sdk::ABI_VERSION`). The compiler refuses a plugin without the section, built for another version, or lacking an export the gateway calls (`E1045`, saying to rebuild it with `barbacane-plugin-sdk` 1.x); the data plane refuses such a plugin when it loads an artifact. The [plugin guide](docs/contributing/plugins.md#abi-version) states what the version covers and when it changes.
- **plugin SDK**: `clock::now_ms()` and `clock::unix_time()` wrap the `clock_now` host functions, with the process clocks on native targets.
- **middlewares**: an operation can drop one global middleware and keep the rest with `enabled: false` on an entry naming it ([ADR-0034](adr/0034-disable-one-global-middleware.md)). A public endpoint under global authentication keeps rate limiting, CORS and logging, and follows later changes to the global chain, where `x-barbacane-middlewares: []` dropped them all. `enabled: false` removes every global entry of that plugin. New compile and `barbacane validate` errors: `E1012` when it is set with a `config`, `E1013` when it matches no global entry, `E1014` on a global entry. The control plane keeps `enabled: false` when it rewrites an operation's middlewares. The artifact format does not change.
- **vacuum ruleset**: five rules for `enabled: false` on middleware entries. Three fail where compilation does (`barbacane-global-middleware-disabled`, `barbacane-middleware-disabled-with-config`, `barbacane-middleware-disabled-unmatched`, mirroring `E1014`, `E1012`, `E1013`). `barbacane-global-auth-disabled` (info) lists every operation that disables a global authentication plugin, and `barbacane-auth-plugins-stacked` (warn) flags an operation that adds an authentication plugin while a different global one keeps running, so a request needs both credentials. The download commands in the vacuum guide include the new `barbacane-disabled-middlewares.js`.
- **artifact signing**: `barbacane key generate --out <FILE>` writes an Ed25519 signing key as PKCS#8, readable by its owner only and never over an existing file, and prints its public key. `barbacane key public --key <FILE>` prints the public key of a signing key in the form `BARBACANE_TRUSTED_PUBKEY` takes. Signing keys are read as PKCS#8 v1 or v2, DER or PEM, so keys from `openssl genpkey -algorithm ed25519` work. An empty `BARBACANE_SIGNING_KEY` means no key.
- **http-upstream**: `tls` sets a client certificate and key (`client_cert` and `client_key`, which go together) and a CA (`ca`) for the upstream connection. With `ca`, the upstream's certificate is verified against that CA only, not the built-in roots. Each file is read under `BARBACANE_SECRETS_DIR` and never outside it, as a `file://` secret is; without `BARBACANE_SECRETS_DIR`, a request to an upstream with `tls` is answered `502`. Streamed responses use the same settings.
- **http-upstream**: `endpoints` balances requests across several upstreams, as the alternative to `url` ([ADR-0035](adr/0035-upstream-load-balancing.md)). Each endpoint has a `url` and a `weight` (default 1), and requests rotate by smooth weighted round-robin. An endpoint whose circuit breaker is open (5 failures in 60 s, counting transport errors and `502`, `503` and `504`; retried after 30 s) leaves the rotation; when every endpoint is open, all are used. `retries` (default 1, at most the number of endpoints minus one) sends a failed attempt to the next endpoint: for any method when the request never reached its endpoint, and for idempotent methods only when it was answered `502`, `503` or `504` or timed out. All attempts share the operation's `timeout`. Every endpoint URL is checked as `url` is (`E1031`); `url` and `endpoints` are exclusive, and `retries` requires `endpoints` (`E1023`). Pool state carries across hot reloads. Plugins reach pools through the new `http_pool` capability (`host_http_pool_call`, and `http::pool_call` in the SDK).
- **metrics**: `barbacane_upstream_endpoint_requests_total{endpoint,outcome}`, `barbacane_upstream_endpoint_retries_total{endpoint}` and `barbacane_upstream_endpoint_circuit_state{endpoint}`, for `endpoints` pools, naming each endpoint as `scheme://host:port`. The request span records the endpoint a pool call used as `upstream_endpoint`.
- **CLI**: `barbacane control <resource> <command>` calls the control-plane API, with one command per operation of its OpenAPI spec and path and query parameters as flags. `push --project <ID> <SPEC>...` uploads specs, compiles them into one artifact and waits for the compilation; `deploy --project <ID> --wait` deploys an artifact and waits until every connected data plane runs it. `--url` (`BARBACANE_CONTROL_URL`) and `--token` (`BARBACANE_CONTROL_ADMIN_TOKEN`) set the connection, and `--output` prints a table or JSON. An error response, or a control plane that cannot be reached, exits with status 1.
- **plugins**: a plugin declares its resource limits in a `[limits]` table of `plugin.toml`: `memory_mib`, `fuel` and `timeout_ms`, each optional, with the defaults 16 MiB, 100,000,000 and 100 ms. Each instance of the plugin runs with them. A value above the gateway's ceiling (1024 MiB, 10,000,000,000, 10,000 ms), below 1, or an unknown key fails compilation with `E1044`, and the data plane refuses an artifact that records one. The limits are recorded with the plugin's capabilities and covered by `artifact_hash`. The official plugins declare none.
- **docs**: the [stability policy](docs/reference/stability.md) states what 1.x keeps compatible (specs, artifacts, the plugin interface, the control-plane API and the CLI, environment variables, metrics and error codes), how deprecations work, and which releases receive security fixes. An installation guide covers the release binaries, the container images and their tags, crates.io and building from source.
- **plugins**: the operator sets a plugin's resource limits in place of its own, key by key: `limits` (`memory_mib`, `fuel`, `timeout_ms`) on the plugin's entry in `barbacane.yaml`, or on a project's plugin in the control plane (`POST` and `PUT /projects/{id}/plugins`, where `"limits": {}` removes them). A key left out keeps the plugin's value. A value outside the gateway's ceilings is `E1044`; the control plane answers it `400`. The limits in effect are recorded in the artifact and covered by `artifact_hash`.
- **data plane**: `barbacane serve --max-connections` sets the connection cap, which `BARBACANE_MAX_CONNECTIONS` still sets too (the flag takes precedence). At start the gateway logs the cap with the process's open-file limit, and a warning when the limit is not above the cap, so connections would fail at accept before the cap sheds them ([connection cap](docs/reference/cli.md#connection-cap)).
- **data plane**: a gateway listening in plaintext on an address other than loopback, the default `0.0.0.0:8080` included, logs a warning at start naming the address.
- **CLI**: `barbacane check --artifact <PATH>` runs the checks `serve` runs when it loads an artifact (format version, signature, content hashes, plugin ABI, imports and capabilities, limits, WAF rules, schemas, secrets), then each plugin's `init` with every configuration the routes give it, without binding a port. It exits with the codes `serve` uses for the same failures (1, and 13 for a secret that does not resolve), so a pipeline can run it before a deployment ([reference](docs/reference/cli.md#barbacane-check)).
- **data plane**: `barbacane serve --trusted-proxies <CIDRS>` (`BARBACANE_TRUSTED_PROXIES`) lists the proxies whose connections report the client address. Behind one of them, the gateway reads `X-Forwarded-For`, or `Forwarded` with `--client-ip-header forwarded`, from right to left past the trusted hops; the address found is the `client_ip` every plugin receives, the WAF's `REMOTE_ADDR` and the client in the WAF audit record. Without the flag, a request is attributed to its TCP peer, as before ([client address](docs/reference/cli.md#client-address)). It replaces the `trusted_proxies` option of `ip-restriction` and `rate-limit`, removed (see Removed).
- **data plane**: `barbacane serve --tls-client-ca <PEM>` requires every client to present a certificate that chains to those CA certificates (mutual TLS on the listener). The certificate, the key and the client CA are reloaded without a restart, on `SIGHUP` and when their content changes (checked every `--tls-reload-interval` seconds, 60 by default, `0` for never); new handshakes use them, and files that do not load leave the previous configuration in place ([client certificates](docs/reference/cli.md#client-certificates), [reloading certificates](docs/reference/cli.md#reloading-certificates)).
- **control plane**: `GET /metrics` serves Prometheus metrics behind the admin token: `barbacane_control_requests_total` (`method`, route template, `status`), `barbacane_control_compilations_total` (`outcome`) and `barbacane_control_data_planes_connected`.

### Changed

- **control plane**: deleting a project deletes its artifacts, as it already deleted its specs and compilations; they were kept with no project. Artifacts left without a project by earlier deletions stay until deleted with `DELETE /artifacts/{id}`.
- **control plane**: the list endpoints return at most 100 items by default and take `limit` (1 to 1000) and `offset`; responses stay JSON arrays, in a stable order. A value out of range is `400`. The CLI gains `--limit` and `--offset` on its list commands, and `deploy --wait` reads every page of data planes. A project's plugin configurations and a plugin's versions are returned whole.

  > **Upgrade note (breaking):** a client that read a list of more than 100 items in one request reads it page by page.

- **plugin SDK**: `Request`, `Response`, `HttpRequest`, `HttpResponse`, `Endpoint`, `TlsSettings`, `ldap::Connection`, `ldap::SearchRequest` and `ldap::Entry` are `#[non_exhaustive]`, as are `HttpError`, `LdapError` and `JwtDecodeError`, so a minor release can add fields and variants. A plugin builds them with `Request::new(method, path)`, `Response::new(status)`, `Endpoint::new(url)`, `TlsSettings::new()`, `Entry::new(dn, attrs)` and the `with_*` methods, or assigns the public fields after construction; a `match` on the error enums needs a `_` arm. `log::log` takes a `log::Level` (`Error`, `Warn`, `Info`, `Debug`) in place of an `i32`; the `LEVEL_*` constants are gone.

  > **Upgrade note (breaking):** a custom plugin that builds an SDK type as a struct literal, or calls `log::log` with a number, does not compile until it uses the constructors and `log::Level`.

- **plugins**: a plugin must export `alloc`; the gateway no longer grows memory on its own to write the configuration and requests into a plugin without one. Every plugin built with the SDK macros exports it.
- **cors**: a request from an origin not in `allowed_origins` passes through, and its response carries no CORS headers, where it was answered `403`; a same-origin `POST` from an application served next to the API no longer needs the API's own origin listed. A preflight from such an origin is still refused with `403`.
- **oauth2-auth**: an introspection endpoint that cannot be reached, or answers something the plugin cannot read, is answered `503` with the problem type `urn:barbacane:error:introspection-unavailable`, where it was `401`; a token the endpoint rejects is still `401`.
- **basic-auth**, **ldap-auth**, **oidc-auth**: the authentication scheme is matched case-insensitively (`BASIC`, `Bearer`, `bearer`), as the other authentication plugins do.
- **cel**: the expression is compiled when the plugin is initialised, so an expression that does not parse fails init (logged by the gateway) rather than answering every request with a `500`.
- **plugins**: every official plugin refuses a configuration with a key it does not know, as the vacuum ruleset already did; a configuration that reaches a plugin without vacuum (the control plane's API, a hand-built artifact) is refused at init rather than ignored in part.
- **middlewares**: a middleware whose `on_response` returns a non-zero code (the SDK macros do when they cannot parse the response) fails the request with a `500`, as a trap does; the response it could not read is not served in its place.
- **data plane**: every (plugin, configuration) pair an artifact uses is registered with the plugin pool when the artifact loads, once, rather than on every request.
- **artifacts**: the `.bca` format version is 8. The MCP configuration was part of `artifact_hash`, so a data plane from this release refuses an artifact built by an earlier compiler: recompile it.

  > **Upgrade note (breaking):** recompile every artifact with this release's compiler before upgrading a data plane.
- **data-plane image**: `barbacane` is built on `cgr.dev/chainguard/glibc-dynamic` (glibc, libgcc, libstdc++ and CA certificates), in place of `gcr.io/distroless/cc-debian12`. It has no shell and no OpenSSL, which the gateway does not use (TLS is rustls), and runs as uid 65532 as before.
- **control-plane image**: `barbacane-control` runs the API alone, as the non-root `barbacane` user, and exposes only port 9090. Port 80 and its `/api/` prefix are gone: clients call the API on port 9090.

  > **Upgrade note (breaking):** clients and compose files that reached the API on port 80 under `/api/` call port 9090 without the prefix.
- **middlewares**: operation and global entries match by plugin name without the `@version` suffix. A spec naming `rate-limit@0.1.0` globally and `rate-limit` on an operation ran both; the operation entry now replaces the global one.

  > **Upgrade note (breaking):** an operation entry that meant to add a second instance of a plugin in the global chain now replaces it; check such operations.
- **middlewares**: a middleware that fails in `on_response` stops the chain, and the request is answered with a 500, as a failure in `on_request` or `dispatch` is. This includes the chain run after a short-circuit, and the WebSocket upgrade, which is refused. On a streamed response, which is already sent, the failure is logged.
- **schemas**: no schema makes the compiler, the data plane or the control plane fetch a URL or read a file: `jsonschema` is built without its retrieval features. Request schemas read the OpenAPI 3.1 and 3.2 dialect URIs as JSON Schema 2020-12. A request schema the gateway cannot build (another `$schema` dialect, a reference outside the spec, an invalid `pattern`) fails compilation with `E1059`, and the data plane refuses to load an artifact holding one.
- **limits**: a YAML document whose aliases make it stand for a value more than 16 times its size (plus 1 MiB) is refused as `E1002`, wherever YAML is read. An artifact may expand to at most 256 MiB when decompressed, archive headers included; the data plane refuses a larger one. A hot reload downloads the artifact as sent, without decompressing it, abandons a download past 256 MiB, and leaves no temporary file behind when a download fails.
- **client addresses**: an IPv4-mapped IPv6 address (`::ffff:10.0.0.1`), as a dual-stack listener sees an IPv4 client, is the IPv4 address it carries. The gateway reports such a peer as `10.0.0.1` to plugins, the WAF and logs; `ip-restriction` matches clients and rules in that form, so a rule like `::/0` no longer covers IPv4 clients, and a range written as `::ffff:10.0.0.0/104` is `10.0.0.0/8`.
- **metrics**: the `method` label is one of `GET`, `HEAD`, `POST`, `PUT`, `DELETE`, `CONNECT`, `OPTIONS`, `TRACE`, `PATCH` and `QUERY`, or `OTHER` for any other method, including one declared under OpenAPI 3.2 `additionalOperations`.
- **data plane**: `barbacane serve` refuses to start unless `BARBACANE_TRUSTED_PUBKEY` pins the Ed25519 public key artifacts are signed with, and then loads only artifacts carrying that key's signature, at startup and on every hot reload. With no key pinned, `--dev` and the new `--allow-unsigned` load unsigned artifacts, with a warning at every load; a pinned key requires its signature whatever the flags. A pinned value that is not a 32-byte hex key is refused at startup. `barbacane dev` follows the `--dev` rule.

  > **Upgrade note (breaking):** **`barbacane serve` without `BARBACANE_TRUSTED_PUBKEY` no longer starts.** Generate a key with `barbacane key generate`, compile with `BARBACANE_SIGNING_KEY` set to it (on the control plane too), and pin its `barbacane key public` output on every data plane. `--allow-unsigned` keeps serving unsigned artifacts.

- **plugins**: a plugin may import the `barbacane` host functions and seven WASI functions from `wasi_snapshot_preview1`: `random_get`, `clock_time_get`, `fd_write`, `sched_yield`, `environ_get`, `environ_sizes_get` and `proc_exit`. A plugin importing anything else fails compilation with `E1043`, which names the import, and the data plane refuses to load an artifact holding one. Such a plugin loaded and failed on its first request.
- **plugin SDK**: `HttpRequest` has `tls`, `endpoints` and `retries` fields and implements `Default`. A plugin that builds `HttpRequest` as a struct literal adds `..Default::default()`.

  > **Upgrade note (breaking):** a custom plugin building `HttpRequest` as a struct literal does not compile until it adds `..Default::default()`.
- **control plane**: the OpenAPI spec describes every operation the API serves, ten of them for the first time (a project's specs, compilations, artifacts, operations and plugins, and `PATCH /specs/{id}/operations`), and is valid OpenAPI 3.1: a nullable field's type is `[T, 'null']` in place of `nullable: true`. Clients generated from the spec see these types.
- **control plane**: `GET /projects/{id}/operations` answers `404` for a project that does not exist, as the project's other sub-resources do.
- **plugins**: only a plugin that receives bodies, a dispatcher or a middleware with `body_access`, has its memory raised to `max_body_size` plus 4 MiB. A middleware without `body_access` keeps its own limit, 16 MiB unless it declares another, whatever `max_body_size` is.
- **wasm runtime**: a plugin's `init(config)` runs once for each plugin and config. What it leaves in linear memory is kept, and every request runs in a new instance started from that memory, so nothing one request writes reaches another. A module whose state after `init` may not all be in memory (one that imports a global, defines more than one mutable global, or changes a table or a passive data segment) runs `init` for each instance. The host functions are linked once per module. Getting an instance of an official plugin takes about 15 µs, where it took about 38 µs. The plugin guide's "Instances and state" section states the contract.
- **YAML**: documents are parsed by serde-saphyr, in safe Rust, in place of `yaml_serde`, whose parser is a translation of libyaml's C. Every crate reads YAML through `barbacane_compiler::yaml`, configured to read documents as libyaml did, and a test holds every YAML and JSON file in the repository to that. Twenty-eight kinds of construct read differently, each listed with its reason in the [migration guide](docs/guide/migrating-to-1.0.md#yaml-is-read-by-a-different-parser). Those a spec can meet: a file that starts with a byte order mark reads as it would without one, where libyaml took the mark for a column and refused a block mapping with more than one key; an alias written after its anchor name is reused resolves to the last node with that name, where it could resolve to another anchor's node; a block scalar (`|`, `>`) that ends the file without a line break gains one; mapping keys spelled differently but equal as integers (`10`, `+10` and `0xA`) are one key, as YAML 1.2 defines key equality, and the last is kept, and so are `1000` and `1_000`, through a serde-saphyr bug; a plain `null`, `~` or empty mapping key refuses the document; a quoted scalar whose continuation lines are not indented past the node that holds it, or are indented with tabs only, refuses the document, as YAML 1.2 requires; and `0X1F`, `0O17` and `0B101` are integers, where they were strings. Quote a key named `null`, indent the continuation lines of a quoted scalar with spaces, and end the file with a line break to keep such a document as it read. The others concern YAML that libyaml refused or read against YAML 1.2: the module reads integers past 64 bits (as floats), nodes with a local tag, `!!null ""`, JSON surrogate pairs, keys in a flow mapping that span lines, and anchor names with punctuation (`&a:b`); it resolves a plain scalar under a tag it does not know as untagged, reads `-.nan` as not-a-number, `1e400` as a float (null in a JSON value), `{?a: 1}` as the key `?a` and `{!t :a}` as the key `:a`, and the lines at column 0 of a block scalar at the top of a document as its text; it keeps U+0085, U+2028 and U+2029 as characters; and it refuses malformed tags, a core tag (`!!int`, `!!bool`, ...) on content of another type or one of the local tags `!seq` and `!map` on a mapping key, a comment with no whitespace before it, a block node not indented past its key, a byte order mark that begins a node, and a plain `-` in a flow collection (`[-]`). Documents that break lines with a bare carriage return read differently too. Reading a large spec takes about 1.2 times as long.
- **artifacts**: the data plane loads every artifact format from the oldest its major version reads to the one it writes, and refuses a newer one with a message to upgrade the data plane, where it said to recompile.
- **CLI**: `barbacane init --fetch-plugins` downloads the plugins from the release of its own version. It downloaded them from the latest stable release, which skips release candidates.
- **error types**: one problem type per meaning. The gateway and the official dispatchers answer an internal failure with `urn:barbacane:error:internal-error`, where the dispatchers and one data-plane path used `urn:barbacane:error:internal`. `ldap-auth` refuses a user in none of the `required_groups` with `urn:barbacane:error:authorization-failed`, as `oauth2-auth` and `oidc-auth` refuse a missing scope, where it used `urn:barbacane:error:forbidden`. `http-upstream` maps a 503 of its own to `urn:barbacane:error:upstream-unavailable`, where it named it `urn:barbacane:error:circuit-open`; it produces none today, and forwards an upstream's 503 as the upstream sent it.

  > **Upgrade note (breaking):** an exact match on an old type no longer matches. Update clients and alerts that match `urn:barbacane:error:internal` to `urn:barbacane:error:internal-error`, `urn:barbacane:error:forbidden` from `ldap-auth` to `urn:barbacane:error:authorization-failed`, and `urn:barbacane:error:circuit-open` to `urn:barbacane:error:upstream-unavailable`.

- **data plane**: the API key a data plane presents to the control plane is read from `BARBACANE_CONTROL_API_KEY` (or `--api-key`), beside `BARBACANE_CONTROL_URL` and `BARBACANE_CONTROL_ADMIN_TOKEN`. The configuration reference lists it and `BARBACANE_CONTROL_URL`.

  > **Upgrade note (breaking):** a data plane given its key through `BARBACANE_API_KEY` sets `BARBACANE_CONTROL_API_KEY` instead.

- **plugin metrics**: each metric a plugin emits through the `telemetry` capability is its own family, `barbacane_plugin_<plugin>_<metric>` (the plugin name's `-` written `_`), and the labels the plugin sends are its Prometheus labels. They were exported as two families, `barbacane_plugin_counter` and `barbacane_plugin_histogram`, labelled `plugin`, `metric` and `labels_json`, the plugin's labels as a JSON string. A metric or label name that cannot appear in Prometheus, labels that are not a JSON object of strings, numbers or booleans, a name another plugin's metric already exports, or a metric used with both types are refused and counted in `barbacane_plugin_metrics_dropped_total` (reasons `invalid_name`, `invalid_labels`, `name_conflict`, `type_conflict`).

  > **Upgrade note (breaking):** a query on `barbacane_plugin_counter_total` or `barbacane_plugin_histogram` reads the plugin's own family, such as `barbacane_plugin_observability_slo_violation_total`.

- **observability**: `barbacane_plugin_observability_slo_violation_total` is labelled `slo_ms` only. It also carried the measured duration as `actual_ms`, a series per distinct latency, which reached the 1,000-series cap. The latency histogram is `barbacane_plugin_observability_latency_seconds`, observed in seconds: `latency_ms` observed milliseconds into buckets made for seconds.

- **barbacane.yaml**: a key the format does not have, at the top level or in a plugin entry, fails with an error naming it, where it was ignored. A plugin entry has `path` or `url`, not both, and `sha256` only with `url`.

  > **Upgrade note (breaking):** a `barbacane.yaml` with a misspelled or unknown key (`spec:` for `specs:`, a stray key in a plugin entry) no longer compiles; fix or remove the key.

- **data plane**: a `BARBACANE_MAX_CONNECTIONS` that is not a whole number from 1 up stops `barbacane serve` at start with a usage error (exit status 2), where it was ignored in favour of 10000; a value above what the gateway can count no longer panics at start. An empty value is the default.

### Deprecated

- **plugins**: the host function `host_time_now`, in favour of `host_clock_now` (`clock::now_ms()` in the SDK), which returns the same clock. A plugin importing it compiles with the warning `E1016` and loads with a warning in the gateway's log. It is removed in 1.2.0 at the earliest.

### Removed

- **ip-restriction**, **rate-limit**: the `trusted_proxies` option. The gateway's `--trusted-proxies` resolves the client address once, for every plugin, the WAF and the audit records, so the plugins read `client_ip` as it hands it to them.
- **plugin SDK**: `resolve_client_ip`. `req.client_ip` is already the address the gateway attributes the request to.

  > **Upgrade note (breaking):** a configuration of `ip-restriction` or `rate-limit` that sets `trusted_proxies` fails compilation with `E1023`; remove the key and list the proxies with the data plane's `--trusted-proxies`. A plugin calling `resolve_client_ip` reads `req.client_ip` instead.

> **Upgrade note (breaking):** specs that dispatch to `ai-proxy`, use an `ai-*` middleware or set `x-barbacane-mcp`, and tooling that used the web interface, need the steps in the [migration guide](docs/guide/migrating-to-1.0.md#removed-features).

- **AI gateway**: the `ai-proxy` dispatcher and the `ai-prompt-guard`, `ai-token-limit`, `ai-cost-tracker` and `ai-response-guard` middlewares, with the `schemas/ai-gateway.yaml` spec fragment, their guide pages, and the `barbacane-ai-regex-*` lint rules. A spec that dispatches to `ai-proxy` or uses one of these middlewares no longer compiles against the official plugins. Scripts that download the ruleset functions must drop `barbacane-validate-ai-regex.js`. The `host_http_stream` plugin capability (ADR-0023) stays.
- **MCP server**: the `POST` and `DELETE /__barbacane/mcp` endpoint, the `x-barbacane-mcp` extension, the E1060 and E1061 warnings, and the `barbacane-mcp-requires-operation-id` lint rule. A spec that still sets `x-barbacane-mcp` compiles with the E1015 unknown-extension warning and serves no MCP endpoint. Scripts that download the ruleset functions must drop `barbacane-mcp-requires-fields.js`.
- **web UI**: the control plane's web interface and the nginx server that served it from the `barbacane-control` image, with the `make ui` and `make dev-tmux` targets. The control plane is managed through its REST API, documented interactively at `/docs`.

### Fixed

- **data plane**: at `SIGTERM`, a relayed WebSocket gets a Close frame `1001` (going away) on both sides, and the drain waits for WebSocket relays and for the middleware `on_response` that runs after a streamed response, within `--shutdown-timeout`. A WebSocket was cut without a close frame when the process exited, and a client that left a streamed response early could leave that `on_response` (an `http-log` entry, for instance) unrun.
- **metrics**: a streamed response is recorded when its body ends, or when the client leaves: `barbacane_response_size_bytes` counts the bytes sent, where it recorded 0, and `barbacane_request_duration_seconds` runs to the last byte, where it stopped at the headers. `barbacane_requests_total` for a streamed response is counted at the same moment.
- **ws-upstream**: a WebSocket upstream the gateway cannot connect to is answered `502` with `urn:barbacane:error:upstream-unavailable`, as the dispatchers answer an unreachable upstream, where it was `500` `internal-error`.
- **control plane**: a compilation interrupted by a stop goes back to `pending` at the next start, and every `pending` compilation is queued again; they stayed `compiling` or `pending` forever. On `SIGTERM` or `SIGINT` the control plane stops accepting connections, closes the data planes' sessions, lets the compilation in progress finish (30 seconds at most), and exits 0, where the signal killed it.
- **control plane**: `POST /init` writes the project name, version and description into `api.yaml` as quoted YAML strings; a name with a newline or a `key: value` added keys to the generated document. The default project, which receives the specs uploaded with `POST /specs`, cannot be deleted (`409`), and a migration re-creates it where it was deleted, since `POST /specs` failed without it.
- **control plane**: the API answers as its OpenAPI document says. Deploying another project's artifact is `404`, where it was `400`; listing the API keys of an unknown project is `404`, where it was `200` with an empty list; `?name=` on `GET /specs` matches part of a name, with `%` and `_` matching themselves, where it had to match the whole name. The document gains the fields the API already returned (`Spec.project_id`, `UploadResponse.warnings`, `DataPlane.artifact_hash` and `drift_detected`, `Compilation.project_id`) and no longer promises a `401` on `/ws/data-plane`, which authenticates in its `register` message.
- **docs**: the README, guides, references, specs and ADRs state the current product: no web UI, AI gateway or MCP references, 29 official plugins listed everywhere (`docker/plugins.yaml` included), `x-barbacane-waf` and the `http-upstream` load-balancing and TLS fields in the extensions reference, the control plane's authentication and environment variables, and a historical note on the specs that describe an earlier design.
- **oidc-auth**: the discovery document and the JWKS are kept in the host cache for `jwks_refresh_seconds` and shared by every request, where each request fetched both from the issuer before verifying its token. The plugin declares the `cache` capability. A token whose `kid` is unknown still triggers one JWKS refresh, at most every 10 seconds across requests.
- **routing**: two templates naming the parameter at the same position differently (`/users/{id}` and `/users/{userId}/orders`) each capture it under their own name; the second was handed the first's name, so its validation refused valid requests with a `400` and its dispatcher found no value for the parameter. A request path that ends inside a longer static template (`/files/archive`, with `/files/{name}` and `/files/archive/latest` declared) matches the parameter template at that position, where it was answered `404`.
- **connected mode**: a data plane downloads the artifact `deploy` announces with its own API key, and the control plane accepts the data-plane key of the artifact's project on `GET /artifacts/{id}/download`, besides the admin token. The download took the admin token only, which a data plane does not hold, so every deployment ended in a failed hot-reload.
- **plugins**: `cache`, `opa-authz`, `http-log` and `observability` declare `body_access`, so they receive the request and response bodies. Without it the host hands a middleware no body: a cache hit answered with an empty body, `include_body` sent OPA no body and gave `http-log` no sizes, and `observability` logged `body_size=0`.
- **streaming**: a response streamed with `host_http_stream` is forwarded to the client as the upstream delivers it and no longer retained in host memory; a client that reads slowly holds the upstream read back, and a client that goes away ends it. The plugin's `host_http_read_result` returns the status and headers. Memory per streamed response is bounded by the chunks in flight, whatever the body size.
- **control plane**: `/ws/data-plane` reads messages of at most 64 KiB, before and after registration, and refuses a registration whose `name` exceeds 128 characters, whose `metadata` exceeds 4 KiB as JSON or whose API key exceeds 256 characters; a heartbeat `artifact_hash` over 128 characters is dropped. The spec states the limits.
- **data plane**: a client's `x-request-id` is kept when it is at most 128 bytes of visible ASCII, and a `traceparent` gives the trace id only when well-formed (W3C version, 32 lowercase hex digits, parent id and flags); otherwise new ids are generated. A plugin's `host_log` message is cut at 4 KiB, flagged `truncated`, and has its control characters replaced by spaces.
- **data plane**: a middleware's `on_request` and `on_response` run as blocking work, like a dispatcher's `dispatch`, so a middleware waiting on a slow backend (an identity provider, OPA, LDAP) holds its own request and no longer a runtime worker and the requests queued on it.
- **data plane**: a request body must arrive within `--keepalive-timeout` seconds (60 by default), the deadline its headers already had; a body still incomplete at the deadline is answered `408` (`urn:barbacane:error:request-timeout`) and the connection is closed. A plugin's `timeout_ms` on an outbound HTTP call is cut to 60 seconds, and a WebSocket `connect_timeout_ms` to 30 seconds, so a plugin cannot hold a host thread past them.
- **data plane**: a failed `accept` on the listener or the admin listener is retried after 100 ms, where the listener spun on the error and the admin API stopped serving `/health` and `/metrics` until restart; a `heartbeat_interval_secs` of 0 from the control plane is read as 1, where it ended the connection task.
- **control plane**: `GET /health` is a liveness probe and makes no database query, where it queried the database on every call and let probes occupy the connection pool; `GET /ready` is the readiness probe, `200` when the database answers and `503` otherwise, with the answer cached for one second.
- **data plane**: only a request shaped as a WebSocket handshake (a `GET` with `Upgrade: websocket`, `Connection: upgrade` and `Sec-WebSocket-Key`) skips body handling; an `Upgrade` header on any other request left its body unread, unvalidated and uninspected. `serve` refuses a plaintext `ws://` control plane link to a host other than loopback, since the link carries the API key, unless `--allow-plaintext-control-plane` is set.
- **control plane**: a refused data-plane registration is answered with one reason, `registration refused`, where the answer said whether the key existed, matched the project or had the scope; the cause is logged. An `artifact_id` a data plane claims, at registration, in a heartbeat or after a download, is recorded only when the artifact belongs to the data plane's project, where any artifact's id was accepted and an unknown one ended the message handling.
- **jwt-auth**: `public_key_pem` and `jwks_url` are refused, where the plugin accepted and ignored them, so an operator who set only one of them got a 401 on every token; `public_key_jwk` is the key, or use `oidc-auth` for JWKS. A key the plugin does not know refuses the configuration. `ES512` is no longer listed as accepted, since the host verifies ES256 and ES384.
- **ldap-auth**: the credential cache fingerprints passwords with an HMAC keyed with the service bind password, where it held their plain SHA-256.
- **data plane**: `serve` refuses an artifact that carries no authoritative plugin capabilities (one compiled with `barbacane_compiler::compile`, without a manifest), where it loaded it with a warning and no capability check: the import check at load is what keeps a plugin to its declared host functions. `barbacane compile` and the control plane always write them. `/__barbacane/specs/openapi` and `/asyncapi` serve documents merged once at load, where every request merged all embedded specs again; `--no-introspection` makes every `/__barbacane/specs*` path answer 404.
- **connected mode**: the deployed artifact is kept as `current.bca` next to the `--artifact` file and loaded in place of it at the next start, where each deployment left an `artifact-<uuid>.bca` behind and a restart served the `--artifact` file; a deployment arriving during a reload waits for it, where it was reported as failed; a hot-reload is observed by the next request on every connection, where a keep-alive connection kept the artifact it was accepted with; heartbeats carry the deployed artifact's id and the requests handled since start, where they carried none and 0.
- **data plane**: the `Server` header is `barbacane`, with no version, and `/__barbacane/health` answers `{"status":"healthy"}` only; the artifact version, the compiler version and the route count are on the admin API's `/health`. The admin listener has the header-read deadline, keep-alive bounds and stream cap of the main one, and serves at most 64 connections at once. A hot-reload compiles the new artifact off the async workers. An artifact whose operations carry an index other than their position is refused at load.
- **data plane**: a `HEAD` request is answered by the operation declared for `GET` on the same path, with no body, where it was 405 unless the spec declared `head`. After `SIGTERM` the listener is closed at once, so a new connection is refused instead of being accepted into the backlog and reset at exit, and both health endpoints answer `503` `{"status":"draining"}` while the requests in flight finish; the admin API serves through the drain, where it stopped at the signal.
- **control plane**: `BARBACANE_CONTROL_ADMIN_TOKEN` must be at least 32 bytes, and `BARBACANE_CONTROL_ADMIN_TOKEN_PREVIOUS` is accepted alongside it during a rotation; every request that changes something is logged at `info` with its method, path and status; deleting a data plane ends its session, where it kept receiving nothing silently; `/docs` loads the description from `/openapi`, and both need no token, where the page pointed at a path that no longer existed behind the token; a plugin registration refuses a name that is not lower-case letters, digits and `-`, a version that is not semantic, or a file that is not a WebAssembly module; an API key refuses an unknown scope or an expiry in the past, and its hash is indexed and unique; a JSON spec is downloaded as `application/json`; the `application/vnd.barbacane.v1+json` content type, set on bodyless responses only, is gone.
- **vacuum ruleset**: `barbacane-no-unknown-extension` accepts `x-barbacane-waf`, so a spec that configures the WAF no longer gets an unknown-extension warning.
- **docker-compose**: the control-plane service passes `BARBACANE_CONTROL_ADMIN_TOKEN`, and compose stops with a message when it is unset, instead of starting a control plane that exits for want of it.
- **specs**: a `$ref` stands for the object it names in OpenAPI request bodies and in AsyncAPI channels, channel messages, operation messages and channel parameters; one that does not resolve is `E1003`. In OpenAPI 3.1 and later, keywords beside a schema's `$ref` apply, as JSON Schema 2020-12 defines; OpenAPI 3.0 and AsyncAPI ignore them. The values of `const`, `enum`, `default`, `example` and `examples` are kept as written. An AsyncAPI 3 channel parameter's `enum` is enforced.
- **AsyncAPI**: an operation's `summary` and `description` are recorded in the artifact's operations, as an OpenAPI operation's are; both were dropped for every AsyncAPI operation.
- **cors**: `*.example.com` matches an origin whose host is one or more labels followed by `.example.com`, so `evilexample.com` does not match.
- **telemetry**: a plugin's `host_metric_counter_inc` and `host_metric_histogram_observe` calls (the `telemetry` capability) record into the gateway's metrics. Plugin instances had no metrics registry, so these calls recorded nothing.
- **docs**: the control-plane guide's examples match the API. They showed `deployment_id`, `current_artifact_id` and a `connected` status, which it does not have.
- **wasm runtime**: `host_http_stream` drops the headers a plugin may not set (`Host`, `Content-Length`, `Transfer-Encoding`, `Connection`, `Keep-Alive`, `Proxy-Connection`, `Upgrade`, `TE`, `Trailer`), as `host_http_call` does. It forwarded every header a plugin set.
- **CLI**: the example spec `barbacane init` writes answers `GET /users/{id}` with the requested id, where it answered `"{id}"`, and the `.gitignore` it writes ignores `*.pk8` signing keys.

## [0.12.6] - 2026-12-07

Dependency updates for advisories published since 0.12.5. Three Wasmtime advisories reach the gateway through a plugin crafted for them.

### Security

- **wasm runtime**: Wasmtime 48.0.11, for RUSTSEC-2026-0633 to RUSTSEC-2026-0643 and RUSTSEC-2026-0646 to RUSTSEC-2026-0648. Three reach the gateway through a plugin crafted for them: two Cranelift miscompilations of very large functions (more than 2^24 spill slots, or jumps near 2 GiB of machine code), which can give the plugin the gateway process's memory, and loop-invariant code motion, which let a plugin compute more than its fuel limit counts; the per-call time limit (100 ms by default) still stopped it. The others do not: six are in the component model, which the gateway does not load; two need host call hooks, which it does not build; one needs a host function that re-enters WebAssembly on another stack, and none does; one is in the host API for GC references, which it does not call; and the missing Spectre guards on `memory.copy` and `memory.fill` concern explicit bounds checks, where the gateway uses Wasmtime's default of guard pages on 64-bit hosts.
- **dependencies**: serde_json 1.0.157, for RUSTSEC-2026-0649 and RUSTSEC-2026-0650. A JSON document that nests documents behind the key `$serde_json::private::RawValue` escapes the nesting limit and can overflow the parser's stack, aborting the process. The key is special only with serde_json's `raw_value` feature: the gateway is built without it, so no request reaches it; the control plane builds it (for axum and sqlx), and accepts JSON only from clients it has authenticated, with the admin token or a data plane's API key. RUSTSEC-2026-0649 concerns deserializing a `RawValue` from a `Map`, which Barbacane does not do.
- **dependencies**: RUSTSEC-2026-0620 (curve25519-dalek 4.1.3, through async-nats) is ignored: only the AVX-512 backend is affected, which 4.x selects when built with nightly, and every build uses stable. The fix needs ed25519-dalek 3, which async-nats's `nkeys` does not take yet.

## [0.12.5] - 2026-11-23

Dependency updates for advisories published since 0.12.4. None of them reaches Barbacane 0.12.

### Security

- **wasm runtime**: Wasmtime 48.0.9, for RUSTSEC-2026-0566 to RUSTSEC-2026-0573. None of them reaches the gateway: two are in `wasmtime-wasi` and `wasmtime-wasi-http`, which it does not build, and one in the component model, which it does not load; two abort builds without the `threads` or `gc` feature, and it builds both; one is a panic in `Caller::get_module_export`, which it does not call; one needs a host function that hands the guest a GC reference, and none does; one needs a GC heap reservation that is not a multiple of the page size, and it configures none.
- **dependencies**: tar 0.4.46 and rand 0.8.6. tar 0.4.45 applied a PAX header to the extension header after it rather than to the file, so a crafted archive lists different members under tar-rs than under other tar readers (GHSA-3pv8-6f4r-ffg2). Barbacane opens a `.bca` only with tar-rs, so its own readers agree; a review of the archive with another tool could miss a member. rand 0.8.5 is unsound when a custom `log` logger draws from `thread_rng` (GHSA-cq8v-f236-94qc); Barbacane builds rand 0.8 without its `log` feature. Neither advisory has a RustSec id, so `cargo deny` does not report them.
- **dependencies**: url 2.5.9, for RUSTSEC-2026-0592: `Url::origin()` overflows the stack on a deeply nested `blob:` URL. Neither Barbacane nor any crate in its tree that uses `url` calls `Url::origin()`.

## [0.12.4] - 2026-11-06

Security fixes and dependency updates. Wasmtime moves to 48.0.8: on aarch64, a plugin could make the host jump to arbitrary code (RUSTSEC-2026-0379). A `.bca` is read once and every member is checked against its manifest before use, and the control plane checks plugin capabilities the way `barbacane compile` does. Auth plugins and `acl` keep group names containing commas whole, which changes how `x-auth-consumer-groups` writes `,` and `%`. `response-transformer` refuses a response whose fields cannot be removed, and its body pointers must start with `/`, so a spec that compiled under 0.12.3 can be refused: compile yours before upgrading a running gateway. The artifact format version does not change.

### Security

- **wasm runtime**: Wasmtime is upgraded from 48.0.5 to 48.0.8. RUSTSEC-2026-0379: on aarch64, Cranelift compiled a large `br_table` so that a plugin could make the host jump to arbitrary code; the `linux/arm64` images and the aarch64 binaries were exposed to any plugin they loaded. RUSTSEC-2026-0364 (exception tags left host data unaligned) and RUSTSEC-2026-0359 (stack overflow dropping a long chain of recursive GC types) concern features the gateway leaves on, exceptions and GC. The other advisories fixed by these releases are in the component model, which the gateway does not load, or need `i31`/`nullref` arguments on host-to-guest calls, which it does not make.
- **TLS**: rustls 0.23.46, rustls-webpki 0.103.16 and webpki-roots 1.0.11. They fix `Debug` output exposing session secrets, unauthenticated ServerHello downgrading later connections to classical key exchange, up to 1 GiB allocated for Brotli certificate decompression before authentication, data sent to the outer server after an ECH rejection, and certificate verification accepting distrusted intermediates (RUSTSEC-2026-0346 to -0349, -0381, -0382).
- **tokio**: 1.54.1, for `AsyncFd` constructors violating I/O safety (RUSTSEC-2026-0386).
- **zstd**: zstd-sys 2.1.2 (RUSTSEC-2026-0410). RUSTSEC-2026-0391, -0398 and -0403, in zstd 0.13 and zstd-safe 7, are ignored in `deny.toml`: rskafka and Wasmtime's cache still require zstd 0.13, and the gateway reaches none of the affected code (Kafka records are produced uncompressed and never consumed, the Wasmtime cache is off, and zstd-safe is built without `seekable`).
- **tests**: p256 0.14 in the test crate, so crypto-bigint 0.7 replaces 0.5 (RUSTSEC-2026-0387). The gateway does not use it.

### Changed

- **dependencies**: YAML is read and written with `yaml_serde`, the YAML Organization's continuation of `serde_yaml`, in place of the deprecated `serde_yaml` 0.9. Its parser `libyaml-rs` replaces `unsafe-libyaml`, which is unmaintained (RUSTSEC-2024-0449). Both are the same translation of libyaml, so documents parse as before.
- **artifacts**: the data plane reads a `.bca` once and checks every member (routes, specs, plugins, WAF rules) against the checksums `artifact_hash` covers before using any of it. A duplicate, unlisted or missing member is refused, and a plugin is read only from `plugins/<name>.wasm` under its recorded checksum. The compiler refuses two specs with the same file name (E1058), since the artifact stores specs by file name.
- **control plane**: compilations read each plugin's capabilities from the manifest embedded in its WASM and mark the artifact capability-enforced, so the data plane checks control-plane builds the same way as `barbacane compile` builds. A plugin without an embedded manifest is refused (E1041). Secret config fields from the embedded schema now produce the plaintext-secret warning (E1070) in control-plane builds too.
- **response-transformer**: with `body.remove` configured, a response whose body is not JSON, or a `remove` pointer that does not parse, is answered `502` (problem+json, type `urn:barbacane:error:response-transform-failed`). `body.allow_non_json: true` passes a body that is not JSON through unchanged, for upstreams that also return other content types. Every body pointer (`add` and `rename` keys, `rename` targets, `remove` items) must start with `/`, so a config with one that does not fails compilation with `E1023`.

### Fixed

- **WAF**: the libinjection classifiers follow libinjection 4.0.1 ([`barbacane-libinjection`](https://crates.io/crates/barbacane-libinjection) 0.1.2). `@detectSQLi` flags a number with an empty exponent, as in `1' or 1.e(1)`, which MySQL ignores, and reads `LIKE (` after an operand as an operator rather than a function call. `@detectXSS` checks attributes after a 0xFF byte, which had ended tokenizing, and uses upstream's list of 432 event-handler attributes (145 added, 11 removed). The OWASP CRS v4.9.0 regression results are unchanged.
- **ldap host function**: `host_ldap_bind` refuses an empty password as `invalid_credentials` without contacting the directory. A DN with an empty password is an unauthenticated bind (RFC 4513 §5.1.2), which a directory may accept without checking the DN. `ldap-auth` already refused it; the host now does for every plugin.
- **auth plugins and acl**: a group name containing a comma, such as an LDAP DN or a single-group claim value, stays one group. In `x-auth-consumer-groups` and `auth.groups` a name's `,` is written `%2C` and its `%` is written `%25`, and `acl` decodes them, so its rules match whole group names. Names without either character are unchanged. An upstream that reads `x-auth-consumer-groups` and has groups with commas must decode the two escapes.
- **control plane**: revoking a data-plane API key ends the WebSocket sessions registered with it: each receives `disconnect` and the socket closes. Sessions also recheck their key at the heartbeat interval, so an expired key, or one revoked through another control-plane instance, ends them as well.
- **spec endpoint**: `/__barbacane/specs/{file}` reads a spec with the compiler's parser, so YAML and JSON are accepted whatever the file name, and strips the `x-barbacane-*` extensions. A spec that cannot be parsed is answered `500` and logged.
- **mock**: placeholder values are encoded for the configured `content_type`: as the inside of a JSON string for `application/json` and `+json` types, as HTML text for any other type.

## [0.12.3] - 2026-10-13

Wasmtime moves to 48.0.5 for five advisories. Two reach the gateway: a plugin could run past its fuel budget, or corrupt the GC heap using GC references and exceptions. A response to a request carrying `Authorization` is no longer cached unless the upstream allows a shared cache to reuse it, and responses `rate-limit` lets through now carry the documented `X-RateLimit-*` headers. A plugin configuration with an unknown key inside a nested object, such as `request-transformer`'s `headers`, now fails compilation with `E1023` instead of being ignored, so a spec that compiled under 0.12.2 can be refused: compile yours before upgrading a running gateway. The MSRV is 1.95. No artifact change: 0.12.x artifacts load as they are.

### Security

- **wasm runtime**: Wasmtime is upgraded from 47.0.4 to 48.0.5 for RUSTSEC-2026-0315 (GHSA-m63x-6p34-q65x). With fuel metering and Cranelift, both of which the gateway uses, a plugin containing `call_ref` or `try_table` could drop the fuel its callees consumed and run for exponential time on linear fuel. RUSTSEC-2026-0316, in the component-model `Val` API, is fixed by the same release; the gateway loads core modules and does not use that API.
- **wasm runtime**: the same upgrade fixes RUSTSEC-2026-0326 (GHSA-hw8m-q44c-ggrf). A GC reference live across a `try_call` could be left unrooted, so a plugin using GC references and exceptions, both enabled by default since Wasmtime 47, could corrupt the GC heap and execute incorrectly. RUSTSEC-2026-0325 and RUSTSEC-2026-0327, fixed by the same release, are in component validation and the component-model async ABI; the gateway loads core modules.

### Added

- **request-transformer**: `skip_if_empty: true` skips an `add` or `set` (headers, query parameters, body) whose value references a variable that resolves to an empty string, absent values included. `Authorization: "Bearer $cookie.sso_token"` under `set` then sends no header for a request without the cookie, instead of `Bearer `. Values without variables are always written, and the option is off by default.

### Changed

- **plugin config**: the nested objects of `request-transformer` (`headers`, `querystring`, `path`, `path.replace`, `body`), `response-transformer` (`headers`, `body`) and the `kafka` and `nats` `ack_response` reject unknown keys, so a key in the wrong place (such as `skip_if_empty` under `headers`) fails compilation with `E1023` instead of being ignored. A test requires every object schema in a plugin's `config-schema.json` to state `additionalProperties`; `jwt-auth`'s `public_key_jwk` stays open, as a JWK may carry other members.
- **MSRV**: the minimum supported Rust version is 1.95, required by Wasmtime 48. The Docker images build with `rust:1.95`.

### Fixed

- **wasm runtime**: initialising a plugin gives the config write a fresh fuel and time budget. The plugin's `alloc` ran on what instantiation had left, so a slow instantiation (a loaded host, an instrumented build) could fail it and the route answered `500`. A failing `alloc` now names its cause (out of fuel, timeout, or the trap) instead of only `alloc failed`.
- **docs**: the transformation guide gives the order request-transformer applies header operations in (remove, rename, set, add; query and body: remove, rename, add). It listed add first.
- **cache**: a response to a request carrying `Authorization` is no longer stored unless it allows a shared cache to reuse it (`public`, `s-maxage` or `must-revalidate`, per RFC 9111 §3.5), or the middleware varies on `authorization`. An upstream returning a user-specific response without `Cache-Control` could have it served to other users. `Cache-Control` directives are now matched by name, so an extension such as `x-private-hint` no longer prevents caching. The caching guide now describes what the middleware does: `max-age` and `no-cache` are not interpreted, and the query string is part of the key.
- **rate-limit**: allowed responses carry the `X-RateLimit-Policy`, `X-RateLimit-Limit`, `X-RateLimit-Remaining` and `X-RateLimit-Reset` headers, as documented. They were set only on the request forwarded to the upstream, so clients never received them. With stacked instances, the response reports the policy with the fewest requests remaining, and a `429` from one of them carries only the rejecting policy's `RateLimit` headers. The plugin now declares the `context_set` capability.
- **oidc-auth**: an empty `issuer_override` means unset, so the issuer from the discovery document is expected. It was taken as the expected issuer itself, so every token was refused with `invalid_token`. An `env://` reference to a variable set but empty resolves to exactly that.
- **vacuum ruleset**: `barbacane-auth-opt-out-explicit` is removed. It reported every operation that set its own `x-barbacane-middlewares` without an auth plugin as dropping auth, but operation middlewares are merged with the global ones, so those operations keep the global auth; only `x-barbacane-middlewares: []` removes it. `barbacane-auth-opt-out.js` is still published and reports nothing, so download scripts that list it keep working. The vacuum guide's download loops now list the functions the ruleset uses; the CI example named `barbacane-no-duplicate-middlewares`, which does not exist.

## [0.12.2] - 2026-09-28

Uploads through the `s3` dispatcher larger than about 750 KB are stored instead of failing with 500: plugins can now hash request bodies on the host, where it costs no fuel. A request that fails inside the gateway is now logged with its cause and its request ID, outside dev mode too. `barbacane compile` inside the standalone and control images can fetch plugins by URL. No artifact change: 0.12.x artifacts load as they are. The new `s3.wasm` declares the `hash` capability, so it needs a 0.12.2 gateway; an older `s3.wasm` keeps working on this one.

### Added

- **plugins**: a `hash` capability and host function, `host_sha256(data_ptr, data_len, out_ptr) -> i32`, computing the SHA-256 of a range of plugin memory on the host. The SDK wraps it as `hash::sha256` and `hash::sha256_hex`. Hashing in WASM costs fuel for every byte while a call's budget does not grow with the request body, so a plugin hashing a body of more than a few hundred kilobytes ran out of fuel.

### Fixed

- **s3**: uploads larger than about 750 KB failed with 500. SigV4 signs the payload hash, which the dispatcher computed in WASM until the call ran out of fuel. The hash is now computed by the host, and uploads up to `--max-body-size` are signed and stored. The plugin declares the new `hash` capability, so this `s3.wasm` needs a gateway of this version or later.
- **observability**: a request that fails inside the gateway (a plugin trap, a plugin that cannot be instantiated, output that does not parse) is logged at `error` with its cause. The cause was returned to the caller in dev mode and otherwise dropped, so a 500 outside dev mode left no trace. A dispatch failure names its plugin. Every log line of a request carries its `request_id` (the `x-request-id` the caller gets back) and `trace_id`, at any log level.
- **plugins**: a trap reports its cause. Running out of fuel says so and states the budget, a missed deadline is reported as a timeout, and other traps keep wasmtime's full cause instead of only the backtrace header.
- **images**: `barbacane compile` works inside the standalone and control images when the manifest fetches plugins by URL. Both images set `HOME` to a directory they never created, and the compiler caches downloaded plugins under it, so the compile failed with `failed to create plugin cache directory /home/barbacane/.barbacane/cache/plugins: Permission denied`. The bundled `/etc/barbacane/plugins.yaml` loads plugins from local paths and was not affected.

## [0.12.1] - 2026-09-25

A spec that reads a plugin setting from the environment compiles again. 0.12.0 began validating plugin configuration at compile time (`E1023`) and judged `env://` and `file://` references as if they were the values they stand for, so a `ws-upstream` URL given as `env://NAME` was refused. No artifact change: 0.12.0 artifacts load as they are.

### Fixed

- **compiler**: a plugin configuration value given as a runtime reference (`env://`, `file://`) is no longer refused by `E1023` for not looking like the value it stands for. The value is resolved when the gateway loads the artifact, so its content cannot be checked at compile time. A `ws-upstream` dispatch reading its `url` from `env://` failed the compile against the plugin's `^wss?://` pattern; an `http-upstream` one passed only because `env://NAME` happens to be a valid URI. A reference is still refused where the schema admits no string: a number or an object, or an `enum` or `const` of numbers. `vault://`, `aws-sm://` and `k8s://` get no exemption, since the gateway refuses them at startup.

## [0.12.0] - 2026-09-24

Headline: the model 0.11.0 introduced, where a document declares the headers and security schemes an operation accepts, now covers AsyncAPI as well as OpenAPI and is checked against what the plugins in the chain actually read. Separately, a document's schema definitions are held once for the whole document rather than once per schema, so a published spec that needed gigabytes to parse now needs a fraction of that.

> **Upgrade note (breaking):** **all pre-0.12 `.bca` artifacts must be recompiled.** Schema definitions move into a pool held once in `routes.json`, so the file changes shape and its checksum is bound into `artifact_hash`. The artifact format version is now **7** and the data plane compares it, so a stale artifact is refused by version, with a message naming the recompile rather than failing the integrity check. Recompile with 0.12.0 (`barbacane compile`); re-sign signed artifacts (`BARBACANE_SIGNING_KEY`).
>
> **A document that compiled under 0.11.0 can be refused.** Two new checks report a pairing that previously failed only once the gateway was running: a plugin configuration the plugin's own schema rejects (`E1023`), and an operation pairing an authentication plugin with a security requirement whose scheme types it does not read (`E1032`).
>
> **AsyncAPI documents are checked as OpenAPI ones already were.** An operation now inherits the security its servers declare, so `E1057` and `E1032` apply to AsyncAPI for the first time and can refuse a document that compiled before. Compile yours before upgrading a running gateway.
>
> **What reaches your upstream changes in two places.** An AsyncAPI operation forwards the credential its server declares, which was previously dropped at ingress, and every operation forwards the headers a browser sends unasked (`referer`, the `sec-fetch-*` set, the `sec-ch-ua*` client hints, `dnt`, `sec-gpc`, `priority`) without declaring them. Both are corrections, but an upstream that came to rely on their absence will see them.

### Added

- **compiler**: a plugin configuration is validated against the JSON Schema the plugin publishes, and a configuration the schema rejects fails the compile (`E1023`). The code was specified in SPEC-001 and implemented nowhere, so a configuration the plugin itself refuses compiled cleanly and then failed at load: the plugin returned an error from `init` and the data plane answered 500 on every request through that operation. Validation is skipped for an operation that names no `config`, since the plugin applies its own defaults, and for a plugin bundled without its schema, which `E1071` already reports.
- **compiler**: an authentication plugin declares the security scheme types it reads, as `implements` in its `plugin.toml` (`apiKey`, `http:<scheme>`, `oauth2`, `openIdConnect`). An operation pairing the plugin with a requirement naming none of them is refused (`E1032`). Schemes the connection carries take no part in the match, since no middleware reads one off a request. Both halves of such a pairing are valid on their own, so nothing caught it before and the first sign was a 401 on every call. A plugin declaring no list is exempt, so a third-party plugin compiles as before. The reverse case, an operation requiring a credential with no authentication plugin in its chain, is a warning (`E1033`): the credential is forwarded and the request reaches the upstream unauthenticated, though the upstream may be the one checking it.

### Changed

- **compiler**: schema definitions are held once per document instead of once per schema. Resolution already shared a definition between the references inside one schema, but each schema started a fresh set, so a definition many operations reach was copied into every one of them. Parsing Stripe's published document needed 5.67 GB for 7.7 MB of JSON: its `error` schema is referenced once per operation, 594 times, and reaches most of a 1454-component graph. It now needs 0.09 GB. The pool is stored once in `routes.json` and the data plane attaches to each schema only the definitions that schema reaches, so `ARTIFACT_VERSION` is 7 and an artifact must be recompiled for a gateway that reads it.

### Fixed

- **control plane**: a compilation no longer blocks the tokio worker that started it. `barbacane_compiler::compile` is synchronous throughout, and the worker called it directly from an `async fn`, so reading and parsing the specs, compiling every schema validator, hashing the plugin binaries and writing the archive all ran on the runtime thread polling that task. While one compilation ran, that thread could serve no API request, no database work and no other compilation. It now runs on the blocking pool.
- **test harness**: `TestGateway` drains the gateway's stdout and stderr as it runs and prints them when an assertion fails, so a failing test reports the cause the gateway logged rather than a status alone. The streams were piped and read only when the child had already exited during startup, so anything a running gateway logged sat in an undrained pipe until `Drop` killed the process and closed it. `TestGateway::log()` exposes the same output to a test that wants to assert on it.
- **compiler**: an AsyncAPI operation inherits the security requirement its servers declare, so a credential the document names reaches the upstream instead of being dropped at ingress. AsyncAPI puts `security` on the server rather than the operation, and the parser read neither `servers` nor `channels.<name>.servers`, so every generated operation was anonymous and a `httpApiKey` header declared on a server contributed nothing to the allowlist. Each server's schemes are alternatives, a channel narrowed with `servers:` inherits only from those, and one that is not is reachable on all of them. A scheme declared inline on a server is registered under a synthesized name, since the allowlist is keyed on names. `E1057`, `E1032` and `E1072` now apply to AsyncAPI operations as they already did to OpenAPI ones.
- **compiler**: `E1072` no longer fires when an operation offers several credential headers as alternatives and the plugin reads one of them. It compared the configured header against each scheme header in turn, so a requirement with more than one alternative warned about every header the plugin did not read, which is every AsyncAPI operation on a channel reached through more than one server.
- **data plane**: the headers a browser sends unasked reach the upstream without being declared: `referer`, the `sec-fetch-*` set, the `sec-ch-ua*` client hints, `dnt`, `sec-gpc` and `priority`. They describe the request rather than the caller, which is why `user-agent`, `accept-language` and `origin` were already in the baseline. The fetch-metadata set is the one that mattered: an upstream uses it to reject cross-site requests, so dropping it silently removed a defence the upstream believed it had. It also made `serve --dev` unusable, naming eight headers on every browser request that no operation should ever declare, which buried the ones an author had to act on.
- **data plane**: `barbacane serve` exits 0 on `SIGTERM` instead of panicking and exiting 101. The plugin host builds a NATS publisher, a Kafka publisher and an LDAP client whatever the artifact contains, each carrying its own tokio runtime, and dropping a runtime inside an async context is a panic. Every clean shutdown therefore looked like a crash to a supervisor: restart backoff, crash-loop counters and alerts fired on an ordinary stop. The same panic fired when startup failed after the artifact loaded, for instance on a taken port, burying the real cause and making a configuration error indistinguishable from a crash by exit code.
- **compiler**: `compile` resolves a URL-sourced plugin instead of panicking. `reqwest::blocking` refuses to run inside a tokio runtime, on construction and on every request, and `compile` runs inside one, so a manifest with a remote plugin could not be compiled at all from a dev-profile build. The download now runs on a thread of its own.
- **data plane**: `barbacane serve` and `barbacane dev` report the address they bound rather than the one they were asked for, and the control plane does the same. The two differ when the port is `0` and the operating system chooses: the line read `127.0.0.1:0`, which names nothing listening. The admin API is bound before it is announced, for the same reason.

## [0.11.0] - 2026-09-17

Headline: a request now carries only the headers its operation admits, so the document describes what an upstream receives and not only what a client may send. Specs that could not be compiled at all now can, including any with a recursive schema.

> **Upgrade note (breaking):** **all pre-0.11 `.bca` artifacts must be recompiled.** Each operation records the request headers it accepts and the data plane forwards only those, so `routes.json` changes shape and its checksum is bound into `artifact_hash`, which the data plane verifies on load. The artifact format version is now **6**, and the data plane compares it, so a stale artifact is refused by version with a message naming the recompile rather than failing the integrity check. Recompile every artifact with 0.11.0 (`barbacane compile`); re-sign signed artifacts (`BARBACANE_SIGNING_KEY`).
>
> Two changes need a look at your specs before you upgrade: a header the document does not describe no longer reaches your upstream, and an operation running an authentication middleware must declare the security scheme carrying its credential. Both carry their own upgrade note below.

### Added

- **wasm**: `ldap` capability with three host functions, `host_ldap_bind`, `host_ldap_search` and `host_ldap_read_result`, backed by a native LDAP client (`ldap3` with rustls on aws-lc-rs, no new TLS stack). Credential binds run on a fresh connection each time; service-account search connections are pooled per plugin, URL and bind identity (32 per plugin, 256 in total, least-recently-used eviction, liveness-checked). A password crosses a plaintext `ldap://` connection only when the request sets `allow_plaintext` (`plaintext_refused` otherwise). Directory egress goes through the plugin SSRF guard (`BARBACANE_ALLOW_INTERNAL_EGRESS`), plaintext connections are pinned to the vetted address, StartTLS fails closed, and searches are capped at 1000 entries / 1 MiB while entries stream in. Results carry a stable `code` (`invalid_credentials`, `connection_failed`, `timeout`, ...) so an auth plugin can map rejected credentials to 401 and directory failures to 502. Decision record: ADR-0032, which supersedes ADR-0028.
- **plugins/ldap-auth**: LDAP / Active Directory authentication middleware. `Authorization: Basic` credentials are verified by locating the user entry with a service-account search (`user_filter`, `{username}` escaped per RFC 4515) and binding as that entry; groups come from `memberOf` or a configurable group search and are emitted as `x-auth-consumer-groups` for `acl`. Sets `x-auth-consumer`, `x-auth-user`, `x-auth-dn`; strips `Authorization`; answers 401 with a Basic challenge (identical for unknown user and wrong password), 403 when `required_groups` is not met, 503 when the directory is unavailable. Verified and rejected credentials are cached for `cache_ttl_seconds`; empty passwords are rejected without a bind; a password is sent over plaintext `ldap://` only with `allow_plaintext: true`. Integration-tested against a glauth directory in CI.
- **plugin-sdk**: `barbacane_plugin_sdk::ldap` wraps the LDAP host functions with typed `Connection` / `SearchRequest` / `Entry` types, maps host result codes to `LdapError`, and provides `escape_filter_value` (RFC 4515) and `escape_dn_value` (RFC 4514).
- **cli**: `barbacane dev` accepts the request-limit and log-format flags of `serve` (`--max-body-size`, `--max-headers`, `--max-header-size`, `--max-uri-length`, `--log-format`), so a dev loop that uploads files larger than 1 MiB no longer needs the separate compile-then-serve cycle (#177).

### Changed

- **data plane**: a request carries only the headers its operation admits. The baseline every operation accepts (message framing and negotiation, CORS, tracing, the WebSocket handshake, and the proxy chain as it arrives), plus the `in: header` parameters the operation declares, `cookie` when it declares an `in: cookie` parameter, the credential header named by its security scheme, and the headers a plugin in its chain reads. Everything else is dropped before any plugin or upstream sees it, so the spec describes what an upstream receives rather than only what a client may send. Decision record: ADR-0033.

  > **Upgrade note (breaking):** **a header not described by the spec no longer reaches your upstream.** Declare it as an `in: header` parameter on the operation, on the path item, or through `components/parameters`, for it to travel. `authorization` is not in the baseline: it travels because the operation's `security` requirement names a scheme carrying it, and for no other reason. `cookie` travels only when the operation declares an `in: cookie` parameter. Dropped headers are counted by `barbacane_request_headers_dropped_total`, and `serve --dev` logs each one by name, so a first run against an existing spec shows exactly what to declare.

- **compiler**: `E1057` refuses an operation that runs an authentication middleware without naming the security scheme carrying the credential. A plugin's `plugin.toml` states its family in a new `category` field, and `authentication` is the one the compiler acts on, so a third-party auth plugin behaves the same way without the compiler knowing its name. `category` also carries the grouping the middleware guide documents.

  > **Upgrade note (breaking):** **an operation running `basic-auth`, `jwt-auth`, `apikey-auth`, `oauth2-auth`, `oidc-auth` or `ldap-auth` must now declare a `security` requirement** naming a scheme defined under `components.securitySchemes`, on the operation or at the root. Attaching the middleware through `x-barbacane-middlewares` alone described the operation as anonymous while requiring a credential, so nothing admitted the credential header and generated documentation and clients were wrong about it. The compile error names the operation and the plugin. An operation deliberately outside the chain keeps `x-barbacane-middlewares: []` and takes no requirement.

  > **Note for plugin authors:** a plugin's manifest and config schema are embedded in its `.wasm` at build time, so rebuild the plugin after editing either for the compiler to see the change.

- **plugins**: `config-schema.json` is embedded in the `.wasm` by the SDK macros, as `plugin.toml` already was. The schema carries the annotations naming the request headers a plugin reads, and it was only ever read from a file beside the binary, which neither the container image nor the release download ships. Compiled from those, an operation lost every header its plugin's configuration names: a `rate-limit` partitioned on `header:x-client-id` admitted no such header, so the gateway limited every caller in one bucket instead of per client, silently. The schema now travels inside the binary, so the compiler reads it from a container holding only the `.wasm`, from a release download, and from a URL-sourced plugin, which could never supply one before. Plaintext-secret detection (`E1070`) reaches all three for the same reason, and the control plane reads both the schema and the category out of the binary its registry stores.

- **compiler**: the security scheme decides where a credential travels and the plugin reading it follows, so an `apiKey` in the query string satisfies the requirement and admits no header. `E1072` warns when a scheme names one header and the plugin's configuration names another, since the document is the contract.

### Fixed

- **plugins/rate-limit**: `partition_key: "context:<key>"` now reads the request context (`host_context_get`). It previously used the key name itself as the partition, so `context:auth.sub` rate-limited every caller in one bucket named `auth.sub`. Requests without the context value share one `unknown` bucket, as a missing header does (#180).
- **plugins (auth)**: `basic-auth`, `apikey-auth`, `jwt-auth`, `oauth2-auth`, `oidc-auth` and `ldap-auth` now publish the verified identity in the request context as `auth.sub` and `auth.groups` (when the identity has groups), alongside the `x-auth-*` headers, so `context:auth.sub` and `context:auth.groups` work as documented for `rate-limit`, `request-transformer` and `opa-authz` input mappings. The SDK gains `barbacane_plugin_sdk::context` (`get`, `set`, the `AUTH_SUB` / `AUTH_GROUPS` keys, and a thread-local store on native targets for tests).
- **metrics**: counter names no longer carry a doubled `_total` suffix. Every counter was registered with an explicit `_total`, and the OpenMetrics encoder appends `_total` to counters, so they were exported as `barbacane_*_total_total` (for example `barbacane_requests_total_total`, `barbacane_waf_blocked_total_total`). They now export the correct single-suffix names (`barbacane_requests_total`, `barbacane_waf_blocked_total`, and so on).

  > **Upgrade note (dashboards):** any Prometheus query, alert, or dashboard that referenced a `barbacane_*_total_total` series must be updated to the single-`_total` name. This affects all 13 gateway counters (`requests`, `connections`, `waf_matched`, `waf_blocked`, `waf_allowed`, `waf_response_body_skipped`, `waf_audit`, `validation_failures`, `middleware_short_circuits`, `dispatch_errors`, `wasm_traps`, `deprecated_route_requests`, `plugin_metrics_dropped`). Histograms and gauges are unaffected.

### Security

- **wasm**: LDAP `ldaps://` and StartTLS connections are opened to the address vetted by the SSRF guard, closing the DNS-rebinding window between resolution and connect that plaintext connections already had closed. The socket is handed to `ldap3` with the URL, so SNI and certificate validation still use the hostname.
- **wasm**: NATS refuses the servers a broker advertises in `INFO.connect_urls`. They entered the reconnect pool without passing the SSRF guard, so a broker could steer a reconnect at an internal address. A `tls://` server is still reached by hostname: `async_nats` derives the TLS server name from the address it is given, and an IP literal suppresses SNI, so pinning the address would break a broker that selects its certificate by SNI.
- **data plane**: client-supplied `x-auth-*` request headers are dropped before the middleware chain runs. Auth plugins set `x-auth-consumer-groups` only when the identity has groups, so a caller authenticated as a user without groups could previously send `x-auth-consumer-groups: admin` and satisfy `acl`. The `x-auth-*` namespace now belongs to auth plugins only.

## [0.10.0] - 2026-09-12

Headline: the WAF now inspects responses (CRS phases 3 to 5) and writes a per-transaction audit log, and request transformers can read cookies.

> **Upgrade note (breaking):** **all pre-0.10 `.bca` artifacts must be recompiled.** The manifest now binds two new WAF policy fields (`max_response_body`, `audit`) into `artifact_hash`, and the data plane recomputes and verifies `artifact_hash` on load unconditionally, so an artifact built before 0.10 fails with `artifact integrity check failed`. Recompile every artifact with 0.10 (`barbacane compile`); re-sign signed artifacts (`BARBACANE_SIGNING_KEY`). The artifact format version is now **5**.

### Added

- **WAF**: response-phase inspection (CRS phases 3, 4 and 5). Phase 3 (response headers) runs on every path including streaming; phase 4 (response body) runs on a buffered body at or under a configurable `max_response_body` cap (default 1 MiB), while a streamed or oversized body has its headers inspected and its body skipped and counted in `barbacane_waf_response_body_skipped_total`; phase 5 (logging and correlation) runs on every transaction, including a blocked one. `thresholds.outbound` is now live (it scored nothing before, because response phases were not evaluated). A WebSocket upgrade has no response phases.
- **WAF**: per-transaction audit logging. One structured record per inspected transaction on the `waf.audit` tracing target, carrying the request id, client address, method, path, the rules that matched (id, message, logdata, tags, matched variable), the inbound and outbound anomaly scores, the verdict, and the response status. Controlled by `x-barbacane-waf.audit`: `off`, `relevant-only` (default; only blocked or rule-matching transactions, the CRS crs-setup default), or `on`. `nolog` rules are excluded, as in the ModSecurity audit log. Records written are counted by `barbacane_waf_audit_total`.
- **plugins/request-transformer**: variables can read request cookies with `$cookie.<name>` (RFC 6265, case-sensitive names, quoted values unwrapped), and `$`-variables now interpolate when embedded in a larger string rather than only as a whole value.

### Changed

- **WAF**: the engine ([`barbacane-waf`](https://crates.io/crates/barbacane-waf)) is now a crates.io dependency (0.1.1) rather than a git pin.
- **CI**: the pipeline is faster: coverage moved off the per-PR path (full coverage runs on `main` and nightly), and integration tests are sharded. Unit-test coverage was also raised (validator ~96%, `waf.rs` ~88.5%).

### Fixed

- **WAF**: the HTTP/2 `:authority` pseudo-header is exposed as a `Host` header, so CRS Host rules (for example 920280, missing Host) evaluate correctly on HTTP/2 requests instead of always seeing an absent Host.

## [0.9.0] - 2026-09-11

Headline: the WAF's libinjection classifiers are live, so OWASP CRS SQL injection and XSS rules are enforced end to end.

### Added

- **WAF**: the `@detectSQLi` and `@detectXSS` operators are implemented, so OWASP CRS rules 941100, 941101, 942100 and 942101 (the libinjection classifiers) are enforced rather than skipped, and stock CRS v4.9.0 compiles in full. They run on the [`libinjectionrs`](https://github.com/barbacane-dev/libinjectionrs) port, which is differential-tested against the C library through an FFI harness over its ~163,000-input corpus and matches it on every input, both verdicts and fingerprints, with any divergence failing CI. `@detectSQLi` captures the fingerprint into `TX:0`, as ModSecurity does. ADR-0031 is accepted.
- **plugins/ai-proxy**: tool-use translation for the Anthropic provider on both Chat Completions and the Responses API. Previously the Anthropic translation dropped the client's `tools`/`tool_choice` entirely (the model never saw the tools, so it could never call them) and ignored `tool_use` blocks in the response (a tool-calling turn came back malformed, with `finish_reason: "tool_calls"` but no `tool_calls`). Now: `tools` and `tool_choice` are mapped to Anthropic's `tools`/`tool_choice` (`parameters` → `input_schema`, `"required"` → `any`, `parallel_tool_calls: false` → `disable_parallel_tool_use`); assistant `tool_calls` and `role:"tool"` history messages are translated to `tool_use`/`tool_result` blocks; and Anthropic `tool_use` responses are translated back to OpenAI `tool_calls` / Responses `function_call`. Codex freeform `custom` tools (e.g. `apply_patch`), `local_shell`, and hosted server tools have no Anthropic representation and are now rejected on the Responses path with `400 custom_tools_not_supported_for_provider` instead of being dropped silently. Shared mapping lives in a new `protocols::tools` module. OpenAI/Ollama remain passthrough.
- **plugins/ai-proxy**: configurable credential attachment via a new `auth` field on targets, routes, and the flat config. `auth` is orthogonal to `provider` (which selects the wire protocol): `bearer` → `Authorization: Bearer`, `api_key` → `x-api-key`, `{ header: "Name" }` → an arbitrary credential header, `{ query: "param" }` → key in the query string. When omitted it defaults to the provider's convention (bearer for OpenAI/Ollama, `x-api-key` for Anthropic), so existing configs are unchanged. This lets OpenAI-compatible endpoints with non-standard credential headers (e.g. Brave AI Grounding's `X-Subscription-Token`, Azure OpenAI's `api-key`) be configured without a dedicated provider type. Internally, the three previously hardcoded auth call sites (OpenAI transport, Anthropic transport, `/v1/models` aggregator) now share a single `apply_auth` implementation.

## [0.8.1] - 2026-07-15

Patch release: fixes a regression that made the `barbacane-standalone` image unable to serve specs under 0.8's capability enforcement.

### Fixed

- **plugins**: WASM plugins are now **self-describing**. The SDK macros (`#[barbacane_middleware]` / `#[barbacane_dispatcher]`) embed each plugin's `plugin.toml` into a custom wasm section (`barbacane_manifest`), and the compiler reads declared capabilities directly from the binary (falling back to a sibling/downloaded `plugin.toml` for plugins built before 0.8.1). The standalone image shipped plugins as bare `.wasm` files with no sidecar `plugin.toml`, so every bundled plugin was compiled with empty capabilities and the data plane rejected the first one to import a host function under `capabilities_enforced` (`plugin '<name>' violates its declared capabilities: plugin imports undeclared host function: ...`). As a result the standalone image could compile a spec but not serve it. Capability contracts now travel inside the `.wasm`, so no sidecar file has to accompany a plugin. A compile-time warning is emitted when a plugin resolves with no manifest from either source.

## [0.8.0] - 2026-07-10

Headline: a comprehensive security-hardening pass (adversarial review + full remediation) landed on top of the earlier sweep, plus pre-release housekeeping — plugin SDK consolidation, an MSRV/toolchain floor, supply-chain CI gates, and an OpenTelemetry stack upgrade.

> **Upgrade notes (breaking):**
> - **MSRV is now Rust 1.85+** at the source level; the dependency floor (wasmtime 43 / cranelift 0.130) requires **rustc 1.91**. Build with 1.91 or newer.
> - **`.bca` artifact hash format changed → all pre-0.8 artifacts must be recompiled.** `artifact_hash` now also binds the capability-enforcement surface (`capabilities_enforced`, per-plugin `host_functions`/`body_access`, MCP config). The data plane recomputes and verifies `artifact_hash` on load **unconditionally** (independent of signing), so a `.bca` built before 0.8 fails with `artifact integrity check failed`. Recompile every artifact with 0.8 (`barbacane compile`); re-sign signed artifacts (`BARBACANE_SIGNING_KEY`). The artifact format version is now **4**.

### Added

- **security**: control-plane admin authentication (`BARBACANE_CONTROL_ADMIN_TOKEN`), CORS allowlist (`BARBACANE_CONTROL_ALLOWED_ORIGINS`).
- **security**: `.bca` Ed25519 signing (`BARBACANE_SIGNING_KEY`) and verify-on-load against a pinned key (`BARBACANE_TRUSTED_PUBKEY`), plus per-plugin/spec/route checksum verification on load.
- **security**: WASM plugin SSRF guard (blocks loopback/link-local/private/metadata egress; `BARBACANE_ALLOW_INTERNAL_EGRESS` to override) and redirect following disabled.
- **security**: WASM plugin capability enforcement — plugins may only import host functions covered by the capabilities declared in `plugin.toml`.
- **security**: `jwt-auth` performs real signature verification via the host `verify_signature` capability (inline JWK).
- **security**: a security testing framework — adversarial integration suite (`crates/barbacane-test/tests/security/`) and `cargo-fuzz` targets (`fuzz/`).
- **security**: WASM sandbox resource limits — buffered plugin HTTP responses are capped (`BARBACANE_MAX_UPSTREAM_RESPONSE_BYTES`, default 16 MiB); the host cache and rate limiter bound their entry/partition counts and clamp plugin-supplied TTL/window/quota; a wall-clock epoch deadline backstops fuel-based CPU limiting.
- **security**: ingress DoS hardening — a per-request header-read deadline (slowloris defense, doubling as the HTTP keep-alive idle timeout, wiring the previously-ignored `--keepalive-timeout`), a TLS handshake timeout, an HTTP/2 concurrent-stream cap, and a concurrent-connection ceiling (`BARBACANE_MAX_CONNECTIONS`, default 10000).
- **security**: plugin outbound HTTP drops attacker-controllable `Host` and hop-by-hop / message-framing headers (`Content-Length`, `Transfer-Encoding`, `Connection`, …), preventing routing confusion and request smuggling. `Authorization` is still allowed so dispatchers can authenticate to their upstream.
- **security**: the plugin HTTP SSRF guard is now DNS-rebinding safe — a custom resolver filters internal addresses at connection time, so the vetted IP is the one actually connected to.
- **security**: WebSocket upstreams (`host_ws_upgrade`) are covered by the SSRF guard (internal/metadata targets blocked unless `BARBACANE_ALLOW_INTERNAL_EGRESS`).
- **security**: `barbacane compile` warns (E1070) when a plugin config field marked `writeOnly` in its `config-schema.json` (a secret) is set to a plaintext literal instead of an `env://` / `file://` reference; the vacuum ruleset flags the same at lint time.
- **docs**: [Configuration & environment variables](docs/reference/configuration.md) reference.

### Changed (breaking, secure-by-default)

- The control plane refuses to start without `BARBACANE_CONTROL_ADMIN_TOKEN`, and all API routes (except `/health` and the data-plane WebSocket) require the bearer token.
- `file://` secret references require `BARBACANE_SECRETS_DIR` and are confined to it.
- MCP requires a valid session for non-`initialize` requests.
- Plugin egress to internal/metadata addresses is blocked by default — this now covers Kafka/NATS broker connections and WebSocket upstreams in addition to plugin HTTP calls.

### Fixed

- **security**: fail-open middleware short-circuit downgrade in the WASM chain.
- **security**: panic on hostile `x-request-id` / `traceparent`; unbounded Prometheus path-label cardinality on unmatched routes.
- **security**: panic vectors in WASM host functions — guest-controlled pointer/length slice reads now use saturating arithmetic, and cache/rate-limiter time arithmetic is overflow/underflow-safe.
- **security**: chunked request bodies with no `Content-Length` are now size-capped while streaming (`http_body_util::Limited`) instead of being fully buffered before the limit check.
- **plugin**: `jwt-auth` and `oidc-auth` now declare the `log` capability they use, so they load under WASM capability enforcement (they emit a one-time warning when no `audience` is configured).
- **ci**: the adversarial security suite (`crates/barbacane-test/tests/security/`) now runs in CI.
- **ci**: the full `barbacane-test` integration suite (every `tests/*.rs` binary) now runs in CI instead of only the crate's lib tests, repairing ~21 integration tests that had rotted while excluded.
- **wasm**: blocking host calls (broker publish, HTTP call/stream) no longer count their network wait against the plugin's wall-clock execution deadline — a slow/unavailable upstream now returns a clean error (e.g. broker-unavailable → 502) instead of trapping the dispatch (500). The CPU guard on actual WASM execution is unchanged.
- **security (control plane)**: request-body size limits — 1 MiB default for JSON endpoints, 32 MiB for spec/plugin uploads — bound in-memory buffering; database errors are routed through the generic error mapper (no schema disclosure); upload filenames are sanitized to a safe basename (defeating path traversal into the compile temp dir and CRLF/quote injection in `Content-Disposition`); and concurrent WebSocket sessions are capped so unauthenticated sockets can't pile up during the registration window.
- **security (data plane)**: a single canonical, UTF-8-correct percent-decoder is applied to query and path parameters before validation and dispatch (the previous per-byte decode corrupted multi-byte sequences); request header limits are enforced on the raw header map so duplicate header names can't undercount the header limit or skip per-value size checks; and the unauthenticated admin port (`/health`, `/metrics`, `/provenance`) logs a startup warning when bound to a non-loopback address.
- **deps**: bump `anyhow` to 1.0.103 (RUSTSEC-2026-0190).
- **security**: the signed `.bca` hash now binds the capability-enforcement surface (`capabilities_enforced`, per-plugin `host_functions`/`body_access`, MCP config), so a tampered-but-still-signature-verifying artifact can no longer silently disable the WASM sandbox.
- **security**: MCP tool-call path parameters are validated and percent-encoded (rejecting `/`/`..` traversal and prefix-authz confusion that bypassed the router), and unauthenticated MCP `initialize` sessions are capped with the attacker-controlled `clientInfo` no longer retained (memory-exhaustion DoS).
- **security**: per-plugin isolation of shared host state — response-cache keys and rate-limiter partitions are namespaced by the calling plugin (no cross-plugin cache poisoning/DoS), and plugin metrics gain name/label length caps, a per-plugin cardinality budget, and non-finite-value rejection (host-heap exhaustion).
- **security**: WS / NATS / Kafka egress now pin the SSRF-vetted IP at connect time (DNS-rebinding safe), matching the HTTP client; the Kafka bootstrap connection is pinned (advertised-broker filtering is tracked as a follow-up, blocked on the client library).
- **security**: WASI `random_get` is backed by the host CSPRNG — plugin-side `getrandom` / `uuid` / crypto nonces are no longer predictable, and HashDoS via a fixed hasher seed is closed. Plugin-supplied response headers are validated before insertion, so a malicious/buggy plugin can no longer panic the connection task (per-route DoS).
- **security (hygiene)**: duplicate declared query parameters are rejected (HTTP parameter pollution); offline `data_plane` rows are reaped past a retention window (unbounded-row DoS); the E1070 plaintext-secret scan now covers version-pinned plugin references; remote plugin downloads are size-capped.

### Changed

- **plugin-sdk**: shared building blocks (`errors::ProblemDetails`, `log`, `http`, `jwt`) added and adopted across the plugin fleet, removing over 1,000 lines of duplicated error/logging/HTTP/JWT plumbing. The `#[barbacane_middleware]` / `#[barbacane_dispatcher]` macros now hold plugin state in a `thread_local` `RefCell` instead of `static mut` (sound under Rust 2024's `static_mut_refs`).
- **build**: declared MSRV (`rust-version = 1.91`) enforced by a CI job; clippy now runs `--all-targets` (tests/benches included).
- **ci/supply-chain**: third-party GitHub Actions are SHA-pinned (incl. `trivy` off `@master`), jobs run with least-privilege `permissions`, the `/bench` comment trigger is gated on author association, and the full `cargo deny check` (advisories + licenses + bans + sources) is a CI gate with a weekly scheduled run.
- **deps**: OpenTelemetry stack upgraded to 0.32 (`tracing-opentelemetry` 0.33); workspace `tokio` features narrowed from `full` to the set actually used. The OTel upgrade also eliminated the duplicate axum 0.7 / tower 0.4 major versions previously pulled in transitively.

## [0.7.0] - 2026-05-05

Headline: AI gateway extensions land — caller-owned model, glob-based dynamic routing, stateless Responses API, aggregated model catalog, and four new policy middlewares (ADR-0024 + ADR-0030).

### Added

#### AI Gateway — Caller-owned model + dynamic routing (ADR-0030 §0, §3)
- **plugin**: `ai-proxy` `routes` table — glob-based dynamic model routing (ADR-0030 §3). Each entry has a `pattern` (`*`, `?`, `[...]` glob, case-sensitive), a `provider`, and optional `api_key` / `base_url` / `allow` / `deny`. First match wins. Resolution precedence: `ai.target` context key (set by `cel`) > routes glob match > `default_target` > flat `provider`. When `routes` is configured but no entry matches and there's no fallthrough, the dispatcher returns `400 problem+json` with `code: "no_route"` rather than silently picking a default.
- **plugin**: `ai-proxy` `allow` / `deny` glob lists on `targets.<name>` and on `routes[]` entries — catalog policy attached to the target. Evaluated against the client's `model` after resolution; `deny` is evaluated after `allow`. A denied model returns `403 problem+json` with `code: "model_not_permitted"` and does NOT fall through to fallback or to another route — that would silently escalate to a different provider. Critically, this applies on every resolution path: a `cel` misconfig that sets `ai.target` to a target whose `deny` covers the requested model still gets 403, because catalog policy is a property of the target, not the resolution path.
- **plugin**: `ai-proxy` emits `resolution_total{resolution="context|routes|default|flat"}` counter and a debug log `ai-proxy: resolved provider=X via=Y` so operators can debug "why did my request go to provider X?".

#### AI Gateway — Stateless Responses API (ADR-0030 §2)
- **plugin**: `ai-proxy` `POST /v1/responses` — OpenAI Responses API support, stateless only. For OpenAI provider, the dispatcher passes through to the upstream `/v1/responses` and **rewrites the response `id` to a synthetic `resp_<uuid-v7>`** so the gateway's stateless contract holds uniformly across providers — without this, OpenAI's real id leaks to the client and they could send it back as `previous_response_id` (which we 400 on). For Anthropic, the request is translated to Messages API: `input_text`/`input_image` → `text`/`image` content blocks, `function_call` + `function_call_output` → `tool_use` + `tool_result`, `reasoning` items are dropped (Anthropic doesn't accept client-supplied reasoning). The response is translated back to Responses shape with a synthetic time-ordered `id`. For Ollama, returns 400 `responses_not_supported_for_provider` (Ollama's OpenAI-compat surface is Chat Completions only). Streaming SSE on the OpenAI passthrough does not rewrite the in-event id — true SSE handling is deferred for both protocols (ADR-0030 §2 "Streaming").
- **plugin**: `ai-proxy` `previous_response_id` returns 400 `previous_response_id_not_supported`. The stateful Responses API (`previous_response_id` + `GET /v1/responses/{id}` retrieval) requires session-scoped storage that ADR-0030 §2 explicitly defers; the rejection is the forward-compatibility hook.
- **plugin**: `ai-proxy` `store` flag is permissive — `true`, `false`, and absent all flow through unchanged. When `store ≠ false` (most clients send `true` as an unexamined default), the dispatcher emits a `Warning: 299 - "store ignored; gateway is stateless, see ADR-0030"` header and increments `barbacane_plugin_ai_proxy_responses_store_downgrades_total`. Operators can quantify stateful-API usage and decide whether to prioritize the future session-storage capability.
- **plugin**: `ai-proxy` `reasoning` items dropped on the Responses → Anthropic translation path emit `Warning: 299 - "reasoning items dropped..."` and increment `barbacane_plugin_ai_proxy_responses_reasoning_dropped_total`. Silent reasoning drops can degrade output quality on multi-turn agent flows in ways the client cannot detect.

#### AI Gateway — Aggregated model catalog (ADR-0030 §4)
- **plugin**: `ai-proxy` `GET /v1/models` — model catalog aggregator. Walks every unique provider declared in `routes`, `targets`, and the flat config, queries each upstream's `/v1/models` (or `/api/tags` for Ollama, then translates the shape), and returns an OpenAI-compatible `{ object: "list", data: [...] }` payload. On per-provider failure (5xx, timeout, connection error) returns `200 OK` with `partial: true` + `warnings: [{provider, status, detail}]` so a single flaky upstream doesn't take the discovery endpoint down. Each failure increments `barbacane_plugin_ai_proxy_models_provider_failures_total{provider}`. Caching, single-flight, and route-based filtering of advertised models are tracked as a follow-up; v1 hits upstreams on every call (the endpoint is not on the data plane critical path).
- **spec-fragment**: `schemas/ai-gateway.yaml` — operator-facing OpenAPI fragment declaring all three AI gateway operations (`/v1/chat/completions`, `/v1/responses`, `/v1/models`) bound to `ai-proxy`. Drop into your project's `specs/` folder; multi-file spec discovery picks it up automatically. Provider keys + base URL are read from `OPENAI_API_KEY` / `ANTHROPIC_API_KEY` / `OLLAMA_BASE_URL` via `env://` references. Default routes are `claude-*` → Anthropic, `gpt-*` / `o[1-4]*` → OpenAI, `*` → Ollama; copy the fragment into your own folder to customise. Tested via `test_shipped_ai_gateway_spec_fragment_compiles` so the artifact build is regression-protected.

#### AI Gateway — Policy middlewares (ADR-0024)
- **`ai-prompt-guard` middleware plugin**: validates LLM chat-completion requests before dispatch — named profiles carry `max_messages`, `max_message_length`, regex `blocked_patterns`, and managed `system_template` with `{var}` substitution. Short-circuits with 400 + RFC 9457 problem+json on violation.
- **`ai-token-limit` middleware plugin**: token-based sliding-window rate limiting for LLM endpoints. Named profiles carry `quota` + `window` (seconds); `partition_key` / `policy_name` / `count` stay top-level. Advisory semantics: streaming responses can't be interrupted mid-flight, so overshoots are absorbed and the next request 429s. Emits standard `ratelimit-*` response headers.
- **`ai-cost-tracker` middleware plugin**: per-request LLM cost in USD from a configurable `provider/model` price table (USD per 1,000 tokens). Emits the Prometheus counter `barbacane_plugin_ai_cost_tracker_cost_dollars` with `provider` and `model` labels for Grafana spend dashboards. No profile map — prices are operator facts, not policy.
- **`ai-response-guard` middleware plugin**: inspects LLM responses (OpenAI chat-completion format) in on_response. Named profiles carry `redact` rules (regex → replacement, scoped to `choices[].message.content` and `delta.content`) and `blocked_patterns` (match replaces the response with 502). Streamed responses cannot be redacted after the fact; the plugin emits `redactions_skipped_streaming_total` instead.
- **Named-profile + CEL composition pattern**: all four AI middlewares read a `context_key` (default `ai.policy`, overridable) to select the active profile. A `cel` middleware upstream writes `ai.policy` via `on_match.set_context`; one CEL decision fans out to prompt strictness, token budget, redaction strictness, and the `ai-proxy` dispatcher's named targets (via `ai.target`).

#### CEL extensions for AI policy
- **plugin**: `cel` now binds `request.body_json` in addition to the existing `request.body` string when the inbound `content-type` is `application/json` or any `application/*+json` vendor type. Enables consumer-policy expressions like `request.body_json.model.startsWith('gpt-4o')` without writing string-matching CEL. Empty map on non-JSON content-types and on parse failures (warning logged on failure; never short-circuits the request — a CEL plugin that 500s on every garbled body would let an attacker take down every downstream policy with one bad byte). Prereq for the AI consumer-policy examples in ADR-0030.
- **plugin**: `cel` `on_match.deny: { status, code, message? }` — reject the request with a configurable problem+json status and code when the expression matches. The `code` is exposed both as the URN suffix on the response `type` field and as a `code` field on the body, matching the `error.type = "model_not_permitted"` convention used by `ai-proxy`. Status defaults to 403 and is clamped into the 4xx range — denying as 5xx would mask a policy decision as a server fault. When both `set_context` and `deny` are configured for the same `on_match`, `deny` wins on a match and context is not written. `OnMatch` and `DenyAction` now `deny_unknown_fields`, so operator typos surface at config-load time instead of being silently dropped.

#### Local development workflow
- **cli**: `barbacane dev` — local development server with file watching and automatic hot-reload. Compiles specs, starts the gateway, watches for changes to specs, manifest, and plugin WASM files, and reloads the gateway on every save. No more manual compile-serve cycle during development.
- **compiler**: `specs` field in `barbacane.yaml` — point to a folder (e.g., `specs: ./specs/`) and all `*.yaml`/`*.json` files are discovered automatically. Used by `barbacane dev` for zero-config operation and as a fallback for `barbacane compile` when `--spec` is omitted.
- **cli**: `barbacane compile` now discovers specs from the manifest's `specs` folder when `--spec` is not provided — `barbacane compile -m barbacane.yaml -o api.bca` works with zero spec args.
- **cli**: `barbacane init` now scaffolds a `specs/` directory and places the generated spec in `specs/api.yaml` with `specs: ./specs/` in the manifest.

### Changed
- **plugin (BREAKING)**: `ai-proxy` no longer accepts a `model` field on flat config, on `targets.<name>`, or on `fallback[]` entries (ADR-0030 §0 — caller-owned model). The model identifier is now always taken from the client's `model` field on the request body and passed to the upstream provider verbatim; the gateway never picks a default. Migration: delete `model:` from every `ai-proxy` config block. Operators upgrading get a clear error from both layers — vacuum lints `Unknown config field "model" for dispatcher "ai-proxy"` against the JSON schema, and the runtime `serde(deny_unknown_fields)` rejects leftover nested `model:` at WASM instance load. Requests that omit `model` (or send an empty string / non-string value) now get `400 problem+json` with `code: "model_required"` and `type: "urn:barbacane:error:model_required"`.
- **plugin**: `cel` `on_match` now rejects unknown fields at config-load time (`deny_unknown_fields`). Previously a typo like `on_match: { set_contxt: {...} }` was silently dropped — and crucially, the `on_match.deny` block proposed in early ADR-0030 drafts was silently dropped against any pre-existing `cel` deployment, which is the bug that motivated this PR. Operators with typos in `on_match` will now see a clear deserialization error instead of a silently broken policy.
- **plugin**: `ai-token-limit` config now uses `quota` + `window` (seconds) — aligned with the `rate-limit` plugin — instead of `max_tokens_per_minute` / `max_tokens_per_hour`. For multiple concurrent windows (e.g. per-minute and per-hour caps), stack two instances of the middleware with different `policy_name`s.
- **plugin**: AI guard/limit plugins (`ai-prompt-guard`, `ai-token-limit`, `ai-response-guard`) **fail-closed** on misconfiguration — a missing `default_profile` or invalid regex in a profile returns `500 problem+json` instead of silently letting traffic through. A silently disabled PII rule is precisely the class of bug operators only catch from an incident.
- **plugin**: `ai-token-limit` now persists the resolved partition key into context between `on_request` and `on_response` (scoped by `policy_name`) so `client_ip` and `header:*` partition sources charge the same bucket the request was admitted against. Previously token consumption leaked into a shared `"unknown"` bucket, effectively disabling per-consumer budgeting for those partition sources.

### Fixed
- **gateway**: dispatcher plugins now receive the middleware chain's accumulated context — previously `host_context_get` calls inside a dispatcher (e.g. `ai-proxy` reading `ai.target` written by `cel`) returned nothing because the dispatcher instance was started with an empty context. This also means context keys *written* by a dispatcher (e.g. `ai.prompt_tokens` from `ai-proxy`) now flow into the `on_response` middleware chain, which is what makes `ai-cost-tracker` and `ai-token-limit` actually see token usage.
- **gateway**: stale framing headers (`content-length`, `transfer-encoding`, `connection`, `keep-alive`) from upstream responses are stripped before returning to the client so `on_response` middleware that mutates the body (e.g. `ai-response-guard` PII redaction) doesn't cause `IncompleteMessage` errors from a length mismatch.
- **plugin**: `ai-proxy` no longer returns `404 Not Found` when the operation is bound to a path other than `/v1/chat/completions`. The path-based dispatch added in PR-1 was too strict — operators are free to bind `ai-proxy` to any operation path, and the dispatcher routes Chat Completions requests through unchanged.

## [0.6.3] - 2026-04-07

### Fixed
- **plugin**: S3 dispatcher now strips query parameters from S3 requests when `fallback_key` is set — fixes SigV4 signature errors on SPA routes with query strings (e.g. OIDC `/callback?code=...`)

### Documentation
- **plugin**: added `fallback_key` property and SPA fallback section to S3 dispatcher docs

## [0.6.2] - 2026-04-03

### Added
- **plugin**: S3 dispatcher `fallback_key` config — on GET 404, retries with the fallback key (e.g. `index.html`) for single-page application hosting without a reverse proxy

### Changed
- **ci**: benchmark job now runs on-demand only (add `run-benchmarks` label or comment `/bench` on a PR)

## [0.6.1] - 2026-04-02

### Fixed
- **gateway**: HTTP/2 connections over TLS failed with a framing error because hyper's HTTP/2 server builder had no timer — now supplies `TokioTimer` explicitly
- **ruleset**: `fire-and-forget` dispatcher was missing from the vacuum custom ruleset enum and config schema validation

## [0.6.0] - 2026-03-27

### Added
- **gateway**: MCP (Model Context Protocol) server — API operations are automatically exposed as AI-callable tools via JSON-RPC 2.0 at `POST /__barbacane/mcp` (ADR-0025)
- **compiler**: `x-barbacane-mcp` extension for enabling MCP globally or per-operation, with `server_name`, `server_version`, and `description` overrides
- **plugin**: `fire-and-forget` dispatcher — forwards request to upstream (best-effort) and returns an immediate static response, useful for webhook ingestion, async job submission, and audit trails
- **ruleset**: `barbacane-mcp-requires-fields` vacuum rule — validates that MCP-enabled operations have `operationId` and `summary`/`description`

### Fixed
- **gateway**: CORS headers now included on `/__barbacane/*` reserved endpoints
- **gateway**: 404 and 405 responses use RFC 9457 `application/problem+json` format

## [0.5.2] - 2026-03-25

### Added
- **plugin**: `mock` dispatcher now supports `{{placeholder}}` body interpolation — `{{headers.<name>}}`, `{{path_params.<name>}}`, `{{request.method}}`, `{{request.path}}`, `{{request.query}}`, `{{request.client_ip}}`

### Changed
- **plugin**: `apikey-auth` `keys` config changed from object (API key as map key) to array of entries with explicit `key` field — enables `env://` and `file://` secret references on keys
- **plugin**: `basic-auth` `credentials` config changed from object (username as map key) to array of entries with explicit `username` field

### Fixed
- **plugin**: `env://` and `file://` secret references in `apikey-auth` keys were silently ignored because the secret resolver only walks JSON object values, not keys

## [0.5.1] - 2026-03-20

### Added
- **plugin**: `redirect` middleware — URL redirections (301/302/307/308) with exact path matching, prefix matching with path rewriting, and query string preservation

### Fixed
- **ruleset**: vacuum custom ruleset now supports Barbacane's `{paramName+}` wildcard catch-all path syntax — disables the built-in `path-params` rule and replaces it with `barbacane-valid-path-params` which strips the `+` suffix before matching

## [0.5.0] - 2026-03-18

### Added
- **compiler**: remote plugin loading — `url:` sources in `barbacane.yaml` now download WASM plugins over HTTPS at compile time (ADR-0029)
- **compiler**: optional `sha256` field on URL plugin sources for integrity verification
- **compiler**: local plugin download cache at `~/.barbacane/cache/plugins/` with checksum-based invalidation
- **compiler**: automatic `plugin.toml` metadata discovery from sibling URLs
- **cli**: `--no-cache` flag on `barbacane compile` to bypass the plugin download cache entirely
- **ci**: release workflow now builds and publishes all 27 plugin `.wasm` files + checksums as GitHub release assets

## [0.4.1] - 2026-03-17

### Fixed
- **gateway**: plugins now receive the resolved request path (e.g. `/items/42`) instead of the OpenAPI template path (e.g. `/items/{id}`) in `req.path` — fixes `http-upstream` forwarding literal `{paramName}` placeholders when no explicit `path` config is set

## [0.4.0] - 2026-03-16

### Added
- **wasm**: side-channel body passing via 7 new host functions (`host_body_len`, `host_body_read`, `host_body_set`, `host_body_clear`, `host_http_response_body_len`, `host_http_response_body_read`, `host_http_request_body_set`)
  - Bodies travel as raw bytes instead of base64-encoded inside JSON
  - Eliminates ~3.65× memory overhead per boundary crossing
  - 10MB+ bodies work within the default 16MB WASM memory limit
- **plugin-sdk**: `barbacane_plugin_sdk::body` module — side-channel body helpers (`read_request_body`, `set_response_body`, `clear_response_body`, `read_http_response_body`, `set_http_request_body`)

### Fixed
- **wasm**: fix WASM OOM on large request bodies — input buffers now allocated via plugin's own dlmalloc instead of writing to top-of-memory
- **wasm**: short-circuit response bodies now always collected regardless of `body_access` flag (fixes empty error responses from middleware like opa-authz)

### Changed
- **plugin-sdk**: `Request.body` and `Response.body` now use `#[serde(skip)]` — bodies travel via side-channel, not JSON. Proc macros handle the protocol transparently.
- **plugin-sdk**: request/response body is now `Option<Vec<u8>>` (was `Option<String>`), enabling binary payload support across all plugins
- **wasm**: `body_access` capability — middleware that doesn't declare `body_access = true` receives `null` body, reducing WASM memory usage
  - `request-transformer`, `response-transformer`, `cel`, `request-size-limit` declare `body_access = true`; all other middleware plugins skip the body
- **wasm**: WASM memory formula changed from `max(16MB, body × 4)` to `max(16MB, body + 4MB)`
- **plugins**: all 27 plugins migrated to side-channel body protocol; `http-upstream` removed `base64` dependency

### CI
- Upgraded all GitHub Actions to Node.js 24-compatible versions (#50)

## [0.3.1] - 2026-03-13

### Fixed
- **ws-upstream**: defer upstream WebSocket connection to main tokio runtime (fixes panic when relay runs on WASM thread)

### Changed
- **docs**: vacuum guide now documents custom function download steps (vacuum requires local `-f` flag for JS functions)

## [0.3.0] - 2026-03-13

### Added

#### WebSocket Transparent Proxy (ADR-0026)
- `ws-upstream` dispatcher plugin — WebSocket transparent proxy via thin WASM plugin
  - HTTP Upgrade request runs through the full middleware chain (auth, rate-limit, logging)
  - Host runtime handles bidirectional frame relay via tokio
  - Correct `Sec-WebSocket-Accept` header in 101 response per RFC 6455 §4.2.2

#### WASM Streaming Dispatch (ADR-0023)
- `host_http_stream` host function — streaming HTTP dispatch for large or chunked responses
  - Responses streamed directly to client without full buffering in WASM memory
  - Used by `ai-proxy` for OpenAI/Ollama SSE passthrough

#### Vacuum Ruleset
- `barbacane.yaml` ruleset for [vacuum](https://quobix.com/vacuum/) linter — validates `x-barbacane-*` extensions at lint time
  - Catches upstream refs, plugin config errors, and missing auth opt-outs before compile/runtime
  - Scoped to Barbacane extensions only (no `spectral:oas` extends)

#### AsyncAPI 3.1
- AsyncAPI 3.1 spec support added alongside existing 3.0 support

#### Response Transformer
- `response-transformer` middleware plugin — declarative response transformations before client delivery
  - Status code mapping: configurable mapping table (e.g., 200 → 201, 400 → 403)
  - Header transformations: add, set (if absent), remove, rename
  - JSON body transformations using JSON Pointer (RFC 6901): add, remove, rename fields

#### AI Gateway (ADR-0024)
- **`ai-proxy` dispatcher plugin**: unified OpenAI-compatible API routing to OpenAI, Anthropic, and Ollama
  - Automatic request/response translation for Anthropic Messages API (system message extraction, stop reason mapping, usage token remapping)
  - Named targets via `targets` map + `default_target`; active target selected by `ai.target` context key written by `cel` middleware
  - Provider fallback: tries `fallback` list in order on 5xx or connection errors; 4xx returned directly to client
  - Token count propagation: writes `ai.provider`, `ai.model`, `ai.prompt_tokens`, `ai.completion_tokens` into request context for downstream middlewares
  - Metrics: `requests_total`, `request_duration_seconds`, `fallback_total`, `tokens_total` (all labelled by provider)
  - WASM streaming passthrough for OpenAI/Ollama; Anthropic buffered (SSE translation deferred)
- **`cel` routing mode**: backwards-compatible extension enabling policy-driven model routing
  - New `on_match.set_context` config: on `true`, writes specified key-value pairs into request context (e.g. `ai.target: premium`) and continues
  - On `false` in routing mode: continues without 403 (no-op); stack multiple `cel` instances for multi-rule routing
  - Access-control mode (no `on_match`) unchanged: `false` still returns 403 Forbidden

#### Documentation
- **FIPS 140-3 compliance guide**: step-by-step instructions for enabling FIPS mode via the `rustls` `fips` feature flag and `aws-lc-fips-sys`
- **`fips` Cargo feature flag**: `cargo build -p barbacane --features fips` enables FIPS 140-3 compliant cryptography without manual `Cargo.toml` edits

#### Config Provenance & Drift Detection (ADR-0021)
- **Artifact fingerprinting**: combined SHA-256 hash of all artifact inputs (`artifact_hash`) embedded in manifest at compile time; hash-of-hashes approach using sorted source spec hashes and BTreeMap checksums
- **Build provenance metadata**: optional `--provenance-commit` and `--provenance-source` CLI flags on `barbacane compile` to embed Git commit SHA and build source (e.g., `ci/github-actions`) into the artifact
- **Drift detection via heartbeat**: data plane reports `artifact_hash` in WebSocket heartbeats; control plane compares against expected hash and flags drift
- **`Provenance` struct**: new type in `barbacane-compiler` with optional `commit` and `source` fields
- **Bumped artifact version to 2**: `artifact_hash` and `provenance` are required fields in the manifest

#### Admin API Listener (ADR-0022)
- **Dedicated admin HTTP port**: new `--admin-bind` flag (default `127.0.0.1:8081`, `off` to disable) serving operational endpoints separate from user traffic
- **`GET /health`**: gateway health with uptime on admin port
- **`GET /metrics`**: Prometheus metrics moved from `/__barbacane/metrics` (main port) to `/metrics` (admin port)
- **`GET /provenance`**: full artifact provenance including `artifact_hash`, `compiled_at`, `compiler_version`, source specs, bundled plugins, and `drift_detected` status

#### Control Plane
- **Drift detection columns**: `artifact_hash` and `drift_detected` columns added to `data_planes` table (migration 004)
- **Heartbeat drift comparison**: control plane compares reported hash against expected artifact hash from artifacts table and updates drift status
- **`HeartbeatAck` with drift status**: data planes receive `drift_detected` flag in heartbeat acknowledgements and log warnings when drift is detected

#### Web UI
- **Drift detection badge**: data planes with config drift show an amber warning on the Deploy page
- **Updated `DataPlane` type**: added `artifact_hash` and `drift_detected` fields

#### OIDC Auth
- **RFC 6750 §2.3 query parameter token support**: `allow_query_token` config option enables fallback token extraction from the `access_token` query parameter (disabled by default for security)

### Changed
- Metrics endpoint moved from `/__barbacane/metrics` on the main traffic port to `/metrics` on the dedicated admin port (default 8081)
- License changed from Apache-2.0 to AGPLv3 + commercial dual-license (free tier for ≤€1M ARR / ≤10 employees, non-profit, academic, and OSS)

## [0.2.1] - 2026-02-27

### Fixed

- **Playground gateway**: switched from `barbacane` to `barbacane-standalone` image so the gateway binary includes the wildcard path parameter fix; `barbacane:latest` on GHCR was built from a stale builder layer missing PR #35, causing single-segment `{param+}` wildcards (e.g. `/assets/welcome.txt`) to return 400 instead of routing correctly
- **Playground healthcheck**: replaced `wget` (unavailable in the distroless `barbacane` image) with `bash /dev/tcp` so the container reaches healthy status
- **Router test coverage**: added missing test case for `/{static}/{param}/{wildcard+}` with a single-segment wildcard value

## [0.2.0] - 2026-02-27

### Added

#### S3 Dispatcher
- `s3` dispatcher plugin — proxy requests to AWS S3 or any S3-compatible endpoint (MinIO, RustFS, Ceph) with AWS Signature Version 4 signing
- Virtual-hosted style (`{bucket}.s3.{region}.amazonaws.com`) and path-style URLs (`force_path_style`)
- Custom endpoint support for S3-compatible storage (always uses path-style)
- Single-bucket routes via `bucket` config field (e.g., `/assets/{key+}` CDN pattern)
- Multi-bucket routing via path parameters (`bucket_param`, `key_param`)
- Temporary credential support: `session_token` for STS / AssumeRole / IRSA
- `barbacane-sigv4` promoted from `plugins/sigv4` to a workspace crate (`crates/barbacane-sigv4`) for reuse by future plugins

#### Bot Detection Plugin

- `bot-detection` middleware plugin — block requests from known bots and scrapers by User-Agent pattern matching
  - `deny` list: block any UA containing the given substring (case-insensitive)
  - `allow` list: explicitly allow trusted crawlers (e.g. Googlebot), overrides deny
  - `block_empty_ua`: optionally reject requests with no User-Agent header
  - Configurable `status` and `message` for blocked responses
  - Returns `application/problem+json` with type `urn:barbacane:error:bot-detected`
  - 17 unit tests

#### Wildcard Path Parameters
- `{param+}` greedy path parameter syntax — captures all remaining segments including slashes
- Useful for S3 key routing (`/files/{bucket}/{key+}`), CDN paths, and any route with slash-separated sub-paths
- Enforced constraints: wildcard must be the last segment, at most one per path
- Precedence: static segments > regular params > wildcard param
- Wildcard values arrive in plugins as plain strings via `path_params`

#### Playground: S3 Object Storage
- Added RustFS (S3-compatible) service to the playground Docker Compose stack
- `/storage/{bucket}/{key+}` — OIDC-protected multi-bucket S3 proxy
- `/assets/{key+}` — public rate-limited CDN backed by `s3://assets`
- Added `playground.http` with ready-to-run requests for all playground endpoints

#### Playground: Pre-built Images
- Playground now pulls `ghcr.io/barbacane-dev/barbacane-standalone` and `ghcr.io/barbacane-dev/barbacane-control` from GHCR — no local source build required
- Version pinnable via `BARBACANE_VERSION` environment variable (defaults to `latest`)
- Ready to be extracted as a standalone repository

#### Web UI Improvements (Batch 1)
- Reusable components: `EmptyState`, `SearchInput`, `Breadcrumb`, `DropZone`
- `useDebounce` hook and shared time formatting utilities (`formatDate`, `formatRelativeTime`)
- Search and filtering on specs, plugins, and projects pages
- Breadcrumb navigation across all pages
- Drag-and-drop spec upload zones (empty state and persistent)
- Responsive sidebar with mobile close button
- On-demand spec compliance re-checking via `GET /specs/{id}/compliance`
- Compliance check button on spec cards (global and project pages)
- Build logs viewer with structured log display and level filtering
- Data plane health indicators with auto-refresh intervals

#### Web UI Improvements (Batch 2)
- Error boundaries: `RouteErrorBoundary` with React Router `errorElement` at root and project layout levels
- Confirmation dialogs: `ConfirmDialog` component and `useConfirm` hook replacing browser `confirm()` across 12 call sites
- Spec editor: `CodeBlock` component with `shiki` syntax highlighting for YAML/JSON in spec viewers
- Operations page: middleware chain preview showing resolved chain with correct merge semantics (inherited vs operation-level)
- Operations page: undo/redo support in edit dialogs (`useHistory` hook, keyboard shortcuts)
- E2E tests: Playwright setup with smoke navigation and spec workflow tests using API mocking via `page.route()`

#### CI
- UI unit tests job (Node 22, TypeScript build, vitest)
- UI E2E tests job (Playwright with Chromium, report upload on failure)

#### `$ref` Resolution in Spec Parser
- Local `$ref` pointers (`#/components/schemas/*`, `#/components/parameters/*`, etc.) are now resolved and inlined at parse time
- Applies to OpenAPI parameter schemas, request body schemas, and AsyncAPI message payloads
- Circular references produce a parse error (E1004) instead of causing infinite loops
- Unresolved references produce E1003 at parse time with a clear pointer to the missing component
- Users no longer need to pre-flatten specs with external tools before uploading

### Fixed

- Short-circuit middleware responses now correctly run `on_response` for preceding middlewares in reverse order via `execute_on_response_partial`
- `GET /projects/{id}/data-planes` now returns 404 when the project does not exist (previously returned 200 with an empty array)
- Invalid plugin configs in playground specs: `correlation-id` used `header` instead of `header_name`, `cache` used unsupported `stale_if_error` property

#### Request Transformer
- `request-transformer` middleware plugin — declarative request transformations before upstream dispatch
  - Header transformations: add, set (if absent), remove, rename
  - Query parameter transformations: add, remove, rename
  - Path rewriting: strip prefix, add prefix, regex replace with capture groups
  - JSON body transformations using JSON Pointer (RFC 6901): add, remove, rename fields
  - Variable interpolation: `$client_ip`, `$header.*`, `$query.*`, `$path.*`, `context:*`
  - Snapshot-based interpolation: variables resolve against the original request, unaffected by prior transforms
  - Lazy-compiled regex for path replace (compiled once, reused across requests)

## [0.1.2] - 2026-02-14

### Added

#### OIDC Authentication
- `oidc-auth` middleware plugin — OpenID Connect authentication with automatic JWKS discovery
  - OIDC Discovery (`/.well-known/openid-configuration`) and JWKS endpoint fetching via `host_http_call`
  - JWT parsing with base64url-encoded header, payload, and signature
  - Algorithm validation (RS256/RS384/RS512, ES256/ES384; rejects `none` and HMAC)
  - Claims validation: `iss`, `aud`, `exp`, `nbf` with configurable clock skew
  - Scope enforcement via `required_scopes` config
  - JWKS key caching with configurable refresh interval
  - Key lookup by `kid` with fallback to `kty`/`use` matching
  - RFC 6750 `WWW-Authenticate` error responses
  - Auth context headers: `x-auth-sub`, `x-auth-scope`, `x-auth-claims`
  - `issuer_override` config option for split-network environments (e.g., Docker)

#### CEL Policy Evaluation
- `cel` middleware plugin — inline expression-based access control via [CEL](https://cel.dev/)
  - Pre-compiled expressions for microsecond-latency evaluation
  - Full request context: method, path, headers, query, body, client IP, path params
  - Auth integration: `request.consumer` and `request.claims` from upstream auth plugins
  - CEL standard library: `startsWith`, `endsWith`, `contains`, `exists`, `has`, `in`, `matches`
  - Problem+json error responses (RFC 9457)

#### ACL & Consumer Headers
- `acl` middleware plugin — group and consumer-based access control
  - Allow/deny lists for consumer groups
  - Configurable hide-groups behaviour
- Standardized `x-auth-consumer` and `x-auth-consumer-groups` headers across all 5 auth plugins (`basic-auth`, `jwt-auth`, `oidc-auth`, `oauth2-auth`, `apikey-auth`)
- `groups_claim` config option added to `jwt-auth` for JWT-based group extraction

#### OPA Authorization
- `opa-authz` middleware plugin — policy-based access control via Open Policy Agent
  - Calls OPA Data API via `host_http_call` (POST to configurable endpoint)
  - Sends request context as OPA input: method, path, query, headers, client IP
  - Optional inclusion of auth claims from upstream auth plugins (`include_claims`)
  - Optional inclusion of request body (`include_body`)
  - Configurable deny message and timeout
  - 403 Forbidden with problem+json when policy denies, 503 when OPA unreachable

#### Plugins
- `basic-auth` middleware plugin — HTTP Basic authentication with credential validation
- `http-log` middleware plugin — HTTP logging with configurable endpoint and payload
- Unit tests for all 17 plugins (321 tests) with dedicated CI job

#### Host Functions
- `host_verify_signature` — cryptographic signature verification using `ring`
  - Supports RSA (RS256, RS384, RS512) and ECDSA (ES256, ES384)
  - JWK-based public key input with DER/uncompressed point construction
  - Returns 1 (valid), 0 (invalid), -1 (error)
  - Registered as `verify_signature` capability

### Changed
- Consolidated workspace from 11 crates to 8: merged `barbacane-router`, `barbacane-validator`, and `barbacane-spec-parser` into their parent crates
- Replaced all production `unwrap()`/`panic!()` with proper error handling (`expect()` with reason or `?` propagation)
- Switched to `parking_lot::Mutex`/`RwLock` for lock primitives (no poisoning)
- Enforced workspace-wide clippy lints: `unwrap_used = "warn"`, `panic = "warn"`
- Narrowed CI clippy to `--lib --bins` (test code may use `unwrap`)

### Removed
- `barbacane-router` crate (merged into `barbacane`)
- `barbacane-validator` crate (merged into `barbacane`)
- `barbacane-spec-parser` crate (merged into `barbacane-compiler`)

## [0.1.1] - 2026-02-10

### Added

#### AsyncAPI & Event Dispatch (M10)
- AsyncAPI 3.x parser with channels, operations, messages, and protocol bindings
- Channel parameters with templated addresses (e.g., `notifications/{userId}`)
- Operation actions: `send` (gateway publishes) and `receive` (gateway subscribes)
- Protocol bindings extraction for Kafka, NATS, MQTT, AMQP, WebSocket
- Message schema validation for AsyncAPI payloads
- Host functions: `host_kafka_publish`, `host_nats_publish`
- `kafka` dispatcher plugin with `brokers` config, topic routing, key expressions, and header forwarding
- `nats` dispatcher plugin with `url` config and subject routing
- Sync-to-async bridge: HTTP request in, broker publish out, 202 ack response
- `KafkaPublisher` — real Kafka publishing via `rskafka` (pure-Rust, no C deps) with connection caching and dedicated runtime
- `NatsPublisher` — real NATS publishing via `async-nats` with connection caching and dedicated runtime
- Integration tests for NATS and Kafka dispatchers (spec compilation, broker-unavailable 502, payload validation)

#### Data Plane Connection (M12)
- WebSocket-based connection between data planes and control plane
- Connected mode for centralized fleet management (`--control-plane` flag)
- API key authentication for data plane connections (`--api-key` flag)
- Data plane registration and heartbeat protocol (30-second intervals)
- Artifact deployment notifications to connected data planes
- Deploy tab in UI showing connected data planes
- API key management (create, list, revoke) in Deploy tab
- One-click deployment to all connected data planes
- REST endpoints for data plane management:
  - `GET /projects/{id}/data-planes` — list connected data planes
  - `GET /projects/{id}/data-planes/{dpId}` — get data plane details
  - `DELETE /projects/{id}/data-planes/{dpId}` — disconnect data plane
  - `POST /projects/{id}/deploy` — deploy artifact to connected data planes
  - `POST /projects/{id}/api-keys` — create API key
  - `GET /projects/{id}/api-keys` — list API keys
  - `DELETE /projects/{id}/api-keys/{keyId}` — revoke API key
  - `WS /ws/data-plane` — WebSocket endpoint for data plane connections
- Graceful degradation: data planes continue serving if control plane unavailable
- Reconnection with exponential backoff (1s to 60s max)

#### Web UI Improvements
- Added JSON Schema for CORS plugin configuration
- Improved plugin deletion error handling with user-friendly messages
- Plugin configuration forms now auto-generate from JSON Schema
- Real-time validation of plugin configurations

#### Documentation
- New Web UI guide (`docs/guide/web-ui.md`)
- Updated Control Plane guide with Projects, Data Planes, Deploy sections
- Updated Development guide with Makefile targets and UI setup
- Updated Dispatchers guide with Kafka `brokers` and NATS `url` configuration
- Updated Extensions reference with Kafka and NATS dispatcher schemas
- Updated CLI Reference with `seed-plugins` command documentation
- Added Interactive API Documentation section (Scalar at `/api/docs`)

#### API Spec Endpoint
- New `/__barbacane/specs` endpoint replacing `/__barbacane/openapi`
- Merged spec endpoints: `/__barbacane/specs/openapi` and `/__barbacane/specs/asyncapi`
- Format selection via `?format=json` or `?format=yaml` query parameter
- Type-aware index response separating OpenAPI and AsyncAPI specs
- Internal `x-barbacane-*` extensions stripped from served specs

#### Plugins
- New `observability` middleware plugin for per-operation observability:
  - Latency SLO monitoring with `latency_slo_ms` config
  - Detailed request/response logging with `detailed_request_logs` and `detailed_response_logs`
  - Custom latency histogram emission with `emit_latency_histogram`
  - Emits `barbacane_plugin_observability_slo_violation` counter when SLO exceeded

#### Other
- HTTP/2 support with automatic protocol detection via ALPN
- API lifecycle support with `deprecated` flag and `x-sunset` extension (RFC 8594)
- `Deprecation` and `Sunset` response headers for deprecated routes
- Fixture-based test specs for comprehensive integration testing
- Deprecation metrics (`barbacane_deprecated_route_requests_total`)

### Changed
- Improved test fixtures with more comprehensive scenarios
- Improved foreign key error handling in control plane API
- Plugin deletion now returns "resource is in use" error when referenced by projects
- Refactored compiler: extracted shared `compile_inner` core, eliminating ~380 lines of duplication across `compile_with_options`, `compile_with_manifest`, and `compile_with_plugins`

### Fixed
- CORS plugin now includes JSON Schema (`config-schema.json`) for UI configuration
- Plugin deletion errors now display user-friendly messages in the UI
- Global middlewares are now merged with operation-level middlewares instead of being overridden; operation middlewares override globals by name while preserving non-overridden globals
- `compile_with_plugins` now enforces the plaintext HTTP URL check (E1031), previously missing from this code path

### Removed
- `MessageBroker` trait, `BrokerRegistry`, and placeholder `KafkaBroker`/`NatsBroker` implementations — replaced by concrete `KafkaPublisher` and `NatsPublisher` with real broker connections
- `x-barbacane-observability` extension (dead code - was parsed but never used at runtime)
  - Per-operation observability should be achieved via the middleware plugin system
  - Global trace sampling remains configurable via `--trace-sampling` CLI flag

## [0.1.0] - 2026-01-28

### Added

#### Core Gateway (M1)
- OpenAPI 3.x parser with `x-barbacane-*` extension support
- Prefix trie router with O(path length) lookups
- `.bca` artifact format (tar.gz with manifest, routes, specs, plugins)
- `barbacane compile` CLI command
- `barbacane validate` CLI command
- `barbacane serve` data plane binary
- Path parameter extraction and matching
- 404/405 responses with RFC 9457 format
- Health endpoint at `GET /__barbacane/health`
- Path normalization (trailing slashes, double slashes)

#### Request Validation (M2)
- JSON Schema validation for request bodies
- Path, query, and header parameter validation
- Content-Type enforcement
- Request limits (body size, header count/size, URI length)
- Format validation (date-time, email, uuid, uri, ipv4, ipv6)
- Development mode with verbose error details
- Compiler validation codes E1001-E1024

#### WASM Plugin System (M3)
- Wasmtime 28 integration with AOT compilation
- Instance pooling per (plugin, config) pair
- Plugin manifest (`plugin.toml`) format
- Config schema validation (`config-schema.json`)
- Middleware chain with request/response phases
- Short-circuit support for early responses
- Resource limits: 16 MB memory, 100ms timeout, 1 MB stack
- Host functions:
  - `host_log` - structured logging
  - `host_context_get/set` - per-request context
  - `host_clock_now` - monotonic time
  - `host_set_output` - plugin output
- Plugin SDK with `#[barbacane_middleware]` and `#[barbacane_dispatcher]` macros

#### Built-in Dispatchers (M4)
- `http-upstream` dispatcher - reverse proxy with path rewriting
- `mock` dispatcher - static responses from config
- `lambda` dispatcher - AWS Lambda invocation
- Connection pooling for upstream requests
- Circuit breaker with threshold/window config
- Upstream TLS with rustls
- Upstream mTLS support
- Host function: `host_http_call` / `host_http_read_result`
- Compiler check E1031 for plaintext HTTP upstreams

#### Plugin Manifest System (M5)
- `barbacane.yaml` project manifest
- Plugin sources: `path` (local file)
- Plugin reference extraction from specs
- Validation E1040 for undeclared plugins
- Artifact bundling of resolved WASM plugins
- Manifest embedding in artifacts

#### TLS & Authentication (M6a, M6b)
- TLS termination with rustls
- ALPN negotiation (HTTP/1.1, HTTP/2)
- `jwt-auth` middleware - RS256/ES256 JWT validation
- Claims validation (iss, aud, exp, nbf)
- `apikey-auth` middleware - API key from header/query
- `oauth2-auth` middleware - RFC 7662 token introspection
- Auth context headers (x-auth-sub, x-auth-claims, etc.)

#### Secrets Management (M6c)
- Secret references: `env://VAR_NAME`, `file:///path`
- Resolution at startup with exit code 13 on failure
- Host function: `host_get_secret` / `host_secret_read_result`

#### Rate Limiting & Caching (M7)
- `rate-limit` middleware - sliding window algorithm
- IETF draft alignment (RateLimit-Policy, RateLimit headers)
- Partition keys: client_ip, header, context
- `cache` middleware - in-memory response caching
- Cache key: path + method + vary headers

#### Observability (M8)
- Structured JSON logging via tracing
- Prometheus metrics endpoint at `/__barbacane/metrics`
- Request metrics: total, duration, sizes
- Connection metrics: active, total
- Validation failure metrics
- Middleware/dispatch duration metrics
- WASM execution metrics
- Distributed tracing with W3C Trace Context
- OTLP export to OpenTelemetry Collector
- Plugin telemetry host functions
- `x-barbacane-observability` extension

#### Control Plane (M9)
- `barbacane-control serve` REST API server
- PostgreSQL database with auto-migrations
- Specs API: upload, list, retrieve, delete, history
- Compilation API: async compilation with job queue
- Artifacts API: list, download, delete
- Plugins API: register, list, download, delete
- OpenAPI specification for control plane

#### Production Readiness (M11)
- Graceful shutdown with configurable timeout
- HTTP keep-alive with configurable idle timeout
- `X-Request-Id` header (UUID v4, propagates incoming)
- `X-Trace-Id` header (from traceparent or generated)
- `Server` header with version
- Artifact checksum verification (SHA-256)
- Startup exit codes 10-15 for failure categories
- Multiple specs in one artifact
- Routing conflict detection across specs
- `barbacane-test` crate with `TestGateway`
- CI/CD pipeline with fmt, clippy, audit, tests

### Infrastructure
- Cargo workspace with 14 crates
- 17 Architecture Decision Records (ADRs)
- 7 formal specifications
- Comprehensive documentation
- GitHub Actions CI

[Unreleased]: https://github.com/barbacane-dev/barbacane/compare/v1.0.1...HEAD
[1.0.1]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0...v1.0.1
[1.0.1-rc.2]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0...v1.0.1-rc.2
[1.0.0]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.13...v1.0.0
[1.0.0-rc.13]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.12...v1.0.0-rc.13
[1.0.0-rc.12]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.11...v1.0.0-rc.12
[1.0.0-rc.11]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.10...v1.0.0-rc.11
[1.0.0-rc.10]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.9...v1.0.0-rc.10
[1.0.0-rc.9]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.8...v1.0.0-rc.9
[1.0.0-rc.8]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.7...v1.0.0-rc.8
[1.0.0-rc.7]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.6...v1.0.0-rc.7
[1.0.0-rc.6]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.5...v1.0.0-rc.6
[1.0.0-rc.5]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.4...v1.0.0-rc.5
[1.0.0-rc.4]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.3...v1.0.0-rc.4
[1.0.0-rc.3]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.2...v1.0.0-rc.3
[1.0.0-rc.2]: https://github.com/barbacane-dev/barbacane/compare/v1.0.0-rc.1...v1.0.0-rc.2
[1.0.0-rc.1]: https://github.com/barbacane-dev/barbacane/compare/v0.12.4...v1.0.0-rc.1
[0.12.6]: https://github.com/barbacane-dev/barbacane/compare/v0.12.5...v0.12.6
[0.12.5]: https://github.com/barbacane-dev/barbacane/compare/v0.12.4...v0.12.5
[0.12.4]: https://github.com/barbacane-dev/barbacane/compare/v0.12.3...v0.12.4
[0.12.3]: https://github.com/barbacane-dev/Barbacane/compare/v0.12.2...v0.12.3
[0.12.2]: https://github.com/barbacane-dev/Barbacane/compare/v0.12.1...v0.12.2
[0.12.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.12.0...v0.12.1
[0.12.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.8.1...v0.9.0
[0.8.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.6.3...v0.7.0
[0.6.3]: https://github.com/barbacane-dev/Barbacane/compare/v0.6.2...v0.6.3
[0.6.2]: https://github.com/barbacane-dev/Barbacane/compare/v0.6.1...v0.6.2
[0.6.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.5.2...v0.6.0
[0.5.2]: https://github.com/barbacane-dev/Barbacane/compare/v0.5.1...v0.5.2
[0.5.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/barbacane-dev/Barbacane/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/barbacane-dev/Barbacane/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/barbacane-dev/Barbacane/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/barbacane-dev/Barbacane/releases/tag/v0.1.0
