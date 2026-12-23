//! Response caching middleware plugin for Barbacane API gateway.
//!
//! Caches responses based on TTL configuration and vary headers.
//! Uses the host's response cache via host_cache_get/set.

use barbacane_plugin_sdk::log::log as log_message;
use barbacane_plugin_sdk::log::Level;
use barbacane_plugin_sdk::prelude::*;
use serde::Deserialize;
use std::collections::BTreeMap;

/// Cache middleware configuration.
#[barbacane_middleware]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cache {
    /// Time-to-live for cached responses in seconds.
    #[serde(default = "default_ttl")]
    ttl: u32,

    /// Headers that differentiate cache entries.
    #[serde(default)]
    vary: Vec<String>,

    /// HTTP methods to cache.
    #[serde(default = "default_methods")]
    methods: Vec<String>,

    /// Status codes that are cacheable.
    #[serde(default = "default_cacheable_status")]
    cacheable_status: Vec<u16>,

    /// Cache key for the current request (set during on_request).
    #[serde(skip)]
    current_cache_key: Option<String>,

    /// Whether the current request is cacheable.
    #[serde(skip)]
    is_cacheable: bool,

    /// Whether the current request carried an `authorization` header.
    #[serde(skip)]
    request_authorized: bool,

    /// The current request's headers, matched against the response's `Vary`.
    #[serde(skip)]
    request_headers: BTreeMap<String, String>,
}

fn default_ttl() -> u32 {
    300 // 5 minutes
}

fn default_methods() -> Vec<String> {
    vec!["GET".to_string(), "HEAD".to_string()]
}

fn default_cacheable_status() -> Vec<u16> {
    vec![200, 301, 404]
}

/// Result from host_cache_get.
#[derive(Debug, Deserialize)]
struct CacheResult {
    hit: bool,
    entry: Option<CacheEntry>,
}

/// The largest body the gateway's cache stores in one entry.
const MAX_STORED_BODY: usize = 8 * 1024 * 1024;

/// A cached response entry.
#[derive(Debug, Deserialize, serde::Serialize)]
struct CacheEntry {
    status: u16,
    headers: ResponseHeaders,
    #[serde(with = "barbacane_plugin_sdk::types::base64_body")]
    body: Option<Vec<u8>>,
    /// The stored request's value of each header the response's `Vary` names,
    /// `None` where it had none. A request is served this entry only if it
    /// carries the same values (RFC 9111 §4.1).
    #[serde(default)]
    selecting: BTreeMap<String, Option<String>>,
}

impl Cache {
    /// Handle incoming request - check cache for hit.
    pub fn on_request(&mut self, req: Request) -> Action<Request> {
        self.request_authorized = req.headers.contains_key("authorization");

        // Check if this request method is cacheable
        if !self
            .methods
            .iter()
            .any(|m| m.eq_ignore_ascii_case(&req.method))
        {
            self.is_cacheable = false;
            return Action::Continue(req);
        }

        // The body is not part of the key: a response to a request with one is
        // neither stored for requests without it nor served in its place.
        if req.body.as_deref().is_some_and(|body| !body.is_empty()) {
            self.is_cacheable = false;
            return Action::Continue(req);
        }

        // Build cache key: method + path + vary header values
        let cache_key = self.build_cache_key(&req);

        // Store for on_response
        self.current_cache_key = Some(cache_key.clone());
        self.is_cacheable = true;
        self.request_headers = req.headers.clone();

        let entry = self
            .check_cache(&cache_key)
            .filter(|result| result.hit)
            .and_then(|result| result.entry)
            .filter(|entry| request_selects(&entry.selecting, &req.headers));

        if let Some(entry) = entry {
            log_message(Level::Debug, &format!("cache hit: {}", cache_key));

            let mut headers = entry.headers;
            headers.insert("x-cache".to_string(), vec!["HIT".to_string()]);

            return Action::ShortCircuit({
                let mut resp = Response::new(entry.status).with_headers(headers);
                resp.body = entry.body;
                resp
            });
        }

        log_message(Level::Debug, &format!("cache miss: {}", cache_key));
        Action::Continue(req)
    }

