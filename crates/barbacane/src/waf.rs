//! The WAF pipeline stage.
//!
//! Runs once the route is known and the body is read, before spec validation
//! and the middleware chain. The two models are independent: the spec is a
//! positive model that says what a request may look like, and the rule set is
//! a negative model that recognises attack shapes whether or not they are
//! schema-valid. A schema-valid `?q=1' OR 1=1--` is exactly what the rule set
//! exists to catch, and an attack shape is refused before anything else runs
//! on the request.
//!
//! The rule set arrives already parsed and validated from the artifact, so
//! this module compiles it once at startup and evaluates it per request.

use barbacane_compiler::artifact::{AuditEngine, Manifest, SealedRuleSet, WafMode};
use parapet::transaction::EngineMode;
use parapet::{RuleSet, Transaction, Verdict};
use serde::Serialize;

/// The rule id a block for an unparseable request body is reported under,
/// ModSecurity's for the same check.
pub const UNPARSED_BODY_RULE_ID: u32 = 200_002;

/// A compiled rule set plus the policy that decides what it does.
pub struct WafStage {
    rules: RuleSet,
    mode: EngineMode,
    /// Seeded as `tx.blocking_paranoia_level`, which gates whole CRS rule
    /// files. Left unset it reads as 0 and CRS skips almost everything.
    paranoia_level: u8,
    inbound_threshold: i64,
    outbound_threshold: i64,
    /// Largest response body, in bytes, that phase-4 rules inspect.
    max_response_body: usize,
    /// Largest request body, decoded, the request rules read: the gateway's
    /// body limit.
    max_request_body: usize,
    /// When to write a per-transaction audit record.
    audit: AuditEngine,
}

/// One rule that matched, for an audit record. Only rules that would appear in
/// the audit log (not `nolog`) are included.
#[derive(Debug, Clone, Serialize)]
pub struct WafAuditMatch {
    /// The rule's id.
    pub rule_id: u32,
    /// The rule's expanded `msg:`.
    pub message: String,
    /// The rule's expanded `logdata:`, empty if it had none.
    pub data: String,
    /// The rule's tags.
    pub tags: Vec<String>,
    /// The variable that matched, as `MATCHED_VAR_NAME` reports it.
    pub matched_var: String,
}

/// Whether a transaction should be audited under `engine`. `RelevantOnly` logs
/// a transaction that was blocked or matched at least one logged rule.
pub fn should_audit(engine: AuditEngine, blocked: bool, matched: bool) -> bool {
    match engine {
        AuditEngine::Off => false,
        AuditEngine::On => true,
        AuditEngine::RelevantOnly => blocked || matched,
    }
}

/// An inspection in progress, held between the request and response phases.
///
/// CRS accumulates anomaly scores in `TX` across phases, and the outbound
/// blocking rule reads what the inbound rules wrote, so response inspection
/// has to continue the same transaction rather than start a new one.
pub struct WafInspection<'r> {
    tx: Transaction<'r>,
    /// Why the request body was not inspected, when detection-only mode let
    /// an unreadable one through; it counts as a match of rule 200002.
    unparsed_body: Option<String>,
}

/// What the stage decided about a request.
pub enum WafDecision {
    /// Nothing interrupted the request.
    Allow,
    /// A rule interrupted it.
    Block {
        /// Status to return.
        status: u16,
        /// The rule that interrupted, for logging and metrics.
        rule_id: u32,
        /// The rule's message, if it had one.
        message: String,
    },
}

