# Reserved Endpoints

Barbacane reserves the `/__barbacane/*` path prefix for gateway introspection and management endpoints. No operation of a spec can be served there. `--no-introspection` turns off the spec endpoints (`/__barbacane/specs*`), which then answer `404`.

## Health Check

```
GET /__barbacane/health
```

Returns the gateway health status. `HEAD` is answered like `GET`, without the body, here and on the admin API's endpoints.

### Response

```json
{
  "status": "healthy"
}
```

### Fields

| Field | Type | Description |
|-------|------|-------------|
| `status` | string | `"healthy"`, or `"draining"` (with status `503`) once the gateway is shutting down |

The artifact's format version, the compiler that produced it and the route count are on the admin API's `/health` (loopback by default), not on this public endpoint.

### Usage

```bash
# Kubernetes liveness probe
livenessProbe:
  httpGet:
    path: /__barbacane/health
    port: 8080
  initialDelaySeconds: 5
  periodSeconds: 10

# Load balancer health check
curl -f http://localhost:8080/__barbacane/health
```

Once the gateway receives `SIGTERM` it finishes the requests in flight and accepts no new connection; a probe that still reaches it over a connection already open gets `503` with `{"status":"draining"}` and `Connection: close`. The admin API's `/health` answers the same 503 for the whole drain, so a probe on the admin port sees the instance go away before it exits.

---

## API Specs

```
GET /__barbacane/specs
```

Returns an index of all embedded API specifications (OpenAPI and AsyncAPI).

### Index Response

```bash
curl http://localhost:8080/__barbacane/specs
```

```json
{
  "openapi": {
    "specs": [
      { "name": "users-api.yaml", "url": "/__barbacane/specs/users-api.yaml" },
      { "name": "orders-api.yaml", "url": "/__barbacane/specs/orders-api.yaml" }
    ],
    "count": 2,
    "merged_url": "/__barbacane/specs/openapi"
  },
  "asyncapi": {
    "specs": [
      { "name": "events.yaml", "url": "/__barbacane/specs/events.yaml" }
    ],
    "count": 1,
    "merged_url": "/__barbacane/specs/asyncapi"
  }
}
```

### Merged Specs

Get all OpenAPI specs merged into one (for Swagger UI):

```bash
curl http://localhost:8080/__barbacane/specs/openapi
```

Get all AsyncAPI specs merged into one (for AsyncAPI Studio):

```bash
curl http://localhost:8080/__barbacane/specs/asyncapi
```

### Individual Specs

Fetch a specific spec by filename:

```bash
curl http://localhost:8080/__barbacane/specs/users-api.yaml
```

### Format Selection

Request specs in JSON or YAML format using the `format` query parameter:

```bash
# Get merged OpenAPI as JSON (for tools that prefer JSON)
curl "http://localhost:8080/__barbacane/specs/openapi?format=json"

# Get merged OpenAPI as YAML (default)
curl "http://localhost:8080/__barbacane/specs/openapi?format=yaml"
```

### Extension Stripping

All specs served via these endpoints have internal `x-barbacane-*` extensions stripped automatically. Standard OpenAPI/AsyncAPI fields and other extensions, such as `x-deprecation` and `x-sunset`, are preserved.

### Usage

```bash
# Swagger UI integration (for OpenAPI specs)
# Point Swagger UI to: http://your-gateway/__barbacane/specs/openapi
# Swagger UI served from another origin needs that origin listed:
#   barbacane serve ... --introspection-cors-origins https://docs.example.com

# AsyncAPI Studio integration (for AsyncAPI specs)
# Point to: http://your-gateway/__barbacane/specs/asyncapi

# Download merged spec for documentation
curl -o api.yaml http://localhost:8080/__barbacane/specs/openapi

# API client generation
curl http://localhost:8080/__barbacane/specs/openapi | \
  openapi-generator generate -i /dev/stdin -g typescript-fetch -o ./client
```

---

## Path Reservation

The entire `/__barbacane/` prefix is reserved for the built-in endpoints. An operation under it, under a server's base path included, fails compilation with `E1010`:

```yaml
paths:
  /__barbacane/custom:  # E1010: reserved prefix
    get:
      ...
```

---

## Admin API (Dedicated Port)

Operational endpoints (health, metrics, provenance) are served on a dedicated admin port (default `127.0.0.1:8081`), separate from user traffic, which keeps operational data off the public-facing port.

Configure with `--admin-bind` (default: `127.0.0.1:8081`). Set to `off` to disable.

### Health Check (Admin)

```
GET /health
```

Returns the gateway health status with uptime.

```json
{
  "status": "healthy",
  "artifact_version": 10,
  "compiler_version": "1.0.0",
  "routes_count": 12,
  "uptime_secs": 3600
}
```

### Prometheus Metrics

```
GET /metrics
```