    /// Handle response - cache it if cacheable.
    pub fn on_response(&mut self, resp: Response) -> Response {
        // Check if this request was cacheable and we have a cache key
        if !self.is_cacheable {
            return resp;
        }

        let cache_key = match &self.current_cache_key {
            Some(k) => k.clone(),
            None => return resp,
        };

        // Check if status code is cacheable
        if !self.cacheable_status.contains(&resp.status) {
            return resp;
        }

        // The gateway's cache stores no entry over 8 MiB, so a larger body is
        // passed on before it is copied.
        if resp
            .body
            .as_ref()
            .is_some_and(|body| body.len() > MAX_STORED_BODY)
        {
            return resp;
        }

        // `no-cache` requires revalidation before reuse, which this cache does
        // not do, so such a response is not stored (RFC 9111 §5.2.2.4).
        let directives = cache_control_directives(resp.header_values("cache-control"));
        if directives
            .iter()
            .any(|d| matches!(d.as_str(), "no-store" | "private" | "no-cache"))
        {
            return resp;
        }

        // A cookie the response sets belongs to the client it answers.
        if resp
            .headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("set-cookie"))
        {
            return resp;
        }

        // RFC 9111 §3.5: a shared cache must not reuse a response to an
        // authorized request unless the response explicitly allows it. Varying
        // on `authorization` keys each entry to its credential, which is safe.
        if self.request_authorized
            && !self.varies_on_authorization()
            && !directives
                .iter()
                .any(|d| matches!(d.as_str(), "public" | "s-maxage" | "must-revalidate"))
        {
            return resp;
        }

        // RFC 9111 §4.1: the entry serves only requests that match this one on
        // every header the response's `Vary` names, and `*` matches none.
        let vary = response_vary(&resp.headers);
        if vary.iter().any(|name| name == "*") {
            return resp;
        }
        let selecting = vary
            .into_iter()
            .map(|name| {
                let value = header_value(&self.request_headers, &name).cloned();
                (name, value)
            })
            .collect();

        let entry = CacheEntry {
            status: resp.status,
            headers: resp.headers.clone(),
            body: resp.body.clone(),
            selecting,
        };

        if self.store_in_cache(&cache_key, &entry) {
            log_message(Level::Debug, &format!("cached response: {}", cache_key));
        }

        // Add cache header to response
        let mut modified_resp = resp;
        modified_resp.set_header("x-cache", "MISS");
        modified_resp
    }

    /// Whether `authorization` is one of the headers the cache key varies on.
    fn varies_on_authorization(&self) -> bool {
        self.vary
            .iter()
            .any(|h| h.eq_ignore_ascii_case("authorization"))
    }

    /// The cache key of `req`:
    /// `METHOD:path?query|x-forwarded-proto=…|x-forwarded-host=…|consumer=…|name=value…`,
    /// with the scheme and host the upstream is told, the consumer an
    /// authentication middleware admitted, if any, and each vary header
    /// present. A response is never served for another host or scheme, nor to
    /// another consumer. `%`, `?` and `|` inside a part are percent-encoded, so
    /// they only separate parts and two requests never share a key by accident.
    fn build_cache_key(&self, req: &Request) -> String {
        let mut key = format!("{}:{}", req.method, key_part(&req.path));

        // Add query string if present
        if let Some(query) = &req.query {
            key.push('?');
            key.push_str(&key_part(query));
        }

        // The data plane sets these from the request (or a trusted proxy), and
        // the upstream may build links and redirects from them.
        for name in ["x-forwarded-proto", "x-forwarded-host"] {
            if let Some(value) = req.headers.get(name) {
                key.push_str(&format!(
                    "|{name}={}",
                    key_part(&value.to_ascii_lowercase())
                ));
            }
        }

        // The gateway drops every `x-auth-*` header a client sends, so this
        // one was set by an authentication middleware earlier in the chain.
        if let Some(consumer) = req.headers.get("x-auth-consumer") {
            key.push_str(&format!("|consumer={}", key_part(consumer)));
        }

        // Add vary header values
        for header_name in &self.vary {
            let lower_name = header_name.to_lowercase();
            if let Some(value) = req.headers.get(&lower_name) {
                key.push_str(&format!("|{}={}", key_part(&lower_name), key_part(value)));
            }
        }

        key
    }

    /// Check cache for a key.
    fn check_cache(&self, key: &str) -> Option<CacheResult> {
        let result_len = call_cache_get(key);
        if result_len < 0 {
            return None;
        }

        let mut buf = vec![0u8; result_len as usize];
        let read_len = call_cache_read_result(&mut buf);
        if read_len <= 0 {
            return None;
        }

        serde_json::from_slice(&buf[..read_len as usize]).ok()
    }

    /// Store a response in the cache.
    fn store_in_cache(&self, key: &str, entry: &CacheEntry) -> bool {
        let entry_json = match serde_json::to_string(entry) {
            Ok(j) => j,
            Err(_) => return false,
        };

        call_cache_set(key, &entry_json, self.ttl) == 0
    }
}

