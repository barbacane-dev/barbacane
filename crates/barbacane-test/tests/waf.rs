//! Integration tests for the WAF pipeline stage.
//!
//! These cover the gateway wiring rather than detection quality: header and
//! body collection, anomaly-score accumulation, the block response shape and
//! the metrics. Rule-language conformance is measured by parapet's go-ftw
//! suite, and the compile-time sealing and integrity checks are unit-tested in
//! `barbacane-compiler`.
//!
//! The fixture rule set is `tests/fixtures/waf-rules` (see its README for the
//! rules and their scores). The gateway boots with `--dev`, so the block
//! response carries `rule_id` and the tests can assert which rule fired.
//!
//! Run with: `cargo test -p barbacane-test --test waf`

use barbacane_test::TestGateway;
use reqwest::header::{HeaderName, HeaderValue};

fn fixture(name: &str) -> String {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

/// A copy, in `project`, of the rule set at `rules`: the compiler reads a rule
/// set only within the project's folder.
fn rules_in(project: &std::path::Path, rules: &str) -> String {
    let copy = project.join("waf-rules");
    std::fs::create_dir_all(&copy).expect("rule set folder");
    for entry in std::fs::read_dir(rules).expect("rule set") {
        let path = entry.expect("rule set entry").path();
        if path.is_file() {
            std::fs::copy(&path, copy.join(path.file_name().expect("file name")))
                .expect("copy a rule file");
        }
    }
    copy.display().to_string()
}

/// The rule that makes the blocking decision on the accumulated inbound score.
const ANOMALY_RULE: u64 = 1_009_110;

/// The rule that makes the blocking decision on the accumulated outbound score.
const OUTBOUND_ANOMALY_RULE: u64 = 1_009_120;

async fn blocking_gateway() -> TestGateway {
    TestGateway::from_spec(&fixture("waf.yaml"))
        .await
        .expect("failed to start gateway")
}

/// Assert a request was blocked as an RFC 9457 problem document, and return the
/// id of the rule that blocked it.
async fn assert_blocked(resp: reqwest::Response, expected_status: u16) -> u64 {
    assert_eq!(
        resp.status().as_u16(),
        expected_status,
        "expected the WAF to block with {expected_status}"
    );
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        content_type.contains("application/problem+json"),
        "block response must be a problem document, got content-type {content_type:?}"
    );
    let body: serde_json::Value = resp.json().await.expect("problem document must be JSON");
    assert_eq!(body["type"], "urn:barbacane:error:waf-blocked");
    assert_eq!(body["status"], expected_status);
    body["rule_id"]
        .as_u64()
        .expect("dev mode must report the blocking rule id")
}

async fn metrics(gateway: &TestGateway) -> String {
    let resp = gateway.admin_get("/metrics").await.unwrap();
    assert_eq!(resp.status(), 200);
    resp.text().await.unwrap()
}

/// Find the value of a metric sample whose line contains every fragment given.
fn sample(body: &str, family: &str, fragments: &[&str]) -> Option<f64> {
    body.lines()
        .filter(|l| l.starts_with(family))
        .find(|l| fragments.iter().all(|f| l.contains(f)))
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|v| v.parse().ok())
}

// ---------------------------------------------------------------------------
// Attack classes reach the rules and are refused
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sql_injection_in_a_query_argument_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

#[tokio::test]
async fn cross_site_scripting_in_a_query_argument_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?q=%3Cscript%3Ealert(1)%3C%2Fscript%3E")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

#[tokio::test]
async fn path_traversal_in_a_query_argument_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?file=..%2F..%2F..%2Fetc%2Fpasswd")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

#[tokio::test]
async fn command_injection_in_a_query_argument_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?q=x%3B%20cat%20%2Fetc%2Fpasswd")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