Returns gateway metrics in OpenMetrics text (`Content-Type: application/openmetrics-text; version=1.0.0`), which Prometheus reads. A counter's family is named without `_total`, and its samples with it.

#### Response

```
# HELP barbacane_requests Total number of HTTP requests processed.
# TYPE barbacane_requests counter
barbacane_requests_total{method="GET",path="/users",status="200",api="users"} 42
# HELP barbacane_request_duration_seconds HTTP request duration in seconds.
# TYPE barbacane_request_duration_seconds histogram
barbacane_request_duration_seconds_bucket{method="GET",path="/users",status="200",api="users",le="0.01"} 35
...
# HELP barbacane_active_connections Number of currently active connections.
# TYPE barbacane_active_connections gauge
barbacane_active_connections 5
# EOF
```

#### Available Metrics

The metrics, with their types and labels, are listed in [Observability](../guide/observability.md#available-metrics).

#### Usage

```bash
# Scrape metrics from admin port
curl http://localhost:8081/metrics
```

```yaml
# Prometheus scrape config
scrape_configs:
  - job_name: 'barbacane'
    static_configs:
      - targets: ['barbacane:8081']
    metrics_path: '/metrics'
```

A scraper reaching the admin listener by a name needs that name listed with `--admin-allowed-hosts` (see [Security Considerations](#security-considerations)).

### Provenance

```
GET /provenance
```

Returns full artifact provenance data: cryptographic fingerprint, build metadata, source specs, bundled plugins, and drift detection status.

#### Response

```json
{
  "artifact_hash": "sha256:a1b2c3d4e5f6...",
  "compiled_at": "2026-03-01T10:30:00Z",
  "compiler_version": "1.0.0",
  "artifact_version": 10,
  "provenance": {
    "commit": "abc123def456",
    "source": "ci/github-actions"
  },
  "source_specs": [
    { "file": "api.yaml", "sha256": "abc123...", "type": "openapi" }
  ],
  "plugins": [
    { "name": "rate-limit", "version": "1.0.0", "sha256": "789abc..." }
  ],
  "drift_detected": false
}
```

#### Fields

| Field | Type | Description |
|-------|------|-------------|
| `artifact_hash` | string | Combined SHA-256 fingerprint of all artifact inputs |
| `compiled_at` | string | ISO 8601 compilation timestamp |
| `compiler_version` | string | Barbacane compiler version |
| `artifact_version` | integer | The artifact format version |
| `provenance.commit` | string? | Git commit SHA (if provided at compile time) |
| `provenance.source` | string? | Build source identifier |
| `source_specs` | array | Source specifications with individual hashes |
| `plugins` | array | Bundled plugins with versions and hashes |
| `drift_detected` | boolean | `true` if control plane detected a hash mismatch |

#### Usage

```bash
# Check what's running
curl http://localhost:8081/provenance

# Verify artifact hash
curl -s http://localhost:8081/provenance | jq -r '.artifact_hash'

# Check for drift
curl -s http://localhost:8081/provenance | jq '.drift_detected'
```

---

## Security Considerations

The `/__barbacane/*` endpoints on the main traffic port (8080) serve **health checks** and **API specs** — both are typically safe to expose publicly. Health checks are standard for load balancers and Kubernetes probes. API specs are designed for API consumers (Swagger UI, client generation).

No other origin may read them from a browser unless `--introspection-cors-origins` lists it: they send no `Access-Control-Allow-Origin` by default, so a page on another site cannot read an internal gateway's specs, or a developer's `barbacane dev`, through a visitor's browser.
The admin listener answers only for an IP address, `localhost` (or a name under it), and the names `--admin-allowed-hosts` (`BARBACANE_ADMIN_ALLOWED_HOSTS`) lists; any other host is answered `421`. A web page whose name an attacker rebinds to the listener's address sends its own name, so it reads nothing. `barbacane dev` answers its traffic port the same way, with `--allowed-hosts` for other names.

Operational endpoints (metrics, provenance) are served on the **admin port** (default `127.0.0.1:8081`), which binds to localhost only by default.

In production, consider:

1. **Keep admin port internal**: The default `127.0.0.1:8081` binding is already safe; if you change it to `0.0.0.0:8081`, ensure firewall rules restrict access
2. **Network segmentation**: Only expose port 8080 to your load balancer
3. **Spec access control**: If your API specs contain sensitive information, start the data plane with `--no-introspection` (every `/__barbacane/specs*` path answers 404) or restrict `/__barbacane/specs` via reverse proxy

Example nginx configuration:

```nginx
location /__barbacane/specs {
    # Restrict spec access to internal network if needed
    allow 10.0.0.0/8;
    deny all;

    proxy_pass http://barbacane:8080;
}

location / {
    proxy_pass http://barbacane:8080;
}
```