/// `part` with `%`, `?` and `|` percent-encoded, for a cache key.
fn key_part(part: &str) -> String {
    part.replace('%', "%25")
        .replace('?', "%3F")
        .replace('|', "%7C")
}

/// Lowercased header names the response's `Vary` fields list.
fn response_vary(headers: &ResponseHeaders) -> Vec<String> {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("vary"))
        .flat_map(|(_, values)| values.iter().flat_map(|value| value.split(',')))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// A request header's value, its name matched case-insensitively.
fn header_value<'a>(headers: &'a BTreeMap<String, String>, name: &str) -> Option<&'a String> {
    headers.get(name).or_else(|| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

/// Whether a request carries the stored request's value for every header the
/// stored response's `Vary` names.
fn request_selects(
    selecting: &BTreeMap<String, Option<String>>,
    headers: &BTreeMap<String, String>,
) -> bool {
    selecting
        .iter()
        .all(|(name, value)| header_value(headers, name) == value.as_ref())
}

/// Lowercased directive names of the `Cache-Control` fields, without their
/// arguments.
fn cache_control_directives(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|v| v.split(','))
        .filter_map(|d| {
            let name = d
                .split('=')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

/// Call host_cache_get with a string key.
#[cfg(target_arch = "wasm32")]
fn call_cache_get(key: &str) -> i32 {
    #[link(wasm_import_module = "barbacane")]
    extern "C" {
        fn host_cache_get(key_ptr: i32, key_len: i32) -> i32;
    }
    unsafe { host_cache_get(key.as_ptr() as i32, key.len() as i32) }
}

/// Call host_cache_set.
#[cfg(target_arch = "wasm32")]
fn call_cache_set(key: &str, entry_json: &str, ttl_secs: u32) -> i32 {
    #[link(wasm_import_module = "barbacane")]
    extern "C" {
        fn host_cache_set(
            key_ptr: i32,
            key_len: i32,
            entry_ptr: i32,
            entry_len: i32,
            ttl_secs: u32,
        ) -> i32;
    }
    unsafe {
        host_cache_set(
            key.as_ptr() as i32,
            key.len() as i32,
            entry_json.as_ptr() as i32,
            entry_json.len() as i32,
            ttl_secs,
        )
    }
}

/// Read cache result into buffer.
#[cfg(target_arch = "wasm32")]
fn call_cache_read_result(buf: &mut [u8]) -> i32 {
    #[link(wasm_import_module = "barbacane")]
    extern "C" {
        fn host_cache_read_result(buf_ptr: i32, buf_len: i32) -> i32;
    }
    unsafe { host_cache_read_result(buf.as_mut_ptr() as i32, buf.len() as i32) }
}

#[cfg(not(target_arch = "wasm32"))]
mod mock_host {
    use std::cell::RefCell;
    use std::collections::HashMap;

    thread_local! {
        static CACHE: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
        static LAST_RESULT: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    }

    pub fn cache_get(key: &str) -> i32 {
        CACHE.with(|c| {
            if let Some(entry) = c.borrow().get(key) {
                let result = serde_json::json!({
                    "hit": true,
                    "entry": serde_json::from_str::<serde_json::Value>(entry).unwrap()
                });
                let bytes = serde_json::to_vec(&result).unwrap();
                let len = bytes.len() as i32;
                LAST_RESULT.with(|r| *r.borrow_mut() = Some(bytes));
                len
            } else {
                let result = serde_json::json!({ "hit": false });
                let bytes = serde_json::to_vec(&result).unwrap();
                let len = bytes.len() as i32;
                LAST_RESULT.with(|r| *r.borrow_mut() = Some(bytes));
                len
            }
        })
    }

    pub fn cache_read_result(buf: &mut [u8]) -> i32 {
        LAST_RESULT.with(|r| {
            if let Some(data) = r.borrow().as_ref() {
                let len = data.len().min(buf.len());
                buf[..len].copy_from_slice(&data[..len]);
                len as i32
            } else {
                -1
            }
        })
    }

    pub fn cache_set(key: &str, entry_json: &str, _ttl_secs: u32) -> i32 {
        CACHE.with(|c| {
            c.borrow_mut()
                .insert(key.to_string(), entry_json.to_string())
        });
        0
    }

    #[cfg(test)]
    pub fn reset() {
        CACHE.with(|c| c.borrow_mut().clear());
        LAST_RESULT.with(|r| *r.borrow_mut() = None);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn call_cache_get(key: &str) -> i32 {
    mock_host::cache_get(key)
}

#[cfg(not(target_arch = "wasm32"))]
fn call_cache_read_result(buf: &mut [u8]) -> i32 {
    mock_host::cache_read_result(buf)
}

#[cfg(not(target_arch = "wasm32"))]
fn call_cache_set(key: &str, entry_json: &str, ttl_secs: u32) -> i32 {
    mock_host::cache_set(key, entry_json, ttl_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A configuration with a key the plugin does not know is refused at init
    /// rather than ignored in part.
    #[test]
    fn an_unknown_configuration_key_is_refused() {
        let err = serde_json::from_str::<Cache>(r#"{"ttl": 60, "nope": 1}"#)
            .err()
            .expect("unknown key");
        assert!(err.to_string().contains("nope"), "{err}");
    }

    /// A configuration the schema refuses is refused at init too.
    #[test]
    fn an_invalid_configuration_is_refused() {
        assert!(serde_json::from_str::<Cache>(r#"{"ttl": "sixty"}"#).is_err());
    }

    fn setup() {
        #[cfg(not(target_arch = "wasm32"))]
        mock_host::reset();
    }

    fn create_test_request(method: &str, path: &str) -> Request {
        Request::new(method.to_string(), path.to_string()).with_client_ip("127.0.0.1")
    }

    #[test]
    fn test_build_cache_key_basic() {
        setup();
        let cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let req = create_test_request("GET", "/api/users");
        let key = cache.build_cache_key(&req);
        assert_eq!(key, "GET:/api/users");
    }

    /// A `|` in the path, the query or a vary value cannot make one request's
    /// key another's.
    #[test]
    fn keys_do_not_collide_through_separators() {
        let cache: Cache = serde_json::from_str(r#"{"vary": ["accept"]}"#).unwrap();
        let mut varied = create_test_request("GET", "/api");
        varied.query = Some("a=1".to_string());
        varied
            .headers
            .insert("accept".to_string(), "json".to_string());
        let mut in_query = create_test_request("GET", "/api");
        in_query.query = Some("a=1|accept=json".to_string());
        let in_path = create_test_request("GET", "/api?a=1|accept=json");
        let keys = [
            cache.build_cache_key(&varied),
            cache.build_cache_key(&in_query),
            cache.build_cache_key(&in_path),
        ];
        assert_ne!(keys[0], keys[1]);
        assert_ne!(keys[0], keys[2]);
        assert_ne!(keys[1], keys[2]);
    }

    #[test]
    fn test_build_cache_key_with_query() {
        setup();
        let cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let mut req = create_test_request("GET", "/api/users");
        req.query = Some("page=1&limit=10".to_string());
        let key = cache.build_cache_key(&req);
        assert_eq!(key, "GET:/api/users?page=1&limit=10");
    }

    #[test]
    fn test_build_cache_key_with_vary_headers() {
        setup();
        let cache = Cache {
            ttl: 300,
            vary: vec!["accept".to_string(), "accept-language".to_string()],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let mut req = create_test_request("GET", "/api/users");
        req.headers
            .insert("accept".to_string(), "application/json".to_string());
        req.headers
            .insert("accept-language".to_string(), "en-US".to_string());

        let key = cache.build_cache_key(&req);
        assert_eq!(
            key,
            "GET:/api/users|accept=application/json|accept-language=en-US"
        );
    }

    /// A response made for one host or scheme is never another's: the
    /// upstream may build links from X-Forwarded-Host and X-Forwarded-Proto.
    #[test]
    fn each_forwarded_host_and_scheme_has_its_own_entries() {
        setup();
        let cache: Cache = serde_json::from_str("{}").unwrap();
        let key = |proto: &str, host: &str| {
            let mut req = create_test_request("GET", "/page");
            req.headers
                .insert("x-forwarded-proto".to_string(), proto.to_string());
            req.headers
                .insert("x-forwarded-host".to_string(), host.to_string());
            cache.build_cache_key(&req)
        };
        assert_eq!(
            key("https", "api.example"),
            "GET:/page|x-forwarded-proto=https|x-forwarded-host=api.example"
        );
        assert_ne!(key("https", "api.example"), key("https", "evil.example"));
        assert_ne!(key("https", "api.example"), key("http", "api.example"));
        assert_eq!(key("https", "API.Example"), key("https", "api.example"));
        assert_ne!(
            key("https", "a.example|x=1"),
            key("https", "a.example") + "|x=1",
            "a separator in a host cannot forge another key"
        );
    }

    /// Two consumers an authentication middleware admitted never share an
    /// entry, whatever header carried their credential.
    #[test]
    fn each_admitted_consumer_has_its_own_entries() {
        setup();
        let cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };
        let as_consumer = |consumer: &str| {
            let mut req = create_test_request("GET", "/api/users");
            req.headers
                .insert("x-api-key".to_string(), format!("{consumer}-key"));
            req.headers
                .insert("x-auth-consumer".to_string(), consumer.to_string());
            cache.build_cache_key(&req)
        };
        assert_eq!(as_consumer("key-001"), "GET:/api/users|consumer=key-001");
        assert_ne!(as_consumer("key-001"), as_consumer("key-002"));
        assert_ne!(
            as_consumer("key-001"),
            cache.build_cache_key(&create_test_request("GET", "/api/users"))
        );
    }

    #[test]
    fn test_config_defaults() {
        setup();
        let json = r#"{}"#;
        let cache: Cache = serde_json::from_str(json).unwrap();

        assert_eq!(cache.ttl, 300);
        assert_eq!(cache.methods, vec!["GET", "HEAD"]);
        assert_eq!(cache.cacheable_status, vec![200, 301, 404]);
        assert_eq!(cache.vary.len(), 0);
    }

    #[test]
    fn test_on_request_non_cacheable_method() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let req = create_test_request("POST", "/api/users");
        let action = cache.on_request(req.clone());

        assert!(!cache.is_cacheable);
        assert!(cache.current_cache_key.is_none());

        match action {
            Action::Continue(returned_req) => {
                assert_eq!(returned_req.method, "POST");
                assert_eq!(returned_req.path, "/api/users");
            }
            _ => panic!("Expected Action::Continue"),
        }
    }

    #[test]
    fn test_on_request_cacheable_miss() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let req = create_test_request("GET", "/api/users");
        let action = cache.on_request(req.clone());

        assert!(cache.is_cacheable);
        assert_eq!(cache.current_cache_key, Some("GET:/api/users".to_string()));

        match action {
            Action::Continue(returned_req) => {
                assert_eq!(returned_req.method, "GET");
                assert_eq!(returned_req.path, "/api/users");
            }
            _ => panic!("Expected Action::Continue for cache miss"),
        }
    }

    #[test]
    fn test_on_request_cache_hit() {
        setup();

        // Pre-populate cache
        let entry = CacheEntry {
            status: 200,
            headers: {
                let mut h = BTreeMap::new();
                h.insert(
                    "content-type".to_string(),
                    vec!["application/json".to_string()],
                );
                h
            },
            body: Some(br#"{"users":[]}"#.to_vec()),
            selecting: BTreeMap::new(),
        };
        let entry_json = serde_json::to_string(&entry).unwrap();
        call_cache_set("GET:/api/users", &entry_json, 300);

        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let req = create_test_request("GET", "/api/users");
        let action = cache.on_request(req);

        match action {
            Action::ShortCircuit(resp) => {
                assert_eq!(resp.status, 200);
                assert_eq!(resp.header("x-cache"), Some("HIT"));
                assert_eq!(resp.header("content-type"), Some("application/json"));
                assert_eq!(resp.body, Some(br#"{"users":[]}"#.to_vec()));
            }
            _ => panic!("Expected Action::ShortCircuit for cache hit"),
        }
    }

    #[test]
    fn test_on_response_cacheable() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: Some("GET:/api/users".to_string()),
            is_cacheable: true,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let resp = Response::new(200)
            .with_headers({
                let mut h = BTreeMap::new();
                h.insert(
                    "content-type".to_string(),
                    vec!["application/json".to_string()],
                );
                h
            })
            .with_body(br#"{"users":[]}"#.to_vec());

        let result = cache.on_response(resp);

        assert_eq!(result.status, 200);
        assert_eq!(result.header("x-cache"), Some("MISS"));

        // Verify it was stored in cache
        let result_len = call_cache_get("GET:/api/users");
        assert!(result_len > 0);
    }

    #[test]
    fn test_on_response_non_cacheable_status() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: Some("GET:/api/users".to_string()),
            is_cacheable: true,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let resp = Response::new(500).with_body(b"Internal Server Error".to_vec());

        let result = cache.on_response(resp);

        assert_eq!(result.status, 500);
        assert!(!result.headers.contains_key("x-cache"));

        // Verify it was NOT stored in cache
        let result_len = call_cache_get("GET:/api/users");
        let mut buf = vec![0u8; result_len as usize];
        call_cache_read_result(&mut buf);
        let cache_result: CacheResult = serde_json::from_slice(&buf).unwrap();
        assert!(!cache_result.hit);
    }

    #[test]
    fn test_on_response_cache_control_no_store() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: Some("GET:/api/users".to_string()),
            is_cacheable: true,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let resp = Response::new(200)
            .with_headers({
                let mut h = BTreeMap::new();
                h.insert("cache-control".to_string(), vec!["no-store".to_string()]);
                h
            })
            .with_body(br#"{"users":[]}"#.to_vec());

        let result = cache.on_response(resp);

        assert_eq!(result.status, 200);
        assert!(!result.headers.contains_key("x-cache"));

        // Verify it was NOT stored in cache
        let result_len = call_cache_get("GET:/api/users");
        let mut buf = vec![0u8; result_len as usize];
        call_cache_read_result(&mut buf);
        let cache_result: CacheResult = serde_json::from_slice(&buf).unwrap();
        assert!(!cache_result.hit);
    }

    #[test]
    fn a_response_for_one_client_is_not_stored() {
        for (name, value) in [
            ("set-cookie", "session=abc; HttpOnly"),
            ("Set-Cookie", "session=abc"),
            ("cache-control", "no-cache"),
            ("cache-control", "max-age=60, no-cache=\"set-cookie\""),
        ] {
            setup();
            let mut cache = Cache {
                ttl: 300,
                vary: vec![],
                methods: default_methods(),
                cacheable_status: default_cacheable_status(),
                current_cache_key: Some("GET:/api/me".to_string()),
                is_cacheable: true,
                request_authorized: false,
                request_headers: BTreeMap::new(),
            };
            let resp = Response::new(200)
                .with_header(name, value)
                .with_body(br#"{"me":"alice"}"#.to_vec());

            let result = cache.on_response(resp);

            assert!(!result.headers.contains_key("x-cache"), "{name}: {value}");
            let result_len = call_cache_get("GET:/api/me");
            let mut buf = vec![0u8; result_len as usize];
            call_cache_read_result(&mut buf);
            let cache_result: CacheResult = serde_json::from_slice(&buf).unwrap();
            assert!(!cache_result.hit, "{name}: {value} was stored");
        }
    }

    #[test]
    fn test_on_response_cache_control_private() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: Some("GET:/api/users".to_string()),
            is_cacheable: true,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let resp = Response::new(200)
            .with_headers({
                let mut h = BTreeMap::new();
                h.insert(
                    "cache-control".to_string(),
                    vec!["private, max-age=3600".to_string()],
                );
                h
            })
            .with_body(br#"{"users":[]}"#.to_vec());

        let result = cache.on_response(resp);

        assert_eq!(result.status, 200);
        assert!(!result.headers.contains_key("x-cache"));
    }

    #[test]
    fn test_on_response_not_cacheable_request() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: Some("POST:/api/users".to_string()),
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let resp = Response::new(200).with_body(br#"{"created":true}"#.to_vec());

        let result = cache.on_response(resp);

        assert_eq!(result.status, 200);
        assert!(!result.headers.contains_key("x-cache"));

        // Verify it was NOT stored in cache
        let result_len = call_cache_get("POST:/api/users");
        let mut buf = vec![0u8; result_len as usize];
        call_cache_read_result(&mut buf);
        let cache_result: CacheResult = serde_json::from_slice(&buf).unwrap();
        assert!(!cache_result.hit);
    }

    #[test]
    fn test_response_passthrough_behavior() {
        setup();
        let mut cache = Cache {
            ttl: 300,
            vary: vec![],
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: true,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        };

        let resp = Response::new(200)
            .with_headers({
                let mut h = BTreeMap::new();
                h.insert(
                    "content-type".to_string(),
                    vec!["application/json".to_string()],
                );
                h.insert("x-custom".to_string(), vec!["value".to_string()]);
                h
            })
            .with_body(br#"{"data":"test"}"#.to_vec());

        let result = cache.on_response(resp.clone());

        // Should pass through without x-cache header when no cache key
        assert_eq!(result.status, resp.status);
        assert_eq!(result.body, resp.body);
        assert_eq!(result.header("content-type"), Some("application/json"));
        assert_eq!(result.header("x-custom"), Some("value"));
        assert!(!result.headers.contains_key("x-cache"));
    }

    #[test]
    fn test_cacheable_status_codes() {
        setup();

        let status_tests = vec![
            (200, true),
            (301, true),
            (404, true),
            (201, false),
            (400, false),
            (500, false),
        ];

        for (status, should_cache) in status_tests {
            mock_host::reset();

            let mut cache = Cache {
                ttl: 300,
                vary: vec![],
                methods: default_methods(),
                cacheable_status: default_cacheable_status(),
                current_cache_key: Some(format!("GET:/api/test/{}", status)),
                is_cacheable: true,
                request_authorized: false,
                request_headers: BTreeMap::new(),
            };

            let resp = Response::new(status).with_body(b"test".to_vec());

            let result = cache.on_response(resp);

            if should_cache {
                assert_eq!(result.header("x-cache"), Some("MISS"));
            } else {
                assert!(!result.headers.contains_key("x-cache"));
            }
        }
    }

    fn authorized_request(token: &str) -> Request {
        let mut req = create_test_request("GET", "/api/me");
        req.headers
            .insert("authorization".to_string(), format!("Bearer {token}"));
        req
    }

    fn response_with_cache_control(value: Option<&str>) -> Response {
        let mut headers = BTreeMap::new();
        if let Some(value) = value {
            headers.insert("cache-control".to_string(), vec![value.to_string()]);
        }
        Response::new(200)
            .with_headers(headers)
            .with_body(br#"{"user":"alice"}"#.to_vec())
    }

    fn cache_varying_on(vary: &[&str]) -> Cache {
        Cache {
            ttl: 300,
            vary: vary.iter().map(|h| h.to_string()).collect(),
            methods: default_methods(),
            cacheable_status: default_cacheable_status(),
            current_cache_key: None,
            is_cacheable: false,
            request_authorized: false,
            request_headers: BTreeMap::new(),
        }
    }

    /// Runs one request through the cache and reports whether it was a hit.
    fn is_hit(cache: &mut Cache, req: Request) -> bool {
        matches!(cache.on_request(req), Action::ShortCircuit(_))
    }

    #[test]
    fn a_request_with_a_body_neither_fills_nor_reads_the_cache() {
        setup();
        let mut cache = cache_varying_on(&[]);
        let with_body = |body: &[u8]| {
            let mut req = request_with(&[("content-type", "text/plain")]);
            req.body = Some(body.to_vec());
            req
        };

        assert!(!is_hit(&mut cache, with_body(b"poison=1")));
        cache.on_response(Response::new(200).with_body(b"built from poison=1".to_vec()));
        assert!(
            !is_hit(&mut cache, request_with(&[])),
            "the response to a GET with a body was stored"
        );
        cache.on_response(Response::new(200).with_body(b"page".to_vec()));
        assert!(is_hit(&mut cache, request_with(&[])));

        assert!(
            !is_hit(&mut cache, with_body(b"x=1")),
            "a stored response answered a GET with a body"
        );
        let mut empty = request_with(&[]);
        empty.body = Some(Vec::new());
        assert!(is_hit(&mut cache, empty), "an empty body is no body");
    }

    #[test]
    fn test_authorized_response_without_explicit_directive_is_not_stored() {
        setup();
        let mut cache = cache_varying_on(&[]);

        assert!(!is_hit(&mut cache, authorized_request("alice")));
        let resp = cache.on_response(response_with_cache_control(None));
        assert!(!resp.headers.contains_key("x-cache"));

        assert!(
            !is_hit(&mut cache, authorized_request("bob")),
            "a response to alice's authorized request was served to bob"
        );
    }

    #[test]
    fn test_authorized_response_with_max_age_only_is_not_stored() {
        setup();
        let mut cache = cache_varying_on(&[]);

        assert!(!is_hit(&mut cache, authorized_request("alice")));
        cache.on_response(response_with_cache_control(Some("max-age=3600")));

        assert!(!is_hit(&mut cache, authorized_request("bob")));
    }

    #[test]
    fn test_authorized_response_explicitly_shareable_is_stored() {
        for directive in [
            "public, max-age=60",
            "s-maxage=60",
            "max-age=60, must-revalidate",
        ] {
            setup();
            let mut cache = cache_varying_on(&[]);

            assert!(!is_hit(&mut cache, authorized_request("alice")));
            cache.on_response(response_with_cache_control(Some(directive)));

            assert!(
                is_hit(&mut cache, authorized_request("bob")),
                "`{directive}` allows a shared cache to reuse the response"
            );
        }
    }

    #[test]
    fn test_authorized_response_varying_on_authorization_is_stored_per_credential() {
        setup();
        let mut cache = cache_varying_on(&["Authorization"]);

        assert!(!is_hit(&mut cache, authorized_request("alice")));
        cache.on_response(response_with_cache_control(None));

        assert!(!is_hit(&mut cache, authorized_request("bob")));
        assert!(is_hit(&mut cache, authorized_request("alice")));
    }

    #[test]
    fn test_unauthorized_response_without_directive_is_still_stored() {
        setup();
        let mut cache = cache_varying_on(&[]);

        assert!(!is_hit(&mut cache, create_test_request("GET", "/api/me")));
        cache.on_response(response_with_cache_control(None));

        assert!(is_hit(&mut cache, create_test_request("GET", "/api/me")));
    }

    #[test]
    fn test_cache_control_directives_are_matched_by_name() {
        let values = [
            "Public, max-age=60".to_string(),
            "S-MaxAge=30, x-private-hint".to_string(),
        ];
        assert_eq!(
            cache_control_directives(&values),
            vec!["public", "max-age", "s-maxage", "x-private-hint"]
        );
        assert!(cache_control_directives(&[]).is_empty());
    }

    fn request_with(headers: &[(&str, &str)]) -> Request {
        let mut req = create_test_request("GET", "/api/page");
        for (name, value) in headers {
            req.headers.insert(name.to_string(), value.to_string());
        }
        req
    }

    fn response_varying_on(vary: &str) -> Response {
        Response::new(200)
            .with_header("vary", vary)
            .with_body(b"page".to_vec())
    }

    #[test]
    fn a_response_varying_on_cookie_is_not_served_to_another_session() {
        setup();
        let mut cache = cache_varying_on(&[]);

        assert!(!is_hit(
            &mut cache,
            request_with(&[("cookie", "session=alice")])
        ));
        cache.on_response(response_varying_on("Cookie"));

        assert!(
            !is_hit(&mut cache, request_with(&[("cookie", "session=bob")])),
            "alice's page was served to bob"
        );
        assert!(
            !is_hit(&mut cache, request_with(&[])),
            "alice's page was served to a client without a session"
        );
        assert!(is_hit(
            &mut cache,
            request_with(&[("cookie", "session=alice")])
        ));
    }

    #[test]
    fn every_header_the_vary_fields_name_must_match() {
        setup();
        let mut cache = cache_varying_on(&[]);
        let alice_fr = [("cookie", "session=alice"), ("accept-language", "fr")];

        assert!(!is_hit(&mut cache, request_with(&alice_fr)));
        let mut resp = response_varying_on("accept-language ");
        resp.append_header("vary", " COOKIE");
        cache.on_response(resp);

        assert!(!is_hit(
            &mut cache,
            request_with(&[("cookie", "session=bob"), ("accept-language", "fr")])
        ));
        assert!(!is_hit(
            &mut cache,
            request_with(&[("cookie", "session=alice"), ("accept-language", "en")])
        ));
        assert!(is_hit(&mut cache, request_with(&alice_fr)));
    }

    #[test]
    fn the_variant_answered_last_replaces_the_stored_one() {
        setup();
        let mut cache = cache_varying_on(&[]);

        assert!(!is_hit(
            &mut cache,
            request_with(&[("accept-encoding", "gzip")])
        ));
        cache.on_response(response_varying_on("Accept-Encoding"));

        assert!(
            !is_hit(&mut cache, request_with(&[])),
            "a gzip variant was served to a client that did not accept gzip"
        );
        cache.on_response(response_varying_on("Accept-Encoding"));

        assert!(is_hit(&mut cache, request_with(&[])));
        assert!(!is_hit(
            &mut cache,
            request_with(&[("accept-encoding", "gzip")])
        ));
    }

    #[test]
    fn a_response_varying_on_everything_is_not_stored() {
        for vary in ["*", "Accept, *"] {
            setup();
            let mut cache = cache_varying_on(&[]);

            assert!(!is_hit(&mut cache, request_with(&[])));
            let resp = cache.on_response(response_varying_on(vary));

            assert!(!resp.headers.contains_key("x-cache"), "Vary: {vary}");
            assert!(
                !is_hit(&mut cache, request_with(&[])),
                "a response with Vary: {vary} was reused"
            );
        }
    }
}