#[tokio::test]
async fn an_attack_in_a_json_body_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .post("/waf/submit", r#"{"comment":"1' or '1'='1"}"#)
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

/// The rule set reads a gzip request body decoded, as the application does:
/// the attack in it is found. One that decodes past the body limit is a body
/// it cannot read (rule 200002).
#[tokio::test]
async fn a_gzip_request_body_is_inspected_decoded() {
    use std::io::Write;
    let gzip = |data: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).expect("compress");
        encoder.finish().expect("compress")
    };
    let gateway = blocking_gateway().await;
    let send = |body: Vec<u8>| {
        gateway
            .request_builder(reqwest::Method::POST, "/waf/submit")
            .header("content-type", "application/json")
            .header("content-encoding", "gzip")
            .body(body)
            .send()
    };
    let resp = send(gzip(br#"{"comment":"1' or '1'='1"}"#)).await.unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
    // Valid JSON of 2 MiB once decoded, past the gateway's 1 MiB body limit.
    let big = format!(r#"{{"comment":"{}"}}"#, "a".repeat(2 << 20));
    let resp = send(gzip(big.as_bytes())).await.unwrap();
    assert_eq!(assert_blocked(resp, 400).await, 200_002);
}

/// Exercises `@pmFromFile`: the phrase list is sealed into the artifact at
/// compile time and loaded from it at boot, with no filesystem access at
/// request time.
#[tokio::test]
async fn a_scanner_user_agent_from_a_sealed_phrase_list_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/waf/search?q=hello")
        .header("user-agent", "sqlmap/1.7")
        .send()
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

#[tokio::test]
async fn a_benign_request_passes_through() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/search?q=hello%20world").await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn a_benign_json_body_passes_through() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .post("/waf/submit", r#"{"comment":"looks fine to me"}"#)
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
}

// ---------------------------------------------------------------------------
// Response-phase inspection (phases 3, 4 and 5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_leaking_response_body_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/leak-body").await.unwrap();
    assert_eq!(assert_blocked(resp, 403).await, OUTBOUND_ANOMALY_RULE);

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_matched_total",
            &["rule_id=\"1004100\"", "path=\"/waf/leak-body\""]
        ),
        Some(1.0),
        "the phase-4 body rule must be counted"
    );
}

#[tokio::test]
async fn a_leaking_response_header_is_blocked() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/leak-header").await.unwrap();
    assert_eq!(assert_blocked(resp, 403).await, OUTBOUND_ANOMALY_RULE);

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_matched_total",
            &["rule_id=\"1003100\"", "path=\"/waf/leak-header\""]
        ),
        Some(1.0),
        "the phase-3 header rule must be counted"
    );
}

#[tokio::test]
async fn a_clean_response_passes_through() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/clean-response").await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "all clear");
}

/// A body over `max_response_body` is not collected, so phase-4 body rules do
/// not see it and the skip is counted. The response is not blocked on its body.
#[tokio::test]
async fn an_oversized_response_body_is_not_inspected_and_the_skip_is_counted() {
    let gateway = TestGateway::from_spec(&fixture("waf-response-cap.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.get("/waf/big-body-leak").await.unwrap();
    assert_eq!(
        resp.status(),
        200,
        "the leaking body is over the cap, so it is not inspected or blocked"
    );

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_response_body_skipped_total",
            &["path=\"/waf/big-body-leak\""]
        ),
        Some(1.0),
        "skipping the body must be counted, not silent"
    );
    assert!(
        sample(
            &body,
            "barbacane_waf_matched_total",
            &["rule_id=\"1004100\""]
        )
        .is_none(),
        "the phase-4 body rule must not match a body that was never inspected"
    );
}

/// Response headers are inspected (phase 3) even when the body is skipped, so a
/// leaking header on an oversized response still blocks.
#[tokio::test]
async fn response_headers_are_inspected_even_when_the_body_is_skipped() {
    let gateway = TestGateway::from_spec(&fixture("waf-response-cap.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway.get("/waf/big-body-with-header").await.unwrap();
    assert_eq!(assert_blocked(resp, 403).await, OUTBOUND_ANOMALY_RULE);

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_response_body_skipped_total",
            &["path=\"/waf/big-body-with-header\""]
        ),
        Some(1.0),
        "the body was over the cap, so its inspection was skipped and counted"
    );
}

// ---------------------------------------------------------------------------
// Audit logging
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_blocked_request_writes_an_audit_record() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_audit_total",
            &["path=\"/waf/search\""]
        ),
        Some(1.0),
        "a blocked transaction is relevant and must be audited"
    );
}

