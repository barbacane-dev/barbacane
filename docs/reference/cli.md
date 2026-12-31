# CLI reference

Barbacane provides two command-line tools:
- **barbacane** - Data plane (gateway) for compiling specs and serving traffic
- **barbacane-control** - Control plane for managing specs, plugins, and artifacts via REST API

## barbacane

```bash
barbacane <COMMAND> [OPTIONS]
```

### Commands

| Command | Description |
|---------|-------------|
| `init` | Initialize a new Barbacane project |
| `dev` | Start a local development server with auto-reload |
| `compile` | Compile OpenAPI spec(s) into a `.bca` artifact |
| `validate` | Validate spec(s) without compiling |
| `check` | Check that an artifact loads as `serve` would load it, without serving |
| `serve` | Run the gateway server |
| `key` | Generate artifact signing keys and print their public keys |
| `control` | Manage a control plane: projects, specs, plugins, artifacts, data planes |

---

## barbacane init

Initialize a new Barbacane project with manifest, spec, and directory structure.

```bash
barbacane init [NAME] [OPTIONS]
```

### Arguments

| Argument | Required | Default | Description |
|----------|----------|---------|-------------|
| `NAME` | No | `.` | Project name (creates a directory with this name, or initializes in current directory if `.`) |

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--template`, `-t` | No | `basic` | Template to use: `basic` (full example) or `minimal` (bare bones) |
| `--fetch-plugins` | No | `false` | Download official plugins (mock, http-upstream) from the GitHub release of this version |

### Plugin Download

The `--fetch-plugins` flag downloads official Barbacane plugins from the GitHub release of the CLI's own version (`barbacane --version`), so a release candidate gets its own plugins:

- **mock** — Returns static responses (useful for testing and mocking)
- **http-upstream** — Proxies requests to HTTP/HTTPS backends

Each plugin is kept only when its SHA-256 matches the one the release lists in `plugin-checksums.txt`; a download larger than 32 MiB, or slower than 60 seconds, is abandoned. Downloaded plugins are placed in the `plugins/` directory and automatically configured in `barbacane.yaml`.

```bash
# Create project with plugins downloaded
barbacane init my-api --fetch-plugins
```

If download fails (e.g., network issues), the project is still created with an empty plugins directory.

### Existing files

`init` creates only the files that do not exist yet, and keeps the rest: run in an existing project, it leaves its `barbacane.yaml`, `specs/api.yaml`, `.gitignore` and plugins as they are and lists what it kept. When it keeps a `barbacane.yaml` and downloads plugins, it prints the `plugins:` entries to add. It refuses a `plugins` or `specs` entry that is a symlink or not a directory, and never writes through a symlink.

### Templates

**basic** (default):
- Complete OpenAPI spec with `/health` and `/users` endpoints
- Example `x-barbacane-dispatch` configurations
- Ready to compile and run

**minimal**:
- Bare-bones OpenAPI spec with just the required structure
- Single `/health` endpoint placeholder
- Start from scratch

### Examples

```bash
# Create project in new directory with basic template
barbacane init my-api

# Create project with official plugins downloaded
barbacane init my-api --fetch-plugins

# Create project with minimal template
barbacane init my-api --template minimal

# Initialize in current directory
barbacane init .

