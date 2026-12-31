# Authorization Middlewares

- [`acl`](#acl) — consumer/group-based allow-deny lists
- [`opa-authz`](#opa-authz) — policy-as-code via an external Open Policy Agent server
- [`cel`](#cel) — inline CEL expressions; also the engine behind policy-driven routing ([see below](#policy-driven-routing-cel-stacking))

---

## acl

Enforces access control based on consumer identity and group membership. Reads the standard `x-auth-consumer` and `x-auth-consumer-groups` headers set by upstream auth plugins. A client cannot supply them: the data plane drops every `x-auth-*` header a request arrives with before the first plugin runs, so only an auth plugin sets them.

```yaml
x-barbacane-middlewares:
  - name: basic-auth
    config:
      realm: "my-api"
      credentials:
        - username: admin
          password: "env://ADMIN_PASSWORD"
          roles: ["admin", "editor"]
        - username: viewer
          password: "env://VIEWER_PASSWORD"
          roles: ["viewer"]
  - name: acl
    config:
      allow:
        - admin
      deny:
        - banned
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `allow` | array | `[]` | Group names allowed access. If non-empty, consumer must belong to at least one |
| `deny` | array | `[]` | Group names denied access (takes precedence over `allow`) |
| `allow_consumers` | array | `[]` | Specific consumer IDs allowed (bypasses group checks) |
| `deny_consumers` | array | `[]` | Specific consumer IDs denied (highest precedence) |
| `consumer_groups` | object | `{}` | Static consumer-to-groups mapping, merged with `x-auth-consumer-groups` header |
| `message` | string | `Access denied by ACL policy` | Custom 403 error message |
| `hide_consumer_in_errors` | boolean | `false` | Suppress consumer identity in 403 error body |

### Evaluation order

1. Missing/empty `x-auth-consumer` header → **403**
2. `deny_consumers` match → **403**
3. `allow_consumers` match → **200** (bypasses group checks)
4. Resolve groups (merge `x-auth-consumer-groups` header + static `consumer_groups` config)
5. `deny` group match → **403** (takes precedence over allow)
6. `allow` non-empty + group match → **200**
7. `allow` non-empty + no group match → **403**
8. `allow` empty → **200** (only deny rules active)

### Static consumer groups

You can supplement the groups from the auth plugin with static mappings:

```yaml
- name: acl
  config:
    allow:
      - premium
    consumer_groups:
      free_user:
        - premium    # Grant premium access to specific consumers
```

Groups from the `consumer_groups` config are merged with the `x-auth-consumer-groups` header (deduplicated).

### Error response

Returns `403 Forbidden` with Problem JSON (RFC 9457):

```json
{
  "type": "urn:barbacane:error:acl-denied",
  "title": "Forbidden",
  "status": 403,
  "detail": "Access denied by ACL policy",
  "consumer": "alice"
}
```

Set `hide_consumer_in_errors: true` to omit the `consumer` field.

---

## opa-authz

Policy-based access control via [Open Policy Agent](https://www.openpolicyagent.org/). Sends request context to an OPA REST API endpoint and enforces the boolean decision. Typically placed after an authentication middleware so that auth claims are available as OPA input.

```yaml
x-barbacane-middlewares:
  - name: oidc-auth
    config:
      issuer_url: "https://auth.example.com"
      audience: "my-api"
  - name: opa-authz
    config:
      opa_url: "https://opa.internal:8181/v1/data/authz/allow"
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `opa_url` | string | *(required)* | OPA Data API endpoint URL (e.g., `https://opa.internal:8181/v1/data/authz/allow`); an `http://` URL compiles only with `--allow-plaintext` (`E1031`) |
| `timeout` | number | `5` | HTTP request timeout in seconds for OPA calls, at most 60 |
| `include_body` | boolean | `false` | Include the request body in the OPA input payload |
| `include_claims` | boolean | `true` | Include parsed `x-auth-claims` header (set by upstream auth plugins) in the OPA input |
| `exclude_headers` | array | `["authorization", "proxy-authorization", "cookie", "x-api-key"]` | Request headers left out of the OPA input's `headers`, by name in any case. The default keeps credentials out of OPA's decision logs and policy bundles; `[]` sends every header. Add the header of an API key scheme named otherwise |
| `deny_message` | string | `Authorization denied by policy` | Custom message returned in the 403 response body |

### OPA input payload

The plugin POSTs the following JSON to your OPA endpoint:

```json
{
  "input": {
    "method": "GET",
    "path": "/admin/users",
    "query": "page=1",
    "headers": { "x-auth-consumer": "alice" },
    "client_ip": "10.0.0.1",
    "claims": { "sub": "alice", "roles": ["admin"] },
    "body": "..."
  }
}
```

- `claims` is included only when `include_claims` is `true` and the `x-auth-claims` header contains valid JSON (set by auth plugins like `jwt-auth`, `oauth2-auth`)
- `body` is included only when `include_body` is `true`
- `headers` leaves out the headers `exclude_headers` names: by default `Authorization`, `Proxy-Authorization`, `Cookie` and `X-Api-Key`. A policy reads the caller's identity from `claims`, which the authentication middleware verified

### Decision logic

The plugin expects OPA to return the standard Data API response:

```json
{ "result": true }
```

| OPA Response | Result |
|-------------|--------|
| `{"result": true}` | **200** — request continues |
| `{"result": false}` | **403** — access denied |
| `{}` (undefined document) | **403** — access denied |
| Non-boolean `result` | **403** — access denied |
| OPA unreachable or error | **503** — service unavailable |

### Error responses

**403 Forbidden** — OPA denies access:

```json
{
  "type": "urn:barbacane:error:opa-denied",
  "title": "Forbidden",
  "status": 403,
  "detail": "Authorization denied by policy"
}
```

**503 Service Unavailable** — OPA is unreachable or returns a non-200 status. The cause goes to the gateway log:

```json
{
  "type": "urn:barbacane:error:opa-unavailable",
  "title": "Service Unavailable",
  "status": 503,
  "detail": "The authorization service is unavailable"
}
```

### Example OPA policy

```rego
package authz

default allow := false

# Allow admins everywhere
allow if {
    input.claims.roles[_] == "admin"
}

# Allow GET on public paths
allow if {
    input.method == "GET"
    startswith(input.path, "/public/")
}
```

---

## cel

Inline policy evaluation using [CEL (Common Expression Language)](https://cel.dev/). Evaluates expressions directly in-process — no external service needed. CEL is the same language used by Envoy, Kubernetes, and Firebase for policy rules.

Two modes:

- **Access-control mode** (default, no `on_match`): `true` → continue, `false` → **403**.
- **`on_match` mode** (`on_match` present): on `true`, take the configured actions: write context keys (`set_context`) and/or reject with a configured status + code (`deny`). On `false`, continue unchanged (no 403). Used to drive [policy-driven routing](#policy-driven-routing-cel-stacking) and per-tier resource gating (e.g. reserve one export format for the premium tier without standing up a separate target, see [example](#match-and-deny-per-tier-gating)).

```yaml
x-barbacane-middlewares:
  - name: oidc-auth
    config:
      issuer_url: "https://auth.example.com"
      audience: "my-api"
  - name: cel
    config:
      expression: >
        'admin' in request.claims.roles
        || (request.method == 'GET' && request.path.startsWith('/public/'))
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `expression` | string | *(required)* | CEL expression that must evaluate to a boolean |
| `deny_message` | string | `Access denied by policy` | Custom message returned in the 403 response (access-control mode only; ignored when `on_match` is set) |
| `on_match` | object | - | Enables match-and-act mode. Holds `set_context` (write context keys), `deny` (reject with a configured 4xx + code), or both. When both are present, `deny` wins — a denied request is not also written to context |

The expression is parsed when the plugin starts, at the first request that reaches it; the compiler does not parse it. An expression that does not parse keeps the plugin from starting, so every request it would see answers `500` (`urn:barbacane:error:internal-error`). [`barbacane check`](../../reference/cli.md#barbacane-check) starts every plugin with each of its configurations: run it on the artifact before deploying, and such an expression fails there.

#### `on_match.set_context`

| Property | Type | Description |
|----------|------|-------------|
| *(map)* | `string → string` | Key-value pairs written into the request context when the expression is true. Later middlewares read them through `context:<key>` sources, such as `rate-limit`'s `partition_key` and `request-transformer`'s header values |

#### `on_match.deny`

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `status` | integer | `403` | HTTP status code. Must be 4xx — a `cel` denial returning 5xx would mask a policy decision as a server fault. Out-of-range values fall back to `403` |
| `code` | string | *(required)* | Machine-readable error code, `snake_case`. The response's `type` is `urn:barbacane:policy:<code>`, and `code` is also a field of its body |
| `message` | string | falls back to `code` | Human-readable `detail` message returned in the problem+json body |

### Request context

The expression has access to a `request` object with these fields:

| Variable | Type | Description |
|----------|------|-------------|
| `request.method` | string | HTTP method (`GET`, `POST`, etc.) |
| `request.path` | string | Request path (e.g., `/api/users`) |
| `request.query` | string | Query string (empty string if none) |
| `request.headers` | map | Request headers (e.g., `request.headers.authorization`) |
| `request.body` | string | Request body as text (empty string if none); a byte sequence that is not UTF-8 reads as U+FFFD, so the rest of the body is still there to match |
| `request.body_json` | map | Request body parsed as JSON when `Content-Type` is `application/json` or `application/*+json`, after a UTF-8 byte order mark if it starts with one, as `request.body` reads it; empty map otherwise. A malformed body is logged and yields an empty map (a CEL plugin that 500'd on every malformed body would let an attacker take down every downstream policy with one bad byte). Use `has(...)` to test field presence safely |
| `request.client_ip` | string | Client IP address |
| `request.path_params` | map | Path parameters (e.g., `request.path_params.id`) |
| `request.consumer` | string | Consumer identity from `x-auth-consumer` header (empty if absent) |
| `request.claims` | map | Parsed JSON from `x-auth-claims` header (empty map if absent/invalid) |

### CEL features

CEL supports a rich expression language:

```cel
// String operations
request.path.startsWith('/api/')
request.path.endsWith('.json')
request.headers.host.contains('example')

// List operations
'admin' in request.claims.roles
request.claims.roles.exists(r, r == 'editor')

// Field presence
has(request.claims.email)

// Logical operators
request.method == 'GET' && request.consumer != ''
request.method in ['GET', 'HEAD', 'OPTIONS']
!(request.client_ip.startsWith('192.168.'))
```

Expressions follow the CEL specification. `in` takes a list or a map: a claim that is a string where a list is expected (`"roles": "superadmin"`) makes `'admin' in request.claims.roles` an evaluation error, not a substring test. `&&`, `||` and `!` take booleans: a string claim such as `"email_verified": "false"` is an error there too. An error refuses the request (`500`), unless the other side of `&&` or `||` decides it (`request.path.startsWith('/public/') || 'admin' in request.claims.roles` admits a public path whatever the claims).

### Decision logic

| Expression result | Access-control mode | `on_match` mode |
|------------------|-----|-----|
| `true` | Continue | Run configured actions: `set_context` writes keys, `deny` short-circuits with the configured 4xx + code; if both are set, `deny` wins |
| `false` | **403** Forbidden | Continue unchanged |
| Non-boolean | **500** Internal Server Error | **500** |
| Parse/evaluation error | **500** | **500** |

### Error responses

**403 Forbidden** — access-control mode, expression evaluates to `false`:

```json
{
  "type": "urn:barbacane:error:cel-denied",
  "title": "Forbidden",
  "status": 403,
  "detail": "Access denied by policy"
}
```

**500 Internal Server Error** — the expression fails when evaluated, or its result is not a boolean. The cause goes to the gateway log:

```json
{
  "type": "urn:barbacane:error:cel-evaluation",
  "title": "Internal Server Error",
  "status": 500,
  "detail": "The policy expression could not be evaluated"
}
```

**Configured 4xx** — `on_match.deny` fires:

```json
{
  "type": "urn:barbacane:policy:format_not_permitted_for_tier",
  "title": "Forbidden",
  "status": 403,
  "code": "format_not_permitted_for_tier",
  "detail": "Parquet exports are restricted to the premium tier"
}
```

The `type` (`urn:barbacane:policy:<code>`), the `code` field and the `title` come from `on_match.deny.code` and `status`; `detail` is the configured `message` or, if absent, the `code` itself. The `urn:barbacane:policy:` namespace holds the types an operator names, apart from the gateway's own [problem types](../../reference/problem-types.md).

### Match-and-deny: per-tier gating

The `on_match.deny` action turns `cel` into a programmable gate, useful when access depends on a combination of caller attributes *and* the request body. For example, reserving one export format for the premium tier:

```yaml
x-barbacane-middlewares:
  - name: oidc-auth
    config:
      issuer_url: "https://auth.example.com"
      audience: "my-api"
  - name: cel
    config:
      expression: >
        has(request.body_json.format)
        && request.body_json.format == 'parquet'
        && (!has(request.claims.tier) || request.claims.tier != 'premium')
      on_match:
        deny:
          status: 403
          code: format_not_permitted_for_tier
          message: "Parquet exports are restricted to the premium tier"
```

The expression sees both the parsed JSON body and the JWT claims, so a single rule covers what would otherwise need two layers (a custom auth filter plus a body check).

Reading a key that `request.body_json` or `request.claims` does not have is an evaluation error, which returns a 500, so guard optional fields with `has()`. Here a request without a `format` continues, and a token without a `tier` claim counts as not premium.

### Policy-driven routing (cel stacking)

CEL in routing mode is the building block for declarative policy routing. **Stack one entry per rule**, each writing a distinct set of context keys. Later plugins read the written keys through `context:<key>` sources: `rate-limit` can partition on them, and `request-transformer` can forward them to the upstream as headers.

```yaml
x-barbacane-middlewares:
  - name: oidc-auth
    config:
      issuer_url: "https://auth.example.com"
      audience: "my-api"

  - name: cel
    config:
      expression: "has(request.claims.tier) && request.claims.tier == 'premium'"
      on_match:
        set_context:
          plan.tier: premium

  - name: cel
    config:
      expression: "has(request.claims.roles) && 'premium' in request.claims.roles"
      on_match:
        set_context:
          plan.tier: premium

  - name: request-transformer
    config:
      skip_if_empty: true
      headers:
        add:
          X-Plan-Tier: "context:plan.tier"
```

Each entry is evaluated in order. On a `true` match, the context keys are written (the last match wins when keys collide); on `false`, the entry is a no-op. A routing-mode entry without `deny` refuses no request on its result: only an expression that fails to evaluate, or returns something other than a boolean, answers `500`, as in access-control mode.

Derive these keys from authenticated claims rather than from request headers. A client chooses its own headers, so a context key set from one is a value the client picked, and a limit or route keyed on it is one the client can switch.

> **A computed header name needs declaring.** An operation carries only the headers it admits. The compiler reads a literal subscript such as `request.headers['x-region']` and admits that header, so an ordinary condition works as written. A name the expression builds at evaluation time is invisible to it, and so is anything an `opa-authz` policy reads, since that policy lives in OPA. Declare those as an `in: header` parameter on the operation, or the expression sees nothing and evaluates as though the header were absent:
>
> ```yaml
>     parameters:
>       - name: x-region
>         in: header
>         required: false
>         schema:
>           type: string
> ```


### cel vs OPA

| | `cel` | `opa-authz` |
|---|---|---|
| Deployment | Embedded (no sidecar) | External OPA server |
| Language | CEL | Rego |
| Latency | Microseconds (in-process) | HTTP round-trip |
| Best for | Inline route-level rules, policy routing | Complex policy repos, audit trails |
