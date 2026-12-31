# Traffic Control Middlewares

Plugins that decide whether a request makes it to the dispatcher at all — rate limits, CORS, IP allow/deny, bot patterns, payload size caps.

- [`rate-limit`](#rate-limit) — sliding-window request rate limiting
- [`cors`](#cors) — Cross-Origin Resource Sharing
- [`ip-restriction`](#ip-restriction) — allow/deny by IP or CIDR
- [`bot-detection`](#bot-detection) — User-Agent-based blocking
- [`request-size-limit`](#request-size-limit) — body-size cap

---

## rate-limit

Limits request rate per client using a sliding window algorithm. Implements IETF draft-ietf-httpapi-ratelimit-headers.

```yaml
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 100
      window: 60
      policy_name: default
      partition_key: client_ip
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `quota` | integer | **required** | Maximum requests allowed in the window |
| `window` | integer | **required** | Window duration in seconds |
| `policy_name` | string | `default` | Policy name for the `RateLimit-Policy` header |
| `partition_key` | string | `client_ip` | Rate limit key source |
| `fail_open` | boolean | `false` | When the gateway's rate limiter cannot answer, admit the request; by default it is refused with `503` and `urn:barbacane:error:rate-limiter-unavailable` |

### Partition key sources

- `client_ip` — The client address the gateway attributes the request to: the TCP peer, or behind the gateway's `--trusted-proxies` the address they report ([client address](../../reference/cli.md#client-address)). `X-Forwarded-For` counts only when the gateway trusts the proxy that sent it, so a client cannot rotate it to get fresh buckets
- `header:<name>` — Header value (e.g., `header:X-API-Key`). The client chooses the value, so a client can spread its requests over as many buckets as it likes; use it for limits the client is meant to scope itself, not for limits per identity
- `context:<key>` — Context value set by an earlier middleware (e.g., `context:auth.sub`, which every authentication plugin writes and no client can supply): the source for a limit per identity. The entry must run after the authentication middleware: global middlewares run before an operation's, so a global entry reading `context:auth.sub` needs the authentication middleware before it in the global list. The compiler warns (`E1077`) when no authentication middleware runs before such an entry
- Any static string — same limit for all requests sharing that string

A request without the header or context value the key names counts under `unknown`, one bucket every such request shares.

### Response headers

On allowed requests:
- `X-RateLimit-Policy` — Policy name and configuration
- `X-RateLimit-Limit` — Maximum requests in window
- `X-RateLimit-Remaining` — Remaining requests
- `X-RateLimit-Reset` — Unix timestamp when window resets

The same four headers are also set on the request forwarded to the upstream. When instances are stacked, the response reports the policy with the fewest requests remaining, and a `429` from one of them carries only that policy's `RateLimit` headers below, not the `X-RateLimit-*` of the policies that allowed the request.

On rate-limited requests (429):
- `RateLimit-Policy` — IETF draft header
- `RateLimit` — IETF draft combined header; its `reset` is the seconds until a request is admitted again
- `Retry-After` — Seconds until retry is allowed

### Counting

Each rate-limit entry counts requests in its own buckets, one per partition value. A bucket keeps two counts: the requests of the current `window`, which starts with the bucket's first request and follows on from the last, and those of the window before it. A request is admitted while the current count, plus the previous count weighted by the share of the previous window the last `window` seconds still cover, stays below `quota`: half a window in, half the previous window's requests still count. The count assumes the previous window's requests were spread evenly, so a burst at the start of a window holds the quota longer than an exact count would, and one at its end shorter; a bucket's memory does not grow with `quota`. A request stops counting two windows after the window it came in, whatever other entries do. An entry at the document root counts every operation it applies to. An entry in an operation's own `x-barbacane-middlewares` counts that operation only, unless it names a `policy_name`: entries that name one and have the same configuration, `policy_name` included, count their operations together. Changing an entry's configuration starts its counts afresh.

Each entry tracks at most 100,000 partition values at once. When an entry's table is full, the partitions whose requests stopped counting are dropped, then, if it is still full, the tenth used least recently, which start afresh when they come back; a new partition value is always counted. The other entries are not affected. A partition value over 256 bytes is tracked by its SHA-256.

### Layered rate limits (stacking)

Stack multiple instances with **distinct `policy_name`**s to enforce layered limits — for example, a per-IP burst cap *and* a per-user daily budget:

```yaml
x-barbacane-middlewares:
  - name: rate-limit
    config:
      policy_name: per-ip-burst
      quota: 100
      window: 60
      partition_key: client_ip
  - name: oidc-auth            # sets context:auth.sub, which the next entry reads
    config:
      issuer_url: https://idp.example.com/realms/main
      audience: my-api
  - name: rate-limit
    config:
      policy_name: per-user-daily
      quota: 10000
      window: 86400
      partition_key: "context:auth.sub"
```

Each stacked instance counts in its own buckets, so a short window never shortens a long one. Distinct `policy_name`s tell the policies apart in the `RateLimit-Policy` header.

---

## cors

Handles Cross-Origin Resource Sharing per the Fetch specification. Processes preflight OPTIONS requests and adds CORS headers to responses.

```yaml
x-barbacane-middlewares:
  - name: cors
    config:
      allowed_origins:
        - https://app.example.com
        - https://admin.example.com
      allowed_methods:
        - GET
        - POST
        - PUT
        - DELETE
      allowed_headers:
        - Authorization
        - Content-Type
      expose_headers:
        - X-Request-ID
      max_age: 86400
      allow_credentials: false
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `allowed_origins` | array | **required** | Allowed origins (`["*"]` for any, or specific origins) |
| `allowed_methods` | array | `["GET", "POST"]` | Allowed HTTP methods |
| `allowed_headers` | array | `[]` | Request headers a preflight may name beyond the CORS-safelisted `Accept`, `Accept-Language`, `Content-Language` and `Content-Type`, which are always admitted (`["*"]` for any). The preflight's `Access-Control-Allow-Headers` repeats the headers it named |
| `expose_headers` | array | `[]` | Headers exposed to browser JavaScript |
| `max_age` | integer | `3600` | Preflight cache time (seconds) |
| `allow_credentials` | boolean | `false` | Allow credentials (cookies, auth headers) |

### Origin patterns

Origins can be:
- Exact match: `https://app.example.com`
- Wildcard subdomain: `*.example.com` or `https://*.example.com` (matches `https://sub.example.com` and `https://a.b.example.com`, but not `example.com` itself, `evilexample.com` or an `http://` origin). Write `http://*.example.com` to admit plaintext subdomains.
- Wildcard: `*` (only when `allow_credentials: false`)

### Headers the upstream sets

The policy decides every CORS header of a response: the `Access-Control-*` headers the upstream sets are dropped, so an upstream cannot allow credentials or expose headers the configuration does not.

### Requests from an origin not in the list

A request whose `Origin` is not allowed, or that sends none, passes through and its response carries no CORS headers, not even ones the upstream set, and `Vary: Origin`, so a cache in front does not serve it to an allowed origin, as the Fetch model has it: the browser refuses the response to the page, and a same-origin request (a browser sends `Origin` on every `POST`) or a non-browser client is unaffected. A preflight from such an origin is refused with `403 Forbidden`, as are preflights asking for a method or a header not in the list.

A preflight is judged by the CORS configuration of the operation for the method it asks about (`Access-Control-Request-Method`): when `GET` and `POST` on one path configure `cors` differently, a preflight for `POST` gets `POST`'s answer.

### Preflight responses

Returns `204 No Content` with:
- `Access-Control-Allow-Origin`
- `Access-Control-Allow-Methods`
- `Access-Control-Allow-Headers`
- `Access-Control-Max-Age`
- `Vary: Origin, Access-Control-Request-Method, Access-Control-Request-Headers`

---

## ip-restriction

Allows or denies requests based on client IP address or CIDR ranges. Supports both allowlist and denylist modes.

```yaml
x-barbacane-middlewares:
  - name: ip-restriction
    config:
      allow:
        - 10.0.0.0/8
        - 192.168.1.0/24
      deny:
        - 10.0.0.5
      message: "Access denied from your IP address"
      status: 403
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `allow` | array | `[]` | Allowed IPs or CIDR ranges (allowlist mode) |
| `deny` | array | `[]` | Denied IPs or CIDR ranges (denylist mode) |
| `message` | string | `Access denied` | Custom error message for denied requests |
| `status` | integer | `403` | HTTP status code for denied requests |

### Behavior

- If `deny` is configured, IPs in the list are blocked (denylist takes precedence)
- If `allow` is configured, only IPs in the list are permitted (allowlist mode)
- The client IP is the address the gateway attributes the request to: the TCP peer, or behind the gateway's `--trusted-proxies` the address they report ([client address](../../reference/cli.md#client-address)); a client cannot set its address with `X-Forwarded-For` or `X-Real-IP`
- Supports both single IPs (`10.0.0.1`) and CIDR notation (`10.0.0.0/8`). An entry that is neither, such as `203.0.113/24` or `10.0.0.0/33`, fails compilation with `E1023`
- An IPv4 client on a dual-stack listener arrives as an IPv4-mapped IPv6 address (`::ffff:10.0.0.1`); it is matched as the IPv4 address it carries, and so is a rule written in that form

### Error response

Returns Problem JSON (RFC 7807):

```json
{
  "type": "urn:barbacane:error:ip-restricted",
  "title": "Forbidden",
  "status": 403,
  "detail": "Access denied",
  "client_ip": "203.0.113.50"
}
```

---

## bot-detection

Blocks requests from known bots and scrapers by matching the `User-Agent` header against configurable deny patterns. An allow list lets trusted crawlers bypass the deny list.

```yaml
x-barbacane-middlewares:
  - name: bot-detection
    config:
      deny:
        - scrapy
        - ahrefsbot
        - semrushbot
        - mj12bot
        - dotbot
      allow:
        - Googlebot
        - Bingbot
      block_empty_ua: false
      message: "Automated access is not permitted"
      status: 403
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `deny` | array | `[]` | User-Agent substrings to block (case-insensitive substring match) |
| `allow` | array | `[]` | User-Agent substrings that override the deny list (trusted crawlers) |
| `block_empty_ua` | boolean | `false` | Block requests with no `User-Agent` header, or one that is empty or blank |
| `message` | string | `Access denied` | Custom error message for blocked requests |
| `status` | integer | `403` | HTTP status code for blocked requests |

### Behavior

- Matching is **case-insensitive substring**: `"bot"` matches `"AhrefsBot"`, `"DotBot"`, etc.
- The **allow list takes precedence** over deny: a UA matching both allow and deny is allowed through
- Missing `User-Agent` is permitted by default; set `block_empty_ua: true` to block it
- Both `deny` and `allow` are empty by default — the plugin is a no-op unless configured

### Error response

Returns Problem JSON (RFC 7807):

```json
{
  "type": "urn:barbacane:error:bot-detected",
  "title": "Forbidden",
  "status": 403,
  "detail": "Access denied",
  "user_agent": "scrapy/2.11"
}
```

The `user_agent` field is omitted when the request had no `User-Agent` header.

---

## request-size-limit

Rejects requests that exceed a configurable body size limit. Checks both `Content-Length` header and actual body size. The gateway's `--max-body-size` (1 MiB by default) applies first, so `max_bytes` can only lower it.

```yaml
x-barbacane-middlewares:
  - name: request-size-limit
    config:
      max_bytes: 1048576        # 1 MiB
      check_content_length: true
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `max_bytes` | integer | `1048576` | Maximum allowed request body size in bytes (default: 1 MiB) |
| `check_content_length` | boolean | `true` | Check `Content-Length` header for early rejection |

### Error response

Returns `413 Payload Too Large` with Problem JSON:

```json
{
  "type": "urn:barbacane:error:payload-too-large",
  "title": "Payload Too Large",
  "status": 413,
  "detail": "Request body size 2097152 bytes exceeds maximum allowed size of 1048576 bytes."
}
```
