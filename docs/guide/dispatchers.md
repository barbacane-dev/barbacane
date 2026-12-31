# Dispatchers

Dispatchers handle how requests are processed and responses are generated. Every operation in your OpenAPI or AsyncAPI spec needs an `x-barbacane-dispatch` extension.

## Overview

```yaml
paths:
  /example:
    get:
      x-barbacane-dispatch:
        name: <dispatcher-name>
        config:
          # dispatcher-specific config
```

## Available Dispatchers

All dispatchers are implemented as WASM plugins and must be declared in your `barbacane.yaml` manifest.

### Client address

`http-upstream`, `ws-upstream`, `lambda` (with `pass_through_headers`) and `fire-and-forget` send the client's headers to their backend, with `X-Forwarded-For` and `X-Real-IP` set to the client address the gateway resolved: the TCP peer, or behind a proxy listed in [`--trusted-proxies`](../reference/cli.md#client-address) the address that proxy reported. `X-Forwarded-Proto` and `X-Forwarded-Host` carry the scheme and host the client used, resolved the same way. The client's own `X-Forwarded-For`, `X-Real-IP` and `Forwarded` are not sent, so a backend can trust these headers from the gateway. The host is the request target's authority when it has one (an absolute-form target, or `:authority` on HTTP/2), else its `Host`. A request with no `Host` on HTTP/1.1, more than one, or one that is not `host[:port]` (userinfo, a path, spaces, only dots), and on HTTP/2 a `host` header that names another host than `:authority`, answers `400` before routing.

### mock

Returns static or interpolated responses. Useful for health checks, stubs, and testing.

```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: 200
    body: '{"status":"ok"}'
```

#### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `status` | integer | 200 | HTTP status code |
| `body` | string | `""` | Response body (supports `{{placeholder}}` interpolation) |
| `headers` | object | `{}` | Additional response headers |
| `content_type` | string | `"application/json"` | Content-Type header value |

#### Body Interpolation

The `body` field supports `{{placeholder}}` interpolation with values from the incoming request:

| Placeholder | Description |
|-------------|-------------|
| `{{request.method}}` | HTTP method (GET, POST, etc.) |
| `{{request.path}}` | Request path |
| `{{request.query}}` | Query string (unresolved if absent) |
| `{{request.client_ip}}` | Client IP address |
| `{{headers.<name>}}` | Request header value (case-insensitive fallback). The operation must admit the header, with an `in: header` parameter or a security scheme naming it; another header is absent and the placeholder stays unresolved |
| `{{path_params.<name>}}` | Path parameter value |

Unresolved placeholders are left as-is in the response body.

Values come from the request, so they are encoded for the response's `Content-Type`, a configured `Content-Type` header when there is one, else `content_type`: as the inside of a JSON string for `application/json` and `+json` types (quotes, backslashes, control characters, `<`, `>` and `&` escaped), and as HTML text for every other type (`&`, `<`, `>`, `"` and `'` as entities). Place a JSON placeholder inside a string, as in `{"id": "{{path_params.id}}"}`.

#### Examples

**Simple health check:**
```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: 200
    body: '{"status":"healthy","version":"1.0.0"}'
```

**Interpolated response with auth context:**
```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: 418
    body: '{"error":"I am a teapot","consumer":"{{headers.x-auth-key-name}}"}'
```

**Path parameter echo:**
```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: 200
    body: '{"userId":"{{path_params.userId}}","method":"{{request.method}}"}'
```

**Not found response:**
```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: 404
    body: '{"error":"resource not found"}'
```

**Empty success:**
```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: 204
```

**Custom headers:**
```yaml
x-barbacane-dispatch:
  name: mock
  config:
    status: 200
    body: '<html><body>Hello</body></html>'
    content_type: 'text/html'
    headers:
      X-Custom-Header: 'custom-value'
      Cache-Control: 'no-cache'
```

### http-upstream

Reverse proxy to an HTTP/HTTPS upstream backend. Supports path parameter substitution, header forwarding, and configurable timeouts.

```yaml
x-barbacane-dispatch:
  name: http-upstream
  config:
    url: "https://api.example.com"
    path: "/api/v2/resource"
    timeout: 30.0
```

#### Configuration

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `url` | string | One of `url`, `endpoints` | - | Base URL of the upstream (must be HTTPS in production) |
| `endpoints` | array | One of `url`, `endpoints` | - | Instances of the upstream to balance requests across (see below) |
| `retries` | integer | No | 1 | With `endpoints`: how many other endpoints a failed request may be sent to |
| `path` | string | No | Same as operation path | Upstream path template with `{param}` substitution, starting with `/` |
| `timeout` | number | No | 30.0 | Request timeout in seconds, at most 60 |
| `tls` | object | No | - | Client certificate and CA for the upstream connection (see below) |

##### TLS Configuration (mTLS)

For upstreams that require mutual TLS (client certificate authentication), or that present a certificate from a private CA:

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `tls.client_cert` | string | With `client_key` | PEM client certificate presented to the upstream |
| `tls.client_key` | string | With `client_cert` | PEM private key of the client certificate |
| `tls.ca` | string | No | PEM CA certificate the upstream's certificate must chain to |

**Example with mTLS:**

```yaml
x-barbacane-dispatch:
  name: http-upstream
  config:
    url: "https://secure-backend.internal"
    tls:
      client_cert: certs/client.crt
      client_key: certs/client.key
      ca: certs/ca.crt
