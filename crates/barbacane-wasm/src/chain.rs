//! Middleware chain execution.
//!
//! Per SPEC-003 section 5, middlewares execute in order for on_request,
//! and reverse order for on_response. A middleware returning 1 from
//! on_request short-circuits the chain with an immediate response.

use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::error::WasmError;
use crate::instance::{PluginInstance, RequestContext};
use crate::trap::{TrapContext, TrapResult};

/// Callback for recording middleware metrics.
/// Parameters: middleware_name, phase ("request" or "response"), duration_secs,
/// short_circuit, failed (the call trapped or its output was unreadable).
pub type MetricsCallback<'a> = Option<&'a dyn Fn(&str, &str, f64, bool, bool)>;

/// The result of executing on_request on a single middleware.
#[derive(Debug)]
pub enum OnRequestResult {
    /// Continue to the next middleware with possibly modified request.
    Continue(Vec<u8>),
    /// Short-circuit with an immediate response.
    ShortCircuit(Vec<u8>),
}

/// Output format from middleware on_request.
///
/// The plugin sets output as JSON with this structure.
#[derive(Debug, Serialize, Deserialize)]
struct MiddlewareOutput {
    /// 0 = continue, 1 = short-circuit
    action: i32,
    /// The request (if continue) or response (if short-circuit)
    data: serde_json::Value,
}

/// A configured middleware in the chain.
#[derive(Debug, Clone)]
pub struct MiddlewareConfig {
    /// Plugin name.
    pub name: String,
    /// Plugin config as JSON.
    pub config: serde_json::Value,
}

impl MiddlewareConfig {
    /// Create a new middleware config.
    pub fn new(name: impl Into<String>, config: serde_json::Value) -> Self {
        Self {
            name: name.into(),
            config,
        }
    }
}

/// A middleware chain that executes multiple middlewares in sequence.
pub struct MiddlewareChain {
    /// Middleware configs in order of execution.
    configs: Vec<MiddlewareConfig>,
}

impl MiddlewareChain {
    /// Create a new empty middleware chain.
    pub fn new() -> Self {
        Self {
            configs: Vec::new(),
        }
    }

    /// Create a chain from a list of middleware configs.
    pub fn from_configs(configs: Vec<MiddlewareConfig>) -> Self {
        Self { configs }
    }

    /// Add a middleware to the chain.
    pub fn push(&mut self, config: MiddlewareConfig) {
        self.configs.push(config);
    }

    /// Get the number of middlewares in the chain.
    pub fn len(&self) -> usize {
        self.configs.len()
    }

    /// Check if the chain is empty.
    pub fn is_empty(&self) -> bool {
        self.configs.is_empty()
    }

    /// Get the middleware configs.
    pub fn configs(&self) -> &[MiddlewareConfig] {
        &self.configs
    }
}

impl Default for MiddlewareChain {
    fn default() -> Self {
        Self::new()
    }
}

/// Result of executing the full request chain.
#[derive(Debug)]
pub enum ChainResult {
    /// Chain completed, continue to dispatch.
    Continue {
        /// The final request after all middlewares.
        request: Vec<u8>,
        /// Context to pass to on_response chain.
        context: RequestContext,
    },
    /// Chain short-circuited with a response.
    ShortCircuit {
        /// The response from the short-circuiting middleware.
        response: Vec<u8>,
        /// Index of the middleware that short-circuited.
        middleware_index: usize,
        /// Context for response chain (partial).
        context: RequestContext,
    },
    /// Chain failed with an error.
    Error {
        /// The error that occurred.
        error: WasmError,
        /// The trap result for error handling.
        trap_result: TrapResult,
    },
}

/// Execute the on_request chain.
///
/// Processes middlewares in order. If any middleware returns 1 (short-circuit),
/// stops and returns the response. If all middlewares return 0 (continue),
/// returns the final request for dispatch.
pub fn execute_on_request(
    instances: &mut [PluginInstance],
    initial_request: &[u8],
    context: RequestContext,
) -> ChainResult {
    execute_on_request_with_metrics(instances, initial_request, context, None)
}

