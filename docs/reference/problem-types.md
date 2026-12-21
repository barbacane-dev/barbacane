# Problem types

The gateway answers an error with an RFC 9457 problem (`application/problem+json`): `type`, `title`, `status` and, often, `detail`. The `type` is one of the URNs below. A type keeps its meaning for every 1.x release and is not reused for another one ([stability policy](stability.md)); a minor release may add types. `title` and `detail` are for people and may change: match on `type` and `status`.

## Gateway

| Type | Status | Meaning |
|------|--------|---------|
| `urn:barbacane:error:not-found` | 404 | No operation serves the path |
| `urn:barbacane:error:method-not-allowed` | 405 | An operation serves the path, not with this method; `Allow` lists the methods |
| `urn:barbacane:error:misdirected` | 421 | `barbacane dev` does not answer for the request's `Host`: it answers an IP address, `localhost` and names under it, and the names `--allowed-hosts` lists |
| `urn:barbacane:error:bad-request` | 400 | The request cannot be read: a malformed path, header or parameter, or a request a dispatcher cannot forward |
| `urn:barbacane:error:validation-failed` | 400 | The request does not satisfy the operation's parameters or request body schema; `detail` names the first violation, and under `--dev` `errors` lists the violations of the first location that fails |
| `urn:barbacane:error:request-timeout` | 408 | The request body did not arrive in time |
| `urn:barbacane:error:payload-too-large` | 413 | The request body is larger than `--max-body-size`, or than `request-size-limit` allows |
| `urn:barbacane:error:uri-too-long` | 414 | The request's path and query are longer than `--max-uri-length` |
| `urn:barbacane:error:unsupported-media-type` | 415 | The request body's content type is none the operation's `content` declares |
| `urn:barbacane:error:header-fields-too-large` | 431 | More header lines than `--max-headers`, or one larger than `--max-header-size` |
| `urn:barbacane:error:waf-blocked` | 403, or the status the rule sets | A WAF rule blocked the request |
| `urn:barbacane:error:internal-error` | 500 | The gateway or a plugin failed |
| `urn:barbacane:error:overloaded` | 503 | The gateway handles `--max-requests-in-flight` requests already; `Retry-After` says when to retry |
| `urn:barbacane:error:upstream-unavailable` | 502, 503 | The upstream could not be reached or answered with an error |
| `urn:barbacane:error:upstream-timeout` | 504 | The upstream did not answer in time |

## Plugins

| Type | Status | Answered by | Meaning |
|------|--------|-------------|---------|
| `urn:barbacane:error:authentication-failed` | 401 | `apikey-auth`, `basic-auth`, `jwt-auth`, `ldap-auth`, `oauth2-auth`, `oidc-auth` | No credential, or one that does not verify |
| `urn:barbacane:error:authorization-failed` | 403 | `ldap-auth`, `oauth2-auth`, `oidc-auth` | The credential verifies, and lacks a required group or scope |
| `urn:barbacane:error:ldap-unavailable` | 503 | `ldap-auth` | The directory could not be reached |
| `urn:barbacane:error:introspection-unavailable` | 503 | `oauth2-auth` | The introspection endpoint could not be reached |
| `urn:barbacane:error:oidc-unavailable` | 503 | `oidc-auth` | The provider's discovery document or keys could not be fetched |
| `urn:barbacane:error:acl-denied` | 403 | `acl` | The consumer or its groups are not allowed |
| `urn:barbacane:error:opa-denied` | 403 | `opa-authz` | The policy denied the request |
| `urn:barbacane:error:opa-unavailable` | 503 | `opa-authz` | The policy could not be evaluated |
| `urn:barbacane:error:cel-denied` | 403 | `cel` | The expression is false |
| `urn:barbacane:error:cel-evaluation` | 500 | `cel` | The expression could not be evaluated |
| `urn:barbacane:error:cors-not-allowed` | 403 | `cors` | The origin, method or headers are not allowed |
| `urn:barbacane:error:ip-restricted` | 403, or the configured status | `ip-restriction` | The client address is not allowed |
| `urn:barbacane:error:bot-detected` | 403, or the configured status | `bot-detection` | The `User-Agent` matches a blocked pattern |
| `urn:barbacane:error:rate-limit-exceeded` | 429 | `rate-limit` | The client used its quota; `Retry-After` says when to retry |
| `urn:barbacane:error:rate-limiter-unavailable` | 503 | `rate-limit` | The quota could not be checked |
| `urn:barbacane:error:payload-too-large` | 413 | `request-size-limit` | The request body is larger than the plugin allows |
| `urn:barbacane:error:response-transform-failed` | 502 | `response-transformer` | The upstream response could not be transformed |
| `urn:barbacane:error:bad-request` | 400 | `http-upstream`, `s3`, `ws-upstream` | The request cannot be forwarded as it is |
| `urn:barbacane:error:upstream-unavailable` | 502, 503 | `http-upstream`, `s3`, `ws-upstream` | The upstream could not be reached or answered with an error |
| `urn:barbacane:error:upstream-timeout` | 504 | `http-upstream` | The upstream did not answer in time |
| `urn:barbacane:error:internal-error` | 500 | the dispatchers | The plugin failed |
| `urn:barbacane:error:kafka-publish-failed` | 502 | `kafka` | The broker refused the message |
| `urn:barbacane:error:kafka-unavailable` | 503 | `kafka` | No broker could be reached |
| `urn:barbacane:error:nats-publish-failed` | 502 | `nats` | The server refused the message |
| `urn:barbacane:error:nats-unavailable` | 503 | `nats` | The server could not be reached |
| `urn:barbacane:error:lambda-invocation-failed` | 502 | `lambda` | The function failed or answered something the plugin cannot read |
| `urn:barbacane:error:lambda-unavailable` | 503 | `lambda` | The function could not be reached |
| `urn:barbacane:error:lambda-timeout` | 504 | `lambda` | The function did not answer in time |

## Types an operator names

`cel` with `on_match.deny` answers with the status and `code` its configuration sets, as the type `urn:barbacane:policy:<code>`. Those types are the operator's, not the gateway's: they are outside `urn:barbacane:error:*` and this list.

A custom plugin may answer with a type from this list when it means the same thing, or with a URN or URL of its own; it does not add names under `urn:barbacane:error:`.

The control plane's REST API answers with the problem types its [OpenAPI spec](cli.md#full-api-specification) describes.