/// The audit record is written at `--log-level warn`, one JSON field per part,
/// with `matches` as an array.
#[tokio::test]
async fn the_audit_record_is_written_at_the_warn_log_level_with_structured_fields() {
    let gateway = TestGateway::from_spec_with_args(
        &fixture("waf.yaml"),
        &["--log-format", "json", "--log-level", "warn"],
    )
    .await
    .expect("failed to start gateway");
    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);

    let line = gateway
        .log()
        .wait_for_line("\"WAF audit record\"", std::time::Duration::from_secs(5))
        .unwrap_or_else(|| panic!("no audit record:\n{}", gateway.log().text()));
    let json: serde_json::Value =
        serde_json::from_str(&line[line.find('{').expect("a JSON line")..]).expect("JSON");
    assert_eq!(json["target"], "waf.audit", "{json}");
    assert_eq!(json["level"], "INFO", "{json}");
    assert_eq!(json["path"], "/waf/search", "{json}");
    assert_eq!(json["response_status"], 403, "{json}");
    assert_eq!(json["blocked"], true, "{json}");
    assert_eq!(json["blocking_rule_id"], ANOMALY_RULE, "{json}");
    assert!(
        json["inbound_score"].as_i64().is_some_and(|s| s > 0),
        "{json}"
    );
    assert!(json["request_id"].is_string(), "{json}");
    let matches = json["matches"].as_array().expect("matches is an array");
    assert!(matches.iter().any(|m| m["rule_id"].is_u64()), "{json}");
}

#[tokio::test]
async fn a_clean_request_writes_no_audit_record_by_default() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/search?q=hello%20world").await.unwrap();
    assert_eq!(resp.status(), 200);

    let body = metrics(&gateway).await;
    assert!(
        sample(&body, "barbacane_waf_audit_total", &["path="]).is_none(),
        "relevant-only must not audit a transaction that matched nothing"
    );
}

/// A match that only scored, without blocking, is still relevant and audited.
#[tokio::test]
async fn a_detected_but_not_blocked_request_is_audited() {
    let gateway = TestGateway::from_spec(&fixture("waf-detection-only.yaml"))
        .await
        .expect("failed to start gateway");
    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_audit_total",
            &["path=\"/waf/search\""]
        ),
        Some(1.0),
        "a matched-but-not-blocked transaction is relevant and must be audited"
    );
}

/// A request the WAF allowed but spec validation rejects before dispatch is
/// still audited, so a WAF-inspected transaction is not lost from the log just
/// because a later stage refused it. `debug=1` matches a scoring rule (relevant,
/// under the threshold, allowed); `limit` over its maximum fails validation.
#[tokio::test]
async fn a_request_rejected_by_validation_after_the_waf_allowed_it_is_audited() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?debug=1&limit=99999")
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "validation rejects the over-max limit");

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_audit_total",
            &["path=\"/waf/search\""]
        ),
        Some(1.0),
        "a WAF-relevant request rejected by validation must still be audited"
    );
}

// ---------------------------------------------------------------------------
// Header collection
// ---------------------------------------------------------------------------

/// A header value is a byte string, not UTF-8. Dropping the ones that fail to
/// decode leaves an uninspected channel into the application, so values are
/// converted lossily and still reach the rules.
#[tokio::test]
async fn a_header_value_with_invalid_utf8_is_still_inspected() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/waf/search?q=hello")
        .header(
            HeaderName::from_static("user-agent"),
            HeaderValue::from_bytes(b"nikto\xff").unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

/// Two headers with the same name are two values. Collapsing them to one loses
/// whichever the rules needed, so both are collected.
///
/// The first value matches rule 1001610 and the second does not, so a
/// last-value-wins collapse would score zero and let the request through.
#[tokio::test]
async fn every_value_of_a_repeated_header_is_inspected() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/waf/search?debug=1")
        .header("x-trace", "on")
        .header("x-trace", "off")
        .send()
        .await
        .unwrap();
    // 1001610 (+3) on the first value, 1001600 (+3) on `debug=1`, threshold 5.
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

// ---------------------------------------------------------------------------
// Anomaly scoring
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_score_below_the_threshold_is_recorded_and_allowed() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/search?debug=1").await.unwrap();
    assert_eq!(resp.status(), 200, "3 points is under the threshold of 5");

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_matched_total",
            &["rule_id=\"1001600\"", "path=\"/waf/search\""]
        ),
        Some(1.0),
        "a rule that matched without blocking must still be counted"
    );
    assert!(
        sample(
            &body,
            "barbacane_waf_blocked_total",
            &["path=\"/waf/search\""]
        )
        .is_none(),
        "nothing was blocked"
    );
}