/// Execute the on_request chain with optional metrics recording.
pub fn execute_on_request_with_metrics(
    instances: &mut [PluginInstance],
    initial_request: &[u8],
    context: RequestContext,
    metrics_callback: MetricsCallback<'_>,
) -> ChainResult {
    let mut current_request = initial_request.to_vec();
    let mut current_context = context;

    for (index, instance) in instances.iter_mut().enumerate() {
        // Set context for this middleware
        instance.set_context(current_context.clone());

        // Record start time
        let start = Instant::now();
        let middleware_name = instance.name().to_string();

        // Call on_request
        match instance.on_request(&current_request) {
            Ok(result_code) => {
                let output = instance.take_output();

                // Parse the output to determine action
                match parse_middleware_output(&output, result_code) {
                    Ok(OnRequestResult::Continue(new_request)) => {
                        // Record metrics (not a short-circuit)
                        if let Some(callback) = metrics_callback {
                            callback(
                                &middleware_name,
                                "request",
                                start.elapsed().as_secs_f64(),
                                false,
                                false,
                            );
                        }
                        current_request = crate::body_access::keep_later_fields(
                            &current_request,
                            new_request,
                            crate::body_access::REQUEST_FIELDS_AFTER_1_0,
                        );
                        // Get context modifications from the middleware
                        current_context = instance.get_context();
                    }
                    Ok(OnRequestResult::ShortCircuit(response)) => {
                        // Record metrics (short-circuit)
                        if let Some(callback) = metrics_callback {
                            callback(
                                &middleware_name,
                                "request",
                                start.elapsed().as_secs_f64(),
                                true,
                                false,
                            );
                        }
                        // Get context modifications before short-circuit
                        let final_context = instance.get_context();
                        return ChainResult::ShortCircuit {
                            response,
                            middleware_index: index,
                            context: final_context,
                        };
                    }
                    Err(e) => {
                        // Record metrics for error case
                        if let Some(callback) = metrics_callback {
                            callback(
                                &middleware_name,
                                "request",
                                start.elapsed().as_secs_f64(),
                                false,
                                true,
                            );
                        }
                        return ChainResult::Error {
                            trap_result: TrapResult::from_error(&e, TrapContext::OnRequest),
                            error: e,
                        };
                    }
                }
            }
            Err(e) => {
                // Record metrics for error case
                if let Some(callback) = metrics_callback {
                    callback(
                        &middleware_name,
                        "request",
                        start.elapsed().as_secs_f64(),
                        false,
                        true,
                    );
                }
                return ChainResult::Error {
                    trap_result: TrapResult::from_error(&e, TrapContext::OnRequest),
                    error: e,
                };
            }
        }
    }

    ChainResult::Continue {
        request: current_request,
        context: current_context,
    }
}

/// A middleware failed during the on_response chain.
#[derive(Debug, thiserror::Error)]
#[error("plugin '{middleware}' on_response failed: {error}")]
pub struct OnResponseError {
    /// Name of the middleware that failed.
    pub middleware: String,
    /// What it failed with.
    #[source]
    pub error: WasmError,
}

/// Execute the on_response chain.
///
/// Processes middlewares in reverse order. A middleware that fails stops the
/// chain, and its error is returned (SPEC-003 section 6.4).
pub fn execute_on_response(
    instances: &mut [PluginInstance],
    initial_response: &[u8],
    context: RequestContext,
) -> Result<Vec<u8>, OnResponseError> {
    execute_on_response_with_metrics(instances, initial_response, context, None)
}

/// Execute the on_response chain with optional metrics recording.
pub fn execute_on_response_with_metrics(
    instances: &mut [PluginInstance],
    initial_response: &[u8],
    context: RequestContext,
    metrics_callback: MetricsCallback<'_>,
) -> Result<Vec<u8>, OnResponseError> {
    let mut current_response = initial_response.to_vec();

    // Process in reverse order
    for instance in instances.iter_mut().rev() {
        instance.set_context(context.clone());

        // Record start time
        let start = Instant::now();
        let middleware_name = instance.name().to_string();

        match instance.on_response(&current_response) {
            Ok(_result_code) => {
                // Record metrics
                if let Some(callback) = metrics_callback {
                    callback(
                        &middleware_name,
                        "response",
                        start.elapsed().as_secs_f64(),
                        false,
                        false,
                    );
                }
                let output = instance.take_output();
                if !output.is_empty() {
                    current_response = crate::body_access::keep_later_fields(
                        &current_response,
                        output,
                        crate::body_access::RESPONSE_FIELDS_AFTER_1_0,
                    );
                }
            }
            Err(e) => {
                // Record metrics for error case
                if let Some(callback) = metrics_callback {
                    callback(
                        &middleware_name,
                        "response",
                        start.elapsed().as_secs_f64(),
                        false,
                        true,
                    );
                }
                return Err(OnResponseError {
                    middleware: middleware_name,
                    error: e,
                });
            }
        }
    }

    Ok(current_response)
}

/// Execute on_response for a partial chain (after short-circuit).
///
/// Only processes middlewares up to (but not including) the short-circuiting one.
pub fn execute_on_response_partial(
    instances: &mut [PluginInstance],
    response: &[u8],
    short_circuit_index: usize,
    context: RequestContext,
) -> Result<Vec<u8>, OnResponseError> {
    if short_circuit_index == 0 {
        return Ok(response.to_vec());
    }

    let partial_instances = &mut instances[..short_circuit_index];
    execute_on_response(partial_instances, response, context)
}

