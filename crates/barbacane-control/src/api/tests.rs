//! Integration tests for the control plane REST API.
//!
//! Tests use `tower::ServiceExt::oneshot()` to drive the axum router in-process,
//! with a real PostgreSQL connection ([`crate::api::test_pool`]: a local run
//! skips without one, a CI run fails). Set `DATABASE_URL` to run them:
//!
//! ```text
//! DATABASE_URL=postgres://barbacane:barbacane@localhost:5432/barbacane \
//!   cargo test -p barbacane-control
//! ```
//!
//! Tests skip gracefully when the database is not reachable.

use std::sync::Arc;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    response::Response,
    Router,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Test harness
// ---------------------------------------------------------------------------

/// Build the control-plane router connected to the test database
/// ([`crate::api::test_pool`]: skipped locally without one, failed under CI).
async fn make_app() -> Option<Router> {
    let pool = crate::api::test_pool().await?;

    let conn_mgr = Arc::new(crate::api::ConnectionManager::new());
    Some(crate::api::create_router(
        pool,
        None,
        conn_mgr,
        crate::api::AdminAuth::Disabled,
    ))
}

/// The router and its pool, for tests that also query the database
/// ([`crate::api::test_pool`]).
async fn make_app_with_pool() -> Option<(Router, sqlx::PgPool)> {
    let pool = crate::api::test_pool().await?;
    let conn_mgr = Arc::new(crate::api::ConnectionManager::new());
    let app = crate::api::create_router(
        pool.clone(),
        None,
        conn_mgr,
        crate::api::AdminAuth::Disabled,
    );
    Some((app, pool))
}

/// Build the control-plane router with a pool that never connects: for the
/// routes that answer before any query.
fn make_app_without_db() -> Router {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_secs(1))
        .connect_lazy("postgres://nobody@127.0.0.1:1/unreachable")
        .expect("a lazy pool needs no server");
    let conn_mgr = Arc::new(crate::api::ConnectionManager::new());
    crate::api::create_router(pool, None, conn_mgr, crate::api::AdminAuth::Disabled)
}

/// Send one request through the router and return the status + body bytes.
/// The response is checked against what `openapi.yaml` says the operation
/// answers with that status.
async fn send(app: Router, req: Request<Body>) -> (StatusCode, bytes::Bytes) {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let resp: Response = app.oneshot(req).await.expect("router returned error");
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("body collect failed")
        .to_bytes();
    assert_matches_spec(&method, &path, status, &body);
    (status, body)
}

/// The API's contract.
static SPEC: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
    barbacane_compiler::yaml::from_str(include_str!("../../openapi.yaml"))
        .expect("openapi.yaml parses")
});

/// The spec's operation for `method` and a concrete `path`, with its path
/// template.
fn spec_operation(method: &Method, path: &str) -> Option<(&'static str, &'static Value)> {
    let segments: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    let paths = SPEC["paths"].as_object()?;
    paths.iter().find_map(|(template, item)| {
        let parts: Vec<&str> = template.split('/').collect();
        let matches = parts.len() == segments.len()
            && parts
                .iter()
                .zip(&segments)
                .all(|(t, s)| t.starts_with('{') || t == s);
        let operation = item.get(method.as_str().to_ascii_lowercase())?;
        matches.then_some((template.as_str(), operation))
    })
}

/// Fail unless the response is one the spec describes for this operation and
/// status, with a body its schema accepts.
fn assert_matches_spec(method: &Method, path: &str, status: StatusCode, body: &bytes::Bytes) {
    let (template, operation) = spec_operation(method, path)
        .unwrap_or_else(|| panic!("{method} {path} is not in openapi.yaml"));
    let responses = &operation["responses"];
    let mut response = responses
        .get(status.as_str())
        .or_else(|| responses.get("default"))
        .unwrap_or_else(|| panic!("openapi.yaml gives {method} {template} no {status} response"));
    if let Some(reference) = response["$ref"].as_str() {
        let name = reference.trim_start_matches("#/components/responses/");
        response = &SPEC["components"]["responses"][name];
    }
    let Some(schema) = ["application/json", "application/problem+json"]
        .iter()
        .find_map(|media| response["content"][media].get("schema"))
    else {
        // No JSON body described: a 204, or a download.
        return;
    };

    let instance: Value = serde_json::from_slice(body)
        .unwrap_or_else(|e| panic!("{method} {path} {status}: the body is not JSON: {e}"));
    let mut root = schema.clone();
    if let Value::Object(map) = &mut root {
        map.insert("components".to_string(), SPEC["components"].clone());
    }
    let validator = jsonschema::validator_for(&root).unwrap_or_else(|e| {
        panic!("the schema of {method} {template} {status} does not compile: {e}")
    });
    let errors: Vec<String> = validator
        .iter_errors(&instance)
        .map(|e| format!("{} at {}", e, e.instance_path))
        .collect();
    assert!(
        errors.is_empty(),
        "{method} {path} {status} does not match openapi.yaml: {errors:?}\n{instance}"
    );
}

/// Parse body bytes as JSON.
fn json_body(body: &bytes::Bytes) -> Value {
    serde_json::from_slice(body).expect("response is not valid JSON")
}

/// Build a JSON request.
fn json_req(method: Method, uri: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_string(&body).unwrap()))
        .unwrap()
}

