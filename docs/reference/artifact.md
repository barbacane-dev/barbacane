# Artifact Format

Barbacane compiles OpenAPI specs into `.bca` (Barbacane Compiled Artifact) files. This document describes the artifact format.

## Overview

A `.bca` file is a gzip-compressed tar archive containing:

```
artifact.bca (tar.gz)
├── manifest.json       # Artifact metadata
├── routes.json         # Compiled routing table
├── specs/              # Embedded source specifications
│   ├── api.yaml
│   └── ...
└── plugins/            # Bundled WASM plugins (optional)
    ├── rate-limit.wasm
    └── ...
```

An artifact expands to at most 256 MiB when decompressed, archive headers included, and its members, every one a regular file, to at most 256 MiB together. The data plane refuses a larger one, or one with another member type (a directory, a link, a sparse file), when loading it, and a hot reload abandons a download past that size.

## File Structure

### manifest.json

Metadata about the artifact.

```json
{
  "barbacane_artifact_version": 10,
  "compiled_at": "2026-07-10T10:30:00Z",
  "compiler_version": "1.0.0",
  "source_specs": [
    {
      "file": "api.yaml",
      "sha256": "abc123...",
      "type": "openapi",
      "version": "3.1.0"
    }
  ],
  "plugins": [
    {
      "name": "rate-limit",
      "version": "1.0.0",
      "plugin_type": "middleware",
      "wasm_path": "plugins/rate-limit.wasm",
      "sha256": "789abc...",
      "capabilities": {
        "body_access": false,
        "host_functions": ["rate_limit"]
      }
    }
  ],
  "routes_count": 12,
  "checksums": {
    "routes.json": "sha256:def456..."
  },
  "capabilities_enforced": true,
  "artifact_hash": "sha256:a1b2c3d4e5f6...",
  "signature": "…hex…",
  "signing_public_key": "…hex…",
  "provenance": {
    "commit": "abc123def456",
    "source": "ci/github-actions"
  }
}
```

#### Fields