#[tokio::test]
async fn scores_accumulate_across_rules_until_the_threshold() {
    let gateway = blocking_gateway().await;

    // 3 points on its own: allowed.
    let resp = gateway.get("/waf/search?debug=1").await.unwrap();
    assert_eq!(resp.status(), 200);

    // The same argument plus a second 3-point rule: 6 points, refused.
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/waf/search?debug=1")
        .header("x-trace", "on")
        .send()
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

/// A rule can deny with its own status. The problem document's title is
/// derived from that status rather than assumed to be "Forbidden".
#[tokio::test]
async fn a_rule_status_other_than_403_shapes_the_problem_response() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .request_builder(reqwest::Method::GET, "/waf/search?q=hello")
        .header("x-waf-fixture-status", "406")
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    assert_eq!(status, 406);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["title"], "Not Acceptable");
    assert_eq!(body["status"], 406);
    assert_eq!(body["rule_id"].as_u64(), Some(1_001_700));
}

// ---------------------------------------------------------------------------
// Detection-only mode
// ---------------------------------------------------------------------------

#[tokio::test]
async fn detection_only_records_matches_without_blocking() {
    let gateway = TestGateway::from_spec(&fixture("waf-detection-only.yaml"))
        .await
        .expect("failed to start gateway");

    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "detection-only mode must not interrupt the request"
    );

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_matched_total",
            &["rule_id=\"1001100\"", "path=\"/waf/search\""]
        ),
        Some(1.0),
        "the SQL injection rule must be reported even though nothing was blocked"
    );
    assert!(
        sample(
            &body,
            "barbacane_waf_blocked_total",
            &["path=\"/waf/search\""]
        )
        .is_none(),
        "barbacane_waf_blocked_total must stay at zero in detection-only mode"
    );
}

// ---------------------------------------------------------------------------
// Metrics surface
// ---------------------------------------------------------------------------

#[tokio::test]
async fn blocking_a_request_counts_the_rule_that_did_it() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_blocked_total",
            &["rule_id=\"1009110\"", "path=\"/waf/search\""]
        ),
        Some(1.0)
    );
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_matched_total",
            &["rule_id=\"1001100\"", "path=\"/waf/search\""]
        ),
        Some(1.0),
        "the scoring rule that contributed must be counted, not only the blocking rule"
    );
}

#[tokio::test]
async fn an_allowed_request_is_counted_and_timed() {
    let gateway = blocking_gateway().await;
    assert_eq!(
        gateway.get("/waf/search?q=hello").await.unwrap().status(),
        200
    );

    let body = metrics(&gateway).await;
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_allowed_total",
            &[
                "path=\"/waf/search\"",
                "method=\"GET\"",
                "phase=\"request\""
            ]
        ),
        Some(1.0)
    );
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_duration_seconds_count",
            &["path=\"/waf/search\"", "phase=\"request\""]
        ),
        Some(1.0),
        "inspection latency must be observed for every inspected request"
    );
}

/// The response phases are counted and timed under `phase="response"`.
#[tokio::test]
async fn an_allowed_response_is_counted_and_timed() {
    let gateway = blocking_gateway().await;
    assert_eq!(
        gateway.get("/waf/clean-response").await.unwrap().status(),
        200
    );

    let body = metrics(&gateway).await;
    let path = "path=\"/waf/clean-response\"";
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_allowed_total",
            &[path, "phase=\"response\""]
        ),
        Some(1.0),
        "{body}"
    );
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_duration_seconds_count",
            &[path, "phase=\"response\""]
        ),
        Some(1.0),
        "{body}"
    );
}

