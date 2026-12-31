# Authentication Middlewares

All authentication middlewares set the standard [consumer identity headers](index.md#consumer-identity-headers) — `x-auth-consumer` and `x-auth-consumer-groups` — so downstream authorization plugins (notably [`acl`](authorization.md#acl)) don't need to know which auth plugin produced them.

An authentication middleware that admits a request first removes every `x-auth-*` header and the identity in the request context, so in a chain (a global `apikey-auth` and an operation's `jwt-auth`, for one) the identity downstream is the last one admitted, never a mix of two.

- [`jwt-auth`](#jwt-auth): JWT bearer tokens verified against an inline public key (RSA, EC, ML-DSA or Ed25519)
- [`apikey-auth`](#apikey-auth): API keys from header or query parameter
- [`oauth2-auth`](#oauth2-auth): Bearer tokens via RFC 7662 token introspection
- [`oidc-auth`](#oidc-auth): OpenID Connect discovery + JWKS
- [`basic-auth`](#basic-auth) — HTTP Basic per RFC 7617
- [`ldap-auth`](#ldap-auth): HTTP Basic credentials verified against an LDAP or Active Directory server

The scopes an operation's `security` requirement names are not checked by themselves: list them in the `required_scopes` of the middleware that verifies the token (`oauth2-auth`, `oidc-auth`). An operation whose requirement names scopes that no middleware in its chain checks compiles with a warning (`E1074`), since a token without them is admitted.

```yaml
security:
  - oidc: [orders:write]
x-barbacane-middlewares:
  - name: oidc-auth
    config:
      issuer_url: https://auth.example.com
      audience: orders-api
      required_scopes: "orders:write"
```

The chain runs every middleware, so every authentication middleware in it must admit the request. An operation's `security` list holds alternatives, any one of which authorizes the request, and the gateway would then refuse a request carrying only one of them. So when the list offers several, each authentication middleware must read a credential of every alternative, or compilation fails with `E1035`. An alternative carrying no credential a middleware reads fails too when the chain authenticates: the empty alternative (`{}`), or one naming only `mutualTLS`. A key the middleware reads from a header and a key in the query string are two credentials. When the list offers several alternatives, at most one middleware may read each place their credentials travel in: an identity provider's token and an application's token both arrive in `Authorization`, and with `oidc-auth` and `oauth2-auth` both in the chain each would verify the other's token and refuse it, so it fails with `E1035`. One middleware verifying both, or each credential in a place of its own, compiles. Two credentials that are both required go in one requirement:

```yaml
security:
  - bearerAuth: []     # a token and a key, both required
    apiKeyAuth: []
```

An AsyncAPI operation's alternatives are the schemes of the servers its channel reaches, and a server declaring no security, or only a broker mechanism such as SASL (how the broker authenticates, not how clients authenticate to the gateway), is an alternative without a credential: list the channel's `servers` to keep only those the chain authenticates. An operation that declares `security` of its own (AsyncAPI 3.0) needs one of its schemes as well: each alternative pairs one of the operation's schemes with one of the server's, or stands alone where a server requires nothing.

---

## jwt-auth

Validates JWT bearer tokens against a public key given inline as a JWK.

```yaml
x-barbacane-middlewares:
  - name: jwt-auth
    config:
      issuer: "https://auth.example.com"  # Optional: validate iss claim
      audience: "my-api"                  # Optional: validate aud claim
      groups_claim: "roles"               # Optional: claim name for consumer groups
      public_key_jwk:                     # Key that verifies the signature
        kty: RSA
        alg: RS256
        n: "0vx7agoebGcQSuu..."           # base64url modulus
        e: AQAB
```

Every token must carry a valid signature under `public_key_jwk`: without the key, tokens are rejected with `401` at the signature step. A token must carry an `exp` claim, and a token whose header lists `crit` extensions is rejected (RFC 7515 section 4.1.11): the plugin supports none. So is a token whose `typ` header names another use than an access token: any `<use>+jwt` type but `at+jwt`, such as a back-channel logout token (`logout+jwt`), a security event (`secevent+jwt`) or a DPoP proof (`dpop+jwt`), in any case and with or without `application/`. A token typed `JWT` or `at+jwt`, or without `typ`, is not refused for its type. RSA keys verify `RS256`, `RS384` and `RS512`; EC keys (`crv`, `x`, `y`) verify `ES256` and `ES384`; AKP keys (`pub`) verify `ML-DSA-44`, `ML-DSA-65` and `ML-DSA-87` (RFC 9964), and must name their parameter set in `alg`; OKP keys (`crv: Ed25519`, `x`) verify `Ed25519` and `EdDSA` (RFC 8037, RFC 9864). `HS256`/`HS384`/`HS512` and `none` are rejected. When the key sets `alg` or `use`, the token must match them. The key's `kid` is accepted and not matched: the one key verifies every token.

A post-quantum key, for tokens signed with ML-DSA:

```yaml
      public_key_jwk:
        kty: AKP
        alg: ML-DSA-65
        pub: "QksvJn5Y1bO..."             # base64url public key, 1952 bytes for ML-DSA-65
```

An ML-DSA signature is large: an ML-DSA-87 token is about 6.4 KB, within the default `--max-header-size` of 8 KB. A token with many claims may need a larger limit.

To verify against keys an identity provider publishes at a JWKS URL, with rotation, use [`oidc-auth`](#oidc-auth).

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `public_key_jwk` | object | - | Public key as a JWK (RFC 7517) that verifies the token signature. Required for any token to be accepted |
| `issuer` | string | - | Expected `iss` claim. Tokens not matching are rejected |
| `audience` | string | - | Expected `aud` claim. Tokens not matching are rejected. Strongly recommended |
| `clock_skew_seconds` | integer | `60` | Tolerance in seconds for `exp`/`nbf` validation |
| `groups_claim` | string | - | Claim name to extract consumer groups from (e.g., `"roles"`, `"groups"`). Value is set as `x-auth-consumer-groups` |
| `groups_claim_separator` | string | - | Splits a string-valued `groups_claim` into several groups (e.g. `" "` for a space-separated list). Without it, a string claim is one group, commas and spaces included; an array claim is one group per item |
| `skip_signature_validation` | boolean | `false` | Test only: ignored by the compiled plugin, so it cannot disable verification |

### Context headers

Sets headers for downstream:
- `x-auth-consumer` — Consumer identifier (from `sub` claim)
- `x-auth-consumer-groups` — Comma-separated groups (from `groups_claim`, if configured)
- `x-auth-sub` — Subject (user ID)
- `x-auth-claims` — Full JWT claims as JSON

---

## apikey-auth

Validates API keys from header or query parameter.

```yaml
x-barbacane-middlewares:
  - name: apikey-auth
    config:
      key_location: header        # or "query"
      header_name: X-API-Key      # when key_location is "header"
      query_param: api_key        # when key_location is "query"
      keys:
        - key: "env://API_KEY_PRODUCTION"
          id: key-001
          name: Production Key
          scopes: ["read", "write"]
        - key: sk_test_xyz789
          id: key-002
          name: Test Key
          scopes: ["read"]
```

The `key` field supports secret references (`env://`, `file://`) which are resolved at gateway startup. See [Secrets](../secrets.md) for details.

The header or query parameter holding the key is removed before the request goes upstream. Set `forward_key: true` for an upstream that checks the key too.

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `key_location` | string | `header` | Where to find key (`header` or `query`) |
| `header_name` | string | `X-API-Key` | Header name (when `key_location: header`) |
| `query_param` | string | `api_key` | Query param name (when `key_location: query`) |
| `forward_key` | boolean | `false` | Forward the key upstream. By default the header or query parameter holding it is removed |
| `keys` | array | `[]` | List of API key entries with metadata |

### Context headers

Sets headers for downstream:
- `x-auth-consumer` — Consumer identifier (from key `id`)
- `x-auth-consumer-groups` — Comma-separated groups (from key `scopes`)
- `x-auth-key-id` — Key identifier
- `x-auth-key-name` — Key human-readable name
- `x-auth-key-scopes` — Comma-separated scopes

---

## oauth2-auth

Validates Bearer tokens via RFC 7662 token introspection.

```yaml
x-barbacane-middlewares:
  - name: oauth2-auth
    config:
      introspection_endpoint: https://auth.example.com/oauth2/introspect
      client_id: my-api-client
      client_secret: "env://OAUTH2_CLIENT_SECRET"  # resolved at startup
      required_scopes: "read write"                 # space-separated
      timeout: 5.0                                  # seconds
```

The `client_secret` uses a secret reference (`env://`) which is resolved at gateway startup. See [Secrets](../secrets.md) for details.

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `introspection_endpoint` | string | **required** | RFC 7662 introspection URL |
| `client_id` | string | **required** | Client ID for introspection auth |
| `client_secret` | string | **required** | Client secret for introspection auth |
| `required_scopes` | string | - | Space-separated required scopes |
| `audience` | string | - | Audience the introspection response's `aud` must contain; without it, tokens for any audience at this authorization server are accepted, and `init` logs a warning |
| `timeout` | float | `5.0` | Introspection request timeout (seconds), at most 60 |

### Context headers

Sets headers for downstream:
- `x-auth-consumer` — Consumer identifier (from `sub`, fallback to `username`)
- `x-auth-consumer-groups` — Comma-separated groups (from `scope`)
- `x-auth-sub` — Subject
- `x-auth-scope` — Token scopes, space-separated (a `scope` the introspection response gives as an array of scope tokens is joined)
- `x-auth-client-id` — Client ID
- `x-auth-username` — Username (if present)
- `x-auth-claims` — Full introspection response as JSON, members the server adds included

### Error responses

- `401 Unauthorized` — Missing token, invalid token, or inactive token; an answer that says active for a token past its `exp` or before its `nbf` counts as inactive (60 seconds of clock difference allowed)
- `403 Forbidden` — Token lacks required scopes
- `503 Service Unavailable` (`urn:barbacane:error:introspection-unavailable`) — The introspection endpoint cannot be reached or answers something the plugin cannot read; the data plane logs the cause as a `token introspection failed` warning

Includes RFC 6750 `WWW-Authenticate` header with error details.

---

## oidc-auth

OpenID Connect authentication via OIDC Discovery and JWKS. Automatically fetches the provider's signing keys and validates JWT tokens with full cryptographic verification.

```yaml
x-barbacane-middlewares:
  - name: oidc-auth
    config:
      issuer_url: https://accounts.google.com
      audience: my-api-client-id
      required_scopes: "openid profile email"
      issuer_override: https://external.example.com  # optional
      clock_skew_seconds: 60
      jwks_refresh_seconds: 300
      timeout: 5.0
      allow_query_token: false  # RFC 6750 §2.3 query param fallback
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `issuer_url` | string | **required** | OIDC issuer URL (e.g., `https://accounts.google.com`) |
| `audience` | string | - | Expected `aud` claim. If set, tokens must match |
| `required_scopes` | string | - | Space-separated required scopes |
| `issuer_override` | string | - | Override expected `iss` claim (for split-network setups like Docker). Empty means unset, so an `env://` reference to an empty variable falls back to the discovery issuer. The discovery document must name `issuer_url` (OpenID Connect Discovery 4.3) or this issuer, a trailing `/` aside; a document naming another is not used, and tokens are refused as when discovery fails |
| `clock_skew_seconds` | integer | `60` | Clock skew tolerance for `exp`/`nbf` validation |
| `jwks_refresh_seconds` | integer | `300` | How long the discovery document and the JWKS are used, shared by every request, before they are fetched again (seconds); see [Provider outages](#provider-outages) |
| `timeout` | float | `5.0` | HTTP timeout for discovery and JWKS calls (seconds), at most 60 |
| `allow_query_token` | boolean | `false` | Allow token extraction from the `access_token` query parameter ([RFC 6750 §2.3](https://datatracker.ietf.org/doc/html/rfc6750#section-2.3)); the parameter is removed from the query sent upstream. Use with caution — tokens in URLs risk leaking via logs and referer headers. |
| `groups_claim` | string | - | Claim the consumer groups come from, in place of `scope`: a name (`roles`) or a JSON Pointer to a nested claim (`/realm_access/roles`) |
| `groups_claim_separator` | string | - | Splits a string-valued `groups_claim` into several groups; without it, a string claim is one group (an array claim is always one group per item) |

### How it works

1. Extracts the Bearer token from the `Authorization` header (or from the `access_token` query parameter if `allow_query_token` is enabled and no header is present)
2. Parses the JWT header to determine the signing algorithm and key ID (`kid`)
3. Fetches `{issuer_url}/.well-known/openid-configuration` (cached for `jwks_refresh_seconds`)
4. Fetches the JWKS endpoint from the discovery document (cached for `jwks_refresh_seconds`); a token whose `kid` the JWKS lacks fetches it again, at most once every 10 seconds
5. Finds the matching public key by `kid` (or `kty`/`use` fallback); a token whose header lists `crit` extensions is rejected (RFC 7515 section 4.1.11), and so is one whose `typ` names another use than an access token (any `<use>+jwt` type but `at+jwt`, as `jwt-auth` does)
6. Verifies the signature using `host_verify_signature` (RS256/RS384/RS512, ES256/ES384, ML-DSA-44/65/87, Ed25519 and EdDSA). A JWKS key of type `AKP` (RFC 9964) verifies only the ML-DSA parameter set its `alg` names; one without `alg` verifies no token. A key of type `OKP` verifies `Ed25519` and `EdDSA` tokens when its `crv` is `Ed25519`; an Ed448 or X25519 key verifies none
7. Validates claims: `iss`, `aud`, `exp` (required), `nbf`
8. Checks required scopes (if configured)

### Provider outages

Once `jwks_refresh_seconds` has passed, the first request fetches the document again while the others keep using the copy held. When the fetch fails, the copy keeps serving until it is twice `jwks_refresh_seconds` old, the data plane logs a warning, and no request fetches again for 10 seconds. With no copy held, a failed fetch answers `503`, and so does every request in the next 10 seconds, without a fetch.

A key the provider removes from its JWKS is therefore still accepted while the provider cannot be reached, for up to twice `jwks_refresh_seconds` after the copy was fetched (10 minutes at the default). When the provider can be reached, the removal is learned at the next fetch, at most `jwks_refresh_seconds` later. A lower `jwks_refresh_seconds` shortens both, and with them how long a copy serves through an outage.

### Context headers

Sets headers for downstream:
- `x-auth-consumer` — Consumer identifier (from `sub` claim)
- `x-auth-consumer-groups` — Comma-separated groups: from `groups_claim` when set, else from `scope` (space→comma)
- `x-auth-sub` — Subject (user ID)
- `x-auth-scope` — Token scopes, space-separated (a `scope` claim given as an array of scope tokens is joined)
- `x-auth-claims` — Full JWT payload as JSON, with `scope` as in `x-auth-scope`

### Error responses

- `401 Unauthorized` — Missing token, invalid token, expired token, token without `exp`, bad signature, unknown issuer
- `403 Forbidden` — Token lacks required scopes
- `503 Service Unavailable` (`urn:barbacane:error:oidc-unavailable`) — The provider's discovery document or keys cannot be fetched and no copy is held, or a token's `kid` is not in the copy held while the provider cannot be reached; the token was not judged

The `401` and `403` answers include an RFC 6750 `WWW-Authenticate` header with error details.

---

## basic-auth

Validates credentials from the `Authorization: Basic` header per RFC 7617. Useful for internal APIs, admin endpoints, or simple services that don't need a full identity provider.

```yaml
x-barbacane-middlewares:
  - name: basic-auth
    config:
      realm: "My API"
      strip_credentials: true
      credentials:
        - username: admin
          password: "env://ADMIN_PASSWORD"
          roles: ["admin", "editor"]
        - username: readonly
          password: "env://READONLY_PASSWORD"
          roles: ["viewer"]
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `realm` | string | `api` | Authentication realm shown in `WWW-Authenticate` challenge |
| `strip_credentials` | boolean | `true` | Remove `Authorization` header before forwarding to upstream |
| `credentials` | array | `[]` | List of credential entries |

Each credential entry:

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `username` | string | **required** | Username for this credential |
| `password` | string | **required** | Password for this user (supports secret references). An entry whose password is empty, as written or as a secret reference resolves it, matches no request |
| `roles` | array | `[]` | Optional roles for authorization |

### Context headers

Sets headers for downstream:
- `x-auth-consumer` — Consumer identifier (username)
- `x-auth-consumer-groups` — Comma-separated groups (from `roles`)
- `x-auth-user` — Authenticated username
- `x-auth-roles` — Comma-separated roles (only set if the user has roles)

### Error responses

Returns `401 Unauthorized` with `WWW-Authenticate: Basic realm="<realm>"` and Problem JSON:

```json
{
  "type": "urn:barbacane:error:authentication-failed",
  "title": "Authentication failed",
  "status": 401,
  "detail": "Invalid username or password"
}
```

---

## ldap-auth

Authenticates `Authorization: Basic` credentials (RFC 7617) against an LDAP or Active Directory server. The user entry is located with a search as a service account, the password is verified with a bind as that entry, and groups come from the entry's membership attribute (`memberOf` by default) or from a group search. Verified and rejected credentials are cached for `cache_ttl_seconds`, so repeated requests with the same credentials do not reach the directory again until the entry expires. The gateway holds the cache for every request (the plugin uses the `cache` capability), under a key fingerprinting the configuration, the username and the password, so a wrong password never displaces the outcome cached for the right one. It starts empty at each start; a hot reload keeps it when the new artifact runs `ldap-auth` with the same configuration, and drops it otherwise. Attempts with different passwords each reach the directory; put `rate-limit` in front of `ldap-auth` to bound them.

```yaml
x-barbacane-middlewares:
  - name: ldap-auth
    config:
      url: "ldaps://directory.example.com:636"
      bind_dn: "cn=gateway,ou=services,dc=example,dc=com"
      bind_password: "env://LDAP_BIND_PASSWORD"
      user_base_dn: "ou=people,dc=example,dc=com"
      user_filter: "(uid={username})"
      # A group is its DN unless group_name_from_dn or group_name_attr is set.
      required_groups: ["cn=api-users,ou=groups,dc=example,dc=com"]
```

Active Directory uses different attribute names:

```yaml
      user_filter: "(sAMAccountName={username})"
      user_attr: "sAMAccountName"
      group_attr: "memberOf"
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `url` | string | **required** | `ldap://host[:port]` or `ldaps://host[:port]` |
| `bind_dn` | string | `""` | Service-account DN for the user and group searches; empty for an anonymous search |
| `bind_password` | string | `""` | Service-account password (secret reference such as `env://LDAP_BIND_PASSWORD`) |
| `starttls` | boolean | `false` | Upgrade a plaintext `ldap://` connection with StartTLS; the connection fails if the server refuses |
| `allow_plaintext` | boolean | `false` | Send passwords over a plaintext `ldap://` connection without StartTLS. The gateway refuses such binds (503, `plaintext_refused` in the log) unless set; for test directories only |
| `user_base_dn` | string | **required** | Base DN of the user search |
| `user_filter` | string | `(uid={username})` | User search filter; `{username}` is replaced with the escaped username (RFC 4515) |
| `user_attr` | string | `uid` | Attribute of the user entry used as `x-auth-consumer`; when the entry lacks it, the consumer is the entry's DN |
| `group_attr` | string | `memberOf` | Attribute of the user entry holding group DNs |
| `group_base_dn` | string | `""` | When set, groups come from a search under this base with `group_filter` instead of `group_attr` |
| `group_filter` | string | `(member={dn})` | Group search filter; `{dn}` and `{username}` are replaced with escaped values |
| `group_name_attr` | string | `""` | Attribute naming a group entry in group-search mode. Empty names a group by its DN, as `group_attr` mode does; when set (for example `cn`), a group of that name anywhere under `group_base_dn` matches `required_groups` and `acl`, so set it only when the directory holds one group per name |
| `group_name_from_dn` | boolean | `false` | Emit the first RDN value of each group DN (`admins` for `cn=admins,ou=groups,dc=example,dc=com`) instead of the full DN. A group of that name in any OU then matches `required_groups` and `acl`, so turn it on only when the directory holds one group per name |
| `required_groups` | array | `[]` | Groups the user must belong to (any of); otherwise `403`. Use `acl` for richer policy |
| `timeout` | number | `5` | Per-operation timeout in seconds |
| `cache_ttl_seconds` | integer | `60` | Cache lifetime for verified and rejected credentials; `0` disables caching |
| `realm` | string | `api` | Realm shown in the `WWW-Authenticate` challenge |
| `strip_credentials` | boolean | `true` | Remove `Authorization` before forwarding to upstream |

Usernames are escaped before they reach the filter, so a value such as `*)(uid=*` matches nothing. An empty password is rejected without contacting the directory, because an LDAP bind with an empty password is an anonymous bind and would succeed for any DN.

### Context headers

Sets headers for downstream:
- `x-auth-consumer`: consumer identifier (`user_attr` of the entry, or the entry's DN)
- `x-auth-consumer-groups`: comma-separated group names (only set when the user has groups)
- `x-auth-user`: the submitted username
- `x-auth-dn`: the user entry's DN

### Error responses

`401 Unauthorized` with `WWW-Authenticate: Basic realm="<realm>"` and Problem JSON when credentials are missing, malformed or rejected. An unknown user and a wrong password produce the same response.

```json
{
  "type": "urn:barbacane:error:authentication-failed",
  "title": "Authentication failed",
  "status": 401,
  "detail": "Invalid username or password"
}
```

`403 Forbidden` (`urn:barbacane:error:authorization-failed`) when `required_groups` is set and the user is in none of them.

`503 Service Unavailable` (`urn:barbacane:error:ldap-unavailable`) when the directory cannot be reached or a search or bind fails for a reason other than the credentials. Directory failures are never cached.

### Directory connectivity

The gateway opens directory connections through the plugin SSRF guard, which blocks loopback, private-network and link-local addresses by default. A directory on the same host or network requires `BARBACANE_ALLOW_INTERNAL_EGRESS=true` on the gateway process. Use `ldaps://` or `starttls` so passwords do not cross the network in the clear: with a plain `ldap://` URL and no StartTLS, the gateway refuses to send passwords unless `allow_plaintext: true` is set.
