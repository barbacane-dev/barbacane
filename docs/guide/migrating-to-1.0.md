# Migrating from 0.12 to 1.0

This guide takes a 0.12 deployment to 1.0. Each section names what changes, what to do, and how to tell it is done. The [stability policy](../reference/stability.md) applies from 1.0.0 on; 0.12 receives no security fixes.

Do the steps in this order: compile artifacts with the new compiler, then upgrade the data planes, each started on a 1.0 artifact, then the control plane, and deploy from the control plane once it runs 1.0. A 1.0 data plane refuses a 0.12 artifact and a 0.12 data plane cannot load a 1.0 one; a 1.0 data plane registers with a 0.12 control plane, while a 1.0 control plane refuses a 0.12 data plane's connection.

## Before you start

- [ ] Generate a signing key and decide where it lives (`BARBACANE_SIGNING_KEY` on every compiler and on the control plane).
- [ ] List every `barbacane.yaml` and spec you compile, and every custom plugin you build.
- [ ] List what parses the gateway's responses: dashboards on `urn:barbacane:error:*` types, probes on `/__barbacane/health`, alerts on plugin metrics.
- [ ] If you used the AI gateway plugins, the MCP endpoint or the control plane's web interface, read [Removed features](#removed-features) first.

## Data plane

### Artifacts must be signed, and the data plane must know the key

`barbacane serve` refuses to start unless `BARBACANE_TRUSTED_PUBKEY` names the public key your artifacts are signed with (Ed25519, or ML-DSA-87 for a post-quantum signature), and then loads only artifacts carrying that signature, at startup and on every hot reload.

```bash
barbacane key generate --out signing.pk8          # once; keep it out of the repository
barbacane key public --key signing.pk8            # the value for BARBACANE_TRUSTED_PUBKEY
BARBACANE_SIGNING_KEY=signing.pk8 barbacane compile -s api.yaml -m barbacane.yaml -o api.bca
BARBACANE_TRUSTED_PUBKEY=<public key> barbacane serve --artifact api.bca
```

On the control plane, set `BARBACANE_SIGNING_KEY` so compilations are signed. For a development machine, `--dev` or `--allow-unsigned` keeps serving unsigned artifacts, with a warning at every load.

### Recompile every artifact