# Short form
barbacane init my-api -t minimal
```

### Generated Files

```
my-api/
├── barbacane.yaml    # Project manifest (plugin declarations, specs folder)
├── specs/
│   └── api.yaml      # OpenAPI 3.1 specification
├── plugins/          # Directory for WASM plugins
└── .gitignore        # Ignores *.bca, target/, *.pk8 signing keys and IDE folders
```

### Exit Codes

| Code | Meaning |
|------|---------|
| 0 | Success |
| 1 | Directory exists and is not empty, or write error |

---

## barbacane dev

Start a local development server with automatic file watching and hot-reload. Compiles specs from `barbacane.yaml`, starts the gateway, watches for file changes, and reloads automatically on every save.

```bash
barbacane dev [OPTIONS]
```

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--listen` | No | `127.0.0.1:8080` | Listen address. Loopback by default, as the dev server shows error details, loads unsigned artifacts and calls plaintext upstreams; `0.0.0.0:8080` serves other hosts, such as from a container |
| `--manifest`, `-m` | No | `barbacane.yaml` | Path to `barbacane.yaml` manifest |
| `--spec`, `-s` | No | - | Override spec files (uses these instead of the manifest's `specs` folder) |
| `--log-level` | No | `info` | Log level (trace, debug, info, warn, error) |
| `--admin-bind` | No | `127.0.0.1:8081` | Admin API listen address. Set to `off` to disable |
| `--introspection-cors-origins` | No | _none_ | Origins whose pages may read `/__barbacane/*` from a browser (Swagger UI or Redoc hosted on another domain), comma-separated `scheme://host[:port]`, or `*` for any. Without it no other origin may, and a preflight answers `405`. Also set by `BARBACANE_INTROSPECTION_CORS_ORIGINS`, the flag taking precedence |
| `--admin-allowed-hosts` | No | _none_ | Names, besides IP addresses and `localhost`, the admin listener answers for, comma-separated: a scraper that reaches it by a DNS name. Any other host is answered `421`, so a web page whose name rebinds to the listener's address reads nothing. Also set by `BARBACANE_ADMIN_ALLOWED_HOSTS`, the flag taking precedence |
| `--allowed-hosts` | No | _none_ | Names, besides IP addresses and `localhost`, the dev server answers for, comma-separated. Any other host is answered `421`, so a web page whose name rebinds to the dev server's address reaches neither it nor the upstreams it calls. Also set by `BARBACANE_DEV_ALLOWED_HOSTS` |
| `--debounce-ms` | No | `300` | Debounce delay in milliseconds before recompiling after a file change |
| `--log-format` | No | `pretty` | Log format (`json` or `pretty`) |
| `--max-body-size` | No | `1048576` | Maximum request body size in bytes, and maximum WebSocket message size in either direction |
| `--max-headers` | No | `100` | Maximum number of request headers. See [Request Limits](#request-limits) |
| `--max-header-size` | No | `8192` | Maximum size of a single header (name and value) in bytes |
| `--max-uri-length` | No | `8192` | Maximum length in bytes of the request's path and query, on every protocol; a longer one answers 414 |

Dev mode is always enabled (verbose errors, plaintext HTTP upstreams allowed). Upstreams on private addresses still need `BARBACANE_ALLOW_INTERNAL_EGRESS=1`.

### Spec Discovery

The dev server discovers spec files from the `specs` field in `barbacane.yaml`:

```yaml
specs: ./specs/
plugins:
  mock:
    path: ./plugins/mock.wasm
```

All `*.yaml`, `*.yml`, and `*.json` files in the specified folder are compiled. New files added to the folder are picked up on the next reload. A file that is a link must resolve inside the folder; one that resolves outside it fails compilation, without being read. `barbacane compile` discovers specs the same way.

Use `--spec` to override the manifest's specs folder with explicit files.

### File Watching

The dev server watches for changes to:
- `barbacane.yaml` manifest
- The `specs` folder (recursively — new files are detected)
- All local plugin `.wasm` files referenced in the manifest

On file change, the server recompiles and hot-reloads the gateway. If compilation fails, the previous version continues serving while the error is printed to stderr.

### Examples

```bash
# Start with default settings (reads barbacane.yaml in current directory)
barbacane dev

# Custom manifest and port
barbacane dev --manifest path/to/barbacane.yaml --listen 127.0.0.1:3000

# Override spec files instead of using manifest's specs folder
barbacane dev --spec api.yaml --spec events.yaml

# Increase debounce for slow plugin builds
barbacane dev --debounce-ms 1000
```

### Example Output

```
barbacane dev: loaded barbacane.yaml (2 spec(s), 3 plugin(s))
barbacane dev: compiled 5 route(s) in 42ms
barbacane dev: listening on http://127.0.0.1:8080
barbacane dev: admin API on http://127.0.0.1:8081
barbacane dev: watching barbacane.yaml, specs/, plugins/mock.wasm

barbacane dev: [specs/api.yaml] recompiling... reloaded 5 route(s) in 38ms

barbacane dev: [specs/api.yaml] recompiling... compile error: E1020: operation has no x-barbacane-dispatch: GET /users in 'api.yaml'
barbacane dev: serving previous version
```

`dev` prints the compiler's warnings as `compile` does: at start, and after each reload line.

---

## barbacane compile

Compile one or more OpenAPI specs into a `.bca` artifact.

```bash
barbacane compile [--spec <FILES>...] --manifest <PATH> --output <PATH>
```

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--spec`, `-s` | No | - | One or more spec files (YAML or JSON). If omitted, discovers specs from the manifest's `specs` folder |
| `--output`, `-o` | Yes | - | Output artifact path |
| `--manifest`, `-m` | Yes | - | Path to `barbacane.yaml` manifest |
| `--allow-plaintext` | No | `false` | Allow `http://` and `ws://` upstream URLs during compilation |
| `--provenance-commit` | No | - | Git commit SHA to embed in artifact provenance metadata |
| `--provenance-source` | No | - | Build source identifier (e.g., `ci/github-actions`) to embed in artifact provenance |
| `--no-cache` | No | `false` | Bypass the plugin download cache entirely — remote plugins are re-downloaded and not cached |
| `--waf-ruleset-root` | No | `BARBACANE_WAF_RULESET_ROOT`, or else the manifest's folder | The folder an `x-barbacane-waf` rule set must be in, symbolic links followed; a rule set elsewhere fails compilation with `E1080` |

The artifact is signed with the key the `BARBACANE_SIGNING_KEY` environment variable names, from [`barbacane key generate`](#barbacane-key). Without it, the artifact is unsigned and `compile` says so; `serve` loads an unsigned artifact only with `--dev` or `--allow-unsigned` and no pinned key (see [artifact signing](configuration.md#artifact-signing-quickstart)).

`compile` prints the compiler's warnings to stderr: the coded ones (`warning[E1073]: ...`) and the others, such as the digests to pin for a remote plugin.

### Examples

```bash
# Compile using specs folder from manifest (zero spec args)
barbacane compile -m barbacane.yaml -o api.bca

# Compile single spec with manifest
barbacane compile --spec api.yaml --manifest barbacane.yaml --output api.bca

# Compile multiple specs
barbacane compile -s users.yaml -s orders.yaml -m barbacane.yaml -o combined.bca

# Signed with a key from `barbacane key generate`
BARBACANE_SIGNING_KEY=signing.pk8 barbacane compile -m barbacane.yaml -o api.bca

# Short form
barbacane compile -s api.yaml -m barbacane.yaml -o api.bca

# With provenance metadata (CI/CD)
barbacane compile -s api.yaml -m barbacane.yaml -o api.bca \
  --provenance-commit $(git rev-parse HEAD) \
  --provenance-source ci/github-actions
```

### Error Codes

Compilation runs every check, since it is the only command that resolves
plugins and builds an artifact.

| Code | Category | Description |
|------|----------|-------------|
| E1001 | Spec validity | Not a valid OpenAPI 3.x or AsyncAPI 3.x |
| E1002 | Spec validity | YAML/JSON parse error |
| E1003 | Spec validity | Unresolved `$ref` reference |
| E1004 | Spec validity | Schema validation error (missing info, etc.) |
| E1010 | Extension | Routing conflict: two operations the router files as one route, in one spec or several, or an operation under `/__barbacane/`, which the built-in endpoints answer. Paths compare by their non-empty segments, under their servers' base paths (`/users/` is `/users`), and an AsyncAPI `send` is a `POST`, a `receive` a `GET` |
| E1011 | Extension | `x-barbacane-middlewares` is not a list, or an entry is not an object of `name` (string, required), `config` and `enabled` (boolean) |
| E1012 | Extension | Middleware entry sets `enabled: false` and a `config` |
| E1013 | Extension | Operation middleware entry sets `enabled: false` but matches no global entry |
| E1014 | Extension | Global middleware entry sets `enabled: false` |
| E1015 | Extension | Unknown `x-barbacane-*` extension, at the document root, on a path item, an operation, a server, a webhook, or an AsyncAPI channel or message; a misspelled one would drop what it was meant to set |
| E1016 | Plugin | A plugin imports a deprecated host function; it still loads until the release named in the [plugin guide](../contributing/plugins.md#deprecated-host-functions) (warning) |
| E1017 | Extension | A known extension is set where it has no effect: `x-barbacane-dispatch` outside an operation, `x-barbacane-middlewares` and `x-barbacane-allow-encoded-slashes` outside the document root and the operations, `x-barbacane-waf` outside the document root. Servers, webhooks (which are not served), and AsyncAPI channels and messages take none |
| E1018 | Extension | An operation's `x-sunset` or `x-deprecation` is not an HTTP-date, an RFC 3339 date-time or a date, or its sunset is earlier than its deprecation |
| E1019 | Extension | `x-barbacane-dispatch` is not an object of `name` (string, required) and `config` |
| E1021 | Extension | `x-barbacane-allow-encoded-slashes` is not `true` or `false` |
| E1020 | Extension | Operation missing `x-barbacane-dispatch` |
| E1023 | Plugin | A plugin's configuration does not satisfy the JSON Schema the plugin publishes for it |
| E1031 | Extension | Plaintext `http://`, `ws://` or `nats://` URL a dispatcher or middleware calls, a `nats` URL with no scheme, which is reached as `nats://` (`url`, `endpoints[].url`, `endpoint`, `opa_url`, `issuer_url`, `introspection_endpoint`), or `kafka` brokers without `tls: true`, not allowed (use `--allow-plaintext` to override) |
| E1032 | Security | An operation runs an authentication middleware that reads none of the schemes its `security` requirement names |
| E1033 | Security | An operation requires a credential and runs no authentication middleware (warning) |
| E1034 | Security | A caching middleware runs before an authentication middleware, an authorization middleware (`acl`, `cel`, `opa-authz`), `ip-restriction` or `bot-detection` in an operation's chain, so a cached response would answer a request that was never checked |
| E1035 | Security | An operation's `security` list offers alternatives, and an authentication middleware of its chain reads no credential of one of them (by type, and by header or query parameter when its configuration names one), or the list offers an alternative carrying no request credential (`{}`, `mutualTLS` alone, an AsyncAPI broker mechanism), or two authentication middlewares of the chain read the place where an alternative's credential travels (two bearer-token verifiers on `Authorization`): the chain runs every middleware, so a request carrying only that alternative would be refused. An AsyncAPI operation's alternatives are the schemes of the servers its channel reaches, each paired with one of the operation's own `security` schemes when it declares any |
| E1036 | Security | A caching middleware runs on an operation whose `security` names a credential in a header or a cookie that no authentication middleware verifies, and the cache does not `vary` on that header, so one client's response would answer another's request |
| E1040 | Manifest | Plugin used in spec but not declared in `barbacane.yaml` |
| E1043 | Plugin | A plugin imports a function the gateway does not provide: anything outside the `barbacane` host functions and the supported WASI functions (see the [plugin guide](../contributing/plugins.md#wasi)) |
| E1044 | Plugin | Limits for a plugin, in its `plugin.toml`, in `barbacane.yaml` or on the control plane, name an unknown key, or a value below 1 or above the gateway's ceiling (see the [plugin guide](../contributing/plugins.md#resource-limits)) |
| E1045 | Plugin | A plugin is not built for this gateway's plugin ABI: it carries no ABI version, names another one, or lacks an export the gateway calls (see the [plugin guide](../contributing/plugins.md#abi-version)), or it has more than one linear memory or table, or a table that starts with more than 10,000 elements; rebuild it with `barbacane-plugin-sdk` 1.x |
| E1046 | Plugin | A plugin reference pins a version (`name@1.2.0`) other than the version of the plugin bundled under that name |
| E1047 | Plugin | A plugin is used in a role its type does not have: a middleware in `x-barbacane-dispatch`, or a dispatcher in `x-barbacane-middlewares` |
| E1048 | Plugin | A plugin's `plugin.toml` sets a `type` other than `middleware` or `dispatcher` |
| E1049 | Plugin | A plugin's `plugin.toml`, embedded in its WASM or beside it, cannot be read: not TOML, a table or key the format does not have (`body_access` under `[plugin]`), or a `host_functions` name that is not a capability |
| E1050 | Routing | Two paths match the same requests and differ only in their parameter names (`/users/{id}` and `/users/{userId}`) |
| E1051 | Schema | A request schema nests more than 32 levels deep, under any keyword that holds a subschema, within it or within a definition it references |
| E1052 | Schema | A request schema holds more than 1024 properties (`properties` and `patternProperties` entries), counting the definitions it references |
| E1054 | Routing | Invalid path template (unbalanced braces, empty param name, duplicate param, `{param+}` not last segment, multiple wildcards, more than one parameter in a segment), or a path parameter the template does not name |
| E1055 | Spec validity | Two operations share an `operationId`, in one spec or several |
| E1056 | Headers | A declared header name, or one `request-transformer` writes (`headers.add`, `headers.set`, the new name of `headers.rename`), is in the reserved `x-auth-*` namespace |
| E1057 | Security | An operation runs an authentication middleware without a `security` requirement |
| E1058 | Spec validity | Two specs share a file name; the artifact stores each spec by its name |
| E1059 | Schema | A request schema cannot be enforced: its `$schema` names neither a JSON Schema draft nor an OpenAPI dialect, it refers to a resource outside the spec, or it does not compile (an invalid `pattern`, for one) |
| E1070 | Security | A plugin configuration field that holds a secret is a plaintext literal; use an `env://` or `file://` reference (warning) |
| E1071 | Manifest | A plugin was bundled without its manifest or config schema, so its configured headers are not admitted (warning) |
| E1072 | Security | A security scheme and an authentication plugin's configuration name different places for the credential, a header or a query parameter (warning) |
| E1073 | Schema | A request body schema the gateway does not apply: one for a content type other than JSON and form bodies, or an AsyncAPI message payload in a format other than JSON Schema (warning) |
| E1074 | Security | An operation's `security` requirement names scopes for a scheme an authentication middleware in its chain reads, and no middleware lists them in `required_scopes`, so a token without them is admitted (warning) |
| E1075 | Manifest | A plugin publishes a config schema the validator cannot build, so its configuration is not checked (warning) |
| E1076 | Security | A plugin config field whose value reaches the client (one its schema marks `x-barbacane-client-visible`: a response body or header, a redirect target, a deny message) holds an `env://` or `file://` reference |
| E1077 | Security | A `rate-limit` partitioned by `context:auth.*` runs before every authentication middleware of its chain, so the key is unset and every request counts in one bucket (warning) |
| E1080 | WAF | `x-barbacane-waf` cannot be enforced: no `ruleset`, a rule set that is missing, unreadable or outside the rule set folder (`--waf-ruleset-root`), a rule it cannot run, or a key or value it does not read |
| W1080 | WAF | A rule of the WAF rule set is skipped, as `unsupported_rules` allows (warning) |

### Exit Codes

| Code | Meaning |
|------|---------|
| 0 | Success |
| 1 | Compilation failed: a spec or manifest error, a routing conflict, or a plugin that cannot be resolved or used |

---

## barbacane validate

Validate specs without full compilation. Checks for spec validity and extension errors.

```bash
barbacane validate --spec <FILES>... [OPTIONS]
```

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--spec`, `-s` | Yes | - | One or more spec files to validate |
| `--format` | No | `text` | Output format: `text` or `json`; another value is a usage error |

### Error Codes

`validate` reads the specs and nothing else: it resolves no plugins and builds
no artifact, so it reports only the codes that need neither.

| Code | Category | Description |
|------|----------|-------------|
| E1000 | I/O | The spec file could not be read |
| E1001 | Spec validity | Not a valid OpenAPI 3.x or AsyncAPI 3.x |
| E1002 | Spec validity | YAML/JSON parse error |
| E1003 | Spec validity | Unresolved `$ref` reference |
| E1004 | Spec validity | Schema validation error (missing info, etc.) |
| E1011 | Extension | `x-barbacane-middlewares` is not a list, or an entry is not an object of `name` (string, required), `config` and `enabled` (boolean) |
| E1012 | Extension | Middleware entry sets `enabled: false` and a `config` |
| E1013 | Extension | Operation middleware entry sets `enabled: false` but matches no global entry |
| E1014 | Extension | Global middleware entry sets `enabled: false` |
| E1017 | Extension | A known extension is set where it has no effect: `x-barbacane-dispatch` outside an operation, `x-barbacane-middlewares` and `x-barbacane-allow-encoded-slashes` outside the document root and the operations, `x-barbacane-waf` outside the document root. Servers, webhooks (which are not served), and AsyncAPI channels and messages take none |
| E1018 | Extension | An operation's `x-sunset` or `x-deprecation` is not an HTTP-date, an RFC 3339 date-time or a date, or its sunset is earlier than its deprecation |
| E1019 | Extension | `x-barbacane-dispatch` is not an object of `name` (string, required) and `config` |
| E1021 | Extension | `x-barbacane-allow-encoded-slashes` is not `true` or `false` |
| E1010 | Extension | Routing conflict: two operations the router files as one route, or an operation under `/__barbacane/` |
| E1020 | Extension | Operation missing `x-barbacane-dispatch` (a warning here; `compile` refuses it) |

Every other code is reported by `barbacane compile`, whose table lists them all.

### Examples

```bash
# Validate single spec
barbacane validate --spec api.yaml

# Validate multiple specs (checks for routing conflicts)
barbacane validate -s users.yaml -s orders.yaml

# JSON output (for CI/tooling)
barbacane validate --spec api.yaml --format json
```

### Output Examples

**Text format (default):**
```
✓ api.yaml is valid

validated 1 spec(s): 1 valid, 0 invalid
```

**Text format with errors:**
```
✗ api.yaml has 1 error(s)
  E1004 [api.yaml]: E1004: schema validation error: missing 'info' object

validated 1 spec(s): 0 valid, 1 invalid
```

**JSON format:**
```json
{
  "results": [
    {
      "file": "api.yaml",
      "valid": true,
      "errors": [],
      "warnings": []
    }
  ],
  "summary": {
    "total": 1,
    "valid": 1,
    "invalid": 0
  }
}
```

### Exit Codes

| Code | Meaning |
|------|---------|
| 0 | All specs valid |
| 1 | One or more specs have errors |
| 2 | Invalid command-line arguments |

---

## barbacane check

Check that an artifact loads as `serve` would load it, without binding a port or connecting to anything. It runs every check `serve` runs at load: the artifact format version, the signature against `BARBACANE_TRUSTED_PUBKEY`, the content hashes, each plugin's ABI version, exports, imports and declared capabilities, plugin resource limits, the WAF rule set, the request schemas and the secret references. Then it runs each plugin's `init` with every configuration the routes give it, which `serve` does on the first request that reaches the plugin: a configuration the plugin cannot read fails here instead of answering that request `500`.

```bash
barbacane check --artifact <PATH> [--allow-unsigned]
```

Run it where `serve` will run, with the same environment: it reads `BARBACANE_TRUSTED_PUBKEY`, resolves `env://` and `file://` secrets (`BARBACANE_SECRETS_DIR`), and follows the same rules for unsigned artifacts.

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--artifact` | Yes | - | Path to the `.bca` artifact file |
| `--allow-unsigned` | No | `false` | Accept an artifact no trusted key has signed, when `BARBACANE_TRUSTED_PUBKEY` is unset |

### Output

On success, one line on stdout:

```
✓ api.bca: artifact format 10, compiled by barbacane 1.0.0, signature verified; 12 route(s), 5 plugin(s), 9 plugin configuration(s)
```

Warnings `serve` would log at load (an unsigned artifact, a deprecated host function, WAF rules this build does not enforce) are printed on stderr. Each failure is printed on stderr as `error: ...`; a plugin that does not initialise names the operation that configures it.

### Exit Codes

| Code | Meaning |
|------|---------|
| 0 | The artifact loads and every plugin configuration initialises |
| 1 | The artifact is refused, or a plugin configuration does not initialise |
| 2 | Invalid command-line arguments |
| 13 | A secret reference does not resolve |

The codes are those `serve` exits with for the same failures.

---

## barbacane key

Manage the keys that sign artifacts: Ed25519 or ML-DSA-87.

```bash
barbacane key generate --out <FILE> [--algorithm ed25519|ml-dsa-87]
barbacane key public --key <FILE>
```

| Command | Description |
|---------|-------------|
| `generate --out <FILE>` | Write a new PKCS#8 signing key to `<FILE>`, readable by its owner only, and print its public key. An existing file is not overwritten. `--algorithm` is `ed25519` (default) or `ml-dsa-87`, a post-quantum signature (FIPS 204) |
| `public --key <FILE>` | Print the public key of a signing key (PKCS#8, DER or PEM), as `BARBACANE_TRUSTED_PUBKEY` takes it |

```bash
barbacane key generate --out signing.pk8
BARBACANE_SIGNING_KEY=signing.pk8 barbacane compile -m barbacane.yaml -o api.bca
BARBACANE_TRUSTED_PUBKEY=$(barbacane key public --key signing.pk8) \
  barbacane serve --artifact api.bca
```

## barbacane control

A client for the [control plane](../guide/control-plane.md)'s REST API. Its commands are generated from the control plane's OpenAPI spec, one per operation: `barbacane control <resource> <command>`, with path and query parameters as flags.

```bash
barbacane control <resource> <command> [FLAGS]
barbacane control push --project <ID> <SPEC>...
barbacane control deploy --project <ID> [--artifact <ID>] [--wait]
```

### Connection and output

| Option | Environment | Default | Description |
|--------|-------------|---------|-------------|
| `--url` | `BARBACANE_CONTROL_URL` | `http://localhost:9090` | Base URL of the control-plane API |
| `--token` | `BARBACANE_CONTROL_ADMIN_TOKEN` | - | Admin token, sent as a bearer token |
| `--ca` | `BARBACANE_CONTROL_CA` | - (public CAs) | PEM file of the CAs the control plane's certificate is checked against; when set, only these are trusted |
| `--output`, `-o` | - | `table` | `table` or `json` |

A connection that does not open within 10 seconds, or a response that sends nothing for 30 seconds, fails the command. A token sent over plain `http://` to a host other than this machine prints a warning.

A request body is JSON, read with `--file` from a file or, with `--file -`, from standard input. An upload takes one flag per form field; a file field takes a path. A download (`artifacts download`, `plugins download`, `specs download-content`) writes to standard output, or to `--out FILE`.

An error response is printed with its status and the problem's detail, as in `error: 404 Not Found: Project … not found`, and the command exits with status 1. So does a control plane that cannot be reached.

### Workflows

| Command | Description |
|---------|-------------|
| `push --project <ID> <SPEC>...` | Upload the specs to the project, compile them into one artifact (the first spec, with the others bundled), and wait for the compilation; exits 1 when it fails. `--no-compile` uploads only; `--timeout` (default 120 seconds) bounds the wait |
| `deploy --project <ID>` | Deploy an artifact (`--artifact`, or the project's latest) to the project's data planes. With `--wait`, wait until every connected data plane runs it, up to `--timeout`; a data plane that reports refusing it fails the command at once, with its name and why |

```bash
export BARBACANE_CONTROL_URL=https://control.example.com
export BARBACANE_CONTROL_ADMIN_TOKEN=...

barbacane control projects create --file - <<< '{"name": "orders"}'
barbacane control project-plugins add --project-id <ID> --file - \
  <<< '{"plugin_name": "http-upstream", "plugin_version": "0.1.0"}'
barbacane control push --project <ID> orders.yaml
barbacane control deploy --project <ID> --wait
barbacane control data-planes list --project-id <ID> -o json
```

### Commands

<!-- barbacane-control-commands:start -->

#### api-keys

API key management for data plane authentication.

| Command | Request | Flags |
|---------|---------|-------|
| `api-keys list` | `GET /projects/{projectId}/api-keys` | `--project-id`, `--limit` (optional), `--offset` (optional) |
| `api-keys create` | `POST /projects/{projectId}/api-keys` | `--project-id`, `--file` |
| `api-keys revoke` | `DELETE /projects/{projectId}/api-keys/{keyId}` | `--project-id`, `--key-id` |

#### artifacts

Compiled artifact management.

| Command | Request | Flags |
|---------|---------|-------|
| `artifacts list` | `GET /artifacts` | `--limit` (optional), `--offset` (optional) |
| `artifacts get` | `GET /artifacts/{id}` | `--id` |
| `artifacts delete` | `DELETE /artifacts/{id}` | `--id` |
| `artifacts download` | `GET /artifacts/{id}/download` | `--id`, `--out` (optional) |
| `artifacts list-project` | `GET /projects/{projectId}/artifacts` | `--project-id`, `--limit` (optional), `--offset` (optional) |

#### compilations

Async compilation job management.

| Command | Request | Flags |
|---------|---------|-------|
| `compilations get` | `GET /compilations/{id}` | `--id` |
| `compilations delete` | `DELETE /compilations/{id}` | `--id` |
| `compilations list` | `GET /projects/{projectId}/compilations` | `--project-id`, `--limit` (optional), `--offset` (optional) |
| `compilations list-spec` | `GET /specs/{id}/compilations` | `--id`, `--limit` (optional), `--offset` (optional) |
| `compilations start` | `POST /specs/{id}/compile` | `--id`, `--file` (optional) |

#### data-planes

Connected data plane management.

| Command | Request | Flags |
|---------|---------|-------|
| `data-planes list` | `GET /projects/{projectId}/data-planes` | `--project-id`, `--limit` (optional), `--offset` (optional) |
| `data-planes get` | `GET /projects/{projectId}/data-planes/{dataPlaneId}` | `--project-id`, `--data-plane-id` |
| `data-planes disconnect` | `DELETE /projects/{projectId}/data-planes/{dataPlaneId}` | `--project-id`, `--data-plane-id` |
| `data-planes deploy` | `POST /projects/{projectId}/deploy` | `--project-id`, `--file` (optional) |
| `data-planes deployment` | `GET /projects/{projectId}/deployment` | `--project-id` |

#### health

Health check endpoints.

| Command | Request | Flags |
|---------|---------|-------|
| `health check` | `GET /health` | - |

#### operations

The operations of a project's specs, and their plugin bindings.

| Command | Request | Flags |
|---------|---------|-------|
| `operations list` | `GET /projects/{projectId}/operations` | `--project-id` |
| `operations patch-spec` | `PATCH /specs/{id}/operations` | `--id`, `--file` |

#### plugins

Plugin registry management.

| Command | Request | Flags |
|---------|---------|-------|
| `plugins list` | `GET /plugins` | `--type` (optional), `--name` (optional), `--limit` (optional), `--offset` (optional) |
| `plugins register` | `POST /plugins` | `--capabilities` (optional), `--config-schema` (optional), `--description` (optional), `--file`, `--name`, `--type`, `--version` |
| `plugins list-versions` | `GET /plugins/{name}` | `--name` |
| `plugins get` | `GET /plugins/{name}/{version}` | `--name`, `--version` |
| `plugins delete` | `DELETE /plugins/{name}/{version}` | `--name`, `--version` |
| `plugins download` | `GET /plugins/{name}/{version}/download` | `--name`, `--version`, `--out` (optional) |

#### project-plugins

The plugins a project uses, and their configuration.

| Command | Request | Flags |
|---------|---------|-------|
| `project-plugins list` | `GET /projects/{projectId}/plugins` | `--project-id` |
| `project-plugins add` | `POST /projects/{projectId}/plugins` | `--project-id`, `--file` |
| `project-plugins update` | `PUT /projects/{projectId}/plugins/{name}` | `--project-id`, `--name`, `--file` |
| `project-plugins remove` | `DELETE /projects/{projectId}/plugins/{name}` | `--project-id`, `--name` |

#### projects

Project management.

| Command | Request | Flags |
|---------|---------|-------|
| `projects init` | `POST /init` | `--file` |
| `projects list` | `GET /projects` | `--limit` (optional), `--offset` (optional) |
| `projects create` | `POST /projects` | `--file` |
| `projects get` | `GET /projects/{projectId}` | `--project-id` |
| `projects update` | `PUT /projects/{projectId}` | `--project-id`, `--file` |
| `projects delete` | `DELETE /projects/{projectId}` | `--project-id` |

#### specs

API specification management.

| Command | Request | Flags |
|---------|---------|-------|
| `specs list-project` | `GET /projects/{projectId}/specs` | `--project-id`, `--limit` (optional), `--offset` (optional) |
| `specs upload-project` | `POST /projects/{projectId}/specs` | `--project-id`, `--file` |
| `specs list` | `GET /specs` | `--type` (optional), `--name` (optional), `--limit` (optional), `--offset` (optional) |
| `specs upload` | `POST /specs` | `--file` |
| `specs get` | `GET /specs/{id}` | `--id` |
| `specs delete` | `DELETE /specs/{id}` | `--id` |
| `specs get-compliance` | `GET /specs/{id}/compliance` | `--id` |
| `specs download-content` | `GET /specs/{id}/content` | `--id`, `--revision` (optional), `--out` (optional) |
| `specs get-history` | `GET /specs/{id}/history` | `--id`, `--limit` (optional), `--offset` (optional) |

<!-- barbacane-control-commands:end -->

---

## barbacane serve

Run the gateway server, loading routes from a compiled artifact.

```bash
barbacane serve --artifact <PATH> [OPTIONS]
```

The artifact must be signed by the key `BARBACANE_TRUSTED_PUBKEY` pins, and
`serve` refuses to start without one unless `--dev` or `--allow-unsigned` is
passed. See [artifact signing](configuration.md#artifact-signing-quickstart).
The examples below assume the key is set.

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--artifact` | Without `--control-plane` | - | Path to the `.bca` artifact file. In connected mode, optional: the artifact served until the control plane sends the project's deployment; without it, the data plane fetches the deployment before it starts |
| `--listen` | No | `0.0.0.0:8080` | Listen address (ip:port) |
| `--dev` | No | `false` | Enable development mode |
| `--log-level` | No | `info` | Log level (trace, debug, info, warn, error) |
| `--log-format` | No | `json` | Log format (`json` or `pretty`) |
| `--otlp-endpoint` | No | - | OTLP collector to export spans to (e.g., `http://localhost:4317` for gRPC, `http://localhost:4318` for HTTP). Also read from `OTEL_EXPORTER_OTLP_ENDPOINT`. Without one, spans are not exported and requests still carry trace context. See [Distributed tracing](../guide/observability.md#distributed-tracing) |
| `--otlp-protocol` | No | `grpc` | OTLP transport: `grpc` or `http/protobuf` (`http`). Also read from `OTEL_EXPORTER_OTLP_PROTOCOL` |
| `--trace-sampling` | No | `1.0` | Share of the traces a request starts that are recorded, from 0.0 to 1.0; a request that continues a trace keeps its `traceparent`'s sampled flag |
| `--trust-client-trace-context` | No | `false` | Continue the trace any client's `traceparent` names, with its trace id and sampled flag. Without it, only a request from a `--trusted-proxies` peer continues one; any other starts its own trace, linked to the client's, and the client's `traceparent` and `tracestate` reach no plugin or upstream |
| `--max-body-size` | No | `1048576` | Maximum request body size in bytes (1MB), and maximum WebSocket message size in either direction |
| `--max-headers` | No | `100` | Maximum number of request headers. See [Request Limits](#request-limits) |
| `--max-header-size` | No | `8192` | Maximum size of a single header (name and value) in bytes (8KB) |
| `--max-uri-length` | No | `8192` | Maximum length in bytes of the request's path and query, on every protocol (8KB); a longer one answers 414 |
| `--allow-plaintext-upstream` | No | `false` | Allow `http://` and `ws://` upstream URLs (dev only) |
| `--allow-unsigned` | No | `false` | Load artifacts no trusted key has signed, when `BARBACANE_TRUSTED_PUBKEY` is unset (development and testing only; every load logs a warning) |
| `--tls-cert` | No | - | Path to TLS certificate file (PEM format) |
| `--tls-key` | No | - | Path to TLS private key file (PEM format) |
| `--tls-min-version` | No | `1.3` | Minimum TLS version (`1.2` or `1.3`). Post-quantum key exchange needs TLS 1.3. Requires `--tls-cert` or `--acme-domain` |
| `--tls-policy` | No | `prefer-post-quantum` | Key exchange and cipher suites the listener accepts: `prefer-post-quantum`, `post-quantum` or `cnsa2`. Requires `--tls-cert` or `--acme-domain`, which takes `prefer-post-quantum` only. See [TLS policy](#tls-policy) |
| `--tls-client-ca` | No | - | CA certificates (PEM) that client certificates must chain to; every client then presents one (mutual TLS). Requires `--tls-cert` or `--acme-domain`. See [Client certificates](#client-certificates) |
| `--tls-reload-interval` | No | `60` | Seconds between checks of the certificate, key and client CA files; changed files are loaded without a restart. `0` turns the check off; `SIGHUP` reloads at any time. Requires `--tls-cert`. See [Reloading certificates](#reloading-certificates) |
| `--acme-domain` | No | - | Names the listener's certificate covers, comma-separated, obtained and renewed from an ACME CA. Refused with `--tls-cert` and `--tls-key`; requires `--acme-accept-terms`. See [ACME certificates](#acme-certificates) |
| `--acme-accept-terms` | No | - | Agree to the ACME CA's terms of service. Requires `--acme-domain` |
| `--acme-directory` | No | Let's Encrypt | The ACME CA's directory URL. Requires `--acme-domain` |
| `--acme-directory-ca` | No | - | CA certificates (PEM) the directory's HTTPS certificate may chain to, beside the built-in roots, for a private CA. Requires `--acme-domain` |
| `--acme-contact` | No | - | A contact for the ACME account, an email address or a `mailto:` URL. Requires `--acme-domain` |
| `--acme-dir` | No | `/var/lib/barbacane/acme` | Where the ACME account and certificate are kept (env: `BARBACANE_ACME_DIR`) |
| `--keepalive-timeout` | No | `60` | How long a connection may go without a request, in seconds: a connection that sends nothing, an HTTP/1.1 connection between requests and an HTTP/2 connection with no request in flight are closed after it (an HTTP/2 one with `GOAWAY`, after the responses it is sending). Also the deadline for a request's headers (HTTP/1.1), after which the connection is closed, and for its body (both protocols), answered 408 when missed. On HTTP/2 the gateway pings the client every 20 seconds and closes the connection when a ping goes unanswered for this long |
| `--shutdown-timeout` | No | `30` | Graceful shutdown timeout in seconds |
| `--max-connections` | No | `10000` | Maximum number of concurrently served connections, from 1; a connection past it is closed at once. Also set by `BARBACANE_MAX_CONNECTIONS`, the flag taking precedence. See [Connection cap](#connection-cap) |
| `--max-requests-in-flight` | No | `1024` | Maximum number of requests handled at once, across every connection and HTTP/2 stream, from 1; a request past it is answered `503` at once. Also set by `BARBACANE_MAX_REQUESTS_IN_FLIGHT`, the flag taking precedence. See [Requests in flight](#requests-in-flight) |
| `--plugin-instance-pool` | No | `1000` | Plugin instances alive at once that the gateway keeps memory set up for; `0` turns the pool off. Also set by `BARBACANE_PLUGIN_INSTANCE_POOL`, the flag taking precedence. See [Plugin instance pool](#plugin-instance-pool) |
| `--admin-bind` | No | `127.0.0.1:8081` | Admin API listen address for health, metrics, and provenance endpoints. Set to `off` to disable |
| `--admin-allowed-hosts` | No | _none_ | Names, besides IP addresses and `localhost`, the admin listener answers for, comma-separated: a scraper that reaches it by a DNS name. Any other host is answered `421`, so a web page whose name rebinds to the listener's address reads nothing. Also set by `BARBACANE_ADMIN_ALLOWED_HOSTS`, the flag taking precedence |
| `--no-introspection` | No | `false` | Do not serve the embedded specs at `/__barbacane/specs*`; the paths answer 404 |
| `--introspection-cors-origins` | No | _none_ | Origins whose pages may read `/__barbacane/*` from a browser (Swagger UI or Redoc hosted on another domain), comma-separated `scheme://host[:port]`, or `*` for any. Without it no other origin may, and a preflight answers `405`. Also set by `BARBACANE_INTROSPECTION_CORS_ORIGINS`, the flag taking precedence |
| `--trusted-proxies` | No | - | Proxies whose connections report the client address: comma-separated addresses or CIDR ranges (`10.0.0.0/8,192.0.2.7`). Also set by `BARBACANE_TRUSTED_PROXIES`. See [Client address](#client-address) |
| `--client-ip-header` | No | `x-forwarded-for` | The header trusted proxies report the client in: `x-forwarded-for` or `forwarded` (RFC 7239). Also set by `BARBACANE_CLIENT_IP_HEADER` |

**Connected mode** (optional — connect to a control plane for centralized management):

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--control-plane` | No | - | Control plane WebSocket URL (e.g., `wss://control:9090/ws/data-plane`). A `ws://` link to a host other than loopback is refused unless `--allow-plaintext-control-plane` is set |
| `--artifact-dir` | No | - | Directory the artifacts the control plane deploys are kept in (connected mode). Defaults to the directory of `--artifact`; also read from `BARBACANE_ARTIFACT_DIR` (`/var/lib/barbacane` in the image) |
| `--project-id` | No | - | Project UUID for control plane registration. Required if `--control-plane` is set |
| `--api-key` | No | - | The data plane API key the control plane issued for the project. Also read from `BARBACANE_CONTROL_API_KEY` |
| `--data-plane-name` | No | - | Name of this instance in the control plane, at most 128 characters; a longer one is a usage error |
| `--allow-plaintext-control-plane` | No | `false` | Allow a `ws://` control plane link to a host other than loopback; the link carries the API key |
| `--control-plane-ca` | No | - | PEM file of the CAs the control plane's certificate is checked against, for the WebSocket and the artifact downloads, in place of the public CAs. Also read from `BARBACANE_CONTROL_PLANE_CA` |

### Examples

```bash
# Run with defaults (HTTP)
barbacane serve --artifact api.bca

# Custom port
barbacane serve --artifact api.bca --listen 127.0.0.1:3000

# Development mode (verbose errors)
barbacane serve --artifact api.bca --dev

# Production with TLS (HTTPS)
barbacane serve --artifact api.bca \
  --tls-cert /etc/barbacane/certs/server.crt \
  --tls-key /etc/barbacane/certs/server.key

# Production with custom limits
barbacane serve --artifact api.bca \
  --max-body-size 5242880 \
  --max-headers 50

# With observability (OTLP export)
barbacane serve --artifact api.bca \
  --log-format json \
  --otlp-endpoint http://otel-collector:4317

# With reduced trace sampling (10%)
barbacane serve --artifact api.bca \
  --otlp-endpoint http://otel-collector:4317 \
  --trace-sampling 0.1

# Development mode with pretty logging
barbacane serve --artifact api.bca --dev --log-format pretty

# All options
barbacane serve --artifact api.bca \
  --listen 0.0.0.0:8080 \
  --tls-cert /etc/barbacane/certs/server.crt \
  --tls-key /etc/barbacane/certs/server.key \
  --log-level info \
  --log-format json \
  --otlp-endpoint http://otel-collector:4317 \
  --max-body-size 1048576 \
  --max-headers 100 \
  --max-header-size 8192 \
  --max-uri-length 8192
```

### TLS Termination

The gateway supports HTTPS with TLS termination. To enable TLS, provide both `--tls-cert` and `--tls-key`:

```bash
barbacane serve --artifact api.bca \
  --tls-cert /path/to/server.crt \
  --tls-key /path/to/server.key
```

To also serve clients that only speak TLS 1.2:

```bash
barbacane serve --artifact api.bca \
  --tls-cert /path/to/server.crt \
  --tls-key /path/to/server.key \
  --tls-min-version 1.2
```

**TLS Configuration:**
- Minimum TLS version: 1.3 (default) or 1.2 (via `--tls-min-version`)
- Hybrid post-quantum key exchange (X25519MLKEM768) preferred; see [TLS policy](#tls-policy)
- Modern cipher suites (via aws-lc-rs)
- ALPN support for HTTP/2 and HTTP/1.1: a connection speaks the protocol it negotiated, HTTP/2 after `h2` and HTTP/1.1 after `http/1.1` or none, and one whose first bytes are the other protocol is closed

**Certificate Requirements:**
- Certificate and key must be in PEM format
- Certificate file can contain the full chain (cert + intermediates)
- Both `--tls-cert` and `--tls-key` must be provided together

Without `--tls-cert`, a gateway listening on an address other than loopback (the default `0.0.0.0:8080` included) logs a warning at start: `listening in plaintext on <address>`. Behind a load balancer or proxy that terminates TLS, the warning is expected.

#### TLS policy

`--tls-policy` sets the key exchange groups and cipher suites the listener accepts:

| Policy | Key exchange | Cipher suites | TLS versions |
|--------|--------------|---------------|--------------|
| `prefer-post-quantum` (default) | X25519MLKEM768 first, then X25519, P-256 and P-384 for clients without it | AES-256-GCM, AES-128-GCM, ChaCha20-Poly1305 | Per `--tls-min-version` |
| `post-quantum` | X25519MLKEM768, SecP256r1MLKEM768, ML-KEM-1024, ML-KEM-768 | AES-256-GCM, AES-128-GCM, ChaCha20-Poly1305 | 1.3 |
| `cnsa2` | ML-KEM-1024 | AES-256-GCM | 1.3 |

The ML-KEM groups (FIPS 203) protect the session keys against an adversary who records traffic today and breaks classical key exchange later. The hybrid groups combine ML-KEM with an elliptic curve, so a session is as strong as the stronger of the two. Current browsers, Go, OpenSSL 3.5 and rustls offer X25519MLKEM768 by default.

`post-quantum` and `cnsa2` refuse a client that offers no group they accept, during the handshake. They need TLS 1.3: the gateway does not start with `--tls-min-version 1.2`. Browsers offer X25519MLKEM768, so `post-quantum` serves them; they do not offer ML-KEM-1024 by default, so `cnsa2` suits clients you control, such as OpenSSL 3.5 and later (`-groups MLKEM1024`).

`cnsa2` sets the key exchange and the cipher suite to what CNSA 2.0 requires; a CNSA 2.0 deployment also needs a certificate that CNSA 2.0 accepts. The listener serves ML-DSA-87 certificates (an `ML-DSA-87` key from `openssl genpkey`, OpenSSL 3.5 and later), and ECDSA P-384 ones during the transition:

```bash
openssl genpkey -algorithm ML-DSA-87 -out server.key
openssl req -x509 -key server.key -out server.crt -days 365 \
  -subj /CN=api.example.com -addext subjectAltName=DNS:api.example.com
barbacane serve --artifact api.bca \
  --tls-cert server.crt --tls-key server.key --tls-policy cnsa2
```

To see what clients negotiate before tightening the policy, watch `barbacane_tls_handshakes_total`: its `key_exchange` label names the group of each completed handshake, and `barbacane_tls_handshake_failures_total{reason="incompatible"}` counts the clients a policy refuses. See [Observability](../guide/observability.md).

```bash
barbacane serve --artifact api.bca \
  --tls-cert server.crt --tls-key server.key \
  --tls-policy post-quantum
```

#### Client certificates

With `--tls-client-ca`, the gateway asks every client for a certificate and completes the handshake only with one that chains to a certificate in that file; a client without one, or with one from another CA, is refused during the handshake. The file holds one or more PEM certificates. Client certificates need the `clientAuth` extended key usage when they carry an extended key usage at all.

```bash
barbacane serve --artifact api.bca \
  --tls-cert server.crt --tls-key server.key \
  --tls-client-ca clients-ca.crt
```

#### Reloading certificates

The certificate, the key and the client CA are loaded again while the gateway serves: when their content changes (checked every `--tls-reload-interval` seconds, 60 by default), and on `SIGHUP`. New handshakes use the new files; established connections keep the configuration they started with. When the files do not load (a key that does not match the certificate, a file being written), the gateway logs `TLS configuration not reloaded` and keeps serving the previous configuration; it tries again when the files change or on the next `SIGHUP`. A successful reload logs `TLS configuration reloaded`.

To replace a certificate and key, write both and then send `SIGHUP`, or let the next check pick them up. Mounted Kubernetes secrets and cert-manager renewals are picked up by the check.

#### ACME certificates

With `--acme-domain`, the gateway obtains the listener's certificate from an ACME CA (RFC 8555), Let's Encrypt by default, keeps it, and renews it:

```bash
barbacane serve --artifact api.bca \
  --listen 0.0.0.0:443 \
  --acme-domain api.example.com,www.example.com \
  --acme-accept-terms \
  --acme-contact ops@example.com \
  --acme-dir /var/lib/barbacane/acme
```

- **Validation:** TLS-ALPN-01 (RFC 8737) on the listener itself. The CA connects to port 443 of each name and the gateway answers with a challenge certificate; that connection never reaches a route. The listener must be reachable on port 443, directly or through a port mapping. A wildcard name, which needs DNS-01, and an IP address are refused.
- **Keys:** ECDSA P-256, for the account and the certificate.
- **Storage:** the account and the certificate are kept under `--acme-dir`, one directory per CA, readable by the gateway's user only, so a restart serves the stored certificate instead of ordering again (CAs rate-limit orders). The gateway does not start when it cannot write there.
- **First start:** until the first certificate is issued, the admin API's `/health` answers `503` with `{"status":"awaiting_certificate"}`, and every handshake but the CA's fails. Point a liveness probe elsewhere than `/health`, or give it enough time for the first order.
- **Renewal:** in the window the CA suggests through ACME Renewal Information (RFC 9773), otherwise two thirds into the certificate's lifetime. New handshakes use the new certificate; established connections keep theirs. A failed order is logged, counted in `barbacane_acme_orders_total{result="failed"}`, and retried after 10 minutes, doubling up to 6 hours, while the current certificate is served. `barbacane_tls_certificate_expiry_timestamp_seconds` tells when it expires.
- **TLS settings:** `--tls-min-version` and `--tls-client-ca` apply as with files; the CA's validation handshake needs no client certificate. `--tls-policy post-quantum` and `cnsa2` are refused, since a CA's validation may offer none of their key exchanges.
- **Several data planes:** each would order its own certificate and answer only its own validations. Replicas keep certificate files, from cert-manager or a shared ACME client.

For trials, use Let's Encrypt's staging directory, whose rate limits are higher and whose certificates browsers do not trust: `--acme-directory https://acme-staging-v02.api.letsencrypt.org/directory`.

### Connection cap

The gateway serves at most `--max-connections` connections at once (default 10000); a connection past the cap is closed as soon as it is accepted, and `connection limit reached; dropping connection` is logged. A connection holds its place until it closes: one with no request for `--keepalive-timeout` is closed, so idle connections give their places back. The admin listener serves at most 64 connections and closes one with no request after 60 seconds. At start, the gateway logs the cap and the process's open-file limit:

```
serving at most 10000 concurrent connections; open-file limit 1048576
```

A WebSocket connection keeps its place while its relay is open. Each connection holds at least one file descriptor; a relayed WebSocket holds two, its own and the upstream's. When the open-file limit is not above the cap, connections fail at accept before the cap sheds them, and the gateway logs a warning. Raise the limit (`ulimit -n`, `LimitNOFILE=` in a systemd unit, `--ulimit nofile=` for a container) or lower `--max-connections`. A systemd service gets a soft limit of 1024 unless its unit sets one.

### Requests in flight

The gateway handles at most `--max-requests-in-flight` requests at once (default 1024), counted across every connection and every HTTP/2 stream, so one client multiplexing streams on few connections cannot exceed it. A request is counted from when its body has been read until its response is sent, a streamed response until the stream ends; a request whose body is still arriving takes no place, and `--keepalive-timeout` bounds how long its body may take. A request past the cap is answered at once with `503`, `Retry-After: 1` and the problem type `urn:barbacane:error:overloaded`, and `barbacane_requests_shed_total` counts it. The gateway keeps a thread for the dispatch of each request it admits, so a request does not wait behind slower upstreams while the cap is not reached.

Each request holds its body, up to `--max-body-size`, and one plugin instance per middleware and dispatcher of its route, whose memory may grow to that plugin's `memory_mib` (16 MiB by default, at most 1 GiB). The gateway bounds no total beyond the cap: requests in flight may take up to `--max-requests-in-flight` times the body size plus the `memory_mib` of every plugin on the heaviest route (a route of three plugins at the default limit: 48 MiB a request). Size the cap and the gateway's memory together, so that the cap's worth of requests to that route fits; a plugin given a higher `memory_mib` raises that bound for every request to its routes. When the counter climbs under normal load, raise the cap, or add data planes.

### Plugin instance pool

Every plugin on a route runs in a fresh instance for each request. The gateway keeps the memory of up to `--plugin-instance-pool` instances (default 1000) set up and reuses it, reset between instances, instead of mapping and unmapping memory for each one; the gateway logs `plugin instance pool ready` at start. On Linux 6.7 and later, up to 256 KiB of the pages an instance wrote are cleared in place for the slot's next instance, so it takes no page faults on them, and the rest are returned to the kernel; on earlier kernels every page is returned.

A request holds one instance per middleware on its route and one for its dispatcher until its response is sent; a streamed response holds them until the stream ends, the client leaves, or the client takes no data for 30 seconds, which ends the stream. Instances past the pool's size are allocated for the request alone: the request is served, with more kernel time, and `barbacane_wasm_instances_unpooled_total` counts it. The first such instance of each plugin waits while the plugin is compiled for allocation outside the pool, once per artifact load. `barbacane_wasm_instances` is the number of instances alive. When the counter climbs under normal load, raise `--plugin-instance-pool`.

Each instance in the pool reserves about 4 GiB of virtual address space, not memory: the default reserves about 4 TiB. Where the address space is smaller (an address-space limit such as `ulimit -v`, an ARM kernel with 39-bit addresses), the gateway logs `cannot set up the plugin instance pool` and allocates every instance for its request alone; a smaller `--plugin-instance-pool` fits. A plugin whose memory or table cannot fit a pool slot runs the same way; the gateway logs `plugin does not fit the instance pool` when it loads the artifact.

A hot reload keeps the pool when the new artifact's plugins need the same slot size: the requests still running on the old artifact and the new ones share it, and instances past its size are allocated per request until the old ones end. An artifact whose largest plugin memory differs gets a new pool, which reserves its address space beside the old one's until those requests end.

### Client address

Each request is attributed to a client address, which plugins receive as `client_ip` (rate limiting, IP restriction, `{{request.client_ip}}`, `$client_ip`), the WAF evaluates as `REMOTE_ADDR`, and the WAF audit record names. By default it is the TCP peer.

Behind a load balancer or reverse proxy, list the proxies in `--trusted-proxies`. When a request's TCP peer is in the list, the gateway reads `X-Forwarded-For` (or `Forwarded` with `--client-ip-header forwarded`) from right to left: each hop a trusted proxy added is skipped, and the first address that is not trusted is the client. When every hop is trusted, the left-most is the client. A hop that is not an address (`unknown`, an obfuscated `Forwarded` node, a value with a byte outside visible ASCII) ends the walk at the trusted hop to its right; the hops to its right in the same header line are still read. A request from a peer outside the list is attributed to the peer, whatever its headers say, so a client cannot choose its own address.

```bash
barbacane serve --artifact api.bca \
  --trusted-proxies 10.0.0.0/8 \
  --tls-cert server.crt --tls-key server.key
```

List only the proxies that overwrite or append to the header: a proxy that passes a client-written header through unchanged lets the client choose its address. At start, the gateway logs the networks and the header it reads.

The scheme and host the client used follow the same rule. Plugins and upstreams receive them as `X-Forwarded-Proto` and `X-Forwarded-Host`: `https` on a TLS listener and `http` otherwise, and the request's `Host` (its authority on HTTP/2). Behind a trusted proxy reporting in `X-Forwarded-For`, the proxy's own `X-Forwarded-Proto` and `X-Forwarded-Host` are kept, the left-most value of each, a scheme only when it is `http` or `https`, and a host only when it is `host[:port]`; another value gives way to the request's own. With `--client-ip-header forwarded`, `X-Forwarded-Proto` and `X-Forwarded-Host` are not read from the proxy, whose report is `Forwarded`. A client outside the list cannot set either.

### HTTP/2 Support

The gateway supports both HTTP/1.1 and HTTP/2 with automatic protocol detection:

- **With TLS**: HTTP/2 is negotiated via ALPN (Application-Layer Protocol Negotiation). Clients that support HTTP/2 will automatically use it when connecting over HTTPS.
- **Without TLS**: HTTP/1.1 is used by default. HTTP/2 cleartext (h2c) is also supported via protocol detection.

**HTTP/2 Features:**
- Multiplexed streams over a single connection
- Header compression (HPACK)
- Keep-alive pings every 20 seconds
- Full support for all gateway features (routing, validation, middlewares)

No configuration is needed—HTTP/2 works automatically when TLS is enabled. To verify HTTP/2 is working:

```bash
# Test HTTP/2 with curl
curl -v --http2 https://localhost:8080/__barbacane/health

# Expected output shows HTTP/2:
# * Using HTTP/2
# < HTTP/2 200
```

### Development Mode

The `--dev` flag enables:
- Verbose error messages with field names, locations, and detailed reasons
- Extended RFC 9457 problem details with `errors` array
- Loading an unsigned artifact when `BARBACANE_TRUSTED_PUBKEY` pins no key
- Useful for debugging but **do not use in production** - it may expose internal information

### Request Limits

The gateway enforces request limits to protect against abuse:

| Limit | Flag | Default | Over the limit |
|-------|------|---------|----------------|
| Body size | `--max-body-size` | 1 MB | `413`, `payload-too-large` |
| Header count | `--max-headers` | 100 | `431`, `header-fields-too-large` |
| Header size (name and value) | `--max-header-size` | 8 KB | `431`, `header-fields-too-large` |
| URI length | `--max-uri-length` | 8 KB | `414`, `uri-too-long` |

Requests exceeding limits receive an RFC 9457 problem details response:

```json
{
  "type": "urn:barbacane:error:header-fields-too-large",
  "title": "Request Header Fields Too Large",
  "status": 431,
  "detail": "too many headers: 150 exceeds limit of 100"
}
```

The HTTP server also checks the headers while it reads the request, before the gateway sees it, and answers `431` with an empty body:

- Over HTTP/1.1, a request with more than `--max-headers` header lines, or a header section larger than 408 KB in all.
- Over HTTP/2, a header list larger than `--max-header-size` plus 16 KB, counting each field's name and value and 32 bytes (RFC 9113), so the largest header `--max-header-size` admits always fits beside the others.

### Graceful Shutdown

The gateway handles shutdown signals (SIGTERM, SIGINT) gracefully:

1. **Stop accepting** new connections immediately
2. **Close WebSockets**: every relayed WebSocket gets a Close frame with code `1001` (going away), sent to the client and to the upstream
3. **Drain** in-flight requests, WebSocket relays, and the middleware `on_response` that runs after a streamed response, for up to `--shutdown-timeout` seconds (default: 30)
4. **Force close** anything still running after the timeout
5. **Exit** with code 0 on successful shutdown

`SIGHUP` does not stop the gateway: it reloads the TLS files, and a gateway without TLS logs it and goes on serving, so a service manager's reload (systemd `ExecReload`) is safe either way.

```bash
# Send SIGTERM to gracefully shutdown
kill -TERM $(pgrep barbacane)

# Output during graceful shutdown
barbacane: received shutdown signal, draining connections...
barbacane: waiting for 3 active connection(s) and 1 background task(s) to complete...
barbacane: all connections drained, shutting down
```

### Response Headers

Every response includes these standard headers. `X-Request-Id` and `X-Trace-Id` are always the gateway's; `Server`, `X-Content-Type-Options` and `X-Frame-Options` are set when the response has none, so an upstream's or a middleware's value (`X-Frame-Options: SAMEORIGIN` for a page meant to be framed) is kept. Remove an upstream's `Server` with `response-transformer` to keep its software out of responses.

| Header | Description |
|--------|-------------|
| `Server` | `barbacane`, with no version |
| `X-Request-Id` | Request ID: the incoming header when it is at most 128 bytes of visible ASCII, otherwise a generated UUID v4 |
| `X-Trace-Id` | Trace ID: the trace id of a well-formed W3C `traceparent` header from a trusted proxy (or any client with `--trust-client-trace-context`), otherwise generated |
| `X-Content-Type-Options` | `nosniff` - prevents MIME sniffing attacks |
| `X-Frame-Options` | `DENY` - prevents clickjacking via iframes |

Example response headers:

```
HTTP/1.1 200 OK
Server: barbacane
X-Request-Id: 550e8400-e29b-41d4-a716-446655440000
X-Trace-Id: 4bf92f3577b34da6a3ce929d0e0e4736
X-Content-Type-Options: nosniff
X-Frame-Options: DENY
Content-Type: application/json
```

### API Lifecycle Headers

An operation with an `x-deprecation` or `x-sunset` date answers with these headers:

| Header | Description |
|--------|-------------|
| `Deprecation` | `@` and the Unix time the endpoint was or will be deprecated, from `x-deprecation` (per RFC 9745) |
| `Sunset` | HTTP-date when the endpoint will be removed, from `x-sunset` (per RFC 8594) |

Example for deprecated endpoint:

```
HTTP/1.1 200 OK
Server: barbacane
Deprecation: @1751241600
Sunset: Wed, 31 Dec 2025 23:59:59 GMT
Content-Type: application/json
```

See [API Lifecycle](../guide/spec-configuration.md#api-lifecycle) for configuration details.

### Exit Codes

| Code | Meaning |
|------|---------|
| 0 | Clean shutdown |
| 1 | Startup error (artifact not found, bind failed, integrity/signature/capability failure) |
| 2 | Invalid command-line arguments, such as a TLS option without `--tls-cert` |
| 13 | Secret resolution failure (missing env var or file) |

Exit code 13 occurs when a secret reference in your spec cannot be resolved:

```bash
$ export OAUTH2_SECRET=""  # unset the variable
$ unset OAUTH2_SECRET
$ barbacane serve --artifact api.bca
error: failed to resolve secrets: environment variable not found: OAUTH2_SECRET
$ echo $?
13
```

---

## Environment Variables

| Variable | Description |
|----------|-------------|
| `RUST_LOG` | Override log level (e.g., `RUST_LOG=debug`) |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | Alternative to `--otlp-endpoint` flag |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | Alternative to `--otlp-protocol` flag |
| `OTEL_EXPORTER_OTLP_HEADERS` | Headers sent with every OTLP export, `key1=value1,key2=value2` with URL-decoded values, such as a collector's credentials |

---

## Observability

Barbacane provides built-in observability features:

### Logging

Structured logs are written to stdout in either JSON (default) or pretty format:

```bash
# JSON format (production)
barbacane serve --artifact api.bca --log-format json

# Pretty format (development)
barbacane serve --artifact api.bca --log-format pretty --log-level debug
```

### Metrics

Prometheus metrics are exposed on the admin API port (default `127.0.0.1:8081`):

```bash
curl http://localhost:8081/metrics
```

Key metrics include:
- `barbacane_requests_total` - Request counter by method, path, status
- `barbacane_request_duration_seconds` - Request latency histogram
- `barbacane_active_connections` - Current connection count
- `barbacane_validation_failures_total` - Validation error counter

### Distributed Tracing

Enable OTLP export to send traces to OpenTelemetry Collector:

```bash
barbacane serve --artifact api.bca \
  --otlp-endpoint http://otel-collector:4317
```

Barbacane supports W3C Trace Context propagation (`traceparent`/`tracestate` headers) for distributed tracing across services.

---

### Secret References

Dispatcher and middleware configs can reference secrets using special URI schemes. These are resolved at startup:

| Scheme | Example | Description |
|--------|---------|-------------|
| `env://` | `env://API_KEY` | Read from environment variable |
| `file://` | `file:///etc/secrets/key` | Read from a file inside `BARBACANE_SECRETS_DIR` |

Example config with secrets:
```yaml
x-barbacane-middlewares:
  - name: oauth2-auth
    config:
      introspection_endpoint: https://auth.example.com/introspect
      client_id: my-api-client
      client_secret: "env://OAUTH2_SECRET"
```

Run with:
```bash
export OAUTH2_SECRET="my-secret-value"
barbacane serve --artifact api.bca
```

See [Secrets Guide](../guide/secrets.md) for full documentation.

---

## Common Workflows

### Development Cycle

```bash
# Recommended: use the dev server (auto-compiles and hot-reloads on save)
barbacane dev

# Or manually: edit, compile, serve
barbacane validate --spec api.yaml
barbacane compile --spec api.yaml --manifest barbacane.yaml --output api.bca
barbacane serve --artifact api.bca --dev
```

### CI/CD Pipeline

```bash
#!/bin/bash
set -e

# Validate all specs
barbacane validate --spec specs/*.yaml --format json > validation.json

# Compile artifact with provenance
barbacane compile \
  --spec specs/users.yaml \
  --spec specs/orders.yaml \
  --manifest barbacane.yaml \
  --output dist/gateway.bca \
  --provenance-commit "$(git rev-parse HEAD)" \
  --provenance-source ci/github-actions

echo "Artifact built: dist/gateway.bca"
```

### Multi-Spec Gateway

```bash
# Compile multiple specs into one artifact
barbacane compile \
  --spec users-api.yaml \
  --spec orders-api.yaml \
  --spec payments-api.yaml \
  --manifest barbacane.yaml \
  --output combined.bca

# Routes from all specs are merged
# Conflicts (same path+method) cause E1010 error
```

### Testing Locally

```bash
# Start dev server (auto-compiles and reloads)
barbacane dev --listen 127.0.0.1:8080 &

# Test endpoints
curl http://localhost:8080/health
curl http://localhost:8080/__barbacane/health
curl http://localhost:8080/__barbacane/specs

# Stop gateway
kill %1
```

---

## barbacane-control

The control plane CLI for running the control plane server and managing the plugin registry.

```bash
barbacane-control <COMMAND> [OPTIONS]
```

### Commands

| Command | Description |
|---------|-------------|
| `serve` | Start the control plane REST API server |
| `seed-plugins` | Seed the plugin registry with built-in plugins |
| `health` | Check that a running control plane answers on `/health` |

---

## barbacane-control seed-plugins

Seed the plugin registry with built-in plugins from the local `plugins/` directory. This command scans plugin directories, reads their manifests (`plugin.toml`), and registers them in the database.

```bash
barbacane-control seed-plugins [OPTIONS]
```

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--plugins-dir` | No | `plugins` | Path to the plugins directory |
| `--database-url` | Yes | - | PostgreSQL connection URL |
| `--force` | No | `false` | Re-seed plugins that already exist (updates metadata and binary) |
| `--verbose` | No | `false` | Show detailed output |

The `--database-url` can also be set via the `DATABASE_URL` environment variable.

The server reads these environment variables:

| Variable | Required | Description |
|----------|----------|-------------|
| `DATABASE_URL` | Yes, or `--database-url` | PostgreSQL connection URL |
| `BARBACANE_CONTROL_ADMIN_TOKEN` | Yes | Bearer token every API request carries, except the [public endpoints](#api-endpoints). The server refuses to start without it |
| `BARBACANE_SIGNING_KEY` | No | Path to the Ed25519 or ML-DSA-87 key that signs every artifact the control plane compiles (see [artifact signing](configuration.md#artifact-signing-quickstart)) |
| `BARBACANE_CONTROL_ALLOWED_ORIGINS` | No | Comma-separated allowlist of browser origins for CORS; unset means no cross-origin access |
| `RUST_LOG` | No | Log filter (`error`, `warn`, `info`, `debug`, `trace`) |

### Plugin Directory Structure

Each plugin directory should contain:

```
plugins/
├── http-upstream/
│   ├── plugin.toml          # Plugin manifest (required)
│   ├── config-schema.json   # JSON Schema for config (optional)
│   ├── http-upstream.wasm   # Compiled WASM binary (required)
│   └── src/
│       └── lib.rs
├── rate-limit/
│   ├── plugin.toml
│   ├── config-schema.json
│   └── rate-limit.wasm
└── ...
```

### Plugin Manifest (`plugin.toml`)

```toml
[plugin]
name = "http-upstream"
version = "0.1.0"
type = "dispatcher"                    # or "middleware"
description = "HTTP upstream proxy"    # optional
wasm = "http-upstream.wasm"           # optional, defaults to {name}.wasm

[capabilities]
host_functions = ["http_call", "log"]
```

### Examples

```bash
# Build plugins and seed them into the registry
make seed-plugins

# Or manually:
cargo run -p barbacane-control -- seed-plugins \
  --plugins-dir plugins \
  --database-url postgres://localhost/barbacane \
  --verbose

# Output:
#   Registered http-upstream v0.1.0 (dispatcher)
#   Registered rate-limit v0.1.0 (middleware)
#   Registered cors v0.1.0 (middleware)
#   ...
# Seeded 29 plugin(s) into the registry.
```

### Exit Codes

| Code | Meaning |
|------|---------|
| 0 | Success |
| 1 | Error (database connection, invalid manifest, etc.) |

---

## barbacane-control health

Check that a running control plane answers on `/health`. The `barbacane-control` image has no shell, so its `HEALTHCHECK` runs this command, and a Compose health check can too.

```bash
barbacane-control health [OPTIONS]
```

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--url` | No | `http://127.0.0.1:9090` | Base URL of the control plane |

### Examples

```yaml
# docker-compose.yml
services:
  control-plane:
    image: ghcr.io/barbacane-dev/barbacane-control
    healthcheck:
      test: ["CMD", "/usr/local/bin/barbacane-control", "health"]
```

### Exit Codes

| Code | Meaning |
|------|---------|
| 0 | `/health` answered `200` within 5 seconds |
| 1 | It answered another status, or did not answer; the reason is on stderr |

---

## barbacane-control serve

Start the control plane HTTP server with PostgreSQL backend.

```bash
barbacane-control serve [OPTIONS]
```

### Options

| Option | Required | Default | Description |
|--------|----------|---------|-------------|
| `--listen` | No | `127.0.0.1:9090` | Listen address (ip:port) |
| `--database-url` | Yes | - | PostgreSQL connection URL |
| `--migrate[=<BOOL>]` | No | `true` | Run database migrations on startup; `--migrate=false` skips them |
| `--max-sessions` | No | `1024` | Most data-plane sessions served at once, registered or still registering. Also `BARBACANE_CONTROL_MAX_SESSIONS` |
| `--max-sessions-per-project` | No | `64` | Most of those sessions one project's data planes hold, at most `--max-sessions`; a larger value exits with code 2. Also `BARBACANE_CONTROL_MAX_SESSIONS_PER_PROJECT` |

The `--database-url` can also be set via the `DATABASE_URL` environment variable. It takes libpq's TLS parameters (`sslmode`, `sslrootcert`, `sslcert`, `sslkey`): see [PostgreSQL over TLS](../guide/control-plane.md#postgresql-over-tls).

### Examples

```bash
# Start with explicit database URL
barbacane-control serve \
  --database-url postgres://postgres:password@localhost/barbacane \
  --listen 0.0.0.0:9090

# Using environment variable
export DATABASE_URL=postgres://postgres:password@localhost/barbacane
barbacane-control serve

# Skip migrations (not recommended)
barbacane-control serve \
  --database-url postgres://localhost/barbacane \
  --migrate=false
```

### Database Setup

The control plane requires PostgreSQL 14+. Tables are created automatically via migrations:

```bash
# Create database
createdb barbacane

# Start server (migrations run automatically)
barbacane-control serve --database-url postgres://localhost/barbacane
```

### API Endpoints

The server exposes a REST API for managing specs, plugins, artifacts, and projects. Every endpoint takes the admin token (`BARBACANE_CONTROL_ADMIN_TOKEN`) as a bearer token, except:

- `GET /health`, `GET /ready`, `GET /openapi` and `GET /docs`, which take none
- `GET /ws/data-plane`, whose upgrade takes a data-plane API key with the `data-plane:connect` scope as a bearer token, and is answered `401` without one
- `GET /artifacts/{id}/download` and `GET /projects/{id}/deployment`, which take the admin token or a data-plane API key of the project

Errors are RFC 9457 problems (`application/problem+json`), including a body that is not JSON (`415`), too large (`413`) or that does not fit the operation (`400`).

| Endpoint | Description |
|----------|-------------|
| **System** | |
| `GET /health` | Liveness probe |
| `GET /ready` | Readiness probe: the database answers |
| `GET /metrics` | Prometheus metrics |
| `GET /openapi` | OpenAPI specification (YAML) |
| `GET /docs` | Interactive API documentation (Scalar) |
| `POST /init` | Initialize a new project |
| **Specs** | |
| `POST /specs` | Upload spec (multipart) |
| `GET /specs` | List specs |
| `GET /specs/{id}` | Get spec metadata |
| `DELETE /specs/{id}` | Delete spec |
| `GET /specs/{id}/history` | Revision history |
| `GET /specs/{id}/content` | Download spec content |
| `GET /specs/{id}/compliance` | Check the plugins the spec uses against the registry and its project (W1001 to W1004) |
| `POST /specs/{id}/compile` | Start async compilation |
| `GET /specs/{id}/compilations` | List compilations for a spec |
| `PATCH /specs/{id}/operations` | Update plugin bindings for spec operations |
| **Compilations** | |
| `GET /compilations/{id}` | Poll compilation status |
| `DELETE /compilations/{id}` | Delete a compilation record |
| **Plugins** | |
| `POST /plugins` | Register plugin (multipart) |
| `GET /plugins` | List plugins |
| `GET /plugins/{name}` | List versions of a plugin |
| `GET /plugins/{name}/{version}` | Get plugin metadata |
| `DELETE /plugins/{name}/{version}` | Delete plugin |
| `GET /plugins/{name}/{version}/download` | Download WASM binary |
| **Artifacts** | |
| `GET /artifacts` | List artifacts |
| `GET /artifacts/{id}` | Get artifact metadata |
| `DELETE /artifacts/{id}` | Delete an artifact; `409` for a project's deployed artifact |
| `GET /artifacts/{id}/download` | Download `.bca` file |
| **Projects** | |
| `POST /projects` | Create a new project |
| `GET /projects` | List all projects |
| `GET /projects/{id}` | Get project details |
| `PUT /projects/{id}` | Update project |
| `DELETE /projects/{id}` | Delete project |
| `GET /projects/{id}/specs` | List specs in a project |
| `POST /projects/{id}/specs` | Upload spec to a project |
| `GET /projects/{id}/operations` | List all operations across project specs |
| `GET /projects/{id}/plugins` | List plugins configured for project |
| `POST /projects/{id}/plugins` | Add plugin to project |
| `PUT /projects/{id}/plugins/{name}` | Update plugin config |
| `DELETE /projects/{id}/plugins/{name}` | Remove plugin from project |
| `GET /projects/{id}/compilations` | List compilations for a project |
| `GET /projects/{id}/artifacts` | List artifacts for a project |
| `POST /projects/{id}/deploy` | Deploy artifact to connected data planes |
| `GET /projects/{id}/deployment` | The artifact the project's data planes run |
| **Data Planes** | |
| `GET /ws/data-plane` | Data plane WebSocket |
| `GET /projects/{id}/data-planes` | List connected data planes |
| `GET /projects/{id}/data-planes/{dp_id}` | Get data plane status |
| `DELETE /projects/{id}/data-planes/{dp_id}` | Disconnect a data plane |
| **API Keys** | |
| `POST /projects/{id}/api-keys` | Create API key for data plane auth |
| `GET /projects/{id}/api-keys` | List API keys |
| `DELETE /projects/{id}/api-keys/{key_id}` | Revoke API key, ending the data plane sessions registered with it |

### Codes

Uploading a spec (`POST /specs`, `POST /projects/{id}/specs`) and `GET /specs/{id}/compliance` return warnings about the plugins the spec uses. A compilation fails with the codes `barbacane compile` reports, and with E1041. Two of those codes have a control-plane meaning:

| Code | Category | Description |
|------|----------|-------------|
| E1000 | Compilation | The control plane could not finish the compilation: a spec to bundle no longer exists, the compiler stopped, or a database or file error; its log has the cause |
| E1040 | Plugin | A plugin the spec uses is not in the project, or is disabled there |
| E1041 | Plugin | A registered plugin carries no embedded manifest, so its capabilities are unknown; rebuild it with the current `barbacane-plugin-sdk` |
| W1001 | Plugin | A plugin the spec uses is not registered (warning) |
| W1002 | Plugin | A plugin is used in a role its type does not have: a middleware in `x-barbacane-dispatch`, or a dispatcher in `x-barbacane-middlewares` (warning) |
| W1003 | Plugin | A plugin the spec uses is not enabled in the spec's project (warning) |
| W1004 | Plugin | A plugin's configuration does not satisfy the plugin's config schema (warning) |

### Interactive API Documentation

The control plane includes interactive API documentation powered by [Scalar](https://scalar.com/). Access it at:

```
http://localhost:9090/docs
```

This provides a browsable interface for exploring and testing all API endpoints.

### Full API Specification

Full OpenAPI specification: [Control Plane OpenAPI](https://github.com/barbacane-dev/barbacane/blob/main/crates/barbacane-control/openapi.yaml), also served by a running control plane at `GET /openapi`

See the [Control Plane Guide](../guide/control-plane.md) for detailed usage examples.