impl WafStage {
    /// Build the stage from a verified artifact's rule set, if the manifest
    /// enables the WAF.
    ///
    /// Compiles the rule set once. This is the cost the compile-time design
    /// buys down: without it the automata would be rebuilt per request.
    pub fn from_rules(
        manifest: &Manifest,
        sealed: Option<SealedRuleSet>,
    ) -> Result<Option<Self>, String> {
        if !manifest.waf.enabled {
            return Ok(None);
        }
        let Some(sealed) = sealed else {
            return Err(
                "the manifest enables the WAF but the artifact carries no rule set".to_string(),
            );
        };

        // The sealed rule set is its own data loader: `@pmFromFile` phrase
        // lists travel in the artifact beside the rules, so the gateway needs
        // no filesystem access to compile them.
        //
        // The compiler already refused anything unenforceable, so a failure
        // here means the artifact and this binary disagree about what SecLang
        // this build supports. Refusing to start is correct: the alternative
        // is running with rules missing and no signal.
        let rules = RuleSet::compile(&sealed.directives, &sealed).map_err(|e| {
            format!(
                "the artifact's WAF rule set cannot be compiled by this build: {e}. \
                 The artifact was built by a different version; recompile it."
            )
        })?;

        Ok(Some(WafStage {
            rules,
            mode: match manifest.waf.mode {
                WafMode::Blocking => EngineMode::Blocking,
                WafMode::DetectionOnly => EngineMode::DetectionOnly,
            },
            paranoia_level: manifest.waf.paranoia_level,
            inbound_threshold: manifest.waf.inbound_threshold,
            outbound_threshold: manifest.waf.outbound_threshold,
            // Saturate rather than truncate: a cap larger than the address
            // space means "no effective limit", never a wrapped small value
            // that would silently stop inspecting bodies it should.
            max_response_body: usize::try_from(manifest.waf.max_response_body)
                .unwrap_or(usize::MAX),
            max_request_body: usize::MAX,
            audit: manifest.waf.audit,
        }))
    }

    /// Largest response body, in bytes, that phase-4 rules inspect. A buffered
    /// response at or under this is collected and inspected; a larger or
    /// streamed one has its body skipped.
    pub fn response_body_cap(&self) -> usize {
        self.max_response_body
    }

    /// When the stage writes a per-transaction audit record.
    pub fn audit_engine(&self) -> AuditEngine {
        self.audit
    }

    /// How many rules the stage carries.
    pub fn rule_count(&self) -> usize {
        self.rules.rule_count()
    }

    /// How many rules run on the request side (phases 1 and 2) versus the
    /// response side (phases 3, 4 and 5). Reported at startup.
    pub fn rules_by_direction(&self) -> (usize, usize) {
        use parapet::Phase::*;
        let request =
            self.rules.rules_in_phase(RequestHeaders) + self.rules.rules_in_phase(RequestBody);
        let response = self.rules.rules_in_phase(ResponseHeaders)
            + self.rules.rules_in_phase(ResponseBody)
            + self.rules.rules_in_phase(Logging);
        (request, response)
    }

    /// Whether the stage will actually interrupt a request.
    pub fn is_blocking(&self) -> bool {
        self.mode == EngineMode::Blocking
    }

