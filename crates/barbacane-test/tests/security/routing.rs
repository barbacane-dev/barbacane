//! BARB-SEC-007: one operation per path, whatever its spelling.
//!
//! Threat: a request spells a path so that the router matches one operation
//! while the upstream, or a policy plugin, reads it as another: an escaped
//! static segment (`/orders/%65xport`) that misses the static route and runs a
//! parameter sibling's chain; a `;` parameter (`export;x=1`) that servlet
//! upstreams drop; a doubled or trailing `/`, or an escape, that the router
//! ignores but a path rule in `cel` or `opa-authz` does not.
//!
//! The fix: the data plane routes the canonical path
//! (`barbacane_lib::validator::canonical_path`) and hands plugins and the
//! upstream that same path; a raw `;` in a segment is refused unless a
//! matrix-style parameter holds it.

use barbacane_test::TestGateway;

use crate::security_fixture;

/// Status and body of a GET of `path`, sent as written.
async fn get(gateway: &TestGateway, path: &str) -> (u16, String) {
    let response = gateway
        .request_builder(reqwest::Method::GET, path)
        .send()
        .await
        .expect("request");
    let status = response.status().as_u16();
    (status, response.text().await.unwrap_or_default())
}

async fn gateway() -> TestGateway {
    TestGateway::from_spec(&security_fixture("path-forms.yaml"))
        .await
        .expect("failed to start gateway")
}

/// `/orders/export` is closed by its own chain; `/orders/{id}` is open. Every
/// spelling of `export` runs the closed chain, not the open sibling's.
#[tokio::test]
async fn every_spelling_of_a_static_segment_runs_its_own_chain() {
    let gateway = gateway().await;
    for path in [
        "/orders/export",
        "/orders/%65xport",
        "/orders/%65%78%70%6F%72%74",
        "//orders//export/",
    ] {
        let (status, body) = get(&gateway, path).await;
        assert_eq!(status, 403, "{path}: {body}");
    }
    let (status, body) = get(&gateway, "/orders/42").await;
    assert_eq!((status, body.as_str()), (200, r#"{"route":"order"}"#));
}

/// A raw `;` in a segment is refused outside a matrix-style parameter; an
/// escaped `%3B` is data, and a matrix-style parameter takes its `;`.
#[tokio::test]
async fn a_semicolon_parameter_is_refused_outside_matrix_style() {
    let gateway = gateway().await;
    let (status, body) = get(&gateway, "/orders/export;x=1").await;
    assert_eq!(status, 400, "{body}");

    let (status, body) = get(&gateway, "/orders/export%3Bx=1").await;
    assert_eq!((status, body.as_str()), (200, r#"{"route":"order"}"#));

    let (status, body) = get(&gateway, "/grid/;cell=a1").await;
    assert_eq!((status, body.as_str()), (200, r#"{"route":"grid"}"#));
}

/// A `cel` rule refusing exactly `/admin/users` refuses every spelling the
/// router routes to that operation.
#[tokio::test]
async fn a_path_policy_sees_the_path_the_router_routed() {
    let gateway = gateway().await;
    for path in [
        "/admin/users",
        "//admin/users",
        "/admin//users",
        "/admin/users/",
        "/%61dmin/users",
    ] {
        let (status, body) = get(&gateway, path).await;
        assert_eq!(status, 403, "{path}: {body}");
    }
}
