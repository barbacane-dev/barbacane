# Spec configuration

Barbacane extends OpenAPI and AsyncAPI specs with custom `x-barbacane-*` extensions. These tell the gateway how to route requests, apply middleware, and connect to backends.

## Extension Overview

| Extension | Location | Purpose |
|-----------|----------|---------|
| `x-barbacane-dispatch` | Operation | Route request to a dispatcher (required) |
| `x-barbacane-middlewares` | Root or Operation | Apply middleware chain |

## Server Base Path

An OpenAPI operation is served at the path of its server's URL followed by its own path, as OpenAPI defines it:

```yaml
servers:
  - url: https://api.example.com/v1
paths:
  /users:        # served at /v1/users
    get: ...
```

- The servers an operation uses are its own `servers`, or else its path item's, or else the document's. An empty list, or none, inherits; a document without servers is served at the root.
- The base path is the URL's path: `https://api.example.com/v1`, `//api.example.com/v1` and `/v1` all give `/v1`, and `https://api.example.com` gives none. A trailing `/` is ignored. Server variables take their `default`.
- With several servers whose paths differ, the operation is served under each one.
- A server URL whose path holds a variable without a default, or `..`, fails compilation with `E1004`.
- Routing conflicts (`E1010`) are checked on the served paths, so `/users` under a `/v1` server conflicts with `/v1/users` declared elsewhere.
- `http-upstream` without `path` forwards the path the client sent, base path included. Metrics and logs name the operation by its path as the spec writes it, without the base path.
- AsyncAPI servers are brokers; their paths do not affect the HTTP routes of AsyncAPI operations.

## Path Parameters

### Regular Parameters

Use `{paramName}` for single-segment parameters — the parameter captures exactly one path segment:

```yaml
paths:
  /users/{id}/orders/{orderId}:
    get:
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
        - name: orderId
          in: path
          required: true
          schema:
            type: string
```

Every `in: path` parameter must be named in the path template; one the template does not name would never be captured, and fails compilation with `E1054`. A parameter name is any text without `{`, `}` or `/`: `{user-id}` and `{item.id}` are names.

### A Parameter Within a Segment

A parameter may share its segment with literal text, before or after it:

```yaml
paths:
  /reports/{id}.pdf:          # GET /reports/42.pdf captures id=42
  /files/{id}/thumbnail.{ext}:  # GET /files/7/thumbnail.png captures id=7, ext=png
```

A segment holds at most one parameter (`{name}.{ext}` fails with `E1054`). The literal text is matched as the client sends it, and the value between must not be empty. At each segment, a static segment matches first, then the segments with literal text around a parameter (the longest literal text first), then a plain parameter, then a wildcard.

### Wildcard Parameters

Use `{paramName+}` to capture all remaining path segments as a single value, including any `/` characters:

```yaml
paths:
  /files/{bucket}/{key+}:
    get:
      parameters:
        - name: bucket
          in: path
          required: true
          schema:
            type: string
        - name: key
          in: path
          required: true
          allowReserved: true   # tells client tooling not to percent-encode '/'
          schema:
            type: string
```

A `GET /files/my-bucket/docs/2024/report.pdf` request captures `bucket=my-bucket` and `key=docs/2024/report.pdf`.

**Rules:**
- The wildcard parameter must be the **last segment** of the path
- At most one wildcard parameter per path
- `+` ends the name: `{path+}` captures `path`, and a `+` elsewhere in the name fails with `E1054`

**`allowReserved` note:** This is advisory metadata for client generators and documentation tools — it signals that the value may contain unencoded `/` characters. Barbacane does not parse or enforce it, but including it produces correct client SDKs.

---

## Project Manifest (`barbacane.yaml`)

The manifest declares the specs folder and plugins available to the gateway:

```yaml
specs: ./specs/

plugins:
  mock:
    path: ./plugins/mock.wasm
  http-upstream:
    path: ./plugins/http-upstream.wasm
  jwt-auth:
    url: https://github.com/barbacane-dev/barbacane/releases/download/v1.0.0/jwt-auth.wasm
    sha256: abc123...
    plugin_toml_sha256: def456...
  ip-restriction:
    path: ./plugins/ip-restriction.wasm
    limits:
      memory_mib: 32
```