    /// Inspect a request through phases 1 and 2.
    ///
    /// `remote_addr` feeds `REMOTE_ADDR`, which CRS reputation and rate rules
    /// read; passing the proxy's own address there would make those rules
    /// judge the wrong client.
    #[allow(clippy::too_many_arguments)]
    pub fn inspect_request<'r>(
        &'r self,
        method: &str,
        uri: &str,
        authority: Option<&str>,
        protocol: &str,
        headers: &[(String, String)],
        body: &[u8],
        content_type: Option<&str>,
        remote_addr: Option<&str>,
    ) -> (WafDecision, WafInspection<'r>) {
        let mut tx = Transaction::new(&self.rules, self.mode);

        // CRS gates entire rule files on these, and an unset variable reads as
        // zero, so seeding them is not optional.
        tx.set_tx(
            "blocking_paranoia_level",
            self.paranoia_level.to_string().into_bytes(),
        );
        tx.set_tx(
            "detection_paranoia_level",
            self.paranoia_level.to_string().into_bytes(),
        );
        tx.set_tx(
            "inbound_anomaly_score_threshold",
            self.inbound_threshold.to_string().into_bytes(),
        );
        tx.set_tx(
            "outbound_anomaly_score_threshold",
            self.outbound_threshold.to_string().into_bytes(),
        );

        if let Some(addr) = remote_addr {
            tx.set_remote_addr(addr.as_bytes().to_vec());
        }

        tx.process_uri(method, uri, protocol);
        for (name, value) in headers {
            tx.add_request_header(name, value);
        }
        // HTTP/2 carries the authority in the :authority pseudo-header, which
        // hyper exposes on the URI rather than as a Host header, so an h2
        // request arrives with no Host header. Synthesize one from the URI
        // authority when absent, so Host-based rules (CRS 920280 "missing Host",
        // 920350 "Host is a numeric IP", ...) see the value an HTTP/1.1 client
        // would send. add_request_header also records it in REQUEST_HEADERS_NAMES.
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            if let Some(authority) = authority {
                tx.add_request_header("Host", authority);
            }
        }
        let verdict = tx.process_request_headers();
        if let decision @ WafDecision::Block { .. } = Self::decide(&tx, verdict) {
            return (
                decision,
                WafInspection {
                    tx,
                    unparsed_body: None,
                },
            );
        }

        // The rules read the body as the application does: decoded from the
        // codings `Content-Encoding` names. One the stage cannot decode is a
        // body it cannot read.
        let (body, undecodable) = match decoded_request_body(body, headers, self.max_request_body) {
            Ok(body) => (body, None),
            Err(reason) => (std::borrow::Cow::Borrowed(&[][..]), Some(reason)),
        };
        if !body.is_empty() {
            tx.set_request_body(&body, content_type);
        }
        let verdict = tx.process_request_body();
        let mut decision = Self::decide(&tx, verdict);
        let mut unparsed_body = None;
        // A body its type's parser cannot read has not been inspected, and an
        // application may read it all the same (a JSON byte order mark, `NaN`,
        // deep nesting), so a blocking stage refuses it, as ModSecurity's
        // recommended rule 200002 does; detection-only records it.
        if matches!(decision, WafDecision::Allow) {
            let unreadable = undecodable.or_else(|| match tx.body_error() {
                Some(parapet::collections::BodyError::Malformed(detail)) => {
                    Some(detail.to_string())
                }
                _ => None,
            });
            if let Some(detail) = unreadable {
                let message = format!("request body cannot be parsed for inspection: {detail}");
                if self.is_blocking() {
                    decision = WafDecision::Block {
                        status: 400,
                        rule_id: UNPARSED_BODY_RULE_ID,
                        message,
                    };
                } else {
                    unparsed_body = Some(message);
                }
            }
        }
        (decision, WafInspection { tx, unparsed_body })
    }

    /// The stage, reading request bodies that decode to at most `limit`
    /// bytes.
    pub fn with_max_request_body(mut self, limit: usize) -> Self {
        self.max_request_body = limit;
        self
    }

    fn decide(tx: &Transaction<'_>, verdict: Verdict) -> WafDecision {
        match verdict {
            Verdict::Allow => WafDecision::Allow,
            Verdict::Deny { status, rule_id } => WafDecision::Block {
                status,
                rule_id,
                message: tx
                    .matches()
                    .iter()
                    .rev()
                    .find(|m| m.id == Some(rule_id))
                    .map(|m| m.message.clone())
                    .unwrap_or_default(),
            },
        }
    }
}

