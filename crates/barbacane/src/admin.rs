//! Admin API listener for operational endpoints.
//!
//! Serves health, metrics, and provenance on a dedicated port
//! separate from user traffic (ADR-0022).

use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use bytes::Bytes;
use http_body_util::Full;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use tokio::net::TcpListener;

use barbacane_compiler::Manifest;
use barbacane_telemetry::MetricsRegistry;

use crate::idle;
use crate::validator::RequestLimits;

/// Shared state for the admin server.
pub struct AdminState {
    pub manifest: Arc<ArcSwap<Manifest>>,
    pub metrics: Arc<MetricsRegistry>,
    pub drift_detected: Arc<AtomicBool>,
    pub started_at: Instant,
    /// Names, besides IP addresses and `localhost`, the listener answers for
    /// (`--admin-allowed-hosts`).
    pub allowed_hosts: Vec<String>,
}

/// Maximum number of concurrent HTTP/2 streams per connection, bounding a
/// single client's ability to multiplex a flood of streams.
pub const HTTP2_MAX_CONCURRENT_STREAMS: u32 = 256;

/// The admin listener's header-read deadline and idle keep-alive timeout.
const ADMIN_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(60);

/// Connections the admin listener serves at once. A scraper and a probe need
/// a few; the cap keeps a flood on the port from holding tasks.
const ADMIN_MAX_CONNECTIONS: usize = 64;

/// Room an HTTP/2 header list keeps for the other fields beside one of
/// `max_header_size`.
pub const HTTP2_HEADER_LIST_HEADROOM: usize = 16 * 1024;

/// Apply ingress hardening to a connection builder: a header-read deadline
/// (slowloris defense, doubling as the HTTP/1 idle keep-alive timeout), an
/// HTTP/2 keep-alive probe + timeout, and a per-connection stream cap.
///
/// The header limits are the request's: hyper parses at most
/// `limits.max_headers` HTTP/1 header lines, and an HTTP/2 header list
/// (RFC 9113 counts each field's name, value and 32 bytes) holds at most
/// `limits.max_header_size` plus `HTTP2_HEADER_LIST_HEADROOM`. Both answer
/// 431 beyond.
pub fn configure_conn_builder(
    builder: &mut auto::Builder<TokioExecutor>,
    keepalive: std::time::Duration,
    limits: &RequestLimits,
) {
    let header_list_size = limits
        .max_header_size
        .saturating_add(HTTP2_HEADER_LIST_HEADROOM);
    builder
        .http1()
        // A timer is required for `header_read_timeout` to function.
        .timer(TokioTimer::new())
        .keep_alive(true)
        .header_read_timeout(keepalive)
        .max_headers(limits.max_headers);
    builder
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(Some(std::time::Duration::from_secs(20)))
        .keep_alive_timeout(keepalive)
        .max_concurrent_streams(HTTP2_MAX_CONCURRENT_STREAMS)
        .max_header_list_size(u32::try_from(header_list_size).unwrap_or(u32::MAX));
}

/// Set once the gateway received its shutdown signal: it finishes the
/// requests in flight and accepts no new connection. Both health endpoints
/// answer 503 meanwhile, so a probe reports the instance as going away.
pub static DRAINING: AtomicBool = AtomicBool::new(false);