A key the format does not have, at the top level or in a plugin entry, fails with an error naming it.

### `specs` (optional)

Path to a folder containing spec files (relative to the manifest). All `*.yaml`, `*.yml`, and `*.json` files in this folder are discovered as specs.

Used by:
- `barbacane dev` — auto-discovers specs for compilation and file watching
- `barbacane compile` — falls back to this folder when `--spec` is not provided

### `plugins` (required)

Declares all WASM plugins used by your specs. Each plugin maps a name to a source:

- **Local path**: `path: ./plugins/name.wasm` — relative to the manifest directory
- **Remote URL**: `url: https://...` — downloaded at compile time over HTTPS only, redirects included
- **Checksums** (optional): `sha256: ...` pins the `.wasm` file, and `plugin_toml_sha256: ...` the `plugin.toml` beside it, which declares the plugin's capabilities and limits

A remote plugin is read from the cache, `~/.barbacane/cache/plugins/`, only when its entry pins it: the `.wasm` file with `sha256`, and the `plugin.toml` with `plugin_toml_sha256` when the plugin has one. Anything unpinned is downloaded on every compile, and the compiler warns with the digests to pin. A download that does not match its pin fails compilation.

An entry has `path` or `url`, not both, and `sha256` and `plugin_toml_sha256` only with `url`.

### `limits` (optional)

Resource limits for the plugin's instances, each replacing the value the plugin declares in its `plugin.toml` (or the default): `memory_mib`, `fuel` and `timeout_ms`, as the [plugin guide](../contributing/plugins.md#resource-limits) describes them. A key left out keeps the plugin's value. Raise a limit when your configuration needs more than the plugin's author planned for, such as a long `ip-restriction` list; lower one to confine a plugin further. A `memory_mib` holds for each request to the operation, so raising it raises what requests in flight may take together: see [Requests in flight](../reference/cli.md#requests-in-flight). A `fuel` or `timeout_ms` set here is the call's budget whatever its payload, as a declared one is. A value below 1 or above the gateway's ceiling fails compilation with `E1044`. The control plane takes the same `limits` on a project's plugin.

---

## Dispatchers

Every operation needs an `x-barbacane-dispatch` to tell Barbacane how to handle it:

```yaml
paths:
  /users:
    get:
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.example.com"
          path: /api/v2/users
```

### Dispatch Properties

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `name` | string | Yes | Dispatcher plugin name |
| `config` | object | No | Plugin-specific configuration |

An entry without `config`, dispatcher or middleware, runs the plugin as `config: {}`, with its defaults. A plugin whose schema requires a field refuses it at compile time (`E1023`).

Built-in dispatchers: `mock`, `http-upstream`, `ws-upstream`, `lambda`, `kafka`, `nats`, `s3`, `fire-and-forget`. See [Dispatchers](dispatchers.md) for configuration details.

Config values support secret references: `env://VAR_NAME` (environment variable) or `file:///path/to/secret` (file). See [Secrets](secrets.md).

---

## Middlewares

Middlewares process requests before dispatching and responses after.

### Global Middlewares

Apply to all operations:

```yaml
openapi: "3.1.0"
info:
  title: My API
  version: "1.0.0"

x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 100
      window: 60
  - name: cors
    config:
      allowed_origins: ["https://app.example.com"]

paths:
  # ... all operations get these middlewares
```

### Operation Middlewares

Apply to a specific operation (runs after global middlewares):

```yaml
paths:
  /admin/users:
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

An operation that runs an authentication middleware needs a `security` requirement naming a scheme from `components.securitySchemes`; without one the compiler stops with `E1057`. The [complete example](#complete-example) below declares `bearerAuth`.

### Middleware Merging

Operation middlewares are **merged** with global ones. Entries match by plugin name without the `@version` suffix: an operation entry replaces every global entry of its plugin, and the other globals are preserved.

```yaml
# Global: rate limit 100/min + cors
x-barbacane-middlewares:
  - name: rate-limit
    config:
      quota: 100
      window: 60
  - name: cors
    config:
      allowed_origins: ["*"]

paths:
  /public/stats:
    get:
      # Override rate-limit; cors still applies from globals
      x-barbacane-middlewares:
        - name: rate-limit
          config:
            quota: 1000
            window: 60
      # Resolved chain: cors (global) → rate-limit (operation override)
