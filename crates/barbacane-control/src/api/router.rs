//! Axum router configuration.

use std::sync::Arc;

use axum::{
    extract::DefaultBodyLimit,
    http::{header, HeaderValue, Method, StatusCode},
    response::{Html, IntoResponse},
    routing::{delete, get, patch, post, put},
    Router,
};
use sqlx::PgPool;
use tokio::sync::mpsc;
use tower_http::{
    cors::{AllowOrigin, CorsLayer},
    trace::TraceLayer,
};
use uuid::Uuid;

use super::auth::{require_admin, require_metrics_reader, AdminAuth};
use super::ws::ConnectionManager;
use super::{
    api_keys, artifacts, compilations, data_planes, health, init, operations, plugins,
    project_plugins, projects, specs, ws,
};

/// OpenAPI spec content embedded at compile time.
const OPENAPI_SPEC: &str = include_str!("../../openapi.yaml");

/// Body-size ceiling for ordinary JSON API requests. Bounds how much a caller
/// can make the control plane buffer in memory per request.
const MAX_JSON_BODY: usize = 1024 * 1024; // 1 MiB

/// Body-size ceiling for file uploads (spec documents, WASM plugins). Larger
/// than the JSON limit to accommodate real plugin binaries, but still bounded.
const MAX_UPLOAD_BODY: usize = 32 * 1024 * 1024; // 32 MiB

/// Shared application state.
#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    /// Channel to send compilation job IDs to the worker.
    pub compilation_tx: Option<mpsc::Sender<Uuid>>,
    /// WebSocket connection manager for data planes.
    pub connection_manager: Arc<ConnectionManager>,
    /// The admin credential, for the routes that also take a data-plane key.
    pub admin_auth: AdminAuth,
    /// The readiness probe's cached answer.
    pub readiness: Arc<health::Readiness>,
}

/// Handler to serve the OpenAPI specification.
async fn openapi_spec() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/yaml")],
        OPENAPI_SPEC,
    )
}

/// Whether a request gets a line in the request log: every request that
/// changes something, and the reads that hand out a project's data (a spec's
/// source, an artifact, the deployment, the API keys).
fn audited(method: &Method, path: &str) -> bool {
    if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return true;
    }
    if *method == Method::OPTIONS {
        return false;
    }
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(
        segments.as_slice(),
        ["specs", _, "content"]
            | ["artifacts", _, "download"]
            | ["projects", _, "deployment"]
            | ["projects", _, "api-keys"]
    )
}

/// One line at INFO for each audited request: method, path, status and the
/// credential it authenticated with (`none` when refused). Other reads and
/// probes stay at the tracing layer's debug level.
async fn log_requests(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let response = next.run(req).await;
    if audited(&method, &path) {
        let actor = response
            .extensions()
            .get::<super::auth::Actor>()
            .map_or_else(|| "none".to_string(), ToString::to_string);
        tracing::info!(
            %method,
            %path,
            status = response.status().as_u16(),
            actor,
            "control plane request"
        );
    }
    response
}

/// Count each routed request under its route template.
async fn count_requests(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let method = req.method().to_string();
    let route = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map_or_else(String::new, |p| p.as_str().to_string());
    let response = next.run(req).await;
    crate::metrics::metrics().request(&method, &route, response.status().as_u16());
    response
}

/// GET /metrics: the exposition, in OpenMetrics text.
async fn prometheus_metrics(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
        )],
        crate::metrics::metrics().render(state.connection_manager.connected()),
    )
}

/// The Scalar API reference bundle `/docs` loads: one exact version, which the
/// browser runs only if it matches [`SCALAR_INTEGRITY`].
const SCALAR_BUNDLE: &str =
    "https://cdn.jsdelivr.net/npm/@scalar/api-reference@1.85.0/dist/browser/standalone.js";

/// Subresource integrity of [`SCALAR_BUNDLE`]: the SHA-384 of the file in the
/// npm package, which jsdelivr serves unchanged.
const SCALAR_INTEGRITY: &str =
    "sha384-AFQZ3EtrUL5WZ6bmH4IJDGTnipFpTk1ot4TwMFuHfnV6KGSF31Q2aXGNuyhu0nNZ";