/// Build a request with no body.
fn empty_req(method: Method, uri: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

// ---------------------------------------------------------------------------
// Health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_is_liveness_and_needs_no_database() {
    let (status, body) = send(make_app_without_db(), empty_req(Method::GET, "/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["status"], "healthy");
}

/// A made-up method on a public route is counted as `OTHER`: a client
/// without a token cannot add label values to the request metric.
#[tokio::test]
async fn a_made_up_method_adds_no_metric_label() {
    let method = Method::from_bytes(b"PURGE7F3A").unwrap();
    let response = make_app_without_db()
        .oneshot(empty_req(method, "/health"))
        .await
        .expect("router");
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let text = crate::metrics::metrics().render(0);
    assert!(!text.contains("PURGE7F3A"), "{text}");
    assert!(text.contains(r#"method="OTHER",route="/health""#), "{text}");
}

#[tokio::test]
async fn ready_is_503_without_a_database() {
    let (status, body) = send(make_app_without_db(), empty_req(Method::GET, "/ready")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json_body(&body)["status"], "unavailable");
}

#[tokio::test]
async fn ready_is_200_with_a_database() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let (status, body) = send(app, empty_req(Method::GET, "/ready")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["status"], "ready");
}

#[tokio::test]
async fn health_check_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let (status, body) = send(app, empty_req(Method::GET, "/health")).await;
    assert_eq!(status, StatusCode::OK);
    let j = json_body(&body);
    assert_eq!(j["status"], "healthy");
    assert!(j["version"].is_string());
}

// ---------------------------------------------------------------------------
// Project CRUD
// ---------------------------------------------------------------------------

fn unique_project_name() -> String {
    format!("test-project-{}", Uuid::new_v4().simple())
}

#[tokio::test]
async fn project_create_returns_201() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let name = unique_project_name();
    let (status, body) = send(
        app,
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let j = json_body(&body);
    assert!(j["id"].is_string());
    assert_eq!(j["name"], name);
}

#[tokio::test]
async fn project_get_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let name = unique_project_name();

    // Create
    let (_, create_body) = send(
        app.clone(),
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    let id = json_body(&create_body)["id"].as_str().unwrap().to_string();

    // Get
    let (status, body) = send(app, empty_req(Method::GET, &format!("/projects/{}", id))).await;
    assert_eq!(status, StatusCode::OK);
    let j = json_body(&body);
    assert_eq!(j["id"].as_str().unwrap(), id);
    assert_eq!(j["name"], name);
}

#[tokio::test]
async fn project_list_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let (status, body) = send(app, empty_req(Method::GET, "/projects")).await;
    assert_eq!(status, StatusCode::OK);
    let j = json_body(&body);
    assert!(j.is_array(), "expected array, got: {}", j);
}

#[tokio::test]
async fn project_update_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let name = unique_project_name();

    let (_, create_body) = send(
        app.clone(),
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    let id = json_body(&create_body)["id"].as_str().unwrap().to_string();

    let (status, body) = send(
        app.clone(),
        json_req(
            Method::PUT,
            &format!("/projects/{}", id),
            json!({"description": "updated description"}),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let j = json_body(&body);
    assert_eq!(j["description"], "updated description");

    let uri = format!("/projects/{id}");
    let (status, body) = send(
        app.clone(),
        json_req(
            Method::PUT,
            &uri,
            json!({"name": format!("{name}-renamed")}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["description"],
        "updated description",
        "a field left out keeps its value"
    );

    let (status, body) = send(
        app,
        json_req(Method::PUT, &uri, json!({"description": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["description"],
        Value::Null,
        "null clears it"
    );
}

#[tokio::test]
async fn project_delete_returns_204() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let name = unique_project_name();

    let (_, create_body) = send(
        app.clone(),
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    let id = json_body(&create_body)["id"].as_str().unwrap().to_string();

    // Delete
    let (status, _) = send(
        app.clone(),
        empty_req(Method::DELETE, &format!("/projects/{}", id)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Confirm gone
    let (status, _) = send(app, empty_req(Method::GET, &format!("/projects/{}", id))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn project_not_found_returns_404() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let fake_id = Uuid::new_v4();
    let (status, body) = send(
        app,
        empty_req(Method::GET, &format!("/projects/{}", fake_id)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let j = json_body(&body);
    assert_eq!(j["status"], 404);
    assert!(j["title"].is_string());
    assert!(j["type"].is_string());
}

#[tokio::test]
async fn project_duplicate_name_returns_409() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let name = unique_project_name();

    let (s1, _) = send(
        app.clone(),
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    assert_eq!(s1, StatusCode::CREATED);

    let (s2, body) = send(
        app,
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    assert_eq!(
        s2,
        StatusCode::CONFLICT,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let j = json_body(&body);
    assert_eq!(j["status"], 409);
}

// ---------------------------------------------------------------------------
// API Keys
// ---------------------------------------------------------------------------

/// Create a project and return its ID string.
async fn create_project(app: Router, name: &str) -> String {
    let (status, body) = send(
        app,
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "create_project failed: {}",
        String::from_utf8_lossy(&body)
    );
    json_body(&body)["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn api_key_create_returns_201() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let project_id = create_project(app.clone(), &unique_project_name()).await;

    let (status, body) = send(
        app,
        json_req(
            Method::POST,
            &format!("/projects/{}/api-keys", project_id),
            json!({"name": "test-key"}),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let j = json_body(&body);
    assert!(j["id"].is_string());
    // Full key is returned once on creation
    let key = j["key"].as_str().expect("key field must be present");
    assert!(
        key.starts_with("bbk_"),
        "expected bbk_ prefix, got: {}",
        key
    );
}

#[tokio::test]
async fn api_key_list_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let project_id = create_project(app.clone(), &unique_project_name()).await;

    // Create one key
    send(
        app.clone(),
        json_req(
            Method::POST,
            &format!("/projects/{}/api-keys", project_id),
            json!({"name": "list-test-key"}),
        ),
    )
    .await;

    let (status, body) = send(
        app,
        empty_req(Method::GET, &format!("/projects/{}/api-keys", project_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let j = json_body(&body);
    assert!(j.is_array());
    assert!(
        !j.as_array().unwrap().is_empty(),
        "expected at least one key"
    );
    // Full key is NOT returned in list — only prefix
    assert!(
        j[0]["key"].is_null() || !j[0].as_object().unwrap().contains_key("key"),
        "full key should not appear in list response"
    );
}

/// Revoking a key answers `204`, and the key is refused at once: it reads its
/// project's deployment (`404`, none is deployed) before and gets `401` after.
#[tokio::test]
async fn revoking_an_api_key_refuses_it_at_once() {
    let Some(pool) = crate::api::test_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let app = crate::api::create_router(
        pool.clone(),
        None,
        Arc::new(crate::api::ConnectionManager::new()),
        crate::api::AdminAuth::from_tokens(ADMIN_TOKEN, None),
    );
    let project_id = crate::db::ProjectsRepository::new(pool)
        .create(crate::db::NewProject {
            name: unique_project_name(),
            description: None,
        })
        .await
        .unwrap()
        .id;

    let (status, key_body) = send(
        app.clone(),
        bearer_req(
            Method::POST,
            &format!("/projects/{project_id}/api-keys"),
            ADMIN_TOKEN,
            Some(json!({"name": "revoke-test-key"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created = json_body(&key_body);
    let key_id = created["id"].as_str().unwrap().to_string();
    let key = created["key"].as_str().unwrap().to_string();

    let deployment = format!("/projects/{project_id}/deployment");
    let (status, _) = send(
        app.clone(),
        bearer_req(Method::GET, &deployment, &key, None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "the key authenticates");

    let (status, _) = send(
        app.clone(),
        bearer_req(
            Method::DELETE,
            &format!("/projects/{project_id}/api-keys/{key_id}"),
            ADMIN_TOKEN,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = send(app, bearer_req(Method::GET, &deployment, &key, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a revoked key is refused");
}

/// A data-plane key's reads of its project's deployment and artifacts are
/// logged under the key, also when nothing is found; another credential's are
/// not attributed to it.
#[tokio::test]
async fn a_data_plane_keys_reads_name_the_key() {
    use crate::api::auth::Actor;
    let Some(pool) = crate::api::test_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let app = crate::api::create_router(
        pool.clone(),
        None,
        Arc::new(crate::api::ConnectionManager::new()),
        crate::api::AdminAuth::from_tokens(ADMIN_TOKEN, None),
    );
    let project_id = crate::db::ProjectsRepository::new(pool)
        .create(crate::db::NewProject {
            name: unique_project_name(),
            description: None,
        })
        .await
        .unwrap()
        .id;
    let (status, key_body) = send(
        app.clone(),
        bearer_req(
            Method::POST,
            &format!("/projects/{project_id}/api-keys"),
            ADMIN_TOKEN,
            Some(json!({"name": "audited-reader"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let created = json_body(&key_body);
    let key_id: uuid::Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let key = created["key"].as_str().unwrap().to_string();

    let reads = [
        format!("/projects/{project_id}/deployment"),
        format!("/artifacts/{}/download", uuid::Uuid::new_v4()),
    ];
    for path in &reads {
        let response = app
            .clone()
            .oneshot(bearer_req(Method::GET, path, &key, None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            response.extensions().get::<Actor>().copied(),
            Some(Actor::DataPlaneKey(key_id)),
            "{path}"
        );
        let response = app
            .clone()
            .oneshot(bearer_req(Method::GET, path, ADMIN_TOKEN, None))
            .await
            .unwrap();
        assert_eq!(
            response.extensions().get::<Actor>().copied(),
            Some(Actor::Admin),
            "{path}"
        );
        let response = app
            .clone()
            .oneshot(bearer_req(Method::GET, path, "not-a-key", None))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(response.extensions().get::<Actor>(), None, "{path}");
    }
}

// ---------------------------------------------------------------------------
// Read-only list endpoints
// ---------------------------------------------------------------------------

#[tokio::test]
async fn plugins_list_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let (status, body) = send(app, empty_req(Method::GET, "/plugins")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body).is_array());
}

#[tokio::test]
async fn data_planes_list_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let project_id = create_project(app.clone(), &unique_project_name()).await;

    let (status, body) = send(
        app,
        empty_req(
            Method::GET,
            &format!("/projects/{}/data-planes", project_id),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let j = json_body(&body);
    assert!(j.is_array());
    assert!(
        j.as_array().unwrap().is_empty(),
        "new project should have no data planes"
    );
}

#[tokio::test]
async fn data_planes_nonexistent_project_returns_404() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let fake_id = Uuid::new_v4();
    let (status, _) = send(
        app,
        empty_req(Method::GET, &format!("/projects/{}/data-planes", fake_id)),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn artifacts_list_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let (status, body) = send(app, empty_req(Method::GET, "/artifacts")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body).is_array());
}

// ---------------------------------------------------------------------------
// Error format (RFC 9457 Problem Details)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn not_found_is_rfc9457_problem_details() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let (status, body) = send(
        app,
        empty_req(Method::GET, &format!("/projects/{}", Uuid::new_v4())),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let j = json_body(&body);
    assert_eq!(j["status"], 404, "missing 'status' field");
    assert!(j["title"].is_string(), "missing 'title' field");
    assert!(
        j["type"].as_str().unwrap_or("").starts_with("urn:"),
        "type must be a URN, got: {}",
        j["type"]
    );
}

#[tokio::test]
async fn conflict_is_rfc9457_problem_details() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let name = unique_project_name();
    send(
        app.clone(),
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    let (status, body) = send(
        app,
        json_req(Method::POST, "/projects", json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let j = json_body(&body);
    assert_eq!(j["status"], 409, "missing 'status' field");
    assert!(j["title"].is_string(), "missing 'title' field");
    assert!(
        j["type"].as_str().unwrap_or("").starts_with("urn:"),
        "type must be a URN, got: {}",
        j["type"]
    );
}

#[tokio::test]
async fn project_specs_list_returns_200() {
    let app = match make_app().await {
        Some(a) => a,
        None => {
            eprintln!("skip: database not available");
            return;
        }
    };
    let project_id = create_project(app.clone(), &unique_project_name()).await;

    let (status, body) = send(
        app,
        empty_req(Method::GET, &format!("/projects/{}/specs", project_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(json_body(&body).is_array());
}

// ---------------------------------------------------------------------------
// Project specs, operations, compilations, artifacts
// ---------------------------------------------------------------------------

const PROJECT_SPEC: &str = r#"openapi: "3.1.0"
info:
  title: Contract Test API
  version: "1.0.0"
x-barbacane-middlewares:
  - name: cors
    config:
      allowed_origins: ["https://app.example.com"]
paths:
  /items:
    get:
      operationId: listItems
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
      responses:
        "200":
          description: ok
"#;

/// A `multipart/form-data` request carrying `content` as the `file` field.
fn multipart_req(uri: &str, filename: &str, content: &str) -> Request<Body> {
    let boundary = "barbacane-test-boundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/yaml\r\n\r\n{content}\r\n--{boundary}--\r\n"
    );
    Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn a_project_spec_is_listed_with_its_operations_which_can_be_patched() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let project_id = create_project(app.clone(), &unique_project_name()).await;

    let (status, body) = send(
        app.clone(),
        multipart_req(
            &format!("/projects/{project_id}/specs"),
            "api.yaml",
            PROJECT_SPEC,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{}", json_body(&body));
    let spec_id = json_body(&body)["id"]
        .as_str()
        .expect("spec id")
        .to_string();

    let (status, body) = send(
        app.clone(),
        empty_req(Method::GET, &format!("/projects/{project_id}/specs")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body).as_array().map(Vec::len), Some(1));

    let (status, body) = send(
        app.clone(),
        empty_req(Method::GET, &format!("/projects/{project_id}/operations")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let operations = json_body(&body);
    assert_eq!(
        operations["specs"][0]["global_middlewares"][0]["name"],
        "cors"
    );
    assert_eq!(operations["specs"][0]["operations"][0]["path"], "/items");

    let (status, body) = send(
        app.clone(),
        json_req(
            Method::PATCH,
            &format!("/specs/{spec_id}/operations"),
            json!({
                "global_middlewares": [],
                "operations": [{ "path": "/items", "method": "GET", "middlewares": [] }]
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", json_body(&body));
    assert_eq!(json_body(&body)["global_middlewares"], json!([]));
    assert_eq!(json_body(&body)["operations"][0]["middlewares"], json!([]));

    let (status, body) = send(
        app.clone(),
        json_req(
            Method::PATCH,
            &format!("/specs/{spec_id}/operations"),
            json!({
                "operations": [{ "path": "/items", "method": "GET", "middlewares": null, "dispatch": null }]
            }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", json_body(&body));
    let operation = &json_body(&body)["operations"][0];
    assert_eq!(
        operation["middlewares"],
        Value::Null,
        "null restores the global chain"
    );
    assert!(operation.get("dispatch").is_none(), "null removes it");

    let (status, body) = send(
        app.clone(),
        json_req(
            Method::PATCH,
            &format!("/specs/{spec_id}/operations"),
            json!({ "operations": [{ "path": "/missing", "method": "GET" }] }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{}", json_body(&body));

    for list in ["compilations", "artifacts"] {
        let (status, body) = send(
            app.clone(),
            empty_req(Method::GET, &format!("/projects/{project_id}/{list}")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{list}");
        assert!(json_body(&body).is_array(), "{list}");
    }

    let missing = Uuid::new_v4();
    for list in [
        "specs",
        "compilations",
        "artifacts",
        "operations",
        "plugins",
    ] {
        let (status, _) = send(
            app.clone(),
            empty_req(Method::GET, &format!("/projects/{missing}/{list}")),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{list}");
    }
}

#[tokio::test]
async fn a_plugin_is_added_to_updated_in_and_removed_from_a_project() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://barbacane:barbacane@localhost:5432/barbacane".to_string());
    let pool = crate::db::create_pool(&url).await.expect("pool");
    let plugin_name = format!("contract-{}", Uuid::new_v4().simple());
    crate::db::PluginsRepository::new(pool)
        .create(crate::db::NewPlugin {
            name: plugin_name.clone(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            description: None,
            capabilities: json!([]),
            config_schema: json!({}),
            wasm_binary: b"\0asm\x01\0\0\0".to_vec(),
            sha256: "0".repeat(64),
        })
        .await
        .expect("register plugin");
    let project_id = create_project(app.clone(), &unique_project_name()).await;
    let plugins = format!("/projects/{project_id}/plugins");
    let added = json!({ "plugin_name": plugin_name, "plugin_version": "1.0.0" });

    let configured =
        json!({ "plugin_name": plugin_name, "plugin_version": "1.0.0", "config": { "a": 1 } });
    let (status, body) = send(app.clone(), json_req(Method::POST, &plugins, configured)).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "the specs configure a plugin, not the project: {}",
        json_body(&body)
    );

    let (status, body) = send(app.clone(), json_req(Method::POST, &plugins, added.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{}", json_body(&body));
    assert_eq!(json_body(&body)["enabled"], true);

    let (status, _) = send(app.clone(), json_req(Method::POST, &plugins, added)).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) = send(app.clone(), empty_req(Method::GET, &plugins)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body).as_array().map(Vec::len), Some(1));

    let one = format!("{plugins}/{plugin_name}");
    let (status, body) = send(
        app.clone(),
        json_req(Method::PUT, &one, json!({ "enabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json_body(&body)["enabled"], false);
    assert!(json_body(&body).get("config").is_none());

    let (status, _) = send(
        app.clone(),
        json_req(Method::PUT, &one, json!({ "priority": 3 })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = send(app.clone(), empty_req(Method::DELETE, &one)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = send(app.clone(), empty_req(Method::DELETE, &one)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_projects_limits_for_a_plugin_are_set_replaced_removed_and_checked() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://barbacane:barbacane@localhost:5432/barbacane".to_string());
    let pool = crate::db::create_pool(&url).await.expect("pool");
    let plugin_name = format!("limits-{}", Uuid::new_v4().simple());
    crate::db::PluginsRepository::new(pool)
        .create(crate::db::NewPlugin {
            name: plugin_name.clone(),
            version: "1.0.0".to_string(),
            plugin_type: "middleware".to_string(),
            description: None,
            capabilities: json!([]),
            config_schema: json!({}),
            wasm_binary: b"\0asm\x01\0\0\0".to_vec(),
            sha256: "0".repeat(64),
        })
        .await
        .expect("register plugin");
    let project_id = create_project(app.clone(), &unique_project_name()).await;
    let plugins = format!("/projects/{project_id}/plugins");
    let one = format!("{plugins}/{plugin_name}");

    let invalid = json!({ "plugin_name": plugin_name, "plugin_version": "1.0.0", "limits": { "memory_mib": 4096 } });
    let (status, body) = send(app.clone(), json_req(Method::POST, &plugins, invalid)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(json_body(&body)["detail"]
        .as_str()
        .unwrap_or_default()
        .starts_with("E1044"));

    let added = json!({ "plugin_name": plugin_name, "plugin_version": "1.0.0", "limits": { "memory_mib": 64 } });
    let (status, body) = send(app.clone(), json_req(Method::POST, &plugins, added)).await;
    assert_eq!(status, StatusCode::CREATED, "{}", json_body(&body));
    assert_eq!(json_body(&body)["limits"], json!({ "memory_mib": 64 }));

    let put = |body: Value| json_req(Method::PUT, &one, body);
    let (status, body) = send(app.clone(), put(json!({ "limits": { "fuel": 1000 } }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["limits"],
        json!({ "fuel": 1000 }),
        "replaced, not merged"
    );

    let (status, body) = send(app.clone(), put(json!({ "enabled": false }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["limits"],
        json!({ "fuel": 1000 }),
        "kept when left out"
    );

    for invalid in [json!({ "memory": 1 }), json!({ "timeout_ms": 0 }), json!(5)] {
        let (status, body) = send(app.clone(), put(json!({ "limits": invalid }))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
        assert!(json_body(&body)["detail"]
            .as_str()
            .unwrap_or_default()
            .starts_with("E1044"));
    }

    let (status, body) = send(app.clone(), put(json!({ "limits": {} }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        json_body(&body)["limits"],
        Value::Null,
        "an empty object removes them"
    );
}

// ---------------------------------------------------------------------------
// Operability: public docs, registration shapes, key validation
// ---------------------------------------------------------------------------

/// The router with a real admin token and a pool that never connects.
fn make_app_with_token() -> Router {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_secs(1))
        .connect_lazy("postgres://nobody@127.0.0.1:1/unreachable")
        .expect("a lazy pool needs no server");
    let conn_mgr = Arc::new(crate::api::ConnectionManager::new());
    crate::api::create_router(
        pool,
        None,
        conn_mgr,
        crate::api::AdminAuth::from_tokens(ADMIN_TOKEN, None),
    )
}

/// The admin token of [`make_app_with_token`].
const ADMIN_TOKEN: &str = "an-admin-token-of-at-least-32-bytes!!";

/// The metrics token reads `/metrics` and nothing else; the admin token still
/// reads it, and no token does not.
#[tokio::test]
async fn the_metrics_token_reads_metrics_only() {
    const METRICS_TOKEN: &str = "a-metrics-token-of-at-least-32-bytes!";
    let app = || {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(1))
            .connect_lazy("postgres://nobody@127.0.0.1:1/unreachable")
            .expect("a lazy pool needs no server");
        crate::api::create_router(
            pool,
            None,
            Arc::new(crate::api::ConnectionManager::new()),
            crate::api::AdminAuth::from_tokens(ADMIN_TOKEN, None)
                .with_metrics_token(Some(METRICS_TOKEN))
                .expect("a long enough token"),
        )
    };
    for (token, path, expected) in [
        (Some(METRICS_TOKEN), "/metrics", StatusCode::OK),
        (Some(ADMIN_TOKEN), "/metrics", StatusCode::OK),
        (None, "/metrics", StatusCode::UNAUTHORIZED),
        (Some(METRICS_TOKEN), "/projects", StatusCode::UNAUTHORIZED),
        (Some(METRICS_TOKEN), "/plugins", StatusCode::UNAUTHORIZED),
    ] {
        let req = match token {
            Some(token) => bearer_req(Method::GET, path, token, None),
            None => empty_req(Method::GET, path),
        };
        let (status, _) = raw(app(), req).await;
        assert_eq!(status, expected, "{path} with {token:?}");
    }
}

/// Each change leaves the router with the credential it was made with, which
/// the change log names: the current admin token, the previous one during a
/// rotation, or none when it was refused.
#[tokio::test]
async fn each_change_carries_the_credential_it_was_made_with() {
    use crate::api::auth::Actor;

    const PREVIOUS: &str = "the-previous-admin-token-of-32-bytes!";
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/unreachable")
        .expect("a lazy pool needs no server");
    let app = crate::api::create_router(
        pool,
        None,
        Arc::new(crate::api::ConnectionManager::new()),
        crate::api::AdminAuth::from_tokens(ADMIN_TOKEN, Some(PREVIOUS)),
    );
    let mut actors = Vec::new();
    for token in [ADMIN_TOKEN, PREVIOUS, "not-a-token"] {
        let request = Request::builder()
            .method(Method::POST)
            .uri("/projects")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"audited"}"#))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        actors.push(response.extensions().get::<Actor>().copied());
    }
    assert_eq!(
        actors,
        [Some(Actor::Admin), Some(Actor::AdminPreviousToken), None]
    );
}

/// A request through the router, outside the spec contract: for the routes
/// that are not operations of the API.
async fn raw(app: Router, req: Request<Body>) -> (StatusCode, bytes::Bytes) {
    let resp: Response = app.oneshot(req).await.expect("router returned error");
    let status = resp.status();
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    (status, body)
}

#[tokio::test]
async fn the_api_description_and_its_page_need_no_token() {
    let (status, body) = raw(make_app_with_token(), empty_req(Method::GET, "/openapi")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("openapi: 3.1.0"));
    let (status, body) = raw(make_app_with_token(), empty_req(Method::GET, "/docs")).await;
    assert_eq!(status, StatusCode::OK);
    let page = String::from_utf8_lossy(&body);
    assert!(
        page.contains("\"/openapi\""),
        "the page loads the description from /openapi"
    );
    assert!(!page.contains("/api/openapi"));
    // One pinned version of the bundle, which the browser checks.
    assert!(
        page.contains("@scalar/api-reference@1.85.0/")
            && page.contains(r#"integrity="sha384-"#)
            && page.contains(r#"crossorigin="anonymous""#),
        "{page}"
    );
    assert!(!page.contains("@scalar/api-reference\""), "{page}");
    let (status, _) = raw(make_app_with_token(), empty_req(Method::GET, "/projects")).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "everything else keeps its token"
    );
}

/// A `multipart/form-data` plugin registration.
fn plugin_req(name: &str, version: &str, file: &[u8]) -> Request<Body> {
    let boundary = "barbacane-plugin-boundary";
    let mut body = Vec::new();
    for (field, value) in [("name", name), ("version", version), ("type", "middleware")] {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"p.wasm\"\r\nContent-Type: application/wasm\r\n\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Request::builder()
        .method(Method::POST)
        .uri("/plugins")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap()
}

/// A plugin registration whose `capabilities` field is `value`.
fn plugin_req_with_capabilities(value: &str) -> Request<Body> {
    let boundary = "barbacane-plugin-boundary";
    let mut body = Vec::new();
    for (field, value) in [
        ("name", "ok-name"),
        ("version", "1.0.0"),
        ("type", "middleware"),
        ("capabilities", value),
    ] {
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"p.wasm\"\r\nContent-Type: application/wasm\r\n\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(b"\0asm\x01\0\0\0");
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Request::builder()
        .method(Method::POST)
        .uri("/plugins")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap()
}

/// `capabilities` is a JSON array of strings; any other JSON is refused.
#[tokio::test]
async fn plugin_capabilities_that_are_not_an_array_of_strings_are_refused() {
    for value in [r#"{"log": true}"#, r#"[1, 2]"#, r#""log""#, "null"] {
        let (status, body) = send(make_app_without_db(), plugin_req_with_capabilities(value)).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{value}: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

#[tokio::test]
async fn a_plugin_registration_with_a_bad_name_version_or_file_is_refused() {
    for (name, version, file, why) in [
        ("Bad/Name", "1.0.0", &b"\0asm\x01\0\0\0"[..], "name"),
        ("ok-name", "latest", &b"\0asm\x01\0\0\0"[..], "version"),
        ("ok-name", "1.0.0", &b"not wasm"[..], "file"),
    ] {
        let (status, body) = send(make_app_without_db(), plugin_req(name, version, file)).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{why}: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

#[tokio::test]
async fn an_api_key_with_an_unknown_scope_or_a_past_expiry_is_refused() {
    let project = Uuid::new_v4();
    for (payload, why) in [
        (json!({"name": "k", "scopes": ["admin:all"]}), "scope"),
        (json!({"name": "k", "scopes": []}), "no scope"),
        (
            json!({"name": "k", "expires_at": "2001-01-01T00:00:00Z"}),
            "expiry",
        ),
    ] {
        let (status, body) = send(
            make_app_without_db(),
            json_req(
                Method::POST,
                &format!("/projects/{project}/api-keys"),
                payload,
            ),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{why}: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

/// `GET /metrics` exposes requests by route template, compilations and
/// connected data planes.
#[tokio::test]
async fn metrics_count_requests_by_route_template() {
    let app = make_app_without_db();
    let (status, _) = send(app.clone(), empty_req(Method::GET, "/health")).await;
    assert_eq!(status, StatusCode::OK);
    // A templated route; without a database it answers an error, which is
    // all this needs, so it skips the contract check `send` makes.
    let _ = app
        .clone()
        .oneshot(empty_req(
            Method::GET,
            "/projects/00000000-0000-0000-0000-000000000001",
        ))
        .await
        .expect("a response");

    let resp = app
        .clone()
        .oneshot(empty_req(Method::GET, "/metrics"))
        .await
        .expect("a response");
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/openmetrics-text; version=1.0.0"),
        "the body is OpenMetrics text"
    );
    let (status, body) = send(app, empty_req(Method::GET, "/metrics")).await;
    assert_eq!(status, StatusCode::OK);
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains(
            r#"barbacane_control_requests_total{method="GET",route="/health",status="200"}"#
        ),
        "{text}"
    );
    assert!(
        text.contains(r#"route="/projects/{id}""#),
        "the route template, not the path: {text}"
    );
    assert!(!text.contains("00000000-0000"), "{text}");
    // No compilation finished in this process yet: the family, no sample.
    assert!(
        text.contains("# TYPE barbacane_control_compilations counter"),
        "{text}"
    );
    assert!(
        text.contains("barbacane_control_data_planes_connected 0"),
        "{text}"
    );
}

#[tokio::test]
async fn the_default_project_cannot_be_deleted() {
    let (status, body) = send(
        make_app_without_db(),
        empty_req(
            Method::DELETE,
            "/projects/00000000-0000-0000-0000-000000000001",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        json_body(&body)["detail"]
            .as_str()
            .is_some_and(|d| d.contains("POST /specs")),
        "{body:?}"
    );
}

#[tokio::test]
async fn the_default_project_exists_after_migrations() {
    let Some((_, pool)) = make_app_with_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let default = crate::db::ProjectsRepository::new(pool)
        .get_by_id(crate::api::specs::DEFAULT_PROJECT_ID)
        .await
        .expect("query");
    assert!(default.is_some());
}

#[tokio::test]
async fn deleting_a_project_deletes_its_artifacts() {
    let Some((app, pool)) = make_app_with_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let (_, created) = send(
        app.clone(),
        json_req(
            Method::POST,
            "/projects",
            json!({"name": unique_project_name()}),
        ),
    )
    .await;
    let project: Uuid = json_body(&created)["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("project id");
    let artifacts = crate::db::ArtifactsRepository::new(pool.clone());
    let artifact = artifacts
        .create(
            Some(project),
            json!({}),
            b"artifact".to_vec(),
            &"0".repeat(64),
            "test",
        )
        .await
        .expect("artifact");
    crate::db::ProjectsRepository::new(pool.clone())
        .set_deployment(project, artifact.id, |_| Ok(None))
        .await
        .expect("deployed");

    let (status, _) = send(
        app,
        empty_req(Method::DELETE, &format!("/projects/{project}")),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        artifacts.get(artifact.id).await.expect("query").is_none(),
        "the artifact went with its project, deployed or not"
    );
}

/// Each deploy of a project takes the next number, and the deployment the
/// data planes fetch carries it with the signature made for it, by an Ed25519
/// or an ML-DSA-87 key.
#[tokio::test]
async fn each_deployment_takes_the_next_number_and_its_ed25519_signature() {
    deployments_take_numbers_and_signatures(barbacane_compiler::signing::SigningAlgorithm::Ed25519)
        .await;
}

#[tokio::test]
async fn each_deployment_takes_the_next_number_and_its_ml_dsa_87_signature() {
    deployments_take_numbers_and_signatures(barbacane_compiler::signing::SigningAlgorithm::MlDsa87)
        .await;
}

async fn deployments_take_numbers_and_signatures(
    algorithm: barbacane_compiler::signing::SigningAlgorithm,
) {
    use barbacane_compiler::signing::{
        deployment_statement, generate_signing_key, load_signing_key, sign_deployment,
        verify_deployment,
    };
    let Some((app, pool)) = make_app_with_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let project: Uuid = create_project(app.clone(), &unique_project_name())
        .await
        .parse()
        .expect("project id");
    let artifacts = crate::db::ArtifactsRepository::new(pool.clone());
    let key = load_signing_key(&generate_signing_key(algorithm).unwrap()).unwrap();
    let projects = crate::db::ProjectsRepository::new(pool.clone());
    let mut numbers = Vec::new();
    let mut last = None;
    for content in [&b"first"[..], b"second"] {
        let artifact = artifacts
            .create(
                Some(project),
                json!({}),
                content.to_vec(),
                &"0".repeat(64),
                "test",
            )
            .await
            .expect("artifact");
        let (sequence, _) = projects
            .set_deployment(project, artifact.id, |sequence| {
                sign_deployment(
                    &key,
                    &deployment_statement(
                        &project.to_string(),
                        sequence,
                        &artifact.id.to_string(),
                        &artifact.sha256,
                    ),
                )
                .map(Some)
            })
            .await
            .expect("deployed");
        numbers.push(sequence);
        last = Some(artifact);
    }
    assert_eq!(numbers, [1, 2]);

    let artifact = last.expect("an artifact");
    let (status, body) = send(
        app,
        empty_req(Method::GET, &format!("/projects/{project}/deployment")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let deployment = json_body(&body);
    assert_eq!(deployment["sequence"], 2);
    let signature = deployment["signature"].as_str().expect("a signature");
    verify_deployment(
        &key.public_key(),
        &deployment_statement(
            &project.to_string(),
            2,
            &artifact.id.to_string(),
            &artifact.sha256,
        ),
        signature,
    )
    .expect("the signature of deployment 2");
}

/// The artifact a project deploys cannot be deleted (409): its data planes
/// run it, and a new one fetches it. Another artifact of the project can be.
#[tokio::test]
async fn the_deployed_artifact_cannot_be_deleted() {
    let Some((app, pool)) = make_app_with_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let project: Uuid = create_project(app.clone(), &unique_project_name())
        .await
        .parse()
        .expect("project id");
    let artifacts = crate::db::ArtifactsRepository::new(pool.clone());
    let create = || async {
        artifacts
            .create(
                Some(project),
                json!({}),
                b"artifact".to_vec(),
                &"0".repeat(64),
                "test",
            )
            .await
    };
    let deployed = create().await.expect("artifact");
    let older = create().await.expect("artifact");
    let projects = crate::db::ProjectsRepository::new(pool.clone());
    projects
        .set_deployment(project, deployed.id, |_| Ok(None))
        .await
        .expect("deployed");

    let (status, body) = send(
        app.clone(),
        empty_req(Method::DELETE, &format!("/artifacts/{}", deployed.id)),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    assert!(artifacts.get(deployed.id).await.expect("query").is_some());
    let stored = projects
        .get_by_id(project)
        .await
        .expect("query")
        .expect("project");
    assert_eq!(
        stored.deployed_artifact_id,
        Some(deployed.id),
        "the deployment stays"
    );

    let (status, _) = send(
        app,
        empty_req(Method::DELETE, &format!("/artifacts/{}", older.id)),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

/// `?name=` matches part of a name, case-insensitively; `%` and `_` in it
/// match themselves.
#[tokio::test]
async fn the_spec_name_filter_is_a_partial_match_of_the_text_given() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let project_id = create_project(app.clone(), &unique_project_name()).await;
    let tag = Uuid::new_v4().simple().to_string();
    let spec = PROJECT_SPEC.replace(
        "title: Contract Test API",
        &format!("title: PartialA{tag} Store"),
    );
    let (status, body) = send(
        app.clone(),
        multipart_req(&format!("/projects/{project_id}/specs"), "api.yaml", &spec),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{}", json_body(&body));

    let names = |body: &bytes::Bytes| -> Vec<String> {
        json_body(body)
            .as_array()
            .expect("a list")
            .iter()
            .filter_map(|s| s["name"].as_str().map(str::to_string))
            .collect()
    };
    let (status, body) = send(
        app.clone(),
        empty_req(Method::GET, &format!("/specs?name={}", tag.to_uppercase())),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&body), vec![format!("PartialA{tag} Store")]);

    // `_` is not a wildcard: "Partial_" does not match "PartialA".
    let (_, body) = send(
        app.clone(),
        empty_req(Method::GET, &format!("/specs?name=Partial_{tag}")),
    )
    .await;
    assert!(names(&body).is_empty(), "{:?}", names(&body));
    // Nor is `%`.
    let (_, body) = send(
        app,
        empty_req(Method::GET, &format!("/specs?name=Partial%25{tag}")),
    )
    .await;
    assert!(names(&body).is_empty(), "{:?}", names(&body));
}

#[tokio::test]
async fn deploying_another_projects_artifact_is_404() {
    let Some((app, pool)) = make_app_with_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let ours = create_project(app.clone(), &unique_project_name()).await;
    let theirs: Uuid = create_project(app.clone(), &unique_project_name())
        .await
        .parse()
        .expect("uuid");
    let artifact = crate::db::ArtifactsRepository::new(pool)
        .create(
            Some(theirs),
            json!({}),
            b"artifact".to_vec(),
            &"0".repeat(64),
            "test",
        )
        .await
        .expect("artifact");
    let (status, body) = send(
        app,
        json_req(
            Method::POST,
            &format!("/projects/{ours}/deploy"),
            json!({"artifact_id": artifact.id}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{}", json_body(&body));
}

#[tokio::test]
async fn the_api_keys_of_an_unknown_project_are_404() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let uri = format!("/projects/{}/api-keys", Uuid::new_v4());
    let (status, _) = send(app.clone(), empty_req(Method::GET, &uri)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = send(app, json_req(Method::POST, &uri, json!({"name": "dp"}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{}", json_body(&body));
}

#[tokio::test]
async fn a_limit_or_offset_out_of_range_is_400() {
    for uri in [
        "/projects?limit=0",
        "/projects?limit=1001",
        "/artifacts?limit=ten",
        "/specs?offset=-1",
        "/plugins?limit=-5",
    ] {
        let (status, body) = send(make_app_without_db(), empty_req(Method::GET, uri)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        assert_eq!(json_body(&body)["status"], 400, "{uri}");
    }
}

#[tokio::test]
async fn a_list_is_read_page_by_page() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let project_id = create_project(app.clone(), &unique_project_name()).await;
    for title in ["Paged A", "Paged B", "Paged C"] {
        let spec = PROJECT_SPEC.replace("title: Contract Test API", &format!("title: {title}"));
        let (status, body) = send(
            app.clone(),
            multipart_req(&format!("/projects/{project_id}/specs"), "api.yaml", &spec),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{}", json_body(&body));
    }
    let names = |body: &bytes::Bytes| -> Vec<String> {
        json_body(body)
            .as_array()
            .expect("a list")
            .iter()
            .filter_map(|s| s["name"].as_str().map(str::to_string))
            .collect()
    };
    let page = |query: &'static str| {
        let app = app.clone();
        let uri = format!("/projects/{project_id}/specs{query}");
        async move {
            let (status, body) = send(app, empty_req(Method::GET, &uri)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            names(&body)
        }
    };
    assert_eq!(page("?limit=2").await, vec!["Paged A", "Paged B"]);
    assert_eq!(page("?limit=2&offset=2").await, vec!["Paged C"]);
    assert!(page("?offset=3").await.is_empty());
    assert_eq!(page("").await, vec!["Paged A", "Paged B", "Paged C"]);
}

// ---------------------------------------------------------------------------
// Deployments
// ---------------------------------------------------------------------------

/// A request with `Authorization: Bearer <token>`.
fn bearer_req(method: Method, uri: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request"),
        None => builder.body(Body::empty()).expect("request"),
    }
}

/// A deploy makes the artifact the project's deployment. The admin token
/// and a data-plane key of the project read it; another project's key finds
/// none, and no credential is refused.
#[tokio::test]
async fn a_deploy_becomes_the_projects_deployment() {
    const TOKEN: &str = "an-admin-token-of-at-least-32-bytes!!";
    let Some(pool) = crate::api::test_pool().await else {
        eprintln!("skip: database not available");
        return;
    };
    let app = crate::api::create_router(
        pool.clone(),
        None,
        Arc::new(crate::api::ConnectionManager::new()),
        crate::api::AdminAuth::from_tokens(TOKEN, None),
    );
    let projects = crate::db::ProjectsRepository::new(pool.clone());
    let new_project = |name: String| crate::db::NewProject {
        name,
        description: None,
    };
    let project = projects
        .create(new_project(unique_project_name()))
        .await
        .unwrap()
        .id;
    let other = projects
        .create(new_project(unique_project_name()))
        .await
        .unwrap()
        .id;
    let artifact = crate::db::ArtifactsRepository::new(pool.clone())
        .create(
            Some(project),
            json!({}),
            b"artifact".to_vec(),
            &"a".repeat(64),
            "test",
        )
        .await
        .unwrap();
    let key_of = |project_id: Uuid| {
        let pool = pool.clone();
        async move {
            crate::db::ApiKeysRepository::new(pool)
                .create(
                    project_id,
                    crate::db::NewApiKey {
                        name: format!("dp-{}", Uuid::new_v4().simple()),
                        scopes: vec!["data-plane:connect".to_string()],
                        expires_at: None,
                    },
                )
                .await
                .unwrap()
                .key
        }
    };
    let deployment = format!("/projects/{project}/deployment");

    let (status, _) = send(
        app.clone(),
        bearer_req(Method::GET, &deployment, TOKEN, None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = send(
        app.clone(),
        bearer_req(
            Method::POST,
            &format!("/projects/{project}/deploy"),
            TOKEN,
            Some(json!({"artifact_id": artifact.id})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", json_body(&body));

    let (status, body) = send(
        app.clone(),
        bearer_req(Method::GET, &deployment, TOKEN, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", json_body(&body));
    let read = json_body(&body);
    assert_eq!(read["artifact_id"], artifact.id.to_string());
    assert_eq!(read["sha256"], "a".repeat(64));
    assert_eq!(
        read["download_url"],
        format!("/artifacts/{}/download", artifact.id)
    );

    let own_key = key_of(project).await;
    let (status, _) = send(
        app.clone(),
        bearer_req(Method::GET, &deployment, &own_key, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let other_key = key_of(other).await;
    let (status, _) = send(
        app.clone(),
        bearer_req(Method::GET, &deployment, &other_key, None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = send(app.clone(), empty_req(Method::GET, &deployment)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // The download takes the same credentials: the admin token or a key of
    // the artifact's project.
    let download = format!("/artifacts/{}/download", artifact.id);
    for (who, token, expected) in [
        ("the admin token", Some(TOKEN), StatusCode::OK),
        (
            "a key of the project",
            Some(own_key.as_str()),
            StatusCode::OK,
        ),
        (
            "another project's key",
            Some(other_key.as_str()),
            StatusCode::NOT_FOUND,
        ),
        (
            "a key that is not one",
            Some("bbk_unknown"),
            StatusCode::UNAUTHORIZED,
        ),
        ("no token", None, StatusCode::UNAUTHORIZED),
    ] {
        let req = match token {
            Some(token) => bearer_req(Method::GET, &download, token, None),
            None => empty_req(Method::GET, &download),
        };
        let (status, body) = send(app.clone(), req).await;
        assert_eq!(status, expected, "{who}");
        if expected == StatusCode::OK {
            assert_eq!(&body[..], b"artifact", "{who}");
        }
    }

    let stored = projects.get_by_id(project).await.unwrap().unwrap();
    assert_eq!(stored.deployed_artifact_id, Some(artifact.id));
}

// ---------------------------------------------------------------------------
// Contract: errors, security, optional bodies
// ---------------------------------------------------------------------------

/// The status, content type and body of a request through the router.
async fn raw_with_type(app: Router, req: Request<Body>) -> (StatusCode, String, Value) {
    let resp: Response = app.oneshot(req).await.expect("router returned error");
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    let json = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, content_type, json)
}

#[tokio::test]
async fn a_request_refused_before_its_operation_is_a_problem() {
    let post = |content_type: Option<&str>, body: Vec<u8>| {
        let mut req = Request::builder().method(Method::POST).uri("/projects");
        if let Some(content_type) = content_type {
            req = req.header("content-type", content_type);
        }
        req.body(Body::from(body)).unwrap()
    };
    let cases = [
        ("no content type", post(None, b"{}".to_vec()), 415),
        (
            "not JSON",
            post(Some("application/json"), b"{".to_vec()),
            400,
        ),
        (
            "not a project",
            post(Some("application/json"), br#"{"name": 1}"#.to_vec()),
            400,
        ),
        (
            "over the limit",
            post(Some("application/json"), vec![b' '; 2 * 1024 * 1024]),
            413,
        ),
        (
            "not a uuid",
            empty_req(Method::GET, "/projects/not-a-uuid"),
            400,
        ),
        ("unknown path", empty_req(Method::GET, "/nowhere"), 404),
        ("unknown method", empty_req(Method::PATCH, "/health"), 405),
    ];
    for (case, req, expected) in cases {
        let (status, content_type, problem) = raw_with_type(make_app_without_db(), req).await;
        assert_eq!(status.as_u16(), expected, "{case}: {problem}");
        assert_eq!(content_type, "application/problem+json", "{case}");
        assert_eq!(problem["status"], expected, "{case}: {problem}");
        assert!(
            problem["type"]
                .as_str()
                .is_some_and(|t| t.starts_with("urn:barbacane:error:")),
            "{case}: {problem}"
        );
    }

    let (_, _, problem) = raw_with_type(
        make_app_without_db(),
        post(Some("application/json"), br#"{"name": 1}"#.to_vec()),
    )
    .await;
    assert!(
        problem["detail"]
            .as_str()
            .is_some_and(|d| d.contains("invalid type")),
        "the rejection's text is the detail: {problem}"
    );
}

#[tokio::test]
async fn the_router_asks_for_the_token_where_the_contract_does() {
    let methods = ["get", "post", "put", "patch", "delete"];
    let mut checked = 0;
    let mut admin_only = Vec::new();
    for (template, item) in SPEC["paths"].as_object().expect("paths") {
        let path = template
            .split('/')
            .map(|segment| {
                if segment.starts_with('{') {
                    Uuid::nil().to_string()
                } else {
                    segment.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        for (method, operation) in item.as_object().expect("path item") {
            if !methods.contains(&method.as_str()) {
                continue;
            }
            let security = operation.get("security").unwrap_or(&SPEC["security"]);
            let public = security.as_array().is_some_and(Vec::is_empty);
            let method: Method = method.to_uppercase().parse().expect("method");
            let req = empty_req(method.clone(), &path);
            let (status, _) = raw(make_app_with_token(), req).await;
            if public {
                assert_ne!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{method} {template} is public in the contract"
                );
            } else {
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{method} {template} takes a token in the contract"
                );
                if *security == json!([{ "adminToken": [] }]) {
                    admin_only.push((method, path.clone()));
                }
            }
            checked += 1;
        }
    }
    assert!(checked > 40, "checked {checked} operations");
    assert!(
        admin_only.len() > 40,
        "{} admin-only operations",
        admin_only.len()
    );

    // The admin token passes each operation that takes only it, and another
    // token does not. Past the check, the handlers find no database. The two
    // that also take a data-plane key look a token up in the database, and
    // `a_deploy_becomes_the_projects_deployment` checks them.
    let outcomes = futures_util::future::join_all(admin_only.iter().map(|(method, path)| {
        let request = |token: &str| bearer_req(method.clone(), path, token, None);
        async move {
            let admin = raw(make_app_with_token(), request(ADMIN_TOKEN)).await.0;
            let other = raw(
                make_app_with_token(),
                request("another-token-of-at-least-32-bytes!!!"),
            )
            .await
            .0;
            (method, path, admin, other)
        }
    }))
    .await;
    for (method, path, admin, other) in outcomes {
        assert_ne!(
            admin,
            StatusCode::UNAUTHORIZED,
            "{method} {path} with the admin token"
        );
        assert_eq!(
            other,
            StatusCode::UNAUTHORIZED,
            "{method} {path} with another token"
        );
    }
}

#[tokio::test]
async fn compile_and_deploy_take_no_body() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let (status, body) = send(
        app.clone(),
        empty_req(Method::POST, &format!("/specs/{}/compile", Uuid::new_v4())),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{}", json_body(&body));

    let project = create_project(app.clone(), &unique_project_name()).await;
    let (status, body) = send(
        app,
        empty_req(Method::POST, &format!("/projects/{project}/deploy")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "the latest artifact, of which there is none: {}",
        json_body(&body)
    );
}

/// Upload `PROJECT_SPEC` to a new project; the project and spec ids.
async fn project_with_spec(app: Router) -> (String, String) {
    let project = create_project(app.clone(), &unique_project_name()).await;
    let (status, body) = send(
        app,
        multipart_req(
            &format!("/projects/{project}/specs"),
            "api.yaml",
            PROJECT_SPEC,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{}", json_body(&body));
    let spec = json_body(&body)["id"]
        .as_str()
        .expect("spec id")
        .to_string();
    (project, spec)
}

#[tokio::test]
async fn the_specs_to_bundle_are_other_specs_of_the_project() {
    let Some(app) = make_app().await else {
        eprintln!("skip: database not available");
        return;
    };
    let (_, spec) = project_with_spec(app.clone()).await;
    let (_, elsewhere) = project_with_spec(app.clone()).await;
    let compile = |additional: Value| {
        json_req(
            Method::POST,
            &format!("/specs/{spec}/compile"),
            json!({ "additional_specs": additional }),
        )
    };

    for (case, additional, expected) in [
        (
            "another project's spec",
            json!([elsewhere]),
            StatusCode::NOT_FOUND,
        ),
        (
            "an unknown spec",
            json!([Uuid::new_v4()]),
            StatusCode::NOT_FOUND,
        ),
        ("the spec compiled", json!([spec]), StatusCode::BAD_REQUEST),
    ] {
        let (status, body) = send(app.clone(), compile(additional)).await;
        assert_eq!(status, expected, "{case}: {}", json_body(&body));
    }
    let (status, body) = send(app, compile(json!([]))).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{}", json_body(&body));
}