A 1.0 data plane refuses an artifact built by 0.12 or earlier, with a message saying to recompile. It also refuses the artifacts of the 1.0.0 release candidates up to rc.9: rc.1 and rc.2 wrote artifact format 8, rc.3 bundled plugins built for plugin ABI 1, where 1.0 loads ABI 2, and rc.4 to rc.9 wrote format 9, whose hash leaves out fields the admin API shows; 1.0 reads format 10. From 1.0.0 on, a 1.x data plane loads every artifact a 1.x compiler up to its own version writes ([stability policy](../reference/stability.md#artifacts)), so this is the last recompilation an upgrade requires.

An artifact compiled without a manifest, with `barbacane_compiler::compile` from your own code, carries no plugin capabilities and is refused: compile with `--manifest barbacane.yaml` or `compile_with_manifest`.

### What the gateway discloses changed

- The gateway sets `Server: barbacane`, with no version, on a response that has no `Server` header. An upstream's `Server` reaches the client: remove it with `response-transformer` to keep the upstream's software out of responses. `X-Content-Type-Options` and `X-Frame-Options` are also set only where the response has none, so an upstream's `X-Frame-Options: SAMEORIGIN` is kept.
- `/__barbacane/health` answers `{"status":"healthy"}` and nothing else. The artifact version, the compiler version and the route count are on the admin API's `/health` (`--admin-bind`, loopback by default). A probe that read those fields from the public endpoint reads them there.
- `--no-introspection` makes every `/__barbacane/specs*` path answer 404, if you do not want the embedded specs served.
- `/__barbacane/*` sends no `Access-Control-Allow-Origin`, so a page on another origin cannot read it from a browser. Swagger UI or Redoc served from another origin needs that origin listed with `--introspection-cors-origins` (`*` for any).
- The admin listener answers only for IP addresses, `localhost` and the names `--admin-allowed-hosts` lists, and `421` for any other host. A scraper that reaches it by a name, such as `barbacane:8081` in Docker Compose, needs `--admin-allowed-hosts barbacane`.

### Requests the gateway treats differently

- `HEAD` on a route declared for `GET` is answered like the `GET`, with no body, where it was 405. Plugins and the upstream receive it as `HEAD`, so a policy can tell it from `GET` and `http-upstream` asks the upstream for no body.
- An OpenAPI operation is served under the path of its servers' URLs: with `servers: [{url: https://api.example.com/v1}]`, `/users` is served at `/v1/users`, where it was served at `/users`. `http-upstream` without `path` forwards the request's path, base path included. A spec whose servers carry a path that its clients do not send, because a proxy in front of the gateway strips it, sets each server's URL to the path the gateway receives (or removes the path).
- A request path is routed in one canonical form, and plugins and the upstream receive that form: empty segments and a trailing `/` are dropped, and escaped letters, digits and `-._~!$&'()*+,=:@` are decoded. `http-upstream` without `path` and `lambda` send `/users` for `/users/` and `/users/42` for `//users/%34%32`. A `redirect` rule, a `cel` or `opa-authz` policy, or a `cache` key written with a trailing `/` or an escape no longer matches: write them in the canonical form. A `;` in a path segment answers `400` unless a `matrix`-style path parameter holds it.
- `cache` keys each entry to the consumer an authentication middleware admitted, and a chain that runs `cache` before an authentication middleware fails compilation with `E1034`, root chain included: move `cache` into the operation's chain, after authentication.
- A request whose path holds a `.` or `..` segment, in any spelling (`%2e%2e`, one set apart by an encoded `%2F` or `%5C`, or one followed by `;` path parameters such as `..;`), is answered `400` before routing. In `http-upstream` and `ws-upstream`, a path parameter fills only its own place in the `path` template: its value is percent-encoded, so `?`, `#` and `%` in it stay part of the path, an encoded `%2F` stays `%2F` within the parameter's segment (only a `{name+}` wildcard spans segments), and a value with a `.` or `..` segment answers `400`.
- A path parameter that holds an encoded `/` or `\` (`%2F`, `%5C`), or a raw `\`, answers `400`, whatever the dispatcher. A character a path segment may not hold unescaped and sent raw (`\`, a space, a non-ASCII byte) is escaped in the path plugins and the upstream receive. An API whose identifiers carry encoded slashes (npm scoped packages, `group%2Fproject` identifiers) sets `x-barbacane-allow-encoded-slashes: true` on those operations, or at the document root, and its upstream must read `%2F` as data.
- More of a spec is enforced. Parameter values are checked as the type their schema names, so a `type: integer` parameter accepts `10` where every value answered 400. Arrays and objects are read in the parameter's `style` and `explode` (`?tag=a&tag=b`, `?ids=1,2`, `?filter[year]=2026`), and a parameter described by `content: application/json` is parsed as JSON. A path parameter keeps `+` as `+` where it was read as a space. `in: cookie` parameters, `application/x-www-form-urlencoded` and `multipart/form-data` bodies are validated, so a client that sent a form or cookie the spec does not allow is answered 400; so is a multipart body with a part header line ended by a bare LF or a part with two `Content-Disposition` headers. Compilation warns with `E1073` of a body schema still not applied.
- A query key or cookie name that is a declared parameter's name followed by `[` (`ids[]=1` beside a declared `ids`) answers `400`, unless the parameter has `style: deepObject`; so does a form body field named after a property that way (`role[]` beside `role`). A client that sends `ids[]=1&ids[]=2` declares the parameter as `ids[]`, or sends `ids=1&ids=2`.
- A JSON request body whose object names a member twice answers `400`, where the last member was validated.
- A request with no `Host` on HTTP/1.1, more than one `Host`, or a `Host` that is not `host[:port]`, and an HTTP/2 request whose `host` header differs from `:authority`, answers `400`. `X-Forwarded-Host` names an absolute-form target's authority rather than its `Host`.
- Behind a trusted proxy, an `X-Forwarded-Host` that is not `host[:port]` gives way to the request's host, and with `--client-ip-header forwarded` the proxy's `X-Forwarded-Proto` and `X-Forwarded-Host` are not read.
- Over TLS, a connection speaks the protocol ALPN negotiated: one that negotiated `http/1.1`, or no protocol, and sends the HTTP/2 preface, or one that negotiated `h2` and sends HTTP/1.1, is closed, where the first bytes chose the protocol.
- A request whose `Upgrade` names `websocket` but is not a valid handshake (a version other than 13, a key that is not 16 bytes in base64, HTTP/1.0, no `Connection: Upgrade`) answers `400`, where the gateway relayed it to the upstream or answered `500`.
- A client's `x-request-id` is kept only when it is at most 128 bytes of visible ASCII; otherwise the gateway generates one. Clients that sent longer ids see generated ones in `x-request-id`.
- A client's `traceparent` is continued only from a `--trusted-proxies` peer: any other request starts its own trace, linked to the client's, and the client's trace context reaches no upstream. Behind a proxy that starts traces, list it in `--trusted-proxies`; to continue every client's trace, as before, start the data plane with `--trust-client-trace-context`.
- Only a request shaped as a WebSocket handshake (a `GET` with `Upgrade: websocket`, `Connection: upgrade` and `Sec-WebSocket-Key`) skips body handling. Any other request carrying an `Upgrade` header has its body read, validated and inspected like every request.
- A request over `--max-headers` or `--max-header-size` is answered `431` (`urn:barbacane:error:header-fields-too-large`), on HTTP/1.1 and HTTP/2 alike, where it was `400`.
- The request body must arrive within `--keepalive-timeout` seconds (60 by default), the deadline its headers already had; a body still incomplete at the deadline is answered `408` and the connection closed.
- `http-upstream`, `ws-upstream`, `lambda` and `fire-and-forget` send `X-Forwarded-For` and `X-Real-IP` set to the client the gateway resolved, and drop the client's own `X-Forwarded-For`, `X-Real-IP` and `Forwarded`. A backend behind a load balancer that wrote the chain sees the load balancer's address unless it is listed in `--trusted-proxies`.
- With the WAF blocking (`x-barbacane-waf` with `mode: blocking`), the Core Rule Set's content type, charset and file extension policies (rules 920420, 920480 and 920440) apply, so a body type or charset outside `tx.allowed_request_content_type` and `tx.allowed_request_content_type_charset`, or a path ending in a restricted extension, is refused. A request body the WAF cannot parse (malformed JSON, a byte order mark, `NaN`, nesting deeper than 128 levels, a multipart part with two `Content-Disposition` lines, XML with a document type declaration) and a request holding more than 1,000 arguments answer `400`, reported under rule id 200002. Tune the CRS policies in its setup file, and send bodies an application parser and the WAF read alike.
- With the WAF on, the gateway asks the upstream for gzip rather than passing the client's `Accept-Encoding`, so responses reach clients uncompressed.
- An IPv4 client of a dual-stack listener is reported as its IPv4 address (`10.0.0.1`, not `::ffff:10.0.0.1`) to plugins, the WAF and logs. In `ip-restriction`, a rule like `::/0` no longer covers IPv4 clients; write `0.0.0.0/0`, and write `10.0.0.0/8` for what was `::ffff:10.0.0.0/104`.
- The gateway handles at most 1,024 requests at once, across connections and HTTP/2 streams, and answers one past that `503` (`urn:barbacane:error:overloaded`) at once, where it queued it. A gateway that serves more requests at once sets `--max-requests-in-flight` (`BARBACANE_MAX_REQUESTS_IN_FLIGHT`).

### Secrets

An `env://` reference may not name the data plane's own settings (`BARBACANE_*`, `OTEL_*`); the data plane refuses to load a configuration that does. Put the value in another variable and name that one.

A field whose value reaches the client, such as a `mock` body, a response header, a `redirect` target or a deny message, no longer takes an `env://` or `file://` reference: compilation fails with `E1076`. The [secrets guide](secrets.md#fields-the-client-receives) lists the fields. Write the value in the spec.

### TLS 1.3 by default

- A TLS listener accepts TLS 1.3 only, where it also accepted TLS 1.2. A client that speaks only TLS 1.2 fails the handshake; `--tls-min-version 1.2` admits it again, with classical key exchange, since post-quantum key exchange needs TLS 1.3. After the upgrade, `barbacane_tls_handshake_failures_total{reason="incompatible"}` counts the clients refused.
- Key exchange prefers hybrid post-quantum X25519MLKEM768, as 0.12 did; `--tls-policy` can now require post-quantum key exchange (see [TLS policy](../reference/cli.md#tls-policy)).
- `--tls-min-version`, `--tls-policy`, `--tls-client-ca` and `--tls-reload-interval` need `--tls-cert`: without it, the gateway exits with code 2 instead of ignoring them and serving plaintext.
- An invalid `BARBACANE_MAX_UPSTREAM_RESPONSE_BYTES` stops the gateway at start, as the other numeric variables do; it fell back to 16 MiB.

### Shutdown and reload

- After `SIGTERM` the gateway accepts no new connection while requests in flight finish, and both health endpoints answer `503` `{"status":"draining"}` meanwhile. A probe that treated a 503 during shutdown as a failure should treat it as "going away".
- In connected mode, the artifact the control plane deployed is kept as `current.bca` in the artifact directory (`--artifact-dir`, `BARBACANE_ARTIFACT_DIR`, `/var/lib/barbacane` in the image, else the directory of `--artifact`), and a restart loads it in place of `--artifact`. The directory must be writable by the data plane's user (uid 65532 in the image): mount a volume there, or deployments are not kept. The start-up log says which file was loaded.
- A hot reload is observed by the next request on every connection. Clients with keep-alive connections no longer need to reconnect to see a deployment.
- A hot reload ends the WebSocket relays of an operation it removes or changes; those of an unchanged operation keep running.

### Connecting to the control plane

- A data plane presents its API key on the WebSocket upgrade, and the control plane refuses an upgrade without a valid one, which is why the data planes are upgraded first: a 1.0 data plane also registers with an older control plane.
- The data plane reads its API key from `BARBACANE_CONTROL_API_KEY` (or `--api-key`). `BARBACANE_API_KEY` is not read.
- A `ws://` link to a control plane on a host other than loopback is refused at start, since the link carries the API key: use `wss://` behind TLS, or pass `--allow-plaintext-control-plane` on a network you trust.
- The data plane downloads deployed artifacts with its own API key. Nothing to configure; a 0.12 data plane could not download them at all.
- A data plane that pins a key loads only a deployment the control plane signed with `BARBACANE_SIGNING_KEY`, for its project, numbered above the one it runs. Once the control plane is upgraded, deploy again: a deployment made before has no signature, and a data plane that pins a key refuses it.

## Specs and compilation

### `barbacane.yaml` refuses unknown keys

A key the format does not have, at the top level or in a plugin entry, fails compilation with an error naming it. A misspelled key (`spec:` for `specs:`) that was ignored now stops the build: fix or remove it. A plugin entry has `path` or `url`, not both, and `sha256` only with `url`.

### Middleware entries match by name

An operation's middleware entry matches the global one by plugin name, without the `@version` suffix. A spec that named `rate-limit@0.1.0` globally and `rate-limit` on an operation ran both; the operation entry now replaces the global one. Check operations that meant to add a second instance of a plugin already in the global chain.

`enabled: false` on an operation's entry drops that one global middleware and keeps the rest; `x-barbacane-middlewares: []` keeps dropping them all.

`x-barbacane-middlewares` must be a list, and each entry an object setting only `name`, `config` and `enabled`. A `null` value, a misspelled key (`confg`) or a wrong type fails compilation with `E1011`; such entries were ignored.

`x-barbacane-dispatch` must be an object setting only `name` and `config`. A misspelled key (`confg`) fails compilation with `E1019`, where the dispatcher ran with its defaults; another shape or a wrong type fails with `E1019` too, where it was reported as a missing dispatcher (`E1020`).

`barbacane validate --format` takes `text` or `json`; another value exits with code 2, where it printed text.

### Schemas the gateway cannot build are errors

A request schema may reach 1024 properties, counted through its `$ref`s; one that reaches more fails compilation with `E1052`. Nesting (`E1051`) and properties count under every keyword that holds a subschema, `not`, `if`, `then`, `else`, `prefixItems`, `patternProperties`, `dependentSchemas` and the `unevaluated` keywords included.

No schema makes the compiler, the data plane or the control plane fetch a URL or read a file. A request schema the gateway cannot build (another `$schema` dialect, a reference outside the spec, an invalid `pattern`) fails compilation with `E1059` where it was accepted and failed at runtime. Keywords beside a `$ref` apply in OpenAPI 3.1 and later, as JSON Schema 2020-12 defines.

### Parameters the gateway cannot read are errors

A parameter without `name` or `in`, with an `in` other than `path`, `query`, `header`, `cookie` and `querystring`, with a `style` its location does not take, with both `schema` and `content`, or with a `content` that names more or fewer than one media type fails compilation with `E1004`. Such a parameter was skipped, or checked as a plain string. So do a `parameters` that is not a list, a `required` that is not a boolean (a YAML `yes` is a string), and a `requestBody` that is not an object, has no `content` map, or holds a media type entry that is not an object: each was read as no check.

### Extensions are checked where they are set

An `x-barbacane-waf` rule set must be in the rule set folder: the one `--waf-ruleset-root` or `BARBACANE_WAF_RULESET_ROOT` names, or else the folder of `barbacane.yaml`. A rule set elsewhere, such as an absolute path outside the project, fails compilation with `E1080`: name its folder with `--waf-ruleset-root`. On the control plane, set `BARBACANE_WAF_RULESET_ROOT` to the folder holding the rule sets specs name.

`x-barbacane-dispatch` outside an operation, `x-barbacane-middlewares` anywhere but the document root and operations, and `x-barbacane-waf` anywhere but the document root fail compilation with `E1017`, on servers, webhooks and AsyncAPI channels, servers and messages as on path items; they had no effect. An unknown `x-barbacane-*` extension in any of those places fails compilation with `E1015`, where it was ignored: a misspelled extension no longer drops what it was meant to set, so remove or correct each one the error names. Every `x-barbacane-waf` key is checked (`E1080`): an unknown key or a value of the wrong type or out of range is refused, where it fell back to a default. An `x-sunset` that is not a date fails with `E1018`; a valid one is sent as a `Sunset` header even on an operation that is not deprecated. `x-barbacane-waf` `mode` is `blocking` or `detection-only`; `detection_only` and `detectiononly` fail with `E1080`. A middleware or dispatcher `config` that is not an object fails with `E1011` or `E1019`. An AsyncAPI operation on a channel without an `address` fails with `E1004`, where it was routed at the channel's key or at `/`.

### Security alternatives the chain cannot honour are errors

An operation's `security` list holds alternatives, any one of which authorizes the request, and the chain runs every authentication middleware. An operation that offers a token or a key, with a middleware for each, compiled and then demanded both; it now fails with `E1035`. Put credentials that are all required in one requirement (`- { bearerAuth: [], apiKeyAuth: [] }`), or remove the alternative the chain does not verify. An empty alternative (`{}`) or one naming only `mutualTLS` fails the same way when the chain authenticates, and so does an `apiKey` alternative in a header or query parameter the middleware does not read. In AsyncAPI, list a channel's `servers` so it reaches only the servers the chain authenticates.

### The Deprecation header is a date

`Deprecation` follows RFC 9745: its value is the date of the deprecation, `@` and the Unix time (`Deprecation: @1782777600`), taken from the operation's new `x-deprecation` extension. `deprecated: true` carries no date and no longer sends `Deprecation: true`. To keep the header, add `x-deprecation` with the date the operation was deprecated; a client that read `true` reads a date. An `x-deprecation` that is not a date, or an `x-sunset` earlier than it, fails with `E1018`.

### YAML is read by a different parser

Specs are read by serde-saphyr, configured to read documents as libyaml did. The constructs a spec can meet that read differently, and what to do:

| Construct | 0.12 | 1.0 | What to do |
|---|---|---|---|
| a file starting with a byte order mark | refused when the top-level mapping has more than one key | read as without the mark | nothing |
| an alias written after its anchor name is reused (`&string` twice, `*string` later) | could resolve to another anchor's node | the last node with that name | check specs that reuse anchor names |
| a block scalar (`|`, `>`) ending the file without a final line break | no trailing line break | one trailing line break | end the file with a line break |
| keys spelled differently but equal as integers (`10` and `0xA`) | two keys | one key, the last kept | spell the keys as strings |
| a line of a flow collection (`[`, `{`) that starts with a tab, as in `tags: [` then `<tab>a,` | read | refused, as YAML 1.2 requires | indent the line with spaces |

The full list of twenty-six classes is in `barbacane_compiler::yaml::differential`.

### Resource limits and `--fetch-plugins`

- A plugin's `[limits]` in `plugin.toml`, and the operator's `limits` on the plugin entry of `barbacane.yaml` or on a project's plugin in the control plane, are checked at compile time: a value outside the ceilings is `E1044`.
- `barbacane init --fetch-plugins` downloads the plugins of the CLI's own version, so a release candidate gets its own plugins.

## Custom plugins

Rebuild every plugin against `barbacane-plugin-sdk` 1.0 and check these.

- **Imports.** A plugin may import the `barbacane` host functions and seven WASI functions (`random_get`, `clock_time_get`, `fd_write`, `sched_yield`, `environ_get`, `environ_sizes_get`, `proc_exit`). Anything else fails compilation with `E1043`, which names the import. A plugin built with `wasm32-wasip1` and a standard library that imports more needs the `wasm32-unknown-unknown` target.
- **SDK types are `#[non_exhaustive]`**: `Request`, `Response`, `HttpRequest`, `HttpResponse`, `Endpoint`, `TlsSettings`, `ldap::Connection`, `ldap::SearchRequest` and `ldap::Entry`, and the enums `Action`, `log::Level`, `ldap::Scope`, `jwt::Audience`, `HttpError`, `LdapError` and `JwtDecodeError`. Build them with their constructors (`Request::new(method, path)`, `Response::new(status)`, `Endpoint::new(url)`) and the `with_*` methods, not as struct literals, and give a `match` on an enum a `_` arm, as a test that matches the `Action` `on_request` returns does.
- **`log::log`** takes a `log::Level` (`log::log(log::Level::Warn, "...")`), not a number; `log::warn`, `log::info` and the others are unchanged.
- **`alloc`** must be exported: the gateway writes the configuration and each request through it and no longer grows a plugin's memory on its own. The SDK macros export it; a plugin written without them exports `alloc(len) -> ptr`.
- **`HttpRequest`** has `tls`, `endpoints` and `retries` fields and implements `Default`: a struct literal adds `..Default::default()`.
- **`init` runs once** per plugin and configuration, and each request runs in a fresh instance started from the memory `init` left. Nothing one request writes is seen by the next. State that must carry across requests goes through the host (`context`, `cache`, `rate_limit`). The [plugin guide](../contributing/plugins.md#instances-and-state) states the contract.
- **`body_access`** must be declared by a middleware that reads the request or response body; without it the host hands it no body.
- **`type`** in `plugin.toml` is `middleware` or `dispatcher`; another value fails compilation with `E1048`.
- **`plugin.toml` is read strictly**: a table or key the format does not have, a `host_functions` name that is not a capability, or a file that is not TOML fails compilation with `E1049`, where it was ignored (`body_access` under `[plugin]` gave the middleware no body).
- **A failure in `on_response`** stops the chain and answers 500, as a failure in `on_request` does. A plugin that let `on_response` fail silently now fails the request.
- **`host_http_stream`** forwards the upstream body to the client and no longer retains it: `host_http_read_result` returns the status and headers only. A plugin that read the streamed body afterwards (for token counting, say) uses `host_http_call` instead, within `max_response_bytes`.
- **Timeouts.** `timeout_ms` on an outbound call is cut to 60 seconds and a WebSocket `connect_timeout_ms` to 30.
- **`host_log`** messages are cut at 4 KiB and their control characters replaced.
- **Metrics** emitted through the `telemetry` capability are their own Prometheus families, `barbacane_plugin_<plugin>_<metric>`, with the plugin's labels as labels (see [Observability](#observability)).
- **Response headers are lists.** `Response.headers` and `HttpResponse.headers` map each name to its values (`BTreeMap<String, Vec<String>>`), one per header field, so an upstream's repeated `set-cookie`, `link` or `www-authenticate` fields reach the client as they were sent. Read with `header(name)` or `header_values(name)`; write with `with_header`, `set_header` or `append_header`. Request headers keep one value per name. The plugin ABI is version 2: a plugin built with an earlier SDK, release candidates included, is refused with `E1045` until it is rebuilt.
- **`path::fill_path_template`** takes the request's `wildcard_params` as a third argument: a `/` in a value stays a separator only in a wildcard parameter, and is `%2F` in any other. Call it as `fill_path_template(template, &req.path_params, &req.wildcard_params)`.
- **`resolve_client_ip`** is gone from the SDK. `req.client_ip` is the address the gateway attributes the request to, already resolved behind its `--trusted-proxies`; read it instead.
- **Response header names are case-insensitive.** The header methods take a name in any case and keep it lower-case, and names that differ only in case are one field: a plugin that set `Content-Type` next to a `content-type` it already had now replaces it instead of sending two fields.

### Official plugins

- `cors` lets a request from an origin outside `allowed_origins` through, without CORS headers (an upstream's included), where it answered `403`; the browser then withholds the response from the page. A same-origin `POST` from an application served next to the API no longer needs the API's own origin listed. A preflight from such an origin is still refused with `403`. A preflight is judged by the `cors` configuration of the operation for the method it asks about: where `GET` and `POST` on one path configure `cors` differently, check that each allows the origins and headers its clients send.
- `jwt-auth` takes a string `groups_claim` value as one group, as `oidc-auth` does: `"admin editor"` and `"CN=Ops,OU=Groups,DC=corp"` are one group each, where they were split on spaces or commas. A token whose string claim lists several groups needs `groups_claim_separator` (`" "` or `","`); an array claim is unchanged. `groups_claim_separator` must not be empty, in both plugins.
- `cel` evaluates expressions as the CEL specification defines them. `in` takes a list or a map, and `&&`, `||` and `!` take booleans: `'admin' in request.claims.roles` with a string `roles` claim, or `!request.claims.email_verified` with a string claim, is an evaluation error that refuses the request with `500`, where it ran a substring test or read the string as a boolean. Check expressions against the claim types your identity provider sends.
- `oauth2-auth` answers `503` (`urn:barbacane:error:introspection-unavailable`) when the introspection endpoint cannot be reached or answers something it cannot read, where it answered `401`. A token the endpoint rejects is still `401`. A client that retried only on `5xx` now retries these.
- `opa-authz`'s `opa_url`, `oidc-auth`'s `issuer_url`, `oauth2-auth`'s `introspection_endpoint` and the `endpoint` of `http-log` and `s3` follow the plaintext rules of a dispatcher's `url`: an `http://` URL fails compilation with `E1031` unless `--allow-plaintext`, where it compiled and the gateway refused the call unless `--allow-plaintext-upstream`.
- `ws-upstream` follows the plaintext rules of `http-upstream`: a `ws://` URL needs `--allow-plaintext` to compile and `--allow-plaintext-upstream` to connect. The handshake sends the upstream URL's host as `Host`, not the client's.
- A plugin's outbound HTTP call waits at most 60 seconds. A `timeout` above 60 in `http-upstream`, `lambda`, `s3`, `oidc-auth`, `oauth2-auth` or `opa-authz`, a `fire-and-forget` `timeout_ms` above 60000, or a `ws-upstream` `connect_timeout` above 30 fails compilation with `E1023`, and so does a `timeout` of `0` in `http-upstream`, `s3`, `ldap-auth`, `oauth2-auth`, `oidc-auth` or `opa-authz`.
- `jwt-auth` refuses `public_key_pem` and `jwks_url`, which it never used. Supply `public_key_jwk`, or use `oidc-auth` for JWKS. ES512 is not accepted (the host verifies ES256 and ES384).
- `cache`, `opa-authz`, `http-log` and `observability` now receive bodies, so a cache hit carries the body, `include_body` works, and body sizes are reported.
- `ldap-auth` refuses a user in none of the `required_groups` with `urn:barbacane:error:authorization-failed` (see [Observability](#observability)).
- `ldap-auth` sends the entry's DN as `x-auth-consumer` when the entry has no `user_attr` attribute (as `uid` is often missing on Active Directory), where it sent the username as typed, so that `Alice` and `alice` are one consumer. An `acl`, `rate-limit` or `cel` rule on such consumers names the DN, or sets `user_attr` to an attribute every entry has (`sAMAccountName`).
- `apikey-auth`, `basic-auth`, `jwt-auth`, `oauth2-auth` and `oidc-auth` answer a refused request with `Content-Type: application/problem+json`, as the gateway and the other plugins do, where they sent `application/json`. The body is unchanged.
- `kafka` refuses a broker named by an IPv6 address while the plugin egress guard is on (`BARBACANE_ALLOW_INTERNAL_EGRESS` unset): name the broker by a host name.
- `ip-restriction` and `rate-limit` no longer take `trusted_proxies`; a configuration that sets it fails compilation with `E1023`. Remove the key and list the proxies on the data plane with `--trusted-proxies` (`BARBACANE_TRUSTED_PROXIES`), which accepts CIDR ranges and applies to every plugin, the WAF and the audit records ([client address](../reference/cli.md#client-address)).
- `redirect`'s `prefix` matches whole path segments: a rule whose prefix ends inside a segment (`/api/v` meant to match `/api/v1` and `/api/v2`) matches neither; write one rule per segment. `request-transformer`'s `strip_prefix` likewise removes whole segments only: `/api/v1` strips `/api/v1/users`, not `/api/v10/users`.
- `request-transformer` with body `remove` or `rename` rules answers `400` for a request whose non-empty body is not JSON, by its content type or because it does not parse, where it forwarded the body unchanged.
- A dispatcher's response reaches the client without the fields its `Connection` header names, nor `Proxy-Connection`, `TE` or `Upgrade`, where they were forwarded.
- A `kafka` dispatcher without `tls: true`, and a `nats` dispatcher with a `nats://` URL, fail compilation with `E1031` as plaintext upstreams do, unless `--allow-plaintext` is given.
- `oidc-auth` uses a discovery document only when its `issuer` is the configured `issuer_url` or `issuer_override`, a trailing `/` aside; a document naming another issuer is not used, and tokens are refused as when discovery fails.
- `barbacane dev` listens on `127.0.0.1:8080` by default, where it listened on every interface; pass `--listen 0.0.0.0:8080` to serve other hosts, such as from a container.
- `rate-limit` counts each partition in two windows, the previous one weighted by how much of it the last `window` seconds cover, where it kept every request's time: a burst at the start of a window holds the quota a little longer than before, and the memory a partition takes no longer grows with `quota`.
- `rate-limit`'s `RateLimit` header gives `reset` as the seconds until a request is admitted again, as the IETF draft defines it, where it gave a Unix timestamp. `X-RateLimit-Reset` stays a Unix timestamp.
- `kafka` sends a record with a key to the partition Kafka's default partitioner picks for it (murmur2 of the key), and records without a key to the topic's partitions in turn, where every record went to partition 0. Consumers that relied on one partition read every partition; records with the same key keep their order.
- `kafka`, `nats`, `oauth2-auth`, `opa-authz` and `cel` answer a failed publish, an unavailable introspection endpoint or policy service, or an expression that cannot be evaluated with a fixed `detail`; the cause is in the data plane's log, as a warning.
- `jwt-auth` and `oidc-auth` refuse with `401` a token without an `exp` claim, and a token whose header lists `crit` extensions. Have the identity provider issue tokens that expire.
- `ldap-auth`'s `group_name_from_dn` defaults to `false`: a group is its full DN, so `required_groups` and `acl` name groups by DN. `group_name_from_dn: true` keeps the first RDN value as the group, and then a group of that name in any OU matches. In group-search mode (`group_base_dn` set), a group is its DN too: `group_name_attr` defaults to empty, and setting it (for example to `cn`) names groups by that attribute, with the same caveat.
- An authentication middleware that admits a request removes the `x-auth-*` headers and the context identity an earlier one set: in a chain of two, policies see the identity of the last one only, where they saw one plugin's consumer with the other's groups.
- `apikey-auth` removes the header or query parameter holding the key before the request goes upstream; an upstream that checks the key itself needs `forward_key: true`. `oidc-auth` with `allow_query_token` removes `access_token` from the query sent upstream.
- `http-log` with `include_headers` logs `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie` and `X-API-Key` as `[REDACTED]`, whatever `redact_headers` says; `redact_headers` adds headers to redact.
- `http-log` also redacts any header or query parameter whose name contains `key`, `token`, `secret`, `password` or `signature` (other than the gateway's `x-auth-*` headers), whatever `redact_headers` says; `redact_query_params` names more query parameters to redact.
- `nats` with the plugin egress guard on connects a `tls://`, `ws://` or `wss://` server at the addresses the guard checked, and sends no server name (SNI) in a TLS handshake. A server behind a proxy that routes on SNI is reached only with internal egress allowed (`BARBACANE_ALLOW_INTERNAL_EGRESS`).
- `cors` matches an origin pattern without a scheme, `*.example.com`, against `https://` origins only, where it admitted `http://` ones too. `https://*.example.com` is accepted; list `http://*.example.com` to admit plaintext subdomains.
- `s3` forwards a client's query parameters only when its `query_params` lists them, and drops the others. A route whose clients send `versionId`, `response-content-type` or another S3 query parameter lists it. A bucket taken from a path parameter must follow S3's naming rules, and a key with a `.` or `..` segment answers `400`.

## Control plane

### Image, port and credentials

- The `barbacane-control` image runs the API alone, as `nonroot` (uid 65532, home `/home/nonroot`), on port 9090. Port 80 and the `/api/` prefix are gone: clients call `http://control:9090/...`.
- The image has no shell. A health check that ran a shell command runs `["CMD", "/usr/local/bin/barbacane-control", "health"]`, and a volume the control plane writes to must be writable by uid 65532.
- `BARBACANE_CONTROL_ADMIN_TOKEN` is required and must be at least 32 bytes (`openssl rand -hex 32`). To rotate it, start with the new token and the old one in `BARBACANE_CONTROL_ADMIN_TOKEN_PREVIOUS`, move the clients, then restart without the previous one.
- `GET /openapi` and `GET /docs` need no token; everything else but `/health`, `/ready` and the data-plane WebSocket does.
- The web interface is gone; `barbacane control <resource> <command>` drives the API from the shell, with one command per operation, `push` and `deploy` for the common flow, and `--output json`.
- A project's data planes hold at most 64 sessions on the control plane at once (`--max-sessions-per-project`, `BARBACANE_CONTROL_MAX_SESSIONS_PER_PROJECT`), within 1,024 in all (`--max-sessions`). A project that runs more data planes raises its share.

### API changes a client sees

- The OpenAPI document describes every operation and is valid OpenAPI 3.1: a nullable field's type is `[T, 'null']` in place of `nullable: true`. Regenerate clients from `/openapi`.
- Every protected operation documents its `401`.
- `GET /projects/{id}/operations` answers 404 for a project that does not exist.
- A project plugin is the registry version a project's specs may use, with its `limits`: `project-plugins add` and `update` no longer take `config` or `priority`, and a request that sends them is refused with `400`. Put the configuration in the specs.
- A plugin registration refuses a name outside lower-case letters, digits and `-`, a version that is not semantic, or a file that is not a WebAssembly module. An API key refuses an unknown scope or an expiry in the past.
- `GET /specs/{id}/content` answers `application/json` for a JSON spec.
- `DELETE /artifacts/{id}` answers `409` for an artifact a project has deployed; deploy another artifact first. Deleting the project still deletes its artifacts.
- The `application/vnd.barbacane.v1+json` content type, which only bodyless responses carried, is gone.
- A list returns at most 100 items unless the request names a `limit` (up to 1000); read longer lists with `limit` and `offset` ([lists](control-plane.md#lists)).

### Probes

`GET /health` is the liveness probe and makes no database query. `GET /ready` answers 200 when the database answers and 503 otherwise. A probe that used `/health` to wait for the database uses `/ready`.

### Data planes

- A data-plane registration is refused with one reason, `registration refused`; the cause is in the control plane's log.
- A registration's `name` is at most 128 characters, its `metadata` 4 KiB; a WebSocket message at most 64 KiB.
- An artifact id a data plane reports is recorded only when the artifact belongs to its project.
- Deleting a data plane ends its session at once. Deleting a project ends its data planes' sessions with `project deleted`, and they do not reconnect.
- A deployment reaches the data planes connected to the control plane instance that received it. Run one control plane instance, or have every data plane connect to the same one.

## Observability

### Problem types

One type per meaning. Update dashboards and alerts that match the old types:

| Was | Is |
|---|---|
| `urn:barbacane:error:internal` (dispatchers, one data-plane path) | `urn:barbacane:error:internal-error` |
| `urn:barbacane:error:forbidden` from `ldap-auth` | `urn:barbacane:error:authorization-failed` |
| `urn:barbacane:error:circuit-open` from `http-upstream` | `urn:barbacane:error:upstream-unavailable` |
| `urn:barbacane:error:<code>` from `cel`'s `on_match.deny` | `urn:barbacane:policy:<code>`: the types an operator names are outside the gateway's |

A request whose body did not arrive in time answers `urn:barbacane:error:request-timeout` (408), and one with too many or too large headers `urn:barbacane:error:header-fields-too-large` (431): new types. The [problem types reference](../reference/problem-types.md) lists every type.

### Metrics

- The `method` label is one of the registered HTTP methods, or `OTHER`.
- A plugin's metrics are their own families: a query on `barbacane_plugin_counter_total{plugin="observability",metric="slo_violation"}` reads `barbacane_plugin_observability_slo_violation_total{slo_ms="..."}`; `barbacane_plugin_histogram` becomes the plugin's own histogram, such as `barbacane_plugin_observability_latency_seconds`, observed in seconds.
- `barbacane_upstream_endpoint_requests_total`, `barbacane_upstream_endpoint_retries_total` and `barbacane_upstream_endpoint_circuit_state` describe `endpoints` pools.
- `barbacane_plugin_metrics_dropped_total` counts metrics a plugin emitted that could not be exported, with the reason.
- `/metrics`, on the gateway's admin API and on the control plane, is served as `application/openmetrics-text; version=1.0.0`, the format of its body. Prometheus reads it; a scraper that accepts only the 0.0.4 text format needs OpenMetrics support.

### Logs

- The control plane logs every request that changes something at `info`, with method, path, status and the credential it authenticated with (`actor`: `admin`, `admin-previous-token` or `none`).
- A plugin's log line cut at 4 KiB carries `truncated=true`.
- A JSON log line carries `request_id` and `trace_id` at the top level, where 0.12 nested them in `span`; a log pipeline that read `span.request_id` reads `request_id`.
- Each request ends with a `request completed` line at `info` (target `barbacane::access`) with method, path, status and duration; `RUST_LOG=info,barbacane::access=off` leaves it out.
- `--log-format` takes `json` or `pretty`, and `--log-level` `error`, `warn`, `info`, `debug` or `trace`; another value stops the gateway with a usage error, where it fell back to a default or silenced the logs.
- A WAF block is logged as `WAF blocked request` or `WAF blocked response`, with the rule's message in `rule_message`.

## Removed features

| Removed | What to do |
|---|---|
| The AI gateway: `ai-proxy`, `ai-prompt-guard`, `ai-token-limit`, `ai-cost-tracker`, `ai-response-guard`, `schemas/ai-gateway.yaml` | A spec dispatching to `ai-proxy` or using these middlewares no longer compiles against the official plugins. Route LLM traffic through `http-upstream`. Drop `barbacane-validate-ai-regex.js` from ruleset downloads. |
| The MCP server: `/__barbacane/mcp`, `x-barbacane-mcp`, `E1060`, `E1061` | A spec that still sets `x-barbacane-mcp` fails compilation with `E1015`. Remove the extension; drop `barbacane-mcp-requires-fields.js` from ruleset downloads. |
| The control plane's web interface and the nginx server in the `barbacane-control` image | Use `barbacane control` and the interactive documentation at `/docs`. |

## Checklist

| Area | Done when |
|---|---|
| signing | every compiler and the control plane have `BARBACANE_SIGNING_KEY`; every data plane has `BARBACANE_TRUSTED_PUBKEY` and starts without `--allow-unsigned` |
| artifacts | every artifact recompiled with the 1.0 compiler and loaded by a 1.0 data plane |
| `barbacane.yaml` and specs | compile without errors; middleware entries checked for `@version`; YAML constructs from the table checked |
| custom plugins | rebuilt on SDK 1.0 (plugin ABI 2); response header code reads and writes lists; `E1043` clean; `body_access` declared where a body is read; `HttpRequest` literals use `Default`; `resolve_client_ip` calls replaced by `req.client_ip`; `fill_path_template` passes `req.wildcard_params` |
| official plugins | `jwt-auth` string group claims that list several groups set `groups_claim_separator`; `cel` expressions checked against the claim types sent; `strip_prefix` and `redirect` prefixes end at a segment boundary |
| proxies | `trusted_proxies` removed from `ip-restriction` and `rate-limit`; the proxies listed in the data plane's `--trusted-proxies` |
| control plane | port 9090; token of 32 bytes or more; clients regenerated from `/openapi`; probes on `/health` and `/ready`; data planes use `BARBACANE_CONTROL_API_KEY` and `wss://` |
| observability | dashboards and alerts updated for the problem types, the `method` label and the plugin metric families; probes parse `/__barbacane/health` for `status` only |