```

To drop one global middleware and keep the rest, give its name with `enabled: false`. A public endpoint under global authentication keeps rate limiting and CORS this way:

```yaml
x-barbacane-middlewares:            # global
  - name: oidc-auth
    config: { issuer_url: "env://OIDC_ISSUER_URL", audience: "my-api" }
  - name: rate-limit
    config: { quota: 300, window: 60, partition_key: client_ip }

paths:
  /webhooks/{webhookId}:
    post:
      x-barbacane-middlewares:
        - name: oidc-auth
          enabled: false            # resolved chain: rate-limit
```

`enabled: false` removes every global entry of that plugin, including stacked instances. It takes no `config` (`E1012`), it must match a global entry (`E1013`), and it is refused at the global level (`E1014`).

Use an empty array to explicitly disable all middlewares for an operation:

```yaml
x-barbacane-middlewares: []  # No middlewares at all
```

### Middleware Chain Order

1. Global middlewares (in order defined)
2. Operation middlewares (in order defined)
3. Dispatch
4. Response middlewares (reverse order)

## Complete Example

```yaml
openapi: "3.1.0"
info:
  title: E-Commerce API
  version: "2.0.0"

# Global middlewares
x-barbacane-middlewares:
  - name: correlation-id
    config:
      header_name: X-Request-ID
  - name: cors
    config:
      allowed_origins: ["https://shop.example.com"]
  - name: rate-limit
    config:
      quota: 200
      window: 60

paths:
  /health:
    get:
      operationId: healthCheck
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{"status":"healthy"}'
      responses:
        "200":
          description: OK

  /products:
    get:
      operationId: listProducts
      x-barbacane-middlewares:
        - name: cache
          config:
            ttl: 300
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.shop.example.com"
          path: /api/products
      responses:
        "200":
          description: Product list

  /orders:
    post:
      operationId: createOrder
      security:
        - bearerAuth: []
      x-barbacane-middlewares:
        - name: oidc-auth
          config:
            issuer_url: "https://auth.shop.example.com"
            audience: "shop-api"
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.shop.example.com"
          path: /api/orders
      responses:
        "201":
          description: Order created

  /orders/{orderId}/pay:
    post:
      operationId: payOrder
      security:
        - bearerAuth: []
      x-barbacane-middlewares:
        - name: oidc-auth
          config:
            issuer_url: "https://auth.shop.example.com"
            audience: "shop-api"
            required_scopes: "orders:pay"
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://payments.example.com"  # Different backend!
          path: /process/{orderId}
          timeout: 45.0
      responses:
        "200":
          description: Payment processed

components:
  securitySchemes:
    bearerAuth:
      type: http
      scheme: bearer
```

## AsyncAPI Support

Barbacane supports AsyncAPI 3.x for event-driven APIs. AsyncAPI specs work similarly to OpenAPI, with channels and operations instead of paths and methods.

### Sync-to-Async Bridge Pattern

AsyncAPI `send` operations are accessible via HTTP POST requests. This enables clients to publish messages to Kafka or NATS through the gateway:

1. Client sends HTTP POST to the channel address
2. Gateway validates the message against the schema
3. Dispatcher publishes to Kafka/NATS
4. Gateway returns 202 Accepted

An operation is routed at its channel's `address`. A channel without one has an address AsyncAPI leaves unknown, so an operation on it fails compilation with `E1004`.

### Basic AsyncAPI Example

```yaml
asyncapi: "3.0.0"
info:
  title: User Events API
  version: "1.0.0"

channels:
  userEvents:
    address: /events/users
    messages:
      UserCreated:
        contentType: application/json
        payload:
          type: object
          required:
            - userId
            - email
          properties:
            userId:
              type: string
              format: uuid
            email:
              type: string
              format: email

operations:
  publishUserCreated:
    action: send
    channel:
      $ref: '#/channels/userEvents'
    x-barbacane-dispatch:
      name: kafka
      config:
        brokers: "kafka.internal:9092"
        topic: "user-events"