```

**Notes:**
- Files are read as `file://` secrets are: from under `BARBACANE_SECRETS_DIR`, with relative paths resolved against it, and never from outside it (after symlinks and `..` are resolved). Without `BARBACANE_SECRETS_DIR`, an upstream with `tls` is unreachable and each request answers 502.
- `client_cert` and `client_key` go together; the config schema refuses one without the other.
- With `ca`, the upstream's certificate is verified against that CA only: the built-in roots are not trusted alongside it.
- A path that resolves to an empty string is no setting. With `ca: env://UPSTREAM_CA` and `UPSTREAM_CA` set to an empty string, the upstream is verified against the built-in roots, so one artifact serves deployments with and without a private CA. An unset variable still stops the gateway at startup, as every `env://` reference does, and an empty path written in the spec fails compilation (`E1023`).
- Clients are built once per distinct `tls` setting and reused across requests.

##### Load balancing across endpoints

List a backend's instances under `endpoints` instead of `url`, each with a `url` and an optional `weight` (at least 1, default 1):

```yaml
x-barbacane-dispatch:
  name: http-upstream
  config:
    endpoints:
      - url: https://orders-1.internal:8443
      - url: https://orders-2.internal:8443
      - url: https://orders-3.internal:8443
        weight: 2
    path: /orders/{orderId}
    timeout: 10
    retries: 1
```

- **Selection**: smooth weighted round-robin. With equal weights it is plain round-robin; an endpoint with weight 2 gets two turns in four here, interleaved with the others. Operations listing the same endpoints and weights share one rotation.
- **Health**: each endpoint has a circuit breaker, keyed by `scheme://host:port`. A transport failure (connect error or timeout, TLS handshake) or a `502`, `503` or `504` counts as a failure; any other response, `500` included, as a success. A request the gateway cannot build counts against no endpoint and goes to no other. Five failures within 60 seconds open the breaker, and the endpoint is skipped; after 30 seconds it takes requests again, the first success closes it and a failure reopens it. When every endpoint is open, requests go to them anyway, so that a burst of false positives does not become an outage.
- **Retries**: a request that never reached its endpoint is sent to the next one whatever its method. One that was sent and answered `502`, `503` or `504`, or not answered in time, is sent to another endpoint only if its method is idempotent (`GET`, `HEAD`, `OPTIONS`, `TRACE`, `PUT`, `DELETE`). `retries` bounds the extra attempts, at most the number of other endpoints, and every attempt shares `timeout`.
- **What applies to `url` applies to every endpoint**: `E1031` for a plaintext URL, the egress guard, and `tls`, which every endpoint of the list uses.
- `url` and `endpoints` are exclusive, and `retries` needs `endpoints`; the config schema refuses anything else (`E1023`).
- An upstream given as a single `url` has no circuit breaker: failing fast on the only endpoint would answer 503 without sending the request anywhere else.
- Rotation and breaker state carry over when a new artifact is loaded, for the pools and endpoints it still lists.
- The plugin needs the `http_pool` capability, so a gateway without pool support refuses this `http-upstream.wasm` when it loads it.

#### Path Parameters

Path parameters from the OpenAPI spec are automatically substituted in the `path` template:

```yaml
# OpenAPI path: /users/{userId}/orders/{orderId}
/users/{userId}/orders/{orderId}:
  get:
    x-barbacane-dispatch:
      name: http-upstream
      config:
        url: "https://backend.internal"
        path: "/api/users/{userId}/orders/{orderId}"

# Request: GET /users/123/orders/456
# Backend: GET https://backend.internal/api/users/123/orders/456
```

