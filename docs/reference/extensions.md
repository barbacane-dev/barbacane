# Spec Extensions Reference

Complete reference for all `x-barbacane-*` OpenAPI extensions.

## Summary

| Extension | Location | Required | Purpose |
|-----------|----------|----------|---------|
| [`x-barbacane-dispatch`](#x-barbacane-dispatch) | Operation | Yes | Route to dispatcher |
| [`x-barbacane-middlewares`](#x-barbacane-middlewares) | Root / Operation | No | Apply middleware chain |
| [`x-barbacane-waf`](#x-barbacane-waf) | Root | No | Web application firewall rule set and policy |
| [`x-barbacane-allow-encoded-slashes`](#x-barbacane-allow-encoded-slashes) | Root / Operation | No | Let a path parameter hold an encoded `/` or `\` |

The lifecycle extensions `x-deprecation` and `x-sunset`, on an operation, set the `Deprecation` and `Sunset` response headers; the [spec configuration guide](../guide/spec-configuration.md#api-lifecycle) describes them, and a value that is not a date fails compilation with `E1018`.

Any other `x-barbacane-*` key fails compilation with `E1015`, which names each one: a misspelled `x-barbacane-middlewares` would otherwise leave its operations without their middlewares, authentication included.

---

## x-barbacane-dispatch

Specifies how to handle a request for an operation.

### Location

Operation object (`get`, `post`, `put`, `delete`, `patch`, `options`, `head`), or AsyncAPI operation. At the document root or on a path item it has no effect, and compilation fails with `E1017`.

### Schema

```yaml
x-barbacane-dispatch:
  name: string    # Required. Dispatcher name
  config: object  # Optional. Dispatcher-specific configuration
```

### Properties

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `name` | string | Yes | Name of a dispatcher plugin declared in `barbacane.yaml` (e.g., `mock`, `http-upstream`), optionally pinned to its version: `mock@0.1.0` |
| `config` | object | No | Configuration passed to the dispatcher |

A pinned version must be the version of the plugin bundled under that name (`E1046`), and the plugin must be a dispatcher (`E1047`).

### Dispatcher: `mock`

Returns static responses.

```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: integer   # HTTP status (default: 200)
    body: string      # Response body (default: "")
```

### Dispatcher: `http-upstream`

Reverse proxy to HTTP/HTTPS backend.

```yaml
x-barbacane-dispatch:
  name: http-upstream
  config:
    url: string       # One of url, endpoints. Base URL (HTTPS required in production)
    endpoints:        # One of url, endpoints. Instances balanced by weighted round-robin
      - url: string   #   Required. Base URL of the instance
        weight: integer # Optional. Relative share of requests (default: 1)
    retries: integer  # Optional, with endpoints. Other endpoints a failed request may be sent to (default: 1)
    path: string      # Optional. Upstream path template (default: operation path)
    timeout: number   # Optional. Timeout in seconds (default: 30.0)
    tls:              # Optional. PEM files under BARBACANE_SECRETS_DIR
      client_cert: string # Client certificate for mutual TLS; requires client_key
      client_key: string  # Private key of the client certificate; requires client_cert
      ca: string          # CA the upstream certificate is verified against, in place of the system roots
```

`url` and `endpoints` are exclusive, and `retries` requires `endpoints` (`E1023`). See the [dispatchers guide](../guide/dispatchers.md#http-upstream) for load balancing, retries and TLS.

### Dispatcher: `kafka`

Publish messages to Apache Kafka topics.

```yaml
x-barbacane-dispatch:
  name: kafka
  config:
    brokers: string   # Required. Comma-separated broker addresses
    topic: string     # Required. Kafka topic
```

### Dispatcher: `nats`

Publish messages to NATS subjects.

```yaml
x-barbacane-dispatch:
  name: nats
  config:
    url: string       # Required. NATS server URL (e.g. "nats://localhost:4222")
    subject: string   # Required. NATS subject
```

### Dispatcher: `s3`

Proxy requests to AWS S3 or any S3-compatible endpoint with AWS Signature Version 4 signing.

```yaml
x-barbacane-dispatch:
  name: s3
  config:
    access_key_id: string      # Required. AWS access key ID
    secret_access_key: string  # Required. AWS secret access key
    region: string             # Required. AWS region (e.g. "us-east-1")
    session_token: string      # Optional. STS/AssumeRole session token
    endpoint: string           # Optional. Custom S3-compatible endpoint (e.g. "https://minio.internal:9000")
                               #           Always uses path-style URLs when set.
    force_path_style: boolean  # Optional. Use path-style URLs (default: false)
    bucket: string             # Optional. Hard-coded bucket; ignores bucket_param when set
    bucket_param: string       # Optional. Path param name for bucket (default: "bucket")
    key_param: string          # Optional. Path param name for object key (default: "key")
    timeout: number            # Optional. Timeout in seconds (default: 30.0)
```

**URL styles:**
- **Virtual-hosted** (default): `{bucket}.s3.{region}.amazonaws.com/{key}`
- **Path-style** (`force_path_style: true`): `s3.{region}.amazonaws.com/{bucket}/{key}`
- **Custom endpoint**: `{endpoint}/{bucket}/{key}` (always path-style)

**Multi-segment keys** require `{key+}` (wildcard) in the route and `allowReserved: true` on the parameter:

```yaml
paths:
  /storage/{bucket}/{key+}:
    get:
      parameters:
        - { name: bucket, in: path, required: true, schema: { type: string } }
        - { name: key, in: path, required: true, allowReserved: true, schema: { type: string } }
      x-barbacane-dispatch:
        name: s3
        config:
          region: us-east-1
          access_key_id: env://AWS_ACCESS_KEY_ID
          secret_access_key: env://AWS_SECRET_ACCESS_KEY
```

**Single-bucket CDN** (hard-coded bucket, public route):

```yaml
paths:
  /assets/{key+}:
    get:
      parameters:
        - { name: key, in: path, required: true, allowReserved: true, schema: { type: string } }
      x-barbacane-dispatch:
        name: s3
        config:
          bucket: my-assets
          region: eu-west-1
          access_key_id: env://AWS_ACCESS_KEY_ID
          secret_access_key: env://AWS_SECRET_ACCESS_KEY
```

### Dispatcher: `fire-and-forget`

Forwards the request to an upstream (best-effort), discards the result, and returns a static response once the call has ended or timed out.

```yaml
x-barbacane-dispatch:
  name: fire-and-forget
  config:
    url: string           # Required. Upstream URL to forward the request to
    timeout_ms: integer   # Optional. Timeout in milliseconds (default: 5000)
    response:             # Optional. Static response returned to the client
      status: integer     #   HTTP status code (default: 202)
      content_type: string #  Content-Type header (default: "application/json")
      body: string        #   Response body (default: "")
      headers: object     #   Additional response headers (default: {})
```

### Dispatcher: `lambda`

Invokes an AWS Lambda function through its Function URL.

```yaml
x-barbacane-dispatch:
  name: lambda
  config:
    url: string                  # Required. Lambda Function URL (https://<id>.lambda-url.<region>.on.aws/)
    timeout: number              # Optional. Request timeout in seconds, at most 60 (default: 30)
    pass_through_headers: boolean # Optional. Pass the request's headers to the function (default: true)
```

### Dispatcher: `ws-upstream`

Transparent WebSocket proxy. Upgrades the connection and relays frames bidirectionally.

```yaml
x-barbacane-dispatch:
  name: ws-upstream
  config:
    url: string             # Required. Upstream WebSocket URL (ws:// or wss://)
    connect_timeout: number # Optional. Connection timeout in seconds (default: 5)
    path: string            # Optional. Upstream path template with {param} substitution
```

### Secret References

Config values can reference secrets instead of hardcoding sensitive data. Secrets are resolved at gateway startup.

| Scheme | Example | Description |
|--------|---------|-------------|
| `env://` | `env://API_KEY` | Read from environment variable |
| `file://` | `file:///etc/secrets/key` | Read from a file inside `BARBACANE_SECRETS_DIR` (content trimmed) |

**Example with secret reference:**
```yaml
x-barbacane-middlewares:
  - name: request-transformer
    config:
      headers:
        add:
          # The whole value is the reference: UPSTREAM_AUTHORIZATION holds "Bearer <key>".
          Authorization: "env://UPSTREAM_AUTHORIZATION"
x-barbacane-dispatch:
  name: http-upstream
  config:
    url: "https://api.example.com"
```

A secret reference resolves only as a whole value.

If a secret cannot be resolved, the gateway fails to start with exit code 13.

See [Secrets Guide](../guide/secrets.md) for full documentation.

---

## x-barbacane-middlewares

Defines a middleware chain.

### Location

- **Root level**: Applies to all operations (global)
- **Operation level**: Applies to specific operation (after global)

On a path item it has no effect, and compilation fails with `E1017`.

### Schema

```yaml
x-barbacane-middlewares:
  - name: string    # Required. Middleware name
    config: object  # Optional. Middleware-specific configuration
    enabled: bool   # Optional, default true. false at operation level removes the global entries of this plugin
```

### Properties

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `name` | string | Yes | Name of a middleware plugin declared in `barbacane.yaml`, optionally pinned to its version: `cors@0.1.0` (`E1046` if the bundled plugin is another version, `E1047` if it is not a middleware) |
| `config` | object | No | Configuration passed to the middleware |
| `enabled` | boolean | No | `false` on an operation entry removes the global entries of this plugin from the operation's chain and adds nothing. Default `true`. |

The value must be a list, and each entry an object setting only these keys, with these types. Anything else, `null` and a misspelled key such as `confg` included, fails `compile` and `validate` with `E1011`.

### Middleware Merging

Operation middlewares are merged with the global chain. Entries match by plugin name without the `@version` suffix. Every global entry that matches an operation entry is removed, then the operation entries are appended, except those with `enabled: false`, which add nothing. So an operation entry replaces the global entries of its plugin, and `enabled: false` removes them while keeping the rest of the global chain. An empty array (`x-barbacane-middlewares: []`) disables all middlewares for that operation.

### Examples

**Global middlewares:**
```yaml
openapi: "3.1.0"
info:
  title: My API
  version: "1.0.0"

x-barbacane-middlewares:
  - name: correlation-id
    config:
      header_name: x-correlation-id
  - name: rate-limit
    config:
      quota: 100
      window: 60
  - name: cors
    config:
      allowed_origins: ["https://app.example.com"]

paths:
  /users:
    get:
      # Inherits all global middlewares
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.example.com"
```

**Operation-specific middlewares:**
```yaml
paths:
  /admin:
    get:
      security:
        - bearerAuth: []
      x-barbacane-middlewares:
        - name: oidc-auth
          config:
            issuer_url: "https://auth.example.com"
            audience: "my-api"
            required_scopes: "admin:read"
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.example.com"
```

**Override global config:**
```yaml
# Global: 100 req/min
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 100
      window: 60

paths:
  /high-traffic:
    get:
      # Override: 1000 req/min for this endpoint
      x-barbacane-middlewares:
        - name: rate-limit
          config:
            quota: 1000
            window: 60
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.example.com"
```

---

## x-barbacane-waf

Declares the web application firewall for the whole API: the rule set directory, paranoia level, mode, anomaly thresholds, audit logging and response body cap. One block at the spec root.

```yaml
x-barbacane-waf:
  enabled: boolean             # Optional (default: true). false turns the WAF off; ruleset is then not required
  ruleset: string              # Required unless enabled is false. Directory of SecLang .conf files, in the rule set folder
  paranoia_level: integer      # Optional. 1-4 (default: 1)
  mode: string                 # Optional. blocking | detection-only
  thresholds:
    inbound: integer           # Anomaly score that blocks a request
    outbound: integer          # Anomaly score that blocks a response
  max_response_body: integer   # Optional. Response body inspection cap in bytes (default: 1 MiB)
  audit: string                # Optional. off | relevant-only (default) | on
  unsupported_rules: string    # Optional. fail (default) | skip
```

Every key is checked: an unknown key, or a value of the wrong type or out of range, fails compilation with `E1080`. On a path item or an operation the block has no effect, and compilation fails with `E1017`. See the [WAF guide](../guide/waf.md) for the full reference.

---

## x-barbacane-allow-encoded-slashes

Lets a path parameter hold an encoded slash (`%2F`) or backslash (`%5C`), in either case, or a raw backslash, which reaches the upstream as `%5C`. Without it, a request whose path parameter holds one answers `400` (`urn:barbacane:error:bad-request`).

The router splits a path on `/` only, so `/orders/export%2Fq4.csv` matches `/orders/{id}` with `id` = `export/q4.csv`. An upstream that decodes `%2F` before it routes (nginx, WSGI servers such as Flask and Django) reads `/orders/export/q4.csv` and can serve another operation's path, past that operation's middlewares. Set this only for an operation whose upstream reads `%2F` as data, such as an npm registry (`/@scope%2Fname`).

```yaml
paths:
  /packages/{name}:
    get:
      x-barbacane-allow-encoded-slashes: true
```

### Location

- **Root level**: applies to every operation that does not set it
- **Operation level**: applies to the operation, over the root's value

The value is `true` or `false`; anything else fails `compile` and `validate` with `E1021`. On a path item it has no effect, and compilation fails with `E1017`. Where it is `true`, `http-upstream` and `ws-upstream` keep the slash encoded in a `path` template's single-segment parameter, and send the path as received without `path`.

---

## Available Middlewares

### jwt-auth

```yaml
- name: jwt-auth
  config:
    issuer: https://auth.example.com
    audience: my-api
    groups_claim: roles      # Optional: claim to read consumer groups from
    public_key_jwk:          # Key that verifies the token signature
      kty: RSA
      alg: RS256
      n: "0vx7agoebGcQSuu..." # base64url modulus
      e: AQAB
```

Reads the bearer token from `Authorization`. For keys published at a JWKS URL, use `oidc-auth`.

### rate-limit

```yaml
- name: rate-limit
  config:
    quota: 100             # Maximum requests allowed in window
    window: 60             # Window duration in seconds
    policy_name: "default" # Optional: name for RateLimit-Policy header
    partition_key: "client_ip" # Options: "client_ip", "header:<name>", "context:<key>"
    fail_open: false       # Optional: admit requests when the limiter cannot answer (default: refuse with 503)
```

An allowed response carries `X-RateLimit-Policy`, `X-RateLimit-Limit`, `X-RateLimit-Remaining` and `X-RateLimit-Reset`. A `429` carries the IETF draft-ietf-httpapi-ratelimit-headers headers instead:
- `RateLimit-Policy`: Policy description (e.g., `default;q=100;w=60`)
- `RateLimit`: Current limit status; `reset` is the seconds until a request is admitted again
- `Retry-After`: Seconds until quota reset

### cors

```yaml
- name: cors
  config:
    allowed_origins: ["https://app.example.com"]
    allowed_methods: ["GET", "POST", "PUT", "DELETE"]
    allowed_headers: ["Authorization", "Content-Type"]
    max_age: 86400
```

### cache

```yaml
- name: cache
  config:
    ttl: 300                  # TTL in seconds (default: 300)
    vary: ["Accept-Language"] # Headers that differentiate cache entries
    methods: ["GET", "HEAD"]  # Cacheable methods (default: GET, HEAD)
    cacheable_status: [200, 301, 404] # Cacheable status codes
```

Adds `X-Cache` header to responses:
- `HIT`: Response served from cache
- `MISS`: Response not in cache (will be cached if cacheable)

### correlation-id

```yaml
- name: correlation-id
  config:
    header_name: x-correlation-id   # Header carrying the correlation ID
    generate_if_missing: true       # Generate one if the request has none
    trust_incoming: true            # Propagate an incoming correlation ID
    include_in_response: true       # Echo the correlation ID in the response
```

### acl

```yaml
- name: acl
  config:
    allow: ["admin", "editor"]            # Groups allowed access
    deny: ["banned"]                       # Groups denied (precedence over allow)
    allow_consumers: ["superadmin"]        # Consumer IDs allowed (bypass groups)
    deny_consumers: ["attacker"]           # Consumer IDs denied (highest precedence)
    consumer_groups:                        # Static consumer→groups supplement
      free_user: ["premium"]
    message: "Access denied by ACL policy" # Custom 403 message
    hide_consumer_in_errors: false         # Show consumer in error body
```

Reads `x-auth-consumer` and `x-auth-consumer-groups` headers set by upstream auth plugins. Must run after an authentication middleware (basic-auth, jwt-auth, oidc-auth, oauth2-auth, apikey-auth).

Returns RFC 9457 Problem JSON on 403 with `"type": "urn:barbacane:error:acl-denied"`.

### request-transformer

Declarative request transformations before upstream dispatch.

```yaml
- name: request-transformer
  config:
    headers:
      add: { X-Gateway: "barbacane" }   # Add/overwrite headers
      set: { X-Source: "external" }      # Add only if absent
      remove: ["Authorization"]          # Remove by name
      rename: { X-Old: X-New }           # Rename headers
    querystring:
      add: { version: "1.0" }           # Add/overwrite params
      remove: ["internal"]              # Remove params
      rename: { old: new }              # Rename params
    path:
      strip_prefix: "/api/v1"           # Remove path prefix
      add_prefix: "/internal"           # Add path prefix
      replace:                          # Regex replace
        pattern: "/v1/(.*)"
        replacement: "/v2/$1"
    body:
      add: { /metadata/gw: "barbacane" }  # JSON Pointer add
      remove: ["/password"]               # JSON Pointer remove
      rename: { /userName: /user_name }   # JSON Pointer rename
```

Supports variable interpolation: `$client_ip`, `$header.*`, `$query.*`, `$path.*`, `$cookie.*`, `context:*`. The `$`-variables can be embedded in a larger value (e.g. `Bearer $cookie.sso_token`); `context:*` resolves only as a whole value. Variables resolve against the original request. With `skip_if_empty: true`, an `add` or `set` whose value references a variable that resolves to empty is skipped instead of written.

See [Middlewares Guide](../guide/middlewares/transformation.md#request-transformer) for full documentation.

### response-transformer

Declarative response transformations before client delivery.

```yaml
- name: response-transformer
  config:
    status:                              # Map status codes
      200: 201
      400: 403
    headers:
      add: { X-Gateway: "barbacane" }    # Add/overwrite headers
      set: { X-Frame-Options: "DENY" }   # Add only if absent
      remove: ["Server"]                 # Remove by name
      rename: { X-Old: X-New }           # Rename headers
    body:
      add: { /metadata/gw: "barbacane" } # JSON Pointer add
      remove: ["/internal"]              # JSON Pointer remove
      rename: { /userName: /user_name }  # JSON Pointer rename
```

See [Middlewares Guide](../guide/middlewares/transformation.md#response-transformer) for full documentation.

### observability

Observability middleware for SLO monitoring, detailed logging, and a latency histogram, configured where it is used (an operation, or the document root). Its series are labelled by `slo_ms` and `status`, not by operation: operations that share a configuration share series. Per-route latency is `barbacane_request_duration_seconds`, labelled by route template ([metrics](../guide/observability.md#available-metrics)).

```yaml
- name: observability
  config:
    latency_slo_ms: 200           # Emit SLO violation metric if exceeded
    detailed_request_logs: true   # Log request details (method, path, headers, body size)
    detailed_response_logs: true  # Log response details (status, duration, body size)
    emit_latency_histogram: true  # Emit a latency histogram, by status
```

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `latency_slo_ms` | integer | - | Latency threshold in ms; increments `barbacane_plugin_observability_slo_violation_total{slo_ms}` and logs a warning when exceeded |
| `detailed_request_logs` | boolean | `false` | Log incoming request details, at info |
| `detailed_response_logs` | boolean | `false` | Log outgoing response details including duration, at info |
| `emit_latency_histogram` | boolean | `false` | Emit `barbacane_plugin_observability_latency_seconds{status}`, a latency histogram |

---

## Validation Errors

| Code | Message | Cause |
|------|---------|-------|
| E1010 | Routing conflict | Two operations the router files as one route: the same method and path segments (`/users/` is `/users`), with AsyncAPI `send` as `POST` and `receive` as `GET` |
| E1020 | Missing dispatch | Operation has no `x-barbacane-dispatch`. Compilation fails; `barbacane validate` reports it as a warning |
