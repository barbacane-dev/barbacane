# Reserved Endpoints

Barbacane reserves the `/__barbacane/*` path prefix for gateway introspection and management endpoints. These are always available regardless of your spec configuration.

## Health Check

```
GET /__barbacane/health
```

Returns the gateway health status.

### Response

```json
{
  "status": "healthy"
}
```

### Fields

| Field | Type | Description |
|-------|------|-------------|
| `status` | string | Always `"healthy"` if responding |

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

The entire `/__barbacane/` prefix is reserved. Attempting to define operations under this path in your spec will result in undefined behavior (your routes may be shadowed by built-in endpoints).

**Don't do this:**

```yaml
paths:
  /__barbacane/custom:  # BAD: Reserved prefix
    get:
      ...
```

---

## Admin API (Dedicated Port)

Starting with v0.3.0, operational endpoints (metrics, provenance) are served on a dedicated admin port (default `127.0.0.1:8081`), separate from user traffic. This follows ADR-0022 and keeps operational data off the public-facing port.

Configure with `--admin-bind` (default: `127.0.0.1:8081`). Set to `off` to disable.

### Health Check (Admin)

```
GET /health
```

Returns the gateway health status with uptime.

```json
{
  "status": "healthy",
  "artifact_version": 2,
  "compiler_version": "0.2.1",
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

`api` is the file name, without its extension, of the spec the matched operation comes from (`users` for `users.yaml`), and `<unmatched>` for a request that matches no route, as `path` is.

| Metric | Type | Labels | Description |
|--------|------|--------|-------------|
| `barbacane_requests_total` | counter | method, path, status, api | Total requests processed |
| `barbacane_request_duration_seconds` | histogram | method, path, status, api | Request latency. A streamed response is recorded when its body ends (or the client leaves), so its latency runs to its last byte |
| `barbacane_request_size_bytes` | histogram | method, path, status, api | Request body size |
| `barbacane_response_size_bytes` | histogram | method, path, status, api | Response body size; for a streamed response, the bytes sent before it ended or the client left |
| `barbacane_active_connections` | gauge | - | Current open connections |
| `barbacane_connections_total` | counter | - | Total connections accepted |
| `barbacane_validation_failures_total` | counter | method, path, reason | Validation errors |
| `barbacane_middleware_duration_seconds` | histogram | middleware, phase | Middleware execution time |
| `barbacane_dispatch_duration_seconds` | histogram | dispatcher | Dispatcher execution time; for a streamed response, until the stream ends |
| `barbacane_dispatch_errors_total` | counter | dispatcher | Dispatches that failed: the dispatcher trapped, ran out of fuel or passed its deadline |
| `barbacane_wasm_execution_duration_seconds` | histogram | plugin, function | Time of each plugin call; `function` is `init`, `on_request`, `on_response` or `dispatch` |
| `barbacane_wasm_traps_total` | counter | plugin, function | Plugin calls that trapped, ran out of fuel or passed their deadline |
| `barbacane_deprecated_route_requests_total` | counter | method, path, api | Requests to operations marked `deprecated: true` |
| `barbacane_wasm_instances` | gauge | - | Plugin instances alive now |
| `barbacane_wasm_instances_unpooled_total` | counter | - | Plugin instances allocated per request because the instance pool was full |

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
  "compiler_version": "0.2.1",
  "artifact_version": 2,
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