A value fills only its own place in the template. Path parameters arrive percent-decoded, and each value is percent-encoded again before it goes in: a `/` stays a path separator in a `{param+}` wildcard and is sent as `%2F` in any other parameter, which fills one segment. A request whose path parameter holds an encoded `%2F` or `%5C`, or a raw `\`, answers `400` unless the operation sets [`x-barbacane-allow-encoded-slashes`](../reference/extensions.md#x-barbacane-allow-encoded-slashes); where it does, `/users/1%2Fsecrets` reaches the upstream as `/api/users/1%2Fsecrets`, not `/api/users/1/secrets`, and every other character outside the unreserved set and `!$&'()*+,=:@` is encoded, so `?`, `#` and `;` stay part of the path. A value with a `.` or `..` segment answers `400` (`urn:barbacane:error:bad-request`). Without `path`, the upstream receives the request's path in the canonical form the gateway routes, which drops a trailing `/` and decodes escaped letters and digits (see [request values](spec-configuration.md#request-values)). The data plane also refuses, with `400`, any request whose path holds a `.` or `..` segment, in any spelling (`%2e%2e`, `..%2F`), before routing it, a segment followed by `;` path parameters included (`..;`, which servlet containers resolve as `..`).

#### Path Rewriting

Map frontend paths to different backend paths:

```yaml
# Frontend: /v2/products
# Backend: https://catalog.internal/api/v1/catalog/products
/v2/products:
  get:
    x-barbacane-dispatch:
      name: http-upstream
      config:
        url: "https://catalog.internal"
        path: "/api/v1/catalog/products"
```

#### Wildcard Proxy

Proxy any path to upstream using a greedy wildcard parameter (`{param+}`):

```yaml
/proxy/{path+}:
  get:
    parameters:
      - name: path
        in: path
        required: true
        allowReserved: true
        schema:
          type: string
    x-barbacane-dispatch:
      name: http-upstream
      config:
        url: "https://httpbin.org"
        path: "/{path}"
        timeout: 10.0
```

#### Timeout Override

Per-operation timeout for long-running operations, up to 60 seconds:

```yaml
/reports/generate:
  post:
    x-barbacane-dispatch:
      name: http-upstream
      config:
        url: "https://reports.internal"
        path: "/generate"
        timeout: 60.0  # the longest a plugin's outbound call may take
```

#### Error Handling

The upstream's response reaches the client without its hop-by-hop fields (RFC 9110 7.6.1): `Connection`, the fields it names, `Keep-Alive`, `Proxy-Connection`, `TE` and `Upgrade`. The gateway does the same for every dispatcher's response.

The dispatcher returns RFC 9457 error responses:

| Status | Condition |
|--------|-----------|
| 400 Bad Request | A path parameter with a `.` or `..` segment, or a header no HTTP message can carry: a name that is not a token, or a value with a control character other than tab, such as a line break a middleware copied from a decoded parameter. Neither is sent |
| 502 Bad Gateway | Connection failed or upstream returned invalid response |
| 504 Gateway Timeout | Request exceeded configured timeout |

#### Security

- **HTTPS required in production**: `http://` URLs are rejected by the compiler (E1031)
- **Development mode**: Use `--allow-plaintext` at compile time and `--allow-plaintext-upstream` at runtime
- **TLS**: Uses rustls with the built-in CA roots by default
- **mTLS**: Configure `tls.client_cert` and `tls.client_key` for mutual TLS authentication
- **Private CA**: `tls.ca` verifies the upstream against that CA alone
- **Client address**: `X-Forwarded-For` and `X-Real-IP` name the client the gateway resolved, and `X-Forwarded-Proto` and `X-Forwarded-Host` the scheme and host it used, never a value the client wrote (see [Client address](#client-address))

### lambda

Invokes AWS Lambda functions via Lambda Function URLs. Implemented as a WASM plugin. The request's path and query follow the Function URL, so the function reads them as `rawPath` and `rawQueryString`.

```yaml
x-barbacane-dispatch:
  name: lambda
  config:
    url: "https://abc123.lambda-url.us-east-1.on.aws/"
```

#### Configuration

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `url` | string | Yes | - | Lambda Function URL |
| `timeout` | number | No | 30.0 | Request timeout in seconds, at most 60 |
| `pass_through_headers` | boolean | No | true | Pass incoming headers to Lambda |

#### Setup

1. Enable Lambda Function URLs in AWS Console or via CLI
2. Use the generated URL in your OpenAPI spec

A Function URL created with `--auth-type NONE` is public: whoever learns it invokes the function directly, past the gateway's authentication, rate limits and firewall. The `lambda` dispatcher does not sign its requests, so `AWS_IAM` Function URLs cannot be used. Have the gateway add a secret header the function checks: a `request-transformer` entry that sets, for example, `x-gateway-secret` from `env://LAMBDA_GATEWAY_SECRET`, and a function that refuses requests without it.

```bash
# Enable Function URL for your Lambda
aws lambda create-function-url-config \
  --function-name my-function \
  --auth-type NONE

# Get the URL
aws lambda get-function-url-config --function-name my-function
```

#### Examples

**Basic Lambda invocation:**
```yaml
/api/process:
  post:
    x-barbacane-dispatch:
      name: lambda
      config:
        url: "https://abc123.lambda-url.us-east-1.on.aws/"
```

**With custom timeout:**
```yaml
/api/long-running:
  post:
    x-barbacane-dispatch:
      name: lambda
      config:
        url: "https://xyz789.lambda-url.eu-west-1.on.aws/"
        timeout: 60.0
```

#### Request/Response Format

The dispatcher passes the incoming HTTP request to Lambda:
- Method, headers, and body are forwarded
- Lambda should return a standard HTTP response

Lambda response format:
```json
{
  "statusCode": 200,
  "headers": {"content-type": "application/json"},
  "body": "{\"result\": \"success\"}"
}
```

#### Error Handling

| Status | Condition |
|--------|-----------|
| 502 Bad Gateway | Lambda invocation failed or returned invalid response |
| 504 Gateway Timeout | Request exceeded configured timeout |

### kafka

Publishes messages to Apache Kafka topics. Designed for AsyncAPI specs using the sync-to-async bridge pattern: HTTP POST requests publish messages and return 202 Accepted. Uses a pure-Rust Kafka client with connection caching and a dedicated runtime. The request body is the message value as the client sent it, text or bytes.

```yaml
x-barbacane-dispatch:
  name: kafka
  config:
    brokers: "kafka.internal:9092"
    topic: "user-events"
```

#### Configuration

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `brokers` | string | Yes | - | Comma-separated Kafka broker addresses (e.g. `"kafka:9092"` or `"broker1:9092, broker2:9092"`) |
| `topic` | string | Yes | - | Kafka topic to publish to |
| `key` | string | No | - | Message key expression (see below) |
| `ack_response` | object | No | - | Custom acknowledgment response |
| `include_metadata` | boolean | No | false | Include partition/offset in response |
| `headers_from_request` | array | No | `[]` | Request headers to forward as message headers, matched in any case and sent under the name written here. Every message also carries `x-request-id`, `traceparent` and `tracestate` |
| `tls` | boolean | No | false | Connect to the brokers over TLS (Kafka's `SSL` listeners) |

With `tls`, every broker connection, to the brokers the cluster advertises as well, runs TLS 1.2 or 1.3 and verifies the broker's certificate against the Mozilla root certificates for the broker's host name. Without it, messages and their headers cross the network in plaintext, and compilation fails with `E1031` unless `--allow-plaintext` is given. A private certificate authority and SASL authentication are not supported.

Broker connections pass the plugin egress guard ([`BARBACANE_ALLOW_INTERNAL_EGRESS`](../reference/configuration.md#security-environment-variables)): those to the brokers in `brokers` and those to every broker the cluster advertises. While the guard is on, the gateway relays each Kafka connection through a SOCKS5 relay it runs on a loopback port, and a broker in `brokers` is named by a host name or an IPv4 address, not an IPv6 address.

##### Key Expression

The `key` property supports dynamic expressions:

| Expression | Description |
|------------|-------------|
| `$request.header.X-Key` | Extract key from request header (the name matches in any case) |
| `$request.path.userId` | Extract key from path parameter |
| `literal-value` | Use a literal string value |

A record with a key goes to the partition Kafka's default partitioner picks for it (the key's murmur2 hash, modulo the topic's partitions), so the records of one key stay in order on one partition and consumers of other clients see them where they expect. A record without a key goes to the topic's partitions in turn. The partition count is read from the cluster and kept for a minute; when the cluster's metadata cannot be read, the last count read is used, however old. With no count read yet, a record with a key is refused (`502`), and one without a key goes to partition 0.

##### Custom Acknowledgment Response

Override the default 202 Accepted response:

```yaml
x-barbacane-dispatch:
  name: kafka
  config:
    brokers: "kafka.internal:9092"
    topic: "orders"
    ack_response:
      body: {"queued": true, "estimatedDelivery": "5s"}
      headers:
        X-Queue-Name: "orders"
```

#### Examples

**Basic Kafka publish:**
```yaml
# AsyncAPI spec
asyncapi: "3.0.0"
info:
  title: Order Events
  version: "1.0.0"
channels:
  orderEvents:
    address: /events/orders
    messages:
      OrderCreated:
        payload:
          type: object
          properties:
            orderId:
              type: string
operations:
  publishOrder:
    action: send
    channel:
      $ref: '#/channels/orderEvents'
    x-barbacane-dispatch:
      name: kafka
      config:
        brokers: "kafka.internal:9092"
        topic: "order-events"
        key: "$request.header.X-Order-Id"
        include_metadata: true
```

**With request header forwarding:**
```yaml
x-barbacane-dispatch:
  name: kafka
  config:
    brokers: "kafka.internal:9092"
    topic: "audit-events"
    headers_from_request:
      - "x-correlation-id"
      - "x-user-id"
```

#### Response

On successful publish, returns 202 Accepted:

```json
{
  "status": "accepted"
}
```

With `include_metadata: true` it also carries the record's place:

```json
{
  "status": "accepted",
  "topic": "order-events",
  "partition": 3,
  "offset": 12345
}
```

#### Error Handling

| Status | Condition |
|--------|-----------|
| 502 Bad Gateway | Kafka publish failed |

The `502` (`urn:barbacane:error:kafka-publish-failed`) does not say why the publish failed; the data plane logs the cause as a `Kafka publish failed` warning. A publish takes at most 15 seconds in all, connecting and reading the topic's partitions included, so a broker that accepts connections and does not answer fails requests after that time rather than holding them.

### nats

Publishes messages to NATS subjects. Designed for AsyncAPI specs using the sync-to-async bridge pattern. Uses a pure-Rust NATS client with connection caching and a dedicated runtime.

```yaml
x-barbacane-dispatch:
  name: nats
  config:
    url: "nats://nats.internal:4222"
    subject: "notifications.user"
```

#### Configuration

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `url` | string | Yes | - | NATS server URL (e.g. `"nats://localhost:4222"`); `tls://` connects over TLS, verifying the server's certificate, `nats://` in plaintext, and `ws://` and `wss://` over WebSocket; a `nats://` or `ws://` URL, or one with no scheme, which is reached as `nats://`, fails compilation with `E1031` unless `--allow-plaintext` is given. With the egress guard on, the gateway connects to the addresses it checked rather than resolving the name again, and verifies a `tls://` or `wss://` server's certificate against the name in the URL without sending it in the handshake (no SNI). Credentials in the URL are not used |
| `subject` | string | Yes | - | NATS subject to publish to: dot-separated tokens, without wildcards (`*`, `>`), empty tokens or whitespace, since a message is published to one subject. Any other value fails the plugin's `init` |
| `ack_response` | object | No | - | Custom acknowledgment response |
| `headers_from_request` | array | No | `[]` | Request headers to forward as message headers, matched in any case and sent under the name written here. Every message also carries `x-request-id`, `traceparent` and `tracestate` |

The request body is the message payload as the client sent it, text or bytes.

#### Examples

**Basic NATS publish:**
```yaml
asyncapi: "3.0.0"
info:
  title: Notification Service
  version: "1.0.0"
channels:
  notifications:
    address: /notifications/{userId}
    parameters:
      userId:
        schema:
          type: string
    messages:
      Notification:
        payload:
          type: object
          required:
            - title
          properties:
            title:
              type: string
            body:
              type: string
operations:
  sendNotification:
    action: send
    channel:
      $ref: '#/channels/notifications'
    x-barbacane-dispatch:
      name: nats
      config:
        url: "nats://nats.internal:4222"
        subject: "notifications"
        headers_from_request:
          - "x-request-id"
```

**Custom acknowledgment:**
```yaml
x-barbacane-dispatch:
  name: nats
  config:
    url: "nats://nats.internal:4222"
    subject: "events.user.signup"
    ack_response:
      body: {"accepted": true}
      headers:
        X-Subject: "events.user.signup"
```

#### Response

On successful publish, returns 202 Accepted:

```json
{
  "status": "accepted",
  "subject": "notifications"
}
```

#### Error Handling

| Status | Condition |
|--------|-----------|
| 502 Bad Gateway | NATS publish failed |

The `502` (`urn:barbacane:error:nats-publish-failed`) does not say why the publish failed; the data plane logs the cause as a `NATS publish failed` warning.

### s3

Proxies requests to AWS S3 or any S3-compatible object storage (MinIO, RustFS, Ceph, etc.) with AWS Signature Version 4 signing. Supports multi-bucket routing via path parameters and single-bucket CDN-style routes.

```yaml
x-barbacane-dispatch:
  name: s3
  config:
    region: us-east-1
    access_key_id: env://AWS_ACCESS_KEY_ID
    secret_access_key: env://AWS_SECRET_ACCESS_KEY
```

#### Configuration

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `access_key_id` | string | Yes | - | AWS access key ID. Supports `env://` references (e.g. `env://AWS_ACCESS_KEY_ID`) |
| `secret_access_key` | string | Yes | - | AWS secret access key. Supports `env://` references |
| `region` | string | Yes | - | AWS region (e.g. `us-east-1`, `eu-west-1`) |
| `session_token` | string | No | - | Session token of temporary credentials. Supports `env://` references, resolved once when the gateway loads the artifact: the token is not refreshed, so temporary credentials past their expiry are refused with `403` until the next load |
| `endpoint` | string | No | - | Custom S3-compatible endpoint URL (e.g. `https://minio.internal:9000`), optionally with a path prefix that goes before the bucket (`https://gateway.internal/storage`). When set, path-style URLs are always used |
| `force_path_style` | boolean | No | `false` | Use path-style URLs (`s3.{region}.amazonaws.com/{bucket}/{key}`) instead of virtual-hosted style. Automatically `true` when `endpoint` is set |
| `bucket` | string | No | - | Hard-coded bucket name. When set, `bucket_param` is ignored. Use for single-bucket routes like `/assets/{key+}` |
| `bucket_param` | string | No | `"bucket"` | Name of the path parameter that holds the bucket. The client then chooses the bucket among all those the credentials reach (see below) |
| `key_param` | string | No | `"key"` | Name of the path parameter that holds the object key |
| `fallback_key` | string | No | - | Fallback object key for SPA routing. When set, a 403 or 404 on a GET or HEAD request triggers a second S3 request, with the same method, for this key (e.g. `index.html`). Query parameters are stripped from the S3 request to avoid SigV4 signature errors |
| `query_params` | array | No | `[]` | Query parameters forwarded to S3, by name as the client writes them (e.g. `[versionId]`). They are signed with the gateway's credentials; other query parameters are dropped. Ignored when `fallback_key` is set |
| `timeout` | number | No | `30` | Request timeout in seconds, at most 60 |
| `tls` | object | No | - | Client certificate and CA for the endpoint connection, as for [`http-upstream`](#tls-configuration-mtls) (see below) |

#### URL Styles

**Virtual-hosted (default for AWS S3):**
```
Host: {bucket}.s3.{region}.amazonaws.com
Path: /{key}
```

**Path-style (set `force_path_style: true` or when `endpoint` is set):**
```
Host: s3.{region}.amazonaws.com   # or custom endpoint host
Path: /{bucket}/{key}
```

Custom endpoints always use path-style regardless of `force_path_style`.

A bucket taken from a path parameter must follow S3's naming rules (3 to 63 lowercase letters, digits, `.` or `-`, starting and ending with a letter or digit, not an IP address); any other value answers `400`, so a request cannot choose the host. The client then chooses the bucket, and the gateway signs the request with its own credentials: a route that takes the bucket from the path serves every bucket those credentials can read or write, not only the ones it was meant for. Give the gateway credentials scoped to the buckets the route serves, or set `bucket`. The key is sent percent-encoded exactly as it is signed, so `?`, `#` and `%` in a key are part of the key; a key with a `.` or `..` segment answers `400`.

#### Wildcard Keys

Use `{key+}` (greedy wildcard) to capture multi-segment S3 keys containing slashes:

```yaml
/files/{bucket}/{key+}:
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

`GET /files/uploads/2024/01/report.pdf` → S3 key `2024/01/report.pdf` in bucket `uploads`.

#### Private CA and mutual TLS

An endpoint whose certificate a private CA issued, such as an on-premises MinIO, RustFS or StorageGRID, is verified against that CA with `tls.ca`. `tls` takes the settings of [`http-upstream`](#tls-configuration-mtls) and follows its rules: PEM files under `BARBACANE_SECRETS_DIR`, `client_cert` with `client_key`, and a CA that replaces the built-in roots.

```yaml
x-barbacane-dispatch:
  name: s3
  config:
    region: us-east-1
    endpoint: https://grid.internal:10443
    bucket: uploads
    access_key_id: env://S3_ACCESS_KEY_ID
    secret_access_key: env://S3_SECRET_ACCESS_KEY
    tls:
      ca: env://S3_CA_FILE
```

With `S3_CA_FILE=ca.pem`, the endpoint is verified against `$BARBACANE_SECRETS_DIR/ca.pem`. With `S3_CA_FILE` set to an empty string, against the built-in roots, as for an endpoint with a public certificate.

#### SPA Fallback

Set `fallback_key` to serve a default object (typically `index.html`) when S3 returns a 403 or 404 on a GET or HEAD request. S3 answers 403 for a missing key when the credentials lack `s3:ListBucket`. This enables client-side routing for single-page applications:

```yaml
x-barbacane-dispatch:
  name: s3
  config:
    region: us-east-1
    bucket: my-spa
    access_key_id: env://AWS_ACCESS_KEY_ID
    secret_access_key: env://AWS_SECRET_ACCESS_KEY
    fallback_key: index.html
```

`GET /dashboard/settings` → S3 returns 404 → re-fetches `index.html` from the same bucket.

When `fallback_key` is set, query parameters are automatically stripped from the S3 request. Frontend query strings (e.g. `?code=...&state=...` from OIDC callbacks) belong to the client-side router — forwarding them to S3 would invalidate the SigV4 signature and prevent the 404→fallback path from triggering.

#### Examples

**Multi-bucket proxy with OIDC authentication:**
```yaml
paths:
  /storage/{bucket}/{key+}:
    get:
      parameters:
        - { name: bucket, in: path, required: true, schema: { type: string } }
        - { name: key, in: path, required: true, allowReserved: true, schema: { type: string } }
      security:
        - bearerAuth: []
      x-barbacane-middlewares:
        - name: oidc-auth
          config:
            issuer_url: https://auth.example.com
            audience: my-api
      x-barbacane-dispatch:
        name: s3
        config:
          region: eu-west-1
          access_key_id: env://AWS_ACCESS_KEY_ID
          secret_access_key: env://AWS_SECRET_ACCESS_KEY
```

**Single-bucket CDN (hard-coded bucket, rate limited):**
```yaml
paths:
  /assets/{key+}:
    get:
      parameters:
        - { name: key, in: path, required: true, allowReserved: true, schema: { type: string } }
      x-barbacane-middlewares:
        - name: rate-limit
          config:
            quota: 120
            window: 60
      x-barbacane-dispatch:
        name: s3
        config:
          region: us-east-1
          bucket: public-assets
          access_key_id: env://AWS_ACCESS_KEY_ID
          secret_access_key: env://AWS_SECRET_ACCESS_KEY
```

**S3-compatible storage (MinIO / RustFS):**
```yaml
x-barbacane-dispatch:
  name: s3
  config:
    region: us-east-1
    endpoint: https://minio.internal:9000
    access_key_id: env://MINIO_ACCESS_KEY
    secret_access_key: env://MINIO_SECRET_KEY
    bucket: uploads
```

**Temporary credentials (STS / AssumeRole / IRSA):**
```yaml
x-barbacane-dispatch:
  name: s3
  config:
    region: us-east-1
    access_key_id: env://AWS_ACCESS_KEY_ID
    secret_access_key: env://AWS_SECRET_ACCESS_KEY
    session_token: env://AWS_SESSION_TOKEN
    bucket: my-bucket
```

**SPA with OIDC authentication (fallback to `index.html`):**
```yaml
paths:
  /{path+}:
    get:
      parameters:
        - { name: path, in: path, required: true, allowReserved: true, schema: { type: string } }
      x-barbacane-dispatch:
        name: s3
        config:
          region: us-east-1
          bucket: my-spa
          access_key_id: env://AWS_ACCESS_KEY_ID
          secret_access_key: env://AWS_SECRET_ACCESS_KEY
          key_param: path
          fallback_key: index.html
```

#### Error Handling

| Status | Condition |
|--------|-----------|
| 400 Bad Request | Missing bucket or key path parameter, a bucket name outside S3's naming rules, or a key with a `.` or `..` segment |
| 502 Bad Gateway | `host_http_call` failed (network error, endpoint unreachable) |
| 206 / 304 / 412 | Passed through from S3, for a request with `Range` or a conditional header |
| 403 / 404 / 5xx | Passed through transparently from S3, except a 403 or 404 a `fallback_key` answers |

#### Security

- **Credentials**: Use `env://` references so secrets are never baked into spec files or compiled artifacts
- **Session tokens**: `session_token` takes the token of temporary credentials, read once when the gateway loads the artifact. It is not refreshed: reload the gateway with new credentials before they expire
- **Query parameters**: only those listed in `query_params` reach S3, signed with the gateway's credentials. By default none does, so a client cannot add `response-content-type` or `response-content-disposition` overrides, a `versionId`, or a subresource such as `acl` to a request the gateway signs
- **Request headers**: a GET or HEAD forwards the client's `Range`, `If-Match`, `If-None-Match`, `If-Modified-Since` and `If-Unmodified-Since`, so a client can resume a download or revalidate a cached object; an upload forwards `Content-Type`. No other request header reaches S3
- **Signing**: All requests are signed with AWS Signature Version 4. The signed headers are `host`, `x-amz-content-sha256`, `x-amz-date`, `x-amz-security-token` (when a session token is present), and the forwarded `Range` and conditional headers
- **Binary objects**: bodies travel as bytes, so images, archives and other binary objects are served as stored

### ws-upstream

WebSocket proxy. Upgrades the client connection to WebSocket and relays frames bidirectionally to an upstream WebSocket server. The gateway handles the full lifecycle: handshake, frame relay, and connection teardown. The subprotocols the client offers (`Sec-WebSocket-Protocol`) reach the upstream, and the one it picks is returned in the client's `101`. No extension is negotiated: the relay passes frames as they are, so compression (`permessage-deflate`) is not offered to the upstream and not accepted from the client.

A request whose `Upgrade` names `websocket` must be a valid handshake (RFC 6455 §4.2.1): a `GET` over HTTP/1.1 with `Connection: Upgrade`, a `Sec-WebSocket-Key` of 16 bytes in base64 and `Sec-WebSocket-Version: 13`. Anything else answers `400` before the upstream is contacted, and a version other than 13 is answered with `Sec-WebSocket-Version: 13`.

A browser sends `Origin` on a WebSocket handshake and makes no preflight, and `cors` does not refuse an origin it does not list, so it does not stop a page on another site from opening a WebSocket with the user's cookies. Check `Origin` on an operation whose upstream trusts cookies, with a `cel` rule (`request.headers['origin'] == 'https://app.example'`) or in the upstream.

```yaml
x-barbacane-dispatch:
  name: ws-upstream
  config:
    url: "wss://echo.internal:8443"
```

#### Configuration

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `url` | string | Yes | - | Upstream WebSocket URL (`ws://` or `wss://`) |
| `connect_timeout` | number | No | 5 | Connection timeout in seconds (0.1–30) |
| `path` | string | No | Same as operation path | Upstream path template with `{param}` substitution |

#### How It Works

1. Client sends an HTTP request with `Upgrade: websocket`
2. The plugin validates the upgrade header and connects to the upstream WebSocket server
3. On success, the gateway returns `101 Switching Protocols` to the client
4. Frames are relayed bidirectionally between client and upstream until either side closes, or until no frame (pings included) crosses in either direction for 5 minutes; the gateway then sends both a Close 1001 (going away)

A reload (a deployment in connected mode, a change under `barbacane dev`) ends, with a Close 1001, the relays of an operation the new artifact removes or changes, its middlewares included, so a route taken out or one that now authenticates keeps no open relay; the relays of an unchanged operation keep running. A relayed connection counts against `--max-connections` until it closes. A message, or a frame, longer than [`--max-body-size`](../reference/cli.md) in either direction ends the relay, as a request body over it is refused.

The middleware chain (`x-barbacane-middlewares`) runs on the initial HTTP request and can inspect/modify headers, enforce authentication, apply rate limiting, etc. Once the connection is upgraded, middleware is bypassed for individual frames.

#### Path Parameters

Path parameters from the OpenAPI spec are substituted in the `path` template:

```yaml
/ws/{room}:
  get:
    parameters:
      - name: room
        in: path
        required: true
        schema:
          type: string
    x-barbacane-dispatch:
      name: ws-upstream
      config:
        url: "wss://chat.internal:8443"
        path: "/rooms/{room}"

# Request: GET /ws/general → Upstream: wss://chat.internal:8443/rooms/general
```

#### Query String Forwarding

Query parameters from the client request are automatically forwarded to the upstream URL:

```
Client: GET /ws/echo?token=abc → Upstream: wss://echo.internal:8443/ws/echo?token=abc
```

#### Examples

**Basic WebSocket proxy:**
```yaml
/ws:
  get:
    x-barbacane-dispatch:
      name: ws-upstream
      config:
        url: "wss://backend.internal:8443"
```

**With authentication and path routing:**
```yaml
/ws/{room}:
  get:
    parameters:
      - name: room
        in: path
        required: true
        schema:
          type: string
    security:
      - bearerAuth: []
    x-barbacane-middlewares:
      - name: oidc-auth
        config:
          issuer_url: "https://auth.example.com"
          audience: "chat"
          allow_query_token: true  # browsers cannot set headers on a WebSocket
    x-barbacane-dispatch:
      name: ws-upstream
      config:
        url: "wss://realtime.internal"
        path: "/rooms/{room}"
        connect_timeout: 10
```

**Secure upstream (WSS):**
```yaml
/live:
  get:
    x-barbacane-dispatch:
      name: ws-upstream
      config:
        url: "wss://stream.example.com"
        connect_timeout: 15
```

#### Error Handling

| Status | Condition |
|--------|-----------|
| 400 Bad Request | Missing `Upgrade: websocket` header |
| 502 Bad Gateway | Upstream connection failed or timed out |

#### Security

- **WSS in production**: `ws://` URLs are rejected by the compiler (E1031) and refused by the gateway
- **Development mode**: Use `--allow-plaintext` at compile time and `--allow-plaintext-upstream` at runtime
- **Host**: the handshake's `Host` names the upstream URL's host; the client's `Host` is not sent
- **Authentication**: Apply auth middleware (jwt-auth, oidc-auth, etc.) to protect WebSocket endpoints — middleware runs on the initial upgrade request

### fire-and-forget

Forwards the incoming request to a configured upstream URL, discards the result, and returns a static response once the call has ended or timed out. Useful for webhook ingestion, async job submission, and audit trails.

The outbound HTTP call is best-effort: if the upstream is unreachable or returns an error, the client still receives the configured response.

```yaml
x-barbacane-dispatch:
  name: fire-and-forget
  config:
    url: "https://backend.internal/ingest"
    response:
      status: 202
      body: '{"accepted": true}'
```

#### Configuration

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `url` | string | Yes | - | Upstream URL to forward the request to |
| `timeout_ms` | integer | No | 5000 | Timeout in milliseconds for the upstream HTTP call, at most 60000 |
| `response` | object | No | See below | Static response returned to the client |

##### Response Object

| Property | Type | Required | Default | Description |
|----------|------|----------|---------|-------------|
| `status` | integer | No | 202 | HTTP status code |
| `content_type` | string | No | `application/json` | Content-Type header value |
| `body` | string | No | `""` | Response body |
| `headers` | object | No | `{}` | Additional response headers |

#### How It Works

1. The request arrives (already processed by the middleware chain)
2. The dispatcher forwards method, headers, and body to the configured `url`
3. The upstream response is discarded; a connection failure, a timeout or a status of 400 or above is logged as a warning
4. The configured static response is returned to the client

Because the upstream call happens synchronously in the WASM runtime, the client does wait for the HTTP call to complete (or time out). For truly decoupled async processing, consider using the `kafka` or `nats` dispatchers with a consumer behind them.

#### Examples

**Webhook ingestion:**
```yaml
/webhooks/stripe:
  post:
    x-barbacane-dispatch:
      name: fire-and-forget
      config:
        url: "https://processor.internal/stripe-events"
        timeout_ms: 3000
        response:
          status: 202
          body: '{"received": true}'
```

**Audit logging:**
```yaml
/audit/events:
  post:
    x-barbacane-dispatch:
      name: fire-and-forget
      config:
        url: "https://audit-service.internal/log"
        response:
          status: 200
          body: '{"logged": true}'
          headers:
            X-Audit-Status: accepted
```

**Minimal config (defaults to 202, empty body):**
```yaml
/notify:
  post:
    x-barbacane-dispatch:
      name: fire-and-forget
      config:
        url: "https://notification-service.internal/send"
```

#### Error Handling

The dispatcher never returns an error to the client. Upstream failures are logged but the configured static response is always returned.

| Upstream Outcome | Client Receives | Log Level |
|------------------|----------------|-----------|
| Success | Configured response | DEBUG |
| Connection error | Configured response | WARN |
| Timeout | Configured response | WARN |

---

## Best Practices

### Set Appropriate Timeouts

- Fast endpoints (health, simple reads): 5-10s
- Normal operations: 30s (default)
- Long operations (reports, uploads): up to 60s, the most `timeout` accepts

```yaml
x-barbacane-dispatch:
  name: http-upstream
  config:
    url: "https://backend.internal"
    timeout: 10.0  # Quick timeout for simple operation
```

### Mock for Development

Use mock dispatchers during API design:

```yaml
/users/{id}:
  get:
    x-barbacane-dispatch:
      name: mock
      config:
        status: 200
        body: '{"id":"123","name":"Test User"}'
```

Then switch to real backend:

```yaml
/users/{id}:
  get:
    x-barbacane-dispatch:
      name: http-upstream
      config:
        url: "https://user-service.internal"
        path: "/api/users/{id}"
```

### Use HTTPS in Production

Barbacane enforces HTTPS for upstream connections at two levels:

| Flag | Command | Purpose |
|------|---------|---------|
| `--allow-plaintext` | `compile` | Allow `http://`, `ws://` and `nats://` URLs, and Kafka without `tls: true`, in the spec (bypasses E1031 validation) |
| `--allow-plaintext-upstream` | `serve` | Allow the gateway to connect to `http://` and `ws://` upstreams. Kafka and NATS connections are checked at compile time only |

**Why two flags?**

- **Compile-time validation** catches insecure URLs early in your CI pipeline
- **Runtime enforcement** provides defense-in-depth for HTTP and WebSocket upstreams, even if specs are modified

Upstreams on private addresses (loopback, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` and the others [configuration](../reference/configuration.md) lists) are refused by the outbound guard, in `serve` and `dev` alike, unless `BARBACANE_ALLOW_INTERNAL_EGRESS=1` is set. Set it for a local WireMock or container, and on a gateway whose upstreams sit on a private network.

For local development with services like WireMock or Docker containers:

```bash
# Allow http:// URLs during compilation
barbacane compile --spec api.yaml --manifest barbacane.yaml --output api.bca --allow-plaintext

# Allow plaintext connections and private addresses at runtime
BARBACANE_ALLOW_INTERNAL_EGRESS=1 barbacane serve --artifact api.bca --dev --allow-plaintext-upstream
```

In production, omit both flags to ensure all upstream connections use TLS.
