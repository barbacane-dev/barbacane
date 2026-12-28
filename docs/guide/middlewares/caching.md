# Caching Middlewares

- [`cache`](#cache) — in-memory response caching with TTL

---

## cache

Caches responses in memory with TTL support.

```yaml
x-barbacane-middlewares:
  - name: cache
    config:
      ttl: 300
      vary:
        - Accept-Language
        - Accept-Encoding
      methods:
        - GET
        - HEAD
      cacheable_status:
        - 200
        - 301
```

### Configuration

| Property | Type | Default | Description |
|----------|------|---------|-------------|
| `ttl` | integer | `300` | Cache duration (seconds) |
| `vary` | array | `[]` | Headers that vary cache key |
| `methods` | array | `["GET", "HEAD"]` | HTTP methods to cache |
| `cacheable_status` | array | `[200, 301, 404]` | Status codes to cache |

### Cache key

The cache key is computed from:
- HTTP method
- Request path and query string
- The scheme and host the upstream is told (`X-Forwarded-Proto` and `X-Forwarded-Host`: the request's Host and listener, or what a trusted proxy reported), so a response an upstream built for one host is never served for another
- The consumer an authentication middleware admitted (`x-auth-consumer`), so one consumer's responses are never served to another, whichever header carried the credential
- Values of the headers listed in `vary`

### Storage rules

A request with a body is neither answered from the cache nor stored: the body is not part of the key, and an upstream that reads a `GET` body could otherwise have its answer to one client's body served to everyone.

A response is stored only when its status is in `cacheable_status`, and never when its `Cache-Control` carries `no-store`, `private` or `no-cache` (the cache does not revalidate), or when it sets a cookie (`Set-Cookie`). A response the dispatcher streams to the client (`host_http_stream`, such as server-sent events) is not stored either: its body goes to the client as it arrives, and the cache never holds it.

The response's own `Vary` is honoured ([RFC 9111 §4.1](https://www.rfc-editor.org/rfc/rfc9111#section-4.1)): a stored response is served only to a request that carries the same values as the stored request for every header it names, and a response with `Vary: *` is not stored. One entry is kept per cache key, so a request with other values is a miss and its response replaces the entry; list a header in `vary` to keep one entry per value.

A response to a request carrying `Authorization` is stored only when it explicitly allows a shared cache to reuse it, through `public`, `s-maxage` or `must-revalidate` ([RFC 9111 §3.5](https://www.rfc-editor.org/rfc/rfc9111#section-3.5)), or when `vary` lists `authorization`, which keys each entry to its credential. Without either, one user's response could be served to another.

An operation whose `security` names a credential in another header or a cookie (`apiKey` in `header` or `cookie`) must verify it before the cache, with an authentication middleware, or list that header (or `cookie`) in `vary`. Otherwise the credential reaches the upstream unchecked and the cache would answer one client with the response another got, so compilation fails with `E1036`.

A cache hit ends the chain, so `cache` must run after the authentication middleware: a chain that runs it first, on the operation or because `cache` sits in the root `x-barbacane-middlewares` and authentication on the operation, fails compilation with `E1034`. Put `cache` in the operation's chain, after authentication.

Routes whose `cache` entries have the same configuration share their cached responses; a `cache` entry with another configuration, and every other plugin, has its own. The gateway's cache holds at most 10,000 entries and 256 MiB across all of them (this plugin's responses, `ldap-auth` outcomes, `oidc-auth` keys), counting keys, headers and bodies; a response over 8 MiB is not stored. Past either bound, expired entries are evicted first; then the configurations holding the most give up their entries closest to expiry, down to a common level, so a flood of distinct keys on one route evicts that route's entries before any other's. A hot reload keeps the entries of the configurations the new artifact runs and drops the others; a configuration change starts afresh.

Entries expire after `ttl` seconds. `max-age` in the response is not interpreted.