/// A blocked response is timed but not counted as allowed.
#[tokio::test]
async fn a_blocked_response_is_timed_and_not_counted_as_allowed() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/leak-body").await.unwrap();
    assert_eq!(resp.status(), 403);

    let body = metrics(&gateway).await;
    let path = "path=\"/waf/leak-body\"";
    assert_eq!(
        sample(
            &body,
            "barbacane_waf_duration_seconds_count",
            &[path, "phase=\"response\""]
        ),
        Some(1.0),
        "{body}"
    );
    assert!(
        sample(
            &body,
            "barbacane_waf_allowed_total",
            &[path, "phase=\"response\""]
        )
        .is_none(),
        "{body}"
    );
}

/// A WAF block is counted in the WAF's metric only, not as a validation
/// failure.
#[tokio::test]
async fn a_blocked_request_is_not_counted_as_a_validation_failure() {
    let gateway = blocking_gateway().await;
    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);

    let body = metrics(&gateway).await;
    assert!(
        sample(
            &body,
            "barbacane_waf_blocked_total",
            &["path=\"/waf/search\""]
        )
        .is_some(),
        "{body}"
    );
    assert!(
        !body.contains("reason=\"waf_blocked\""),
        "a WAF block is not a validation failure:\n{body}"
    );
}

#[tokio::test]
async fn a_spec_without_the_waf_extension_exports_no_waf_samples() {
    let gateway = TestGateway::from_spec(&fixture("mock.yaml"))
        .await
        .expect("failed to start gateway");
    let _ = gateway.get("/mock/ok").await.unwrap();

    let body = metrics(&gateway).await;
    assert!(
        sample(&body, "barbacane_waf_allowed_total", &["path="]).is_none(),
        "no rule set is configured, so nothing should be inspected"
    );
    assert!(
        sample(&body, "barbacane_waf_duration_seconds_count", &["path="]).is_none(),
        "no rule set is configured, so nothing should be timed"
    );
}

// ---------------------------------------------------------------------------
// Paranoia level
// ---------------------------------------------------------------------------

/// CRS gates whole rule files on `tx.blocking_paranoia_level`, and an unset
/// variable reads as zero, so the level the spec declares has to reach the
/// engine. The same rule set produces different verdicts at the two levels.
#[tokio::test]
async fn a_higher_paranoia_rule_does_not_fire_at_level_one() {
    let gateway = blocking_gateway().await;
    let resp = gateway.get("/waf/search?q=paranoid").await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn a_higher_paranoia_rule_fires_at_level_two() {
    let gateway = TestGateway::from_spec(&fixture("waf-paranoia-2.yaml"))
        .await
        .expect("failed to start gateway");
    let resp = gateway.get("/waf/search?q=paranoid").await.unwrap();
    assert_eq!(assert_blocked(resp, 403).await, ANOMALY_RULE);
}

/// A block is logged under its own message, `WAF blocked request`, with the
/// rule's message in `rule_message`, so a pipeline can match the line.
#[tokio::test]
async fn a_block_is_logged_with_its_message_and_the_rule_message() {
    let gateway = TestGateway::from_spec_with_args(&fixture("waf.yaml"), &["--log-format", "json"])
        .await
        .expect("failed to start gateway");
    let resp = gateway
        .get("/waf/search?q=1'%20or%20'1'%3D'1")
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let line = gateway
        .log()
        .wait_for_line("\"rule_id\"", std::time::Duration::from_secs(5))
        .unwrap_or_else(|| panic!("no block log line:\n{}", gateway.log().text()));
    let json: serde_json::Value =
        serde_json::from_str(&line[line.find('{').expect("a JSON line")..]).expect("JSON");
    assert_eq!(json["message"], "WAF blocked request", "{json}");
    assert!(json["rule_message"].is_string(), "{json}");
}

/// An upstream that answers a body leaking `SECRET_TOKEN`, which the fixture's
/// phase-4 rule 1004100 matches, compressed in the first encoding the request
/// accepts of deflate and gzip.
struct CompressingUpstream;

impl wiremock::Respond for CompressingUpstream {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        use std::io::Write;
        // Long and repetitive, so the encoders compress it rather than store it
        // as is, and the compressed bytes do not spell the token.
        let body = format!(
            r#"{{"status": "{}"}}"#,
            "SECRET_TOKEN leaked in the body; ".repeat(40)
        )
        .into_bytes();
        let body = &body[..];
        let accepted = request
            .headers
            .get("accept-encoding")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let template =
            wiremock::ResponseTemplate::new(200).insert_header("content-type", "application/json");
        if accepted.contains("deflate") {
            let mut encoder =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(body).expect("compress");
            let compressed = encoder.finish().expect("compress");
            assert!(!compressed.windows(12).any(|w| w == b"SECRET_TOKEN"));
            template
                .insert_header("content-encoding", "deflate")
                .set_body_bytes(compressed)
        } else if accepted.contains("gzip") {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(body).expect("compress");
            let compressed = encoder.finish().expect("compress");
            assert!(!compressed.windows(12).any(|w| w == b"SECRET_TOKEN"));
            template
                .insert_header("content-encoding", "gzip")
                .set_body_bytes(compressed)
        } else {
            template.set_body_bytes(body.to_vec())
        }
    }
}