| Field | Type | Description |
|-------|------|-------------|
| `barbacane_artifact_version` | integer | Format version (currently `10`). The data plane loads the versions its major release reads (see the [stability policy](stability.md#artifacts)), and refuses an older one with a message to recompile and a newer one with a message to upgrade the data plane. |
| `compiled_at` | string | ISO 8601 timestamp of compilation |
| `compiler_version` | string | Version of `barbacane` compiler |
| `source_specs` | array | List of source specifications |
| `plugins` | array | List of bundled WASM plugins (optional) |
| `routes_count` | integer | Number of compiled routes |
| `checksums` | object | SHA-256 checksums for integrity: `routes.json`, each plugin WASM, and the WAF rule set and phrase lists |
| `capabilities_enforced` | bool | Whether per-plugin `host_functions` are authoritative and enforced on load (WA-1) |
| `artifact_hash` | string | SHA-256 of the rest of the manifest (see below) |
| `signature` | string? | Detached signature over `artifact_hash`, hex: Ed25519 or ML-DSA-87, as the signing key is (present when signed with `BARBACANE_SIGNING_KEY`) |
| `signing_public_key` | string? | The public key of the key that signed the artifact, as `BARBACANE_TRUSTED_PUBKEY` takes it; covered by `artifact_hash`, while verification uses the key the data plane pins |
| `provenance` | object | Build provenance metadata |
| `provenance.commit` | string? | Git commit SHA (if provided via `--provenance-commit`) |
| `provenance.source` | string? | Build source identifier (if provided via `--provenance-source`) |

`artifact_hash` is the SHA-256 of the manifest's JSON with `artifact_hash` empty
and no `signature`, so it covers every other field: the checksums of the specs,
routes, plugins and WAF rule set, the capability-enforcement surface
(`capabilities_enforced`, each plugin's `host_functions`, `body_access`,
`limits`, type and version), the WAF policy, and the labels the admin API shows
(`compiled_at`, `compiler_version`, `source_specs`, `provenance`,
`signing_public_key`). A signed artifact cannot be edited, relabelled or have
its sandbox turned off without its signature failing. Since `compiled_at` is
covered, two compilations of the same inputs have different hashes. The data
plane recomputes and verifies `artifact_hash` on **every** load, independent of
signing.

#### source_specs entry

| Field | Type | Description |
|-------|------|-------------|
| `file` | string | Original filename |
| `sha256` | string | Hash of source content |
| `type` | string | Spec type (`openapi` or `asyncapi`) |
| `version` | string | Spec version (e.g., `3.1.0`) |

#### plugins entry

| Field | Type | Description |
|-------|------|-------------|
| `name` | string | Plugin name (kebab-case) |
| `version` | string | Plugin version (semver) |
| `plugin_type` | string | Plugin type (`middleware` or `dispatcher`) |
| `wasm_path` | string | Path to WASM file within artifact |
| `sha256` | string | SHA-256 hash of WASM file |
| `capabilities` | object | `{ body_access: bool, host_functions: [string], limits?: { memory_mib?, fuel?, timeout_ms? } }`: declared in `plugin.toml`, enforced on load when `capabilities_enforced` is true; `limits` is absent when the plugin declares none |

### routes.json

Compiled operations with routing information.

```json
{
  "operations": [
    {
      "index": 0,
      "path": "/users",
      "method": "GET",
      "operation_id": "listUsers",
      "dispatch": {
        "name": "http-upstream",
        "config": {
          "url": "https://backend.internal",
          "path": "/api/users"
        }
      }
    },
    {
      "index": 1,
      "path": "/users/{id}",
      "method": "GET",
      "operation_id": "getUser",
      "dispatch": {
        "name": "http-upstream",
        "config": {
          "url": "https://backend.internal",
          "path": "/api/users/{id}"
        }
      }
    }
  ]
}
```

#### operation entry

| Field | Type | Description |
|-------|------|-------------|
| `index` | integer | Unique operation index |
| `path` | string | OpenAPI path template |
| `method` | string | HTTP method (uppercase) |
| `operation_id` | string | Operation ID (optional) |
| `dispatch` | object | Dispatcher configuration |

### specs/

Directory containing the original source specifications. These are embedded for:

- Serving via `/__barbacane/specs` endpoint
- Documentation and debugging
- Audit trail

Files retain their original names.

## Version History

| Version | Written by | Changes |
|---------|------------|---------|
| 10 | 1.0.0-rc.10 and later | `artifact_hash` is the SHA-256 of the whole manifest, with `artifact_hash` empty and no `signature`, after a domain tag: every other field is covered, `compiled_at`, `signing_public_key` and the WAF rule set included |
| 9 | 1.0.0-rc.3 to rc.9 | `artifact_hash` also binds `barbacane_artifact_version`, `compiler_version`, `routes_count` and `provenance`; a 1.0 data plane refuses it |
| 8 | 1.0.0-rc.1, rc.2 | The MCP configuration is out of `artifact_hash`; a 1.0 data plane refuses it |
| 1 to 7 | 0.x | Earlier formats; a 1.0 data plane refuses them |

A 1.x data plane loads every format from 10 up to the one its own compiler writes. It reads the format version before anything else in the manifest, so it refuses a format it does not read with the message to recompile or to upgrade, whatever else that format changed. An artifact's plugins must also be built for the gateway's plugin ABI, ABI 2 in 1.x; the plugins 1.0.0-rc.3 bundled were built for ABI 1.

## Inspecting Artifacts

### List Contents

```bash
tar -tzf artifact.bca
```

Output:
```
manifest.json
routes.json
specs/
specs/api.yaml
plugins/
plugins/rate-limit.wasm
```

### Extract and View

```bash
# Extract
tar -xzf artifact.bca -C ./extracted

# View manifest
cat extracted/manifest.json | jq .

# View routes
cat extracted/routes.json | jq '.operations | length'
```

### Verify Checksums

```bash
# Extract
tar -xzf artifact.bca -C ./extracted

# Verify routes.json
sha256sum extracted/routes.json
# Compare with manifest.checksums["routes.json"]
```

## Security Considerations

### Integrity

- All embedded files have SHA-256 checksums in the manifest: the `checksums` table, plus `source_specs` for the specs
- On load, the gateway reads the archive once and refuses a duplicate, unlisted or missing member. It checks every member against its checksum before parsing any of it, and reads each plugin only from `plugins/<name>.wasm`
- The `artifact_hash` provides a single combined fingerprint of all inputs for drift detection
- When connected to a control plane, hash mismatches trigger drift alerts

### Contents

- Source specs are embedded and served publicly via `/__barbacane/specs`
- Do not include secrets in spec files
- Use environment variables or secret management for sensitive config

## Programmatic Access

### Rust

```rust
use barbacane_compiler::ArtifactArchive;
use std::path::Path;

let path = Path::new("artifact.bca");

// Read every member, then check each against the manifest's hashes.
let artifact = ArtifactArchive::read(path)?.verify()?;
println!("Routes: {}", artifact.manifest.routes_count);

for op in &artifact.routes.operations {
    println!("{} {}", op.method, op.path);
}
for (name, content) in &artifact.specs {
    println!("Spec: {} ({} bytes)", name, content.len());
}
for (name, plugin) in &artifact.plugins {
    println!("Plugin: {name} {} ({} bytes)", plugin.version, plugin.wasm_bytes.len());
}
```

`load_manifest(path)` and `load_routes(path)` read the manifest or the routes alone, without verifying the rest. `verify` checks content hashes, not the signature: `barbacane_compiler::verify_artifact_signature` checks that against a public key.

## Best Practices

### Naming

Use descriptive names:
```
my-api-v2.1.0.bca
gateway-prod-2025-01-29.bca
```

### Version Control

Don't commit `.bca` files to git. Instead:
- Commit source specs
- Build artifacts in CI/CD
- Store in artifact registry

### CI/CD Pipeline

```bash
# Compile in CI with provenance
barbacane compile \
  --spec specs/*.yaml \
  --manifest barbacane.yaml \
  --output dist/gateway-${VERSION}.bca \
  --provenance-commit "$(git rev-parse HEAD)" \
  --provenance-source ci/github-actions

# Upload to registry
aws s3 cp dist/gateway-${VERSION}.bca s3://artifacts/

# Deploy
# The admin listener (/metrics, /provenance) is unauthenticated: bind it to a private interface
ssh prod "barbacane serve --artifact /opt/barbacane/gateway.bca --admin-bind 10.0.0.5:8081 --admin-allowed-hosts gateway"

# Verify provenance on running gateway
curl -s http://gateway:8081/provenance | jq '.artifact_hash'
```
