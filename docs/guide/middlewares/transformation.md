# Transformation Middlewares

Modify requests before dispatch, modify responses before return, or short-circuit to a different URL entirely.

- [`request-transformer`](#request-transformer) — declarative request-side edits
- [`response-transformer`](#response-transformer) — declarative response-side edits
- [`redirect`](#redirect) — rule-driven 3xx redirects

---

## request-transformer

Declaratively modifies requests before they reach the dispatcher. Supports header, query parameter, path, and JSON body transformations with variable interpolation.

```yaml
x-barbacane-middlewares:
  - name: request-transformer
    config:
      headers:
        add:
          X-Gateway: "barbacane"
          X-Client-IP: "$client_ip"
        set:
          X-Request-Source: "external"
        remove:
          - Authorization
          - X-Internal-Token
        rename:
          X-Old-Name: X-New-Name
      querystring:
        add:
          gateway: "barbacane"
          userId: "$path.userId"
        remove:
          - internal_token
        rename:
          oldParam: newParam
      path:
        strip_prefix: "/api/v1"
        add_prefix: "/internal"
        replace:
          pattern: "/users/(\\w+)/orders"
          replacement: "/v2/orders/$1"
      body:
        add:
          /metadata/gateway: "barbacane"
          /userId: "$path.userId"
        remove:
          - /password
          - /internal_flags
        rename:
          /userName: /user_name
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `skip_if_empty` | boolean | `false` | Skip an `add` or `set` (headers, query parameters, body) when a variable its value references resolves to an empty string. See [Empty variables](#empty-variables) |

#### headers

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `add` | object | `{}` | Add or overwrite headers. Supports variable interpolation |
| `set` | object | `{}` | Add headers only if not already present. Supports variable interpolation |
| `remove` | array | `[]` | Remove headers by name (case-insensitive) |
| `rename` | object | `{}` | Rename headers (old-name to new-name) |

#### querystring

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `add` | object | `{}` | Add or overwrite query parameters, replacing the client's copies and their bracket spellings (`name[]`, `name[0]`, `name[key]`). Supports variable interpolation |
| `remove` | array | `[]` | Remove query parameters by name, with their bracket spellings (`name[]`, `name[0]`, `name[key]`), which Express and PHP read as the same parameter |
| `rename` | object | `{}` | Rename query parameters (old-name to new-name); every copy of a repeated parameter is renamed, where it stands |

#### path

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `strip_prefix` | string | - | Remove a prefix of whole segments from the path (e.g., `/api/v2` strips `/api/v2/users`, not `/api/v20/users`) |
| `add_prefix` | string | - | Add prefix to path (e.g., `/internal`) |
| `replace.pattern` | string | - | Regex pattern to match in path |
| `replace.replacement` | string | - | Replacement string (supports regex capture groups) |

Path operations are applied in order: strip prefix, add prefix, regex replace. An invalid `replace.pattern` fails the plugin's `init`: `barbacane check` reports it, and each request to the operation fails.

#### body

JSON body transformations use [JSON Pointer (RFC 6901)](https://tools.ietf.org/html/rfc6901) paths.

Every pointer is an RFC 6901 JSON Pointer: a `/` before each segment, `~0` for a `~` and `~1` for a `/` in a key. One that is not, such as `password` or `/a~2b`, is a compile error (`E1023`).

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `add` | object | `{}` | Add or overwrite JSON fields. Supports variable interpolation |
| `remove` | array | `[]` | Remove JSON fields by JSON Pointer path |
| `rename` | object | `{}` | Rename JSON fields (old-pointer to new-pointer) |

Body transformations apply to requests whose content type is JSON (`application/json` or a `+json` type), parsed after a leading UTF-8 byte order mark. With `remove` or `rename` set, a request whose non-empty body is not JSON, by its content type or because it does not parse (more than 128 levels of nesting included), answers `400` (`urn:barbacane:error:bad-request`): forwarded unchanged, it would carry the fields the rules remove or rename. With only `add`, such a body passes through unchanged.

### Variable interpolation

Values in `add`, `set`, and body `add` support variable templates:

| Variable | Description | Example |
|----------|-------------|---------|
| `$client_ip` | Client IP address | `192.168.1.1` |
| `$header.<name>` | Request header value (case-insensitive) | `$header.host` |
| `$query.<name>` | Query parameter value | `$query.page` |
| `$path.<name>` | Path parameter value | `$path.userId` |
| `$cookie.<name>` | Cookie value from the `Cookie` header (name case-sensitive) | `$cookie.sso_token` |
| `context:<key>` | Request context value (set by other middlewares) | `context:auth.sub` |

The `$`-variables resolve wherever they appear, so they can be embedded in a larger value, such as `Bearer $cookie.sso_token`. `context:<key>` is the exception: it resolves only as a whole value, not embedded.

Variables always resolve against the **original** incoming request, regardless of transformations applied by earlier sections. This means a query parameter removed in `querystring.remove` is still available via `$query.<name>` in `body.add`.

A known variable whose value is absent (a missing header, cookie, query or path parameter) resolves to an empty string. A `$` expression that is not a known variable (for example `$unknown.thing`, or a literal `$5`) is left unchanged.

A body `add` value that starts with a variable is written as a JSON number or boolean when its result reads as one (`$query.page` with `page=2` gives `2`), and as a string otherwise: a client's value never becomes an object, an array or `null`. A value that starts with literal text is always a string.

### Empty variables

By default an `add` or `set` is written even when its variables resolve to empty, so `Bearer $cookie.sso_token` becomes `Bearer ` for a request without the cookie. With `skip_if_empty: true`, an `add` or `set` whose value references a variable that resolves to an empty string (absent, or present with an empty value such as `sso_token=`) is skipped:

- one empty variable is enough: with `a=1` and no `b` cookie, `$cookie.a-$cookie.b` is skipped rather than written as `1-`;
- a skipped `set` leaves the header absent;
- a skipped `add` leaves the header, query parameter or body field as it was, neither overwritten nor removed;
- a value with no variables, an empty literal included, is always written.

For example, to send the SSO cookie as a bearer token when the request has no `Authorization` header, and no `Authorization` at all when it has neither:

```yaml
parameters:
  - { name: sso_token, in: cookie, schema: { type: string } }  # admits the Cookie header
x-barbacane-middlewares:
  - name: request-transformer
    config:
      skip_if_empty: true
      headers:
        set:                                  # set = only when absent
          Authorization: "Bearer $cookie.sso_token"
```

An operation passes on only the request headers it admits: the `Cookie` header when it declares an `in: cookie` parameter, a header it declares (`in: header`) or a security scheme names, and a header a `$header.<name>` variable in the transformer's configuration reads, which the compiler admits for it. The upstream receives each admitted header.

| `Authorization` in | `Cookie` in | `Authorization` out |
|--------------------|-------------|---------------------|
| - | - | - |
| `Bearer tok` | any | `Bearer tok` |
| - | `sso_token=ck` | `Bearer ck` |
| - | `sso_token=` | - |
| - | `other=ck` | - |

`set` fills only an absent header, so an incoming `Authorization` is kept whatever its value.

### Transformation order

Transformations are applied in this order:

1. **Path**: strip prefix, add prefix, regex replace
2. **Headers**: remove, rename, set, add
3. **Query parameters**: remove, rename, add
4. **Body**: remove, rename, add

### Use cases

**Strip API version prefix:**
```yaml
- name: request-transformer
  config:
    path:
      strip_prefix: "/api/v2"
```

**Move query parameter to body (ADR-0020 showcase):**
```yaml
- name: request-transformer
  config:
    querystring:
      remove:
        - userId
    body:
      add:
        /userId: "$query.userId"
```

**Add gateway metadata to every request:**
```yaml
x-barbacane-middlewares:
  - name: request-transformer
    config:
      headers:
        add:
          X-Gateway: "barbacane"
          X-Client-IP: "$client_ip"
```

---

## response-transformer

Declaratively modifies responses before they return to the client. Supports status code mapping, header transformations, and JSON body transformations.

```yaml
x-barbacane-middlewares:
  - name: response-transformer
    config:
      status:
        200: 201
        400: 403
        500: 503
      headers:
        add:
          X-Gateway: "barbacane"
          X-Frame-Options: "DENY"
        set:
          X-Content-Type-Options: "nosniff"
        remove:
          - Server
          - X-Powered-By
        rename:
          X-Old-Name: X-New-Name
      body:
        add:
          /metadata/gateway: "barbacane"
        remove:
          - /internal_flags
          - /debug_info
        rename:
          /userName: /user_name
```

### Configuration

#### status

A mapping of upstream status codes to replacement status codes. Unmapped codes pass through unchanged.

```yaml
status:
  200: 201    # Created instead of OK
  400: 422    # Unprocessable Entity instead of Bad Request
  500: 503    # Service Unavailable instead of Internal Server Error
```

#### headers

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `add` | object | `{}` | Add or overwrite response headers |
| `set` | object | `{}` | Add headers only if not already present in the response |
| `remove` | array | `[]` | Remove headers by name (case-insensitive) |
| `rename` | object | `{}` | Rename headers (old-name to new-name) |

#### body

JSON body transformations use [JSON Pointer (RFC 6901)](https://tools.ietf.org/html/rfc6901) paths.

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `add` | object | `{}` | Add or overwrite JSON fields |
| `remove` | array | `[]` | Remove JSON fields by JSON Pointer path |
| `rename` | object | `{}` | Rename JSON fields (old-pointer to new-pointer) |
| `allow_non_json` | boolean | `false` | Pass a body that is not JSON through unchanged even when `remove` is set |

Every pointer is an RFC 6901 JSON Pointer: a `/` before each segment, `~0` for a `~` and `~1` for a `/` in a key. One that is not, such as `password` or `/a~2b`, is a compile error (`E1023`).

Body transformations only apply to responses with JSON bodies. A body that is not JSON passes through unchanged, with one exception: when `remove` is set, the plugin answers `502 Bad Gateway` (`application/problem+json`, type `urn:barbacane:error:response-transform-failed`) instead, because the fields it must strip could not be found. Set `allow_non_json: true` on operations whose upstream legitimately returns other content types alongside JSON.

The gateway reads a compressed body as its HTTP client inflates it, gzip or deflate, so a route running a middleware that reads bodies does not offer the upstream the client's other encodings. A body that still arrives encoded (`br`, `zstd`) cannot be read: when `remove` is set it is refused with the same `502`, whatever `allow_non_json` says.

### Transformation order

Transformations are applied in this order:

1. **Status** — map status code
2. **Headers** — remove, rename, set, add
3. **Body** — remove, rename, add

### Use cases

**Strip upstream server headers:**
```yaml
- name: response-transformer
  config:
    headers:
      remove: [Server, X-Powered-By, X-AspNet-Version]
```

**Add security headers to all responses:**
```yaml
- name: response-transformer
  config:
    headers:
      add:
        X-Frame-Options: "DENY"
        X-Content-Type-Options: "nosniff"
        Strict-Transport-Security: "max-age=31536000"
```

**Clean up internal fields from response body:**
```yaml
- name: response-transformer
  config:
    body:
      remove:
        - /internal_metadata
        - /debug_trace
        - /password_hash
```

**Map status codes for API versioning:**
```yaml
- name: response-transformer
  config:
    status:
      200: 201
```

---

The gateway sets `x-request-id` and `x-trace-id` on every response after the middlewares run, so changes to those two do not reach the client. `server`, `x-content-type-options` and `x-frame-options` are set only when the response has none: a value set or kept here is the one sent.

## redirect

Redirects requests based on configurable path rules. Supports exact path matching, prefix matching with path rewriting, configurable status codes (301/302/307/308), and query string preservation.

```yaml
x-barbacane-middlewares:
  - name: redirect
    config:
      status_code: 302
      preserve_query: true
      rules:
        - path: /old-page
          target: /new-page
          status_code: 301
        - prefix: /api/v1
          target: /api/v2
        - target: https://fallback.example.com
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `status_code` | integer | `302` | Default HTTP status code for redirects (301, 302, 307, 308) |
| `preserve_query` | boolean | `true` | Join the request's query to the redirect target's: after the target's own query with `&`, before its fragment |
| `rules` | array | **required** | Redirect rules evaluated in order; first match wins |

### Rule properties

| Property | Type | Description |
|----------|------|-------------|
| `path` | string | Exact path to match. Mutually exclusive with `prefix` |
| `prefix` | string | Path prefix to match at a segment boundary. The matched prefix is stripped and the remainder is appended to `target` as a path below it |
| `target` | string | **Required.** Redirect target URL or path |
| `status_code` | integer | Override the top-level `status_code` for this rule |

If neither `path` nor `prefix` is set, the rule matches all requests (catch-all).

### Matching behavior

- Rules are evaluated in order. The first matching rule wins.
- **Exact match** (`path`): redirects only when the request path equals the value exactly.
- **Prefix match** (`prefix`): strips the matched prefix and appends the remainder to `target`. For example, `prefix: /api/v1` with `target: /api/v2` redirects `/api/v1/users?page=2` to `/api/v2/users?page=2`. The prefix matches whole segments: `/api/v1` matches `/api/v1` and `/api/v1/users`, not `/api/v10`. Target and remainder are joined by exactly one `/`, and the slashes that open the remainder collapse into it, so the location stays below `target`: with `target: /`, `/api/v1//evil.example` redirects to `/evil.example`, a path on the same host.
- **Catch-all**: omit both `path` and `prefix` to redirect all requests hitting the route.

### Status codes

| Code | Meaning | Method preserved? |
|------|---------|-------------------|
| 301 | Moved Permanently | No (may change to GET) |
| 302 | Found | No (may change to GET) |
| 307 | Temporary Redirect | Yes |
| 308 | Permanent Redirect | Yes |

Use 307/308 when you need POST/PUT/DELETE requests to be retried with the same method.

### Use cases

**Domain migration:**
```yaml
- name: redirect
  config:
    status_code: 301
    rules:
      - target: https://new-domain.com
```

**API versioning:**
```yaml
- name: redirect
  config:
    rules:
      - prefix: /api/v1
        target: /api/v2
        status_code: 301
```

**Multiple redirects:**
```yaml
- name: redirect
  config:
    rules:
      - path: /blog
        target: https://blog.example.com
        status_code: 301
      - path: /docs
        target: https://docs.example.com
        status_code: 301
      - prefix: /old-api
        target: /api
```