/// Start the admin HTTP server on an already-bound listener.
///
/// Serves `/health`, `/metrics`, and `/provenance` on a dedicated port. The
/// caller binds, so the port is known before this task is spawned, which is
/// what makes `--admin-bind 127.0.0.1:0` usable.
pub async fn start_admin_server(
    listener: TcpListener,
    state: Arc<AdminState>,
) -> Result<(), String> {
    let addr = listener
        .local_addr()
        .map_err(|e| format!("admin: no local address: {}", e))?;

    // The admin endpoints (/health, /metrics, /provenance) are unauthenticated
    // by design (metrics scraping). /provenance and /metrics expose build and
    // operational metadata, so warn when the port is reachable off-host.
    if !addr.ip().is_loopback() {
        tracing::warn!(
            %addr,
            "admin API (incl. /provenance, /metrics) is bound to a non-loopback \
             address and is UNAUTHENTICATED; restrict it to loopback or place it \
             behind a trusted network boundary"
        );
    }

    // Serves through the drain, so a probe gets the 503 that says the
    // instance is going away; the task ends with the process.
    let connections = Arc::new(tokio::sync::Semaphore::new(ADMIN_MAX_CONNECTIONS));
    loop {
        let result = listener.accept().await;
        // A failed accept is retried after a pause; the admin API
        // keeps serving health and metrics through a descriptor
        // shortage rather than stopping until restart.
        let (stream, _) = match result {
            Ok(conn) => conn,
            Err(e) => {
                tracing::warn!(error = %e, "admin accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(permit) = Arc::clone(&connections).try_acquire_owned() else {
            tracing::warn!("admin connection cap reached; dropping connection");
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            // Held for the connection's lifetime; released on drop.
            let _permit = permit;
            let activity = idle::Activity::new();
            let service_activity = Arc::clone(&activity);
            let service = service_fn(move |req| {
                let state = state.clone();
                let request = service_activity.request();
                async move {
                    let response = handle_request(req, &state);
                    drop(request);
                    response
                }
            });
            let mut builder = auto::Builder::new(TokioExecutor::new());
            configure_conn_builder(&mut builder, ADMIN_KEEPALIVE, &RequestLimits::default());
            let io = TokioIo::new(idle::FirstByteDeadline::new(stream, ADMIN_KEEPALIVE));
            let conn = builder.serve_connection(io, service);
            tokio::pin!(conn);
            // A connection with no request for the keep-alive timeout is
            // closed, so idle ones do not hold the listener's few slots.
            let mut idle_check = tokio::time::interval(idle::check_period(ADMIN_KEEPALIVE));
            let mut closing = false;
            loop {
                tokio::select! {
                    _ = conn.as_mut() => break,
                    _ = idle_check.tick(), if !closing => {
                        if activity.idle_for().is_some_and(|idle| idle >= ADMIN_KEEPALIVE) {
                            closing = true;
                            conn.as_mut().graceful_shutdown();
                        }
                    }
                }
            }
        });
    }
}

fn handle_request(
    req: Request<hyper::body::Incoming>,
    state: &AdminState,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path();
    let method = req.method();

    // A page whose name rebinds to this address names itself.
    let host = req.uri().authority().map(|a| a.as_str()).or_else(|| {
        req.headers()
            .get(hyper::header::HOST)
            .and_then(|h| h.to_str().ok())
    });
    if !crate::client_ip::host_is_local_or_listed(host, &state.allowed_hosts) {
        return Ok(json_response(
            StatusCode::MISDIRECTED_REQUEST,
            r#"{"error":"this listener does not answer for that host"}"#,
        ));
    }

    // HEAD is answered like GET; the server sends no body.
    if method != Method::GET && method != Method::HEAD {
        return Ok(json_response(
            StatusCode::METHOD_NOT_ALLOWED,
            r#"{"error":"method not allowed"}"#,
        ));
    }

    let response = match path {
        "/health" => health_response(state),
        "/metrics" => metrics_response(state),
        "/provenance" => provenance_response(state),
        _ => json_response(StatusCode::NOT_FOUND, r#"{"error":"not found"}"#),
    };

    Ok(response)
}

fn health_response(state: &AdminState) -> Response<Full<Bytes>> {
    if DRAINING.load(Ordering::Relaxed) {
        return json_response(StatusCode::SERVICE_UNAVAILABLE, r#"{"status":"draining"}"#);
    }
    if crate::acme::AWAITING_CERTIFICATE.load(Ordering::Relaxed) {
        return json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"{"status":"awaiting_certificate"}"#,
        );
    }
    let manifest = state.manifest.load();
    let uptime_secs = state.started_at.elapsed().as_secs();

    let body = serde_json::json!({
        "status": "healthy",
        "artifact_version": manifest.barbacane_artifact_version,
        "compiler_version": manifest.compiler_version,
        "routes_count": manifest.routes_count,
        "uptime_secs": uptime_secs,
    });

    json_response(StatusCode::OK, &body.to_string())
}

fn metrics_response(state: &AdminState) -> Response<Full<Bytes>> {
    let body = barbacane_telemetry::prometheus::render_metrics(&state.metrics);

    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", barbacane_telemetry::PROMETHEUS_CONTENT_TYPE)
        .body(Full::new(Bytes::from(body)))
        .expect("valid response")
}

fn provenance_response(state: &AdminState) -> Response<Full<Bytes>> {
    let manifest = state.manifest.load();

    let body = serde_json::json!({
        "artifact_hash": manifest.artifact_hash,
        "compiled_at": manifest.compiled_at,
        "compiler_version": manifest.compiler_version,
        "artifact_version": manifest.barbacane_artifact_version,
        "provenance": manifest.provenance,
        "source_specs": manifest.source_specs.iter().map(|s| {
            serde_json::json!({
                "file": s.file,
                "sha256": s.sha256,
                "type": s.spec_type,
            })
        }).collect::<Vec<_>>(),
        "plugins": manifest.plugins.iter().map(|p| {
            serde_json::json!({
                "name": p.name,
                "version": p.version,
                "sha256": p.sha256,
            })
        }).collect::<Vec<_>>(),
        "drift_detected": state.drift_detected.load(Ordering::Relaxed),
    });

    json_response(StatusCode::OK, &body.to_string())
}

fn json_response(status: StatusCode, body: &str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
        .expect("valid response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::collections::BTreeMap;

    async fn extract_body(response: Response<Full<Bytes>>) -> String {
        let collected = response.into_body().collect().await.expect("collect body");
        String::from_utf8(collected.to_bytes().to_vec()).expect("valid utf8")
    }

    fn test_manifest() -> Manifest {
        Manifest {
            barbacane_artifact_version: 2,
            compiled_at: "2026-03-01T00:00:00Z".to_string(),
            compiler_version: "0.2.1".to_string(),
            source_specs: vec![barbacane_compiler::SourceSpec {
                file: "petstore.yaml".to_string(),
                sha256: "abc123".to_string(),
                spec_type: "openapi".to_string(),
                version: "3.0.3".to_string(),
            }],
            routes_count: 5,
            checksums: BTreeMap::from([("routes.json".to_string(), "sha256:def456".to_string())]),
            plugins: vec![],
            artifact_hash: "sha256:combined123".to_string(),
            provenance: barbacane_compiler::Provenance {
                commit: Some("abc123def".to_string()),
                source: Some("ci/github-actions".to_string()),
            },
            waf: Default::default(),
            signature: None,
            signing_public_key: None,
            capabilities_enforced: false,
        }
    }

    fn test_state() -> Arc<AdminState> {
        Arc::new(AdminState {
            manifest: Arc::new(ArcSwap::new(Arc::new(test_manifest()))),
            metrics: Arc::new(MetricsRegistry::new()),
            drift_detected: Arc::new(AtomicBool::new(false)),
            started_at: Instant::now(),
            allowed_hosts: Vec::new(),
        })
    }

    #[test]
    fn test_health_returns_200() {
        let state = test_state();
        let response = health_response(&state);
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_provenance_response_contains_hash() {
        let state = test_state();
        let response = provenance_response(&state);
        assert_eq!(response.status(), StatusCode::OK);

        let body = extract_body(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).expect("valid json");

        assert_eq!(json["artifact_hash"], "sha256:combined123");
        assert_eq!(json["provenance"]["commit"], "abc123def");
        assert_eq!(json["provenance"]["source"], "ci/github-actions");
        assert_eq!(json["drift_detected"], false);
        assert_eq!(json["source_specs"][0]["file"], "petstore.yaml");
    }

    #[tokio::test]
    async fn test_provenance_reflects_drift() {
        let state = test_state();
        state.drift_detected.store(true, Ordering::Relaxed);

        let response = provenance_response(&state);
        let body = extract_body(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).expect("valid json");

        assert_eq!(json["drift_detected"], true);
    }

    #[test]
    fn test_metrics_returns_200() {
        let state = test_state();
        let response = metrics_response(&state);
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_health_contains_expected_fields() {
        let state = test_state();
        let response = health_response(&state);
        let body = extract_body(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).expect("valid json");

        assert_eq!(json["status"], "healthy");
        assert_eq!(json["artifact_version"], 2);
        assert_eq!(json["compiler_version"], "0.2.1");
        assert_eq!(json["routes_count"], 5);
        assert!(json["uptime_secs"].is_u64());
    }

    #[test]
    fn test_not_found_response() {
        let response = json_response(StatusCode::NOT_FOUND, r#"{"error":"not found"}"#);
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn test_method_not_allowed_response() {
        let response = json_response(
            StatusCode::METHOD_NOT_ALLOWED,
            r#"{"error":"method not allowed"}"#,
        );
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn test_provenance_without_provenance_metadata() {
        let manifest = Manifest {
            barbacane_artifact_version: 2,
            compiled_at: "2026-03-01T00:00:00Z".to_string(),
            compiler_version: "0.2.1".to_string(),
            source_specs: vec![],
            routes_count: 0,
            checksums: BTreeMap::new(),
            plugins: vec![],
            artifact_hash: "sha256:test".to_string(),
            provenance: barbacane_compiler::Provenance::default(),
            waf: Default::default(),
            signature: None,
            signing_public_key: None,
            capabilities_enforced: false,
        };
        let state = Arc::new(AdminState {
            manifest: Arc::new(ArcSwap::new(Arc::new(manifest))),
            metrics: Arc::new(MetricsRegistry::new()),
            drift_detected: Arc::new(AtomicBool::new(false)),
            started_at: Instant::now(),
            allowed_hosts: Vec::new(),
        });

        let response = provenance_response(&state);
        let body = extract_body(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).expect("valid json");

        assert!(json["provenance"]["commit"].is_null());
        assert!(json["provenance"]["source"].is_null());
        assert_eq!(json["source_specs"].as_array().unwrap().len(), 0);
        assert_eq!(json["plugins"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn test_provenance_with_plugins() {
        let manifest = Manifest {
            barbacane_artifact_version: 2,
            compiled_at: "2026-03-01T00:00:00Z".to_string(),
            compiler_version: "0.2.1".to_string(),
            source_specs: vec![],
            routes_count: 0,
            checksums: BTreeMap::new(),
            plugins: vec![barbacane_compiler::BundledPlugin {
                name: "rate-limit".to_string(),
                version: "1.0.0".to_string(),
                plugin_type: "middleware".to_string(),
                wasm_path: "plugins/rate-limit.wasm".to_string(),
                sha256: "sha256:plugin_hash".to_string(),
                capabilities: barbacane_compiler::PluginCapabilities::default(),
            }],
            artifact_hash: "sha256:test".to_string(),
            provenance: barbacane_compiler::Provenance::default(),
            waf: Default::default(),
            signature: None,
            signing_public_key: None,
            capabilities_enforced: false,
        };
        let state = Arc::new(AdminState {
            manifest: Arc::new(ArcSwap::new(Arc::new(manifest))),
            metrics: Arc::new(MetricsRegistry::new()),
            drift_detected: Arc::new(AtomicBool::new(false)),
            started_at: Instant::now(),
            allowed_hosts: Vec::new(),
        });

        let response = provenance_response(&state);
        let body = extract_body(response).await;
        let json: serde_json::Value = serde_json::from_str(&body).expect("valid json");

        let plugins = json["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0]["name"], "rate-limit");
        assert_eq!(plugins[0]["version"], "1.0.0");
        assert_eq!(plugins[0]["sha256"], "sha256:plugin_hash");
    }

    /// The body is OpenMetrics text, so the content type says so.
    #[test]
    fn the_metrics_content_type_is_openmetrics() {
        let state = test_state();
        let response = metrics_response(&state);
        let ct = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(
            ct,
            "application/openmetrics-text; version=1.0.0; charset=utf-8"
        );
    }
}