#[tokio::test]
async fn a_leaking_response_is_blocked_whatever_encoding_the_client_accepts() {
    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .respond_with(CompressingUpstream)
        .mount(&upstream)
        .await;
    let temp = tempfile::TempDir::new().expect("temp dir");
    let spec = format!(
        r#"openapi: "3.1.0"
info:
  title: WAF behind a compressing upstream
  version: "1.0.0"
x-barbacane-waf:
  ruleset: {rules}
  paranoia_level: 1
  mode: blocking
  thresholds:
    inbound: 5
    outbound: 4
paths:
  /leak:
    get:
      operationId: leak
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "{url}"
          timeout: 10.0
      responses:
        "200":
          description: OK
"#,
        rules = rules_in(temp.path(), &fixture("waf-rules")),
        url = upstream.uri()
    );
    let path = temp.path().join("waf-upstream.yaml");
    std::fs::write(&path, spec).expect("write spec");
    let http_upstream = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/http-upstream/http-upstream.wasm");
    std::fs::write(
        temp.path().join("barbacane.yaml"),
        format!(
            "plugins:\n  http-upstream:\n    path: {}\n",
            http_upstream.display()
        ),
    )
    .expect("write manifest");
    let gateway = TestGateway::from_spec(path.to_str().expect("path"))
        .await
        .expect("gateway");
    for encoding in ["deflate", "gzip, deflate", "gzip", "br"] {
        let resp = gateway
            .request_builder(reqwest::Method::GET, "/leak")
            .header("accept-encoding", encoding)
            .send()
            .await
            .expect("request");
        assert_eq!(
            assert_blocked(resp, 403).await,
            OUTBOUND_ANOMALY_RULE,
            "accept-encoding: {encoding}"
        );
    }
}