/// Parse middleware output to determine the action.
pub fn parse_middleware_output(
    output: &[u8],
    result_code: i32,
) -> Result<OnRequestResult, WasmError> {
    // If no output, use result code as simple continue/short-circuit
    if output.is_empty() {
        return if result_code == 0 {
            Ok(OnRequestResult::Continue(Vec::new()))
        } else {
            Err(WasmError::InvalidOutput(
                "middleware returned short-circuit without output".into(),
            ))
        };
    }

    // Try to parse as MiddlewareOutput JSON
    match serde_json::from_slice::<MiddlewareOutput>(output) {
        Ok(parsed) => {
            let data = serde_json::to_vec(&parsed.data).map_err(|e| {
                WasmError::InvalidOutput(format!("failed to serialize output: {}", e))
            })?;

            // Fail safe: short-circuit if EITHER the structured action or the
            // ABI result code signals it. Continue only when both agree, so a
            // deny-intent middleware (action != 0) is never downgraded to
            // Continue just because its return code happened to be 0.
            if parsed.action != 0 || result_code != 0 {
                Ok(OnRequestResult::ShortCircuit(data))
            } else {
                Ok(OnRequestResult::Continue(data))
            }
        }
        Err(_) => {
            // If not structured output, use raw output with result code
            if result_code == 0 {
                Ok(OnRequestResult::Continue(output.to_vec()))
            } else {
                Ok(OnRequestResult::ShortCircuit(output.to_vec()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A middleware whose on_response traps is recorded as failed, so its
    /// span says so.
    #[test]
    fn a_failing_on_response_is_recorded_as_failed() {
        let engine = crate::WasmEngine::new().expect("engine");
        let wat = r#"(module
          (memory (export "memory") 1)
          (func (export "alloc") (param i32) (result i32) (i32.const 1024))
          (func (export "init") (param i32 i32) (result i32) (i32.const 0))
          (func (export "on_request") (param i32 i32) (result i32) (i32.const 0))
          (func (export "on_response") (param i32 i32) (result i32) unreachable))"#;
        let module = engine
            .compile(
                &wat::parse_str(wat).expect("valid WAT"),
                "failing".into(),
                "0.1.0".into(),
                false,
            )
            .expect("compile");
        let mut instances =
            vec![PluginInstance::new(&module, crate::PluginLimits::default()).expect("instance")];
        let seen = std::cell::RefCell::new(Vec::new());
        let record = |name: &str, phase: &str, _: f64, _: bool, failed: bool| {
            seen.borrow_mut()
                .push((name.to_string(), phase.to_string(), failed));
        };
        let result = execute_on_response_with_metrics(
            &mut instances,
            b"{}",
            RequestContext::default(),
            Some(&record),
        );
        assert!(result.is_err());
        assert_eq!(
            *seen.borrow(),
            [("failing".to_string(), "response".to_string(), true)]
        );
    }
    use serde_json::json;

    #[test]
    fn middleware_config_new() {
        let config = MiddlewareConfig::new("rate-limit", json!({"quota": 100}));
        assert_eq!(config.name, "rate-limit");
        assert_eq!(config.config["quota"], 100);
    }

    #[test]
    fn chain_new_is_empty() {
        let chain = MiddlewareChain::new();
        assert!(chain.is_empty());
        assert_eq!(chain.len(), 0);
    }

    #[test]
    fn chain_push() {
        let mut chain = MiddlewareChain::new();
        chain.push(MiddlewareConfig::new("auth", json!({})));
        chain.push(MiddlewareConfig::new("rate-limit", json!({})));

        assert_eq!(chain.len(), 2);
        assert_eq!(chain.configs()[0].name, "auth");
        assert_eq!(chain.configs()[1].name, "rate-limit");
    }

    #[test]
    fn chain_from_configs() {
        let configs = vec![
            MiddlewareConfig::new("auth", json!({})),
            MiddlewareConfig::new("cors", json!({})),
        ];
        let chain = MiddlewareChain::from_configs(configs);

        assert_eq!(chain.len(), 2);
    }

    #[test]
    fn parse_continue_output() {
        let output = serde_json::to_vec(&json!({
            "action": 0,
            "data": {"method": "GET", "path": "/api"}
        }))
        .unwrap();

        let result = parse_middleware_output(&output, 0).unwrap();
        assert!(matches!(result, OnRequestResult::Continue(_)));
    }

    #[test]
    fn parse_short_circuit_output() {
        let output = serde_json::to_vec(&json!({
            "action": 1,
            "data": {"status": 401, "body": "Unauthorized"}
        }))
        .unwrap();

        let result = parse_middleware_output(&output, 1).unwrap();
        assert!(matches!(result, OnRequestResult::ShortCircuit(_)));
    }

    #[test]
    fn parse_deny_action_not_downgraded_when_result_code_zero() {
        // WA-10 regression: a deny-intent middleware (action != 0) must
        // short-circuit even if its ABI return code is 0 — never fail open.
        let output = serde_json::to_vec(&json!({
            "action": 1,
            "data": {"status": 403, "body": "Forbidden"}
        }))
        .unwrap();

        let result = parse_middleware_output(&output, 0).unwrap();
        assert!(matches!(result, OnRequestResult::ShortCircuit(_)));
    }

    #[test]
    fn parse_raw_output_continue() {
        let output = b"raw request data";
        let result = parse_middleware_output(output, 0).unwrap();
        assert!(matches!(result, OnRequestResult::Continue(_)));
    }

    #[test]
    fn parse_raw_output_short_circuit() {
        let output = b"error response";
        let result = parse_middleware_output(output, 1).unwrap();
        assert!(matches!(result, OnRequestResult::ShortCircuit(_)));
    }

    #[test]
    fn parse_empty_continue() {
        let result = parse_middleware_output(&[], 0).unwrap();
        assert!(matches!(result, OnRequestResult::Continue(data) if data.is_empty()));
    }

    #[test]
    fn parse_empty_short_circuit_fails() {
        let result = parse_middleware_output(&[], 1);
        assert!(result.is_err());
    }

    /// Middleware output with Request metadata (body travels via side-channel).
    /// Ensures metadata survives the parse → serialize cycle in parse_middleware_output.
    #[test]
    fn parse_continue_with_request_metadata() {
        use barbacane_plugin_sdk::types::Request;

        // The body travels via the side-channel, not in JSON.
        let req = Request::new("POST", "/upload")
            .with_header("content-type", "application/octet-stream")
            .with_client_ip("127.0.0.1");

        // Build the structured output the macro produces
        let output = serde_json::to_vec(&json!({
            "action": 0,
            "data": req
        }))
        .unwrap();

        let result = parse_middleware_output(&output, 0).unwrap();
        match result {
            OnRequestResult::Continue(data) => {
                let parsed: Request = serde_json::from_slice(&data).unwrap();
                assert_eq!(parsed.method, "POST");
                assert_eq!(parsed.path, "/upload");
                assert_eq!(parsed.body, None); // body is serde(skip)
            }
            OnRequestResult::ShortCircuit(_) => panic!("expected Continue"),
        }
    }

    /// Middleware short-circuit Response metadata (body travels via side-channel).
    #[test]
    fn parse_short_circuit_with_response_metadata() {
        use barbacane_plugin_sdk::types::Response;

        // The body travels via the side-channel, not in JSON.
        let resp = Response::new(403).with_header("content-type", "application/json");

        let output = serde_json::to_vec(&json!({
            "action": 1,
            "data": resp
        }))
        .unwrap();

        let result = parse_middleware_output(&output, 1).unwrap();
        match result {
            OnRequestResult::ShortCircuit(data) => {
                let parsed: Response = serde_json::from_slice(&data).unwrap();
                assert_eq!(parsed.status, 403);
                assert_eq!(parsed.body, None); // body is serde(skip)
            }
            OnRequestResult::Continue(_) => panic!("expected ShortCircuit"),
        }
    }

    #[test]
    fn execute_on_request_empty_instances_returns_continue() {
        let mut instances: Vec<PluginInstance> = vec![];
        let request = b"test request";
        let context = RequestContext::default();

        let result = execute_on_request(&mut instances, request, context);
        assert!(matches!(result, ChainResult::Continue { .. }));

        if let ChainResult::Continue {
            request: req,
            context: _,
        } = result
        {
            assert_eq!(req, request.to_vec());
        }
    }

    #[test]
    fn execute_on_response_empty_instances_returns_input() {
        let mut instances: Vec<PluginInstance> = vec![];
        let response = b"test response";
        let context = RequestContext::default();

        let result = execute_on_response(&mut instances, response, context).expect("no middleware");
        assert_eq!(result, response.to_vec());
    }

    #[test]
    fn execute_with_metrics_none_callback_works() {
        let mut instances: Vec<PluginInstance> = vec![];
        let request = b"test";
        let context = RequestContext::default();

        // Verify None callback doesn't cause issues
        let result =
            execute_on_request_with_metrics(&mut instances, request, context.clone(), None);
        assert!(matches!(result, ChainResult::Continue { .. }));

        let response = execute_on_response_with_metrics(&mut instances, request, context, None)
            .expect("no middleware");
        assert_eq!(response, request.to_vec());
    }

    #[test]
    fn a_short_circuit_without_output_is_invalid_output() {
        let error = parse_middleware_output(&[], 1).expect_err("refused");
        assert!(matches!(error, WasmError::InvalidOutput(_)), "{error:?}");
    }
}