impl WafInspection<'_> {
    /// Inspect the response through phases 3, 4 and 5.
    ///
    /// The body is inspected only when one is supplied. A streamed or oversized
    /// response passes `None`: its headers are inspected (phase 3) but its body
    /// is not, since it has already reached the client by the time a phase-4
    /// rule could block. CRS phase-4 rules are mostly data-leakage detection:
    /// stack traces, SQL errors, source code and credentials in a response body.
    ///
    /// A block in phase 3 skips phase 4, but phase 5 (logging and correlation)
    /// runs on every transaction, including a blocked one, so its correlation
    /// rules contribute to the audit record.
    pub fn inspect_response(
        &mut self,
        status: u16,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> WafDecision {
        self.tx.set_response_status(status);
        for (name, value) in headers {
            self.tx.add_response_header(name, value);
        }
        if let Some(body) = body {
            self.tx.set_response_body(body);
        }

        self.tx.process_response_headers();
        self.tx.process_response_body();
        let verdict = self.tx.process_logging();
        WafStage::decide(&self.tx, verdict)
    }

    /// The ids of every rule that matched, for the match counter. Includes
    /// rules that only scored, which is what detection-only mode needs.
    pub fn matched_rule_ids(&self) -> Vec<u32> {
        let mut ids = self.tx.matched_ids();
        if self.unparsed_body.is_some() {
            ids.push(UNPARSED_BODY_RULE_ID);
        }
        ids
    }

    /// Run phase 5 (logging and correlation) on a request that blocked before
    /// reaching response inspection, so a request-phase block is logged the
    /// same as one that reached the response. The response path runs phase 5
    /// through `inspect_response`, so this is only for the request-block path.
    pub fn run_logging(&mut self) {
        self.tx.process_logging();
    }

    /// The rules that matched and would appear in the audit log, in match
    /// order. Excludes `nolog` rules, which matched and scored but do not log.
    pub fn audit_matches(&self) -> Vec<WafAuditMatch> {
        let mut matches: Vec<WafAuditMatch> = self
            .tx
            .matches()
            .iter()
            .filter(|m| m.logged)
            .map(|m| WafAuditMatch {
                rule_id: m.id.unwrap_or(0),
                message: m.message.clone(),
                data: m.data.clone(),
                tags: m.tags.clone(),
                matched_var: m.matched_name.clone(),
            })
            .collect();
        if let Some(message) = &self.unparsed_body {
            matches.push(WafAuditMatch {
                rule_id: UNPARSED_BODY_RULE_ID,
                message: message.clone(),
                data: String::new(),
                tags: Vec::new(),
                matched_var: "REQBODY_ERROR".to_string(),
            });
        }
        matches
    }

    /// The outbound anomaly score the response accumulated, for logging.
    pub fn outbound_score(&self) -> i64 {
        self.tx.anomaly_score("blocking_outbound_anomaly_score")
    }

    /// The inbound anomaly score the request accumulated, for logging.
    pub fn inbound_score(&self) -> i64 {
        self.tx.anomaly_score("blocking_inbound_anomaly_score")
    }
}