```

### Channel Parameters

AsyncAPI channels can have parameters (like path params in OpenAPI). AsyncAPI 3 restricts a parameter's values with `enum`, which is enforced:

```yaml
channels:
  orderEvents:
    address: /events/{region}/orders
    parameters:
      region:
        enum: [eu, us]
    messages:
      OrderPlaced:
        payload:
          type: object
```

A parameter with a `schema`, as AsyncAPI 2 writes it, is validated against that schema.

### Message Validation

Message payloads are validated against the schema before dispatch. Invalid messages receive a 400 response with validation details.

A `send` operation's body is valid when it matches one of the operation's messages (the channel's messages when the operation names none) of its content type. A message's content type is its `contentType`, else the document's `defaultContentType`, else `application/json`. A payload written as a Multi Format Schema Object is applied when its `schemaFormat` is JSON Schema, AsyncAPI or OpenAPI; a payload in another format (Avro, RAML, Protobuf) is not applied, and compilation warns with `E1073`.

### HTTP Method Mapping

| AsyncAPI Action | HTTP Method |
|-----------------|-------------|
| `send` | POST |
| `receive` | GET |

### Middlewares

AsyncAPI operations support the same middleware extensions as OpenAPI:

```yaml
operations:
  publishEvent:
    action: send
    channel:
      $ref: '#/channels/events'
    # Authenticated through the security scheme the server declares.
    x-barbacane-middlewares:
      - name: oidc-auth
        config:
          issuer_url: "https://auth.example.com"
          audience: "events-api"
    x-barbacane-dispatch:
      name: kafka
      config:
        brokers: "kafka.internal:9092"
        topic: "events"
```

---

## API Lifecycle

Barbacane supports API lifecycle management through standard OpenAPI deprecation and the `x-deprecation` and `x-sunset` extensions.

### Marking Operations as Deprecated

Use the standard OpenAPI `deprecated` field:

```yaml
paths:
  /v1/users:
    get:
      deprecated: true
      summary: List users (deprecated, use /v2/users)
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.example.com"
```

`deprecated: true` marks the operation in the spec. It carries no date, so on its own it adds no header.

### Setting a Deprecation Date

Use `x-deprecation` to give the date the endpoint was or will be deprecated (per [RFC 9745](https://www.rfc-editor.org/rfc/rfc9745.html)):

```yaml
paths:
  /v1/users:
    get:
      deprecated: true
      x-deprecation: "2026-06-30"
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.example.com"
```

The response includes a `Deprecation` header holding that date as a Structured Field Date, the Unix time prefixed with `@` (`Deprecation: @1782777600`). The date may be in the future, to announce a deprecation. `x-deprecation` takes the same formats as `x-sunset` below; any other value fails compilation with `E1018`.

### Setting a Sunset Date

Use `x-sunset` to specify when an endpoint will be removed (per [RFC 8594](https://datatracker.ietf.org/doc/html/rfc8594)):

```yaml
paths:
  /v1/users:
    get:
      deprecated: true
      x-deprecation: "2026-06-30"
      x-sunset: "Thu, 31 Dec 2026 23:59:59 GMT"
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "https://api.example.com"
```

The response includes a `Sunset` header per [RFC 8594](https://datatracker.ietf.org/doc/html/rfc8594), whether or not the operation is deprecated. `x-sunset` is an HTTP-date (RFC 9110), an RFC 3339 date-time, or a date (`2026-12-31`, midnight UTC); the header carries it as an HTTP-date, with the day name of its date. Any other value fails compilation with `E1018`, and so does a sunset earlier than the operation's `x-deprecation` (RFC 9745, section 4).

### Example Response Headers

```
HTTP/1.1 200 OK
Deprecation: @1782777600
Sunset: Thu, 31 Dec 2026 23:59:59 GMT
Content-Type: application/json
```

### Best Practices

1. **Announce the deprecation first**: Set `deprecated: true` and `x-deprecation` before setting a sunset date
2. **Give advance notice**: Set the sunset date at least 6 months in advance
3. **Update API docs**: Include migration instructions in the operation summary or description
4. **Monitor usage**: Track calls to deprecated endpoints via metrics

---

## Validation

`barbacane validate` checks a spec without plugins or an artifact; `barbacane compile` runs every check:

```bash
barbacane validate --spec api.yaml
barbacane compile --spec api.yaml --manifest barbacane.yaml --output api.bca
```

Errors you might see (the [CLI reference](../reference/cli.md#error-codes) lists every code and which command reports it):

| Error Code | Meaning |
|------------|---------|
| E1010 | Routing conflict: two operations the router files as one route, in one spec or several. Paths compare by their non-empty segments, under their servers' base paths (`/users/` is `/users`), and an AsyncAPI `send` is a `POST`, a `receive` a `GET` |
| E1020 | Missing `x-barbacane-dispatch` on operation (`validate` warns, `compile` refuses) |
| E1031 | Plaintext `http://` or `ws://` URL a dispatcher or middleware calls (use HTTPS or WSS, or `--allow-plaintext` at compile time) |
| E1054 | Invalid path template (unbalanced braces, empty param name, `/` in a param name, duplicate param, `{param+}` not last segment, multiple wildcards, more than one parameter in a segment), or a path parameter the template does not name |