/// Handler to serve the Scalar API documentation UI. The page is where an
/// operator enters the admin token, so it runs no script but the pinned
/// bundle and its own initializer, and sends no referrer to the CDN.
async fn api_docs() -> Html<String> {
    let config = serde_json::json!({
        "spec": {
            "url": "/openapi"
        },
        "theme": "purple",
        "layout": "modern",
        "hideModels": false,
        "hideDownloadButton": false
    });

    Html(format!(
        r#"<!doctype html>
<html>
  <head>
    <title>Barbacane control plane API</title>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
  </head>
  <body>
    <div id="app"></div>
    <script src="{SCALAR_BUNDLE}" integrity="{SCALAR_INTEGRITY}" crossorigin="anonymous" referrerpolicy="no-referrer"></script>
    <script>Scalar.createApiReference('#app', {config})</script>
  </body>
</html>
"#
    ))
}

/// Build a CORS layer from the `BARBACANE_CONTROL_ALLOWED_ORIGINS` environment
/// variable (a comma-separated allowlist of origins). When unset or empty, no
/// cross-origin requests are permitted — the admin API is same-origin by
/// default. Credentials are never combined with a wildcard origin.
fn cors_layer() -> CorsLayer {
    let origins: Vec<HeaderValue> = std::env::var("BARBACANE_CONTROL_ALLOWED_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| HeaderValue::from_str(s).ok())
        .collect();

    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
}

/// Create the API router with all routes.
///
/// `admin_auth` is enforced on every route except `/health`, `/ready` and the data-plane
/// WebSocket (`/ws/data-plane`), which authenticates with its own per-data-plane
/// API key.
pub fn create_router(
    pool: PgPool,
    compilation_tx: Option<mpsc::Sender<Uuid>>,
    connection_manager: Arc<ConnectionManager>,
    admin_auth: AdminAuth,
) -> Router {
    let state = AppState {
        pool,
        compilation_tx,
        connection_manager,
        admin_auth: admin_auth.clone(),
        readiness: Arc::new(health::Readiness::default()),
    };

    // Public routes: liveness and readiness, the API's description and docs
    // page, and the data-plane WebSocket (which performs its own API-key
    // authentication inside the handler). The artifact download
    // and the project's deployment authenticate in their handlers too: the
    // admin token, or the data-plane key of the project, since a data plane
    // fetches what `deploy` publishes with its own key.
    let public = Router::new()
        .route("/health", get(health::health_check))
        .route("/ready", get(health::readiness_check))
        // The API's own description and its browsable page carry no data.
        .route("/openapi", get(openapi_spec))
        .route("/docs", get(api_docs))
        // WebSocket for data plane connections
        .route("/ws/data-plane", get(ws::ws_handler))
        .route(
            "/artifacts/{id}/download",
            get(artifacts::download_artifact),
        )
        .route("/projects/{id}/deployment", get(artifacts::get_deployment))
        .route_layer(axum::middleware::from_fn(count_requests));

    // `/metrics`: the admin token, or the metrics token, which reads nothing
    // else.
    let metrics = Router::new()
        .route("/metrics", get(prometheus_metrics))
        .layer(axum::middleware::from_fn_with_state(
            admin_auth.clone(),
            require_metrics_reader,
        ))
        .route_layer(axum::middleware::from_fn(count_requests));

    // Protected routes: everything else requires the admin bearer token.
    let protected = Router::new()
        // Init
        .route("/init", post(init::init_project))
        // Specs
        .route(
            "/specs",
            post(specs::upload_spec).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY)),
        )
        .route("/specs", get(specs::list_specs))
        .route("/specs/{id}", get(specs::get_spec))
        .route("/specs/{id}", delete(specs::delete_spec))
        .route("/specs/{id}/history", get(specs::get_spec_history))
        .route("/specs/{id}/content", get(specs::download_spec_content))
        .route("/specs/{id}/compliance", get(specs::get_spec_compliance))
        .route("/specs/{id}/compile", post(compilations::start_compilation))
        .route(
            "/specs/{id}/compilations",
            get(compilations::list_spec_compilations),
        )
        // Plugins
        .route(
            "/plugins",
            post(plugins::register_plugin).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY)),
        )
        .route("/plugins", get(plugins::list_plugins))
        .route("/plugins/{name}", get(plugins::list_plugin_versions))
        .route("/plugins/{name}/{version}", get(plugins::get_plugin))
        .route("/plugins/{name}/{version}", delete(plugins::delete_plugin))
        .route(
            "/plugins/{name}/{version}/download",
            get(plugins::download_plugin),
        )
        // Artifacts
        .route("/artifacts", get(artifacts::list_artifacts))
        .route("/artifacts/{id}", get(artifacts::get_artifact))
        .route("/artifacts/{id}", delete(artifacts::delete_artifact))
        // Spec operations (plugin bindings)
        .route(
            "/specs/{id}/operations",
            patch(operations::patch_spec_operations),
        )
        // Compilations
        .route("/compilations/{id}", get(compilations::get_compilation))
        .route(
            "/compilations/{id}",
            delete(compilations::delete_compilation),
        )
        // Projects
        .route("/projects", post(projects::create_project))
        .route("/projects", get(projects::list_projects))
        .route("/projects/{id}", get(projects::get_project))
        .route("/projects/{id}", put(projects::update_project))
        .route("/projects/{id}", delete(projects::delete_project))
        // Project specs
        .route("/projects/{id}/specs", get(projects::list_project_specs))
        .route(
            "/projects/{id}/specs",
            post(projects::upload_spec_to_project).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY)),
        )
        // Project plugins
        .route(
            "/projects/{id}/plugins",
            get(project_plugins::list_project_plugins),
        )
        .route(
            "/projects/{id}/plugins",
            post(project_plugins::add_plugin_to_project),
        )
        .route(
            "/projects/{id}/plugins/{name}",
            put(project_plugins::update_project_plugin),
        )
        .route(
            "/projects/{id}/plugins/{name}",
            delete(project_plugins::remove_plugin_from_project),
        )
        // Project operations (plugin bindings across all specs)
        .route(
            "/projects/{id}/operations",
            get(operations::get_project_operations),
        )
        // Project compilations and artifacts
        .route(
            "/projects/{id}/compilations",
            get(projects::list_project_compilations),
        )
        .route(
            "/projects/{id}/artifacts",
            get(projects::list_project_artifacts),
        )
        // Project API keys
        .route("/projects/{id}/api-keys", post(api_keys::create_api_key))
        .route("/projects/{id}/api-keys", get(api_keys::list_api_keys))
        .route(
            "/projects/{id}/api-keys/{key_id}",
            delete(api_keys::revoke_api_key),
        )
        // Project data planes
        .route(
            "/projects/{id}/data-planes",
            get(data_planes::list_data_planes),
        )
        .route(
            "/projects/{id}/data-planes/{dp_id}",
            get(data_planes::get_data_plane),
        )
        .route(
            "/projects/{id}/data-planes/{dp_id}",
            delete(data_planes::disconnect_data_plane),
        )
        .route(
            "/projects/{id}/deploy",
            post(data_planes::deploy_to_data_planes),
        )
        // Admin authentication on every protected route.
        .layer(axum::middleware::from_fn_with_state(
            admin_auth,
            require_admin,
        ))
        .route_layer(axum::middleware::from_fn(count_requests));

    Router::new()
        .merge(public)
        .merge(metrics)
        .merge(protected)
        // Default request-body ceiling for all routes (upload routes opt into a
        // larger limit via their own inner DefaultBodyLimit layer).
        .layer(DefaultBodyLimit::max(MAX_JSON_BODY))
        .layer(axum::middleware::map_response(
            crate::error::problem_json_errors,
        ))
        // Middleware applied to all routes
        .layer(TraceLayer::new_for_http())
        .layer(axum::middleware::from_fn(log_requests))
        .layer(cors_layer())
        .with_state(state)
}

#[cfg(test)]
mod audit_tests {
    use axum::http::Method;

    use super::audited;

    #[test]
    fn mutations_and_reads_of_a_projects_data_are_audited() {
        let id = "0b7c6f2e-8d5a-4c1e-9f3b-2a6d8e4c1b9f";
        for (method, path) in [
            (Method::POST, "/projects".to_string()),
            (Method::DELETE, format!("/artifacts/{id}")),
            (Method::GET, format!("/specs/{id}/content")),
            (Method::HEAD, format!("/specs/{id}/content")),
            (Method::GET, format!("/artifacts/{id}/download")),
            (Method::GET, format!("/projects/{id}/deployment")),
            (Method::GET, format!("/projects/{id}/api-keys")),
        ] {
            assert!(audited(&method, &path), "{method} {path}");
        }
        for (method, path) in [
            (Method::GET, "/health".to_string()),
            (Method::GET, "/projects".to_string()),
            (Method::GET, format!("/specs/{id}")),
            (Method::GET, format!("/artifacts/{id}")),
            (Method::OPTIONS, format!("/specs/{id}/content")),
        ] {
            assert!(!audited(&method, &path), "{method} {path}");
        }
    }
}