/// An upstream that compresses whatever the request accepted: a deflate body
/// is read by the outbound rules as the client reads it, and a body in an
/// encoding the gateway cannot read is counted as skipped.
#[tokio::test]
async fn a_response_compressed_unasked_is_inspected_or_counted() {
    use std::io::Write;
    let leak = format!(
        r#"{{"status": "{}"}}"#,
        "SECRET_TOKEN leaked in the body; ".repeat(40)
    )
    .into_bytes();
    let zlib = {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&leak).expect("compress");
        encoder.finish().expect("compress")
    };
    let raw = {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&leak).expect("compress");
        encoder.finish().expect("compress")
    };
    let upstream = wiremock::MockServer::start().await;
    for (path, encoding, body) in [
        ("/forced/zlib", "deflate", zlib),
        ("/forced/raw", "deflate", raw),
        ("/forced/opaque", "br", b"\x0b\x02\x80opaque".to_vec()),
    ] {
        wiremock::Mock::given(wiremock::matchers::path(path))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .insert_header("content-encoding", encoding)
                    .set_body_bytes(body),
            )
            .mount(&upstream)
            .await;
    }
    let temp = tempfile::TempDir::new().expect("temp dir");
    let spec = format!(
        r#"openapi: "3.1.0"
info:
  title: WAF behind an upstream compressing unasked
  version: "1.0.0"
x-barbacane-waf:
  ruleset: {rules}
  paranoia_level: 1
  mode: blocking
  thresholds:
    inbound: 5
    outbound: 4
paths:
  /forced/{{name}}:
    get:
      operationId: forced
      parameters:
        - name: name
          in: path
          required: true
          schema:
            type: string
      x-barbacane-dispatch:
        name: http-upstream
        config:
          url: "{url}"
          timeout: 10.0
      responses:
        "200":
          description: OK
"#,
        rules = rules_in(temp.path(), &fixture("waf-rules")),
        url = upstream.uri()
    );
    let path = temp.path().join("waf-forced.yaml");
    std::fs::write(&path, spec).expect("write spec");
    let http_upstream = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/http-upstream/http-upstream.wasm");
    std::fs::write(
        temp.path().join("barbacane.yaml"),
        format!(
            "plugins:\n  http-upstream:\n    path: {}\n",
            http_upstream.display()
        ),
    )
    .expect("write manifest");
    let gateway = TestGateway::from_spec(path.to_str().expect("path"))
        .await
        .expect("gateway");

    let resp = gateway.get("/forced/zlib").await.expect("request");
    assert_eq!(assert_blocked(resp, 403).await, OUTBOUND_ANOMALY_RULE);
    // A raw deflate stream is not HTTP's deflate (RFC 9110 8.4.1.2): it is
    // refused, and the leak does not reach the client either way.
    let resp = gateway.get("/forced/raw").await.expect("request");
    let status = resp.status().as_u16();
    let body = resp.bytes().await.expect("body");
    assert!(
        status >= 400 && !body.windows(12).any(|w| w == b"SECRET_TOKEN"),
        "raw deflate sent unasked answered {status}"
    );
    let resp = gateway.get("/forced/opaque").await.expect("request");
    assert_eq!(resp.status(), 200);
    let metrics = gateway
        .admin_get("/metrics")
        .await
        .expect("metrics")
        .text()
        .await
        .expect("metrics body");
    assert!(
        metrics.lines().any(
            |l| l.starts_with("barbacane_waf_response_body_skipped_total") && !l.ends_with(" 0")
        ),
        "a body in an encoding the gateway cannot read was not counted as skipped"
    );
}

/// A gateway with the fixture rule set in blocking mode in front of one
/// operation taking form, multipart and XML bodies, which the gateway does
/// not parse for this operation (no schema), so only the WAF reads them.
async fn body_gateway() -> (tempfile::TempDir, TestGateway) {
    body_gateway_with_rules(&fixture("waf-rules")).await
}

async fn body_gateway_with_rules(rules: &str) -> (tempfile::TempDir, TestGateway) {
    let temp = tempfile::TempDir::new().expect("temp dir");
    let rules = rules_in(temp.path(), rules);
    let spec = format!(
        r#"openapi: "3.1.0"
info:
  title: WAF request bodies
  version: "1.0.0"
x-barbacane-waf:
  ruleset: {rules}
  paranoia_level: 1
  mode: blocking
  thresholds:
    inbound: 5
    outbound: 4
paths:
  /upload:
    post:
      operationId: upload
      requestBody:
        content:
          application/x-www-form-urlencoded: {{}}
          multipart/form-data: {{}}
          application/xml: {{}}
      x-barbacane-dispatch:
        name: mock
        config:
          status: 200
          body: '{{"status": "ok"}}'
          content_type: application/json
      responses:
        "200":
          description: OK
"#,
        rules = rules,
    );
    let path = temp.path().join("waf-bodies.yaml");
    std::fs::write(&path, spec).expect("write spec");
    let mock =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/mock/mock.wasm");
    std::fs::write(
        temp.path().join("barbacane.yaml"),
        format!("plugins:\n  mock:\n    path: {}\n", mock.display()),
    )
    .expect("write manifest");
    let gateway = TestGateway::from_spec(path.to_str().expect("path"))
        .await
        .expect("gateway");
    (temp, gateway)
}

async fn post(gateway: &TestGateway, content_type: &str, body: Vec<u8>) -> reqwest::Response {
    gateway
        .request_builder(reqwest::Method::POST, "/upload")
        .header("content-type", content_type)
        .body(body)
        .send()
        .await
        .expect("request")
}