### Request values

- Path, query, header and cookie parameters are checked against their `schema`, each value read as the type the schema names: under `type: integer`, `?limit=10` is the integer `10` and `?limit=ten` fails validation; under `type: boolean`, `true` and `false` are booleans.
- Arrays and objects are read the way the parameter's `style` and `explode` write them. Query and cookie parameters default to `form` with `explode: true`, path and header parameters to `simple`:

  | Style | Array | Object |
  |-------|-------|--------|
  | `form` (query, cookie) | `?id=1&id=2`; with `explode: false`, `?id=1,2` | `?role=admin&age=3` (one parameter per property); with `explode: false`, `?p=role,admin,age,3` |
  | `spaceDelimited`, `pipeDelimited` (query) | `?id=1%202`, `?id=1\|2` | `?p=role\|admin` |
  | `deepObject` (query) | | `?p[role]=admin&p[age]=3` |
  | `simple` (path, header) | `1,2` | `role,admin,age,3`; with `explode: true`, `role=admin,age=3` |
  | `label` (path) | `.1,2`; with `explode: true`, `.1.2` | `.role,admin`; with `explode: true`, `.role=admin` |
  | `matrix` (path) | `;id=1,2`; with `explode: true`, `;id=1;id=2` | `;p=role,admin`; with `explode: true`, `;role=admin` |