/// The request body as the rules read it: decoded from each `gzip` or
/// `deflate` coding `Content-Encoding` names, the last applied first. `Err`
/// says why when a coding is another, the body does not decode, or it decodes
/// past `limit` bytes.
fn decoded_request_body<'b>(
    body: &'b [u8],
    headers: &[(String, String)],
    limit: usize,
) -> Result<std::borrow::Cow<'b, [u8]>, String> {
    use std::io::Read;
    let codings: Vec<String> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .flat_map(|(_, value)| value.split(','))
        .map(|coding| coding.trim().to_ascii_lowercase())
        .filter(|coding| !coding.is_empty() && coding != "identity")
        .collect();
    if codings.is_empty() || body.is_empty() {
        return Ok(std::borrow::Cow::Borrowed(body));
    }
    let mut data = body.to_vec();
    for coding in codings.iter().rev() {
        let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
        let mut decoded = Vec::new();
        let read = match coding.as_str() {
            "gzip" | "x-gzip" => flate2::read::GzDecoder::new(&data[..])
                .take(cap)
                .read_to_end(&mut decoded),
            "deflate" => flate2::read::ZlibDecoder::new(&data[..])
                .take(cap)
                .read_to_end(&mut decoded),
            other => {
                return Err(format!(
                    "it is encoded with {other}, which the WAF does not decode"
                ))
            }
        };
        read.map_err(|e| format!("its {coding} encoding does not decode: {e}"))?;
        if decoded.len() > limit {
            return Err(format!("it decodes to more than {limit} bytes"));
        }
        data = decoded;
    }
    Ok(std::borrow::Cow::Owned(data))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A rule set with one request-phase rule and response-phase rules in
    /// phases 3, 4 and 5. Rule 5 matches on every response, so its presence in
    /// `matched_ids` shows phase 5 ran.
    fn stage(mode: EngineMode) -> WafStage {
        let source = r#"
SecRule ARGS "@rx attack" "id:1,phase:2,deny,status:403,msg:'inbound'"
SecRule RESPONSE_BODY "@rx secret" "id:2,phase:4,deny,status:403,msg:'outbound leak'"
SecRule RESPONSE_HEADERS:X-Debug "@rx ." "id:3,phase:3,deny,status:403,msg:'debug header'"
SecRule REMOTE_ADDR "@rx ." "id:5,phase:5,pass,nolog,msg:'phase 5 ran'"
"#;
        let directives = parapet::parse(source, "test.conf").expect("must parse");
        let rules = RuleSet::compile(&directives, &parapet::NoDataLoader).expect("must compile");
        WafStage {
            rules,
            mode,
            paranoia_level: 1,
            inbound_threshold: 5,
            outbound_threshold: 4,
            max_response_body: 1_048_576,
            max_request_body: usize::MAX,
            audit: AuditEngine::RelevantOnly,
        }
    }

    fn inspect<'r>(stage: &'r WafStage, uri: &str) -> (WafDecision, WafInspection<'r>) {
        stage.inspect_request(
            "GET",
            uri,
            None,
            "HTTP/1.1",
            &[("Host".to_string(), "example.test".to_string())],
            b"",
            None,
            Some("203.0.113.7"),
        )
    }

    /// A form body sent under `encoding`, as `inspect_request` sees it.
    fn inspect_encoded<'r>(
        stage: &'r WafStage,
        body: &[u8],
        encoding: &str,
    ) -> (WafDecision, WafInspection<'r>) {
        stage.inspect_request(
            "POST",
            "/submit",
            None,
            "HTTP/1.1",
            &[
                ("Host".to_string(), "example.test".to_string()),
                ("Content-Encoding".to_string(), encoding.to_string()),
            ],
            body,
            Some("application/x-www-form-urlencoded"),
            Some("203.0.113.7"),
        )
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    /// The rules read a gzip or deflate request body decoded, as the
    /// application does: the attack in it is found.
    #[test]
    fn an_encoded_request_body_is_inspected_decoded() {
        use std::io::Write;
        let blocking = stage(EngineMode::Blocking);
        let form = b"comment=attack";
        let (decision, _) = inspect_encoded(&blocking, &gzip(form), "gzip");
        assert!(
            matches!(decision, WafDecision::Block { rule_id: 1, .. }),
            "gzip"
        );
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zlib.write_all(form).unwrap();
        let (decision, _) = inspect_encoded(&blocking, &zlib.finish().unwrap(), "deflate");
        assert!(
            matches!(decision, WafDecision::Block { rule_id: 1, .. }),
            "deflate"
        );
        let (decision, _) = inspect_encoded(&blocking, &gzip(b"comment=fine"), "gzip");
        assert!(matches!(decision, WafDecision::Allow));
    }

    /// A body in an encoding the stage does not decode, or one that decodes
    /// past the body limit, is a body it cannot read: refused when blocking
    /// (rule 200002), recorded in detection-only.
    #[test]
    fn an_undecodable_request_body_is_unreadable() {
        let blocking = stage(EngineMode::Blocking).with_max_request_body(1024);
        for (body, encoding) in [
            (b"\x1b\x00opaque".to_vec(), "br"),
            (b"not gzip at all".to_vec(), "gzip"),
            (gzip(&vec![b'a'; 4096]), "gzip"),
        ] {
            let (decision, _) = inspect_encoded(&blocking, &body, encoding);
            assert!(
                matches!(
                    decision,
                    WafDecision::Block {
                        rule_id: UNPARSED_BODY_RULE_ID,
                        ..
                    }
                ),
                "{encoding}"
            );
        }
        let detecting = stage(EngineMode::DetectionOnly);
        let (decision, inspection) = inspect_encoded(&detecting, b"\x1b\x00opaque", "br");
        assert!(matches!(decision, WafDecision::Allow));
        assert!(inspection
            .matched_rule_ids()
            .contains(&UNPARSED_BODY_RULE_ID));
    }

    #[test]
    fn counts_rules_by_direction() {
        // Reported at startup: one request-phase rule, three response-phase
        // rules (phases 3, 4 and 5).
        let (request, response) = stage(EngineMode::Blocking).rules_by_direction();
        assert_eq!(request, 1);
        assert_eq!(response, 3);
    }

    #[test]
    fn a_request_phase_rule_blocks() {
        let stage = stage(EngineMode::Blocking);
        let (decision, _) = inspect(&stage, "/?q=attack");
        match decision {
            WafDecision::Block {
                status,
                rule_id,
                message,
            } => {
                assert_eq!(status, 403);
                assert_eq!(rule_id, 1);
                assert_eq!(message, "inbound");
            }
            WafDecision::Allow => panic!("should have blocked"),
        }
    }

    #[test]
    fn a_request_body_rule_blocks() {
        // The phase-2 ARGS rule must also see JSON body fields: the body
        // inspection path (set_request_body + process_request_body) runs when a
        // body is supplied. A JSON body is flattened into ARGS by content type.
        let stage = stage(EngineMode::Blocking);
        let (decision, _) = stage.inspect_request(
            "POST",
            "/submit",
            None,
            "HTTP/1.1",
            &[("Host".to_string(), "example.test".to_string())],
            br#"{"comment":"attack"}"#,
            Some("application/json"),
            Some("203.0.113.7"),
        );
        assert!(
            matches!(decision, WafDecision::Block { rule_id: 1, .. }),
            "an attack in a JSON body should match the ARGS rule"
        );
    }

    #[test]
    fn a_body_its_parser_cannot_read_is_refused_when_blocking() {
        let body = |stage: &WafStage, body: &[u8]| {
            stage
                .inspect_request(
                    "POST",
                    "/submit",
                    None,
                    "HTTP/1.1",
                    &[("Host".to_string(), "example.test".to_string())],
                    body,
                    Some("application/json"),
                    Some("203.0.113.7"),
                )
                .0
        };
        let blocking = stage(EngineMode::Blocking);
        for unreadable in [
            &b"\xef\xbb\xbf{\"comment\":\"attack\"}"[..],
            br#"{"comment":"attack","n":NaN}"#,
            br#"{"comment":"#,
        ] {
            assert!(
                matches!(
                    body(&blocking, unreadable),
                    WafDecision::Block {
                        status: 400,
                        rule_id: UNPARSED_BODY_RULE_ID,
                        ..
                    }
                ),
                "{}",
                String::from_utf8_lossy(unreadable)
            );
        }
        assert!(matches!(
            body(&blocking, br#"{"comment":"fine"}"#),
            WafDecision::Allow
        ));
        // Detection-only lets it through and records it as rule 200002, for
        // the match counter and the audit record.
        let detecting = stage(EngineMode::DetectionOnly);
        let inspect = |body: &[u8]| {
            detecting.inspect_request(
                "POST",
                "/submit",
                None,
                "HTTP/1.1",
                &[("Host".to_string(), "example.test".to_string())],
                body,
                Some("application/json"),
                Some("203.0.113.7"),
            )
        };
        let (decision, inspection) = inspect(br#"{"comment":"#);
        assert!(matches!(decision, WafDecision::Allow));
        assert!(inspection
            .matched_rule_ids()
            .contains(&UNPARSED_BODY_RULE_ID));
        assert!(inspection
            .audit_matches()
            .iter()
            .any(|m| m.rule_id == UNPARSED_BODY_RULE_ID));
        let (_, readable) = inspect(br#"{"comment":"fine"}"#);
        assert!(!readable.matched_rule_ids().contains(&UNPARSED_BODY_RULE_ID));
    }

    #[test]
    fn matched_ids_and_score_are_exposed() {
        let stage = stage(EngineMode::Blocking);
        let (_, inspection) = inspect(&stage, "/?q=attack");
        assert!(
            inspection.matched_rule_ids().contains(&1),
            "the matched rule id should be reported"
        );
        // The scoring rule ran, so a non-negative inbound score is available.
        assert!(inspection.inbound_score() >= 0);
    }

    #[test]
    fn a_clean_request_is_allowed() {
        let stage = stage(EngineMode::Blocking);
        assert!(matches!(inspect(&stage, "/?q=fine").0, WafDecision::Allow));
    }

    /// A stage whose only rule mirrors CRS 920280: block when there is no Host
    /// header.
    fn host_rule_stage() -> WafStage {
        let source = r#"SecRule &REQUEST_HEADERS:Host "@eq 0" "id:920280,phase:2,deny,status:403,msg:'missing host'""#;
        let directives = parapet::parse(source, "host.conf").expect("must parse");
        let rules = RuleSet::compile(&directives, &parapet::NoDataLoader).expect("must compile");
        WafStage {
            rules,
            mode: EngineMode::Blocking,
            paranoia_level: 1,
            inbound_threshold: 5,
            outbound_threshold: 4,
            max_response_body: 1_048_576,
            max_request_body: usize::MAX,
            audit: AuditEngine::RelevantOnly,
        }
    }

    #[test]
    fn http2_authority_is_exposed_as_host_header() {
        // HTTP/2 carries the authority in :authority, which hyper puts on the
        // URI rather than a Host header, so an h2 request arrives with no Host
        // header and an origin-form target. It must not trip the missing-Host
        // rule.
        let stage = host_rule_stage();
        let (decision, _) = stage.inspect_request(
            "GET",
            "/path",
            Some("api.example.test"),
            "HTTP/2.0",
            &[], // h2: no Host header
            b"",
            None,
            Some("203.0.113.7"),
        );
        assert!(
            matches!(decision, WafDecision::Allow),
            "Host synthesized from the authority should satisfy 920280"
        );
    }

    #[test]
    fn a_genuinely_missing_host_still_matches_920280() {
        // No Host header and no authority in the URI (origin-form) is a real
        // missing-Host request and must still be caught.
        let stage = host_rule_stage();
        let (decision, _) = stage.inspect_request(
            "GET",
            "/path",
            None,
            "HTTP/1.1",
            &[],
            b"",
            None,
            Some("203.0.113.7"),
        );
        assert!(
            matches!(
                decision,
                WafDecision::Block {
                    rule_id: 920280,
                    ..
                }
            ),
            "a request with neither Host header nor authority must match 920280"
        );
    }

    #[test]
    fn detection_only_records_without_blocking() {
        let stage = stage(EngineMode::DetectionOnly);
        assert!(!stage.is_blocking());
        assert!(matches!(
            inspect(&stage, "/?q=attack").0,
            WafDecision::Allow
        ));
    }

    #[test]
    fn a_response_body_rule_blocks() {
        let stage = stage(EngineMode::Blocking);
        let (decision, mut inspection) = inspect(&stage, "/?q=fine");
        assert!(matches!(decision, WafDecision::Allow));

        let decision = inspection.inspect_response(200, &[], Some(b"this leaks a secret"));
        match decision {
            WafDecision::Block {
                rule_id, message, ..
            } => {
                assert_eq!(rule_id, 2);
                assert_eq!(message, "outbound leak");
            }
            WafDecision::Allow => panic!("the response body rule should have blocked"),
        }
    }

    #[test]
    fn a_response_header_rule_blocks() {
        let stage = stage(EngineMode::Blocking);
        let (_, mut inspection) = inspect(&stage, "/?q=fine");
        let decision = inspection.inspect_response(
            200,
            &[("X-Debug".to_string(), "stacktrace".to_string())],
            Some(b"clean"),
        );
        assert!(matches!(decision, WafDecision::Block { rule_id: 3, .. }));
    }

    #[test]
    fn a_clean_response_is_allowed() {
        let stage = stage(EngineMode::Blocking);
        let (_, mut inspection) = inspect(&stage, "/?q=fine");
        assert!(matches!(
            inspection.inspect_response(200, &[], Some(b"nothing to see")),
            WafDecision::Allow
        ));
    }

    #[test]
    fn a_streamed_response_can_be_inspected_without_a_body() {
        // Callers that stream pass None: the body has already gone to the
        // client, so only headers can be judged.
        let stage = stage(EngineMode::Blocking);
        let (_, mut inspection) = inspect(&stage, "/?q=fine");
        assert!(matches!(
            inspection.inspect_response(200, &[], None),
            WafDecision::Allow
        ));
    }

    #[test]
    fn phase_five_runs_on_a_non_blocked_response() {
        let stage = stage(EngineMode::Blocking);
        let (_, mut inspection) = inspect(&stage, "/?q=fine");
        assert!(matches!(
            inspection.inspect_response(200, &[], Some(b"nothing to see")),
            WafDecision::Allow
        ));
        assert!(
            inspection.matched_rule_ids().contains(&5),
            "phase 5 must run when the response was not blocked"
        );
    }

    #[test]
    fn should_audit_follows_the_engine_policy() {
        use AuditEngine::*;
        // Off never logs.
        assert!(!should_audit(Off, true, true));
        assert!(!should_audit(Off, false, false));
        // On always logs.
        assert!(should_audit(On, false, false));
        assert!(should_audit(On, true, true));
        // RelevantOnly logs a block or a match, nothing else.
        assert!(should_audit(RelevantOnly, true, false));
        assert!(should_audit(RelevantOnly, false, true));
        assert!(!should_audit(RelevantOnly, false, false));
    }

    #[test]
    fn audit_matches_report_the_rule_that_matched() {
        let stage = stage(EngineMode::Blocking);
        let (_, mut inspection) = inspect(&stage, "/?q=fine");
        let _ = inspection.inspect_response(200, &[], Some(b"this leaks a secret"));
        let matches = inspection.audit_matches();
        let outbound = matches.iter().find(|m| m.rule_id == 2);
        let outbound = outbound.expect("the phase-4 rule should be in the audit matches");
        assert_eq!(outbound.message, "outbound leak");
    }

    #[test]
    fn audit_matches_exclude_nolog_rules() {
        let source = r#"
SecRule ARGS "@rx attack" "id:10,phase:2,pass,msg:'logged'"
SecRule ARGS "@rx attack" "id:11,phase:2,pass,nolog,msg:'silent'"
"#;
        let directives = parapet::parse(source, "test.conf").expect("must parse");
        let rules = RuleSet::compile(&directives, &parapet::NoDataLoader).expect("must compile");
        let stage = WafStage {
            rules,
            mode: EngineMode::Blocking,
            paranoia_level: 1,
            inbound_threshold: 5,
            outbound_threshold: 4,
            max_response_body: 1_048_576,
            max_request_body: usize::MAX,
            audit: AuditEngine::RelevantOnly,
        };
        let (_, inspection) = inspect(&stage, "/?q=attack");
        let ids: Vec<u32> = inspection
            .audit_matches()
            .iter()
            .map(|m| m.rule_id)
            .collect();
        assert!(ids.contains(&10), "a logged rule must appear in the audit");
        assert!(
            !ids.contains(&11),
            "a nolog rule must not appear in the audit"
        );
    }

    /// The engine stops phase processing after a disruptive verdict, so phases
    /// after the blocking one do not run.
    #[test]
    fn a_phase_three_block_skips_phase_four_but_runs_phase_five() {
        let stage = stage(EngineMode::Blocking);
        let (_, mut inspection) = inspect(&stage, "/?q=fine");
        let decision = inspection.inspect_response(
            200,
            &[("X-Debug".to_string(), "stacktrace".to_string())],
            Some(b"this leaks a secret"),
        );
        assert!(matches!(decision, WafDecision::Block { rule_id: 3, .. }));
        let matched = inspection.matched_rule_ids();
        assert!(
            !matched.contains(&2),
            "phase 4 must not run after a phase-3 block"
        );
        assert!(
            matched.contains(&5),
            "phase 5 runs even after a phase-3 block"
        );
    }
}