#[tokio::test]
async fn a_body_the_waf_reads_otherwise_than_applications_is_refused() {
    let (_temp, gateway) = body_gateway().await;
    let multipart = |dispositions: &[&str]| {
        let mut body = "--b\r\n".to_string();
        for d in dispositions {
            body.push_str(&format!("Content-Disposition: {d}\r\n"));
        }
        body.push_str("\r\nvalue\r\n--b--\r\n");
        body.into_bytes()
    };
    let form = |n: usize| {
        (0..n)
            .map(|i| format!("a{i}=1"))
            .collect::<Vec<_>>()
            .join("&")
            .into_bytes()
    };

    let refused = [
        (
            "multipart/form-data; boundary=b",
            multipart(&[
                r#"form-data; name="q""#,
                r#"form-data; name="f"; filename="a.txt""#,
            ]),
        ),
        (
            "application/xml",
            br#"<!DOCTYPE r [<!ENTITY e "x">]><r>&e;</r>"#.to_vec(),
        ),
        ("application/x-www-form-urlencoded", form(1_001)),
    ];
    for (content_type, body) in refused {
        let resp = post(&gateway, content_type, body).await;
        assert_eq!(assert_blocked(resp, 400).await, 200_002, "{content_type}");
    }

    let allowed = [
        (
            "multipart/form-data; boundary=b",
            multipart(&[r#"form-data; name="q""#]),
        ),
        ("application/xml", b"<r>x</r>".to_vec()),
        ("application/x-www-form-urlencoded", form(1_000)),
    ];
    for (content_type, body) in allowed {
        let resp = post(&gateway, content_type, body).await;
        assert_eq!(resp.status(), 200, "{content_type}");
    }
}

/// An HTTP/2 request carries its host in `:authority`, not in a Host header:
/// the WAF sees it as the Host header an HTTP/1.1 client sends, so a rule on a
/// missing Host (CRS 920280) passes both.
#[tokio::test]
async fn an_http2_request_shows_the_waf_its_host() {
    let rules = tempfile::TempDir::new().expect("temp dir");
    std::fs::write(
        rules.path().join("010-host.conf"),
        r#"SecRule &REQUEST_HEADERS:Host "@eq 0" "id:920280,phase:1,deny,status:403"
"#,
    )
    .expect("write rules");
    let (_temp, gateway) = body_gateway_with_rules(rules.path().to_str().expect("path")).await;
    let http2 = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .expect("client");
    for (name, client) in [("HTTP/1.1", reqwest::Client::new()), ("HTTP/2", http2)] {
        let resp = client
            .post(format!("{}/upload", gateway.base_url()))
            .header("content-type", "application/x-www-form-urlencoded")
            .body("a=1")
            .send()
            .await
            .expect("request");
        assert_eq!(resp.status(), 200, "{name}");
    }
}

#[tokio::test]
async fn a_chained_rule_reads_what_its_first_rule_set() {
    // The shape of CRS 920480: the first rule captures the charset into a TX
    // variable, and the chained rule tests that variable.
    let rules = tempfile::TempDir::new().expect("temp dir");
    std::fs::write(
        rules.path().join("010-charset.conf"),
        r#"SecAction "id:900990,phase:1,pass,nolog,setvar:'tx.allowed_charsets=|utf-8|'"
SecRule REQUEST_HEADERS:Content-Type "@rx charset\s*=\s*([^;\s]+)" "id:920480,phase:1,deny,status:403,capture,setvar:'tx.charset=|%{tx.1}|',chain"
    SecRule TX:charset "!@within %{tx.allowed_charsets}" "t:lowercase"
"#,
    )
    .expect("write rules");
    let (_temp, gateway) = body_gateway_with_rules(rules.path().to_str().expect("path")).await;
    let resp = post(
        &gateway,
        "application/x-www-form-urlencoded; charset=ibm037",
        b"a=1".to_vec(),
    )
    .await;
    assert_eq!(assert_blocked(resp, 403).await, 920_480);
    let resp = post(
        &gateway,
        "application/x-www-form-urlencoded; charset=utf-8",
        b"a=1".to_vec(),
    )
    .await;
    assert_eq!(resp.status(), 200);
}