- A declared query parameter or cookie sent twice is refused, unless it is an array in exploded style, which sends one pair per item. A key that is a declared parameter's name followed by `[` (`role[]`, `role[0]`, `role[x]` beside `role`) is refused too, since qs, PHP and Rack read it into that parameter, unless the parameter has `style: deepObject`, which reads such keys as its properties. For an exploded object parameter, each property name counts as a declared name.
- A parameter described by `content` instead of `schema` is read as its media type: under a JSON media type the value is parsed as a JSON document. An OpenAPI 3.2 `querystring` parameter with `application/x-www-form-urlencoded` and an object schema is checked as the object the query string's fields make.
- A request path is routed in one canonical form, and plugins and the upstream receive that form: empty segments and a trailing `/` are dropped, and an escaped character a path segment may hold unescaped (letters, digits and `-._~!$&'()*+,=:@`) is decoded, so `/orders/%65xport` and `//orders/export/` are both `/orders/export` and run that operation's middlewares. Other escapes stay, in upper-case hex: `%2F` stays inside its segment, and `%3B` stays data. A character a segment may not hold unescaped and sent raw, such as `\`, a space or a non-ASCII byte, is escaped: `/files/a\b` is `/files/a%5Cb`. A `%` that starts no escape is data and becomes `%25`, so the escapes after it never join it into a new one: `/files/%2%65` is `/files/%252e`, not `/files/%2e`.
- A path parameter that holds an encoded `/` or `\` (`%2F`, `%5C`, in either case), or a raw `\`, answers `400` unless the operation, or the document root, sets [`x-barbacane-allow-encoded-slashes: true`](../reference/extensions.md#x-barbacane-allow-encoded-slashes): an upstream that decodes it before routing, or a URL parser that reads `\` as `/`, reads more segments than the gateway routed.
- A `;` in a path parameter's value answers `400` unless the parameter is `matrix`-style: servlet containers read `export;x=1` as `export`. In a static segment it matches no route (`404`).
- Path segments match case-sensitively, as OpenAPI and RFC 3986 define paths, so `/orders/Export` routes to `/orders/{id}` with `id` = `Export`, not to `/orders/export`. An upstream that routes case-insensitively (Express by default, ASP.NET) serves its `/orders/export` handler for it, past the middlewares of the `/orders/export` operation. Make the upstream route case-sensitively (in Express, `app.set('case sensitive routing', true)`), or give the parameter a `pattern` that excludes its static siblings in any case.
- Path parameter values are percent-decoded and keep `+` as `+`; in a query, `+` is a space.
- A parameter the gateway cannot read fails compilation (`E1004`): one without `name` or `in`, an `in` other than `path`, `query`, `header`, `cookie` and `querystring`, a `style` its location does not take, both `schema` and `content`, a `content` that names more or fewer than one media type, or a `querystring` parameter with `schema`. So do a `parameters` that is not a list, a `required` that is not a boolean, and a `requestBody` that is not an object, has no `content` map, or holds a media type entry that is not an object: read leniently, each would leave the operation without the check it declares.
- A request body is checked when its content type is JSON (`application/json`, or a `+json` type), `application/x-www-form-urlencoded` or `multipart/form-data`. A JSON body whose object names a member twice (`{"role":"admin","role":"user"}`, escaped spellings included) answers `400`: parsers disagree on which member counts. A form body is checked as the object its fields make, each field read as the type its property names; a field sent twice is an array, which only an `array` property accepts. A field whose name is a property's name followed by `[` (`role[]`, `role[0]` beside `role`) answers `400`, as in a query. A `multipart/form-data` body with a part header line ended by a bare LF, or a part with two `Content-Disposition` headers, answers `400`: other parsers end or name such a part otherwise. A schema for another content type (XML, plain text) is not applied, and compilation warns with `E1073`.
- A request's content type is matched to the operation's `content` keys by media type, whatever their parameters and case: `application/json; charset=utf-8` and `Application/JSON` both match `application/json`. The exact key wins, then a range (`text/*`), then `*/*`; a content type none of them covers answers `415` (`urn:barbacane:error:unsupported-media-type`).
- In an OpenAPI 3.0 spec, `nullable: true` admits `null` in a schema that names a `type`, as OpenAPI 3.0.3 defines it: a schema without `type` is unchanged, and an `enum` that does not list `null` still refuses it. OpenAPI 3.1 and later spell it `type: [string, "null"]`.
- A property marked `readOnly: true` is not required of a request, even when its schema lists it in `required`: OpenAPI applies that requirement to responses. This holds in a composition too: with `allOf: [{$ref: Pet}, {required: [id, name]}]`, a read-only `id` of `Pet` is not required, and with `allOf: [{$ref: Named}, {properties: {id: {readOnly: true}}}]`, an `id` that the shared `Named` requires is not required of that composition, while `Named` used on its own still requires it. A request that sends the property is checked against its schema.
- A request schema may nest 32 levels deep (`E1051`) and hold 1024 properties (`E1052`), counting the definitions it references. Every keyword that holds a subschema counts (`properties`, `items`, `prefixItems`, the combinators, `not`, `if`, `then`, `else`, `contains`, `propertyNames`, `additionalProperties`, `patternProperties`, `dependentSchemas` and the `unevaluated` keywords), and each `patternProperties` entry counts as a property.

### References

A `$ref` stands for the object it names wherever the spec allows one: schemas, parameters, request bodies, responses and path items, and AsyncAPI channels, messages and parameters. Only references within the document (`#/...`) are followed, and one that does not resolve is an error (`E1003`).

In OpenAPI 3.1 and later, keywords written beside a schema's `$ref` apply too, as JSON Schema 2020-12 defines. OpenAPI 3.0 and AsyncAPI ignore them.

### YAML aliases

A YAML anchor can be repeated with aliases. A spec whose aliases make it stand for a value more than 16 times its own size (plus 1 MiB) is refused as a parse error (`E1002`).

## Next Steps

- [Dispatchers](dispatchers.md) - All dispatcher types and options
- [Middlewares](middlewares/index.md) - Available middleware plugins
- [CLI Reference](../reference/cli.md) - Full command options
