use std::collections::HashMap;

use crate::validator::canonical_literal;

/// The routing trie. Maps HTTP paths + methods to route matches. Template
/// literals are kept in [`crate::validator::canonical_path`]'s form, so a
/// lookup takes a canonical path.
#[derive(Debug, Default)]
pub struct Router {
    root: Node,
}

/// A single node in the prefix trie.
#[derive(Debug, Default)]
struct Node {
    /// Static children keyed by segment name.
    static_children: HashMap<String, Node>,
    /// Children for a parameter with literal text around it in its segment
    /// (`{id}.pdf`), the longest literal text first.
    pattern_children: Vec<PatternNode>,
    /// Parameter child (at most one per node).
    param_child: Option<Box<ParamNode>>,
    /// Wildcard child — matches all remaining path segments joined by `/`.
    /// Only valid at a terminal position (no further trie nodes after it).
    wildcard_child: Option<Box<WildcardNode>>,
    /// Method-to-route mapping at this terminal node.
    methods: HashMap<String, Route>,
}

/// A route at a terminal node.
#[derive(Debug)]
struct Route {
    entry: RouteEntry,
    /// The route's own parameter names, in path order. Templates that share a
    /// trie node can name its parameter differently.
    param_names: Vec<String>,
}

/// A parameter segment node.
#[derive(Debug)]
struct ParamNode {
    /// The subtree below this parameter.
    node: Node,
}

/// A segment holding one parameter between literal text: `thumbnail.{ext}`
/// is prefix `thumbnail.` and suffix empty.
#[derive(Debug)]
struct PatternNode {
    prefix: String,
    suffix: String,
    node: Node,
}

impl PatternNode {
    /// The parameter's value in `segment`, which must hold the prefix, the
    /// suffix, and at least one character between them.
    fn capture<'s>(&self, segment: &'s str) -> Option<&'s str> {
        segment
            .strip_prefix(self.prefix.as_str())?
            .strip_suffix(self.suffix.as_str())
            .filter(|value| !value.is_empty())
    }
}

/// A wildcard segment node (e.g. `{path+}`).
///
/// Matches all remaining path segments joined by `/` and captures the result
/// as a single parameter value.
#[derive(Debug)]
struct WildcardNode {
    /// Terminal node — holds the method map.
    node: Node,
}

/// A matched route entry.
#[derive(Debug, Clone)]
pub struct RouteEntry {
    /// Index into the compiled operations list.
    pub operation_index: usize,
}

/// The result of a route lookup.
#[derive(Debug)]
pub enum RouteMatch {
    /// Matched a path and method.
    Found {
        entry: RouteEntry,
        params: Vec<(String, String)>,
    },
    /// Path matched but method is not allowed.
    MethodNotAllowed { allowed: Vec<String> },
    /// No path matched.
    NotFound,
}

/// A parsed path segment.
#[derive(Debug, Clone)]
enum Segment {
    Static(String),
    Param(String),
    /// One parameter with literal text before or after it in the segment.
    Pattern {
        prefix: String,
        name: String,
        suffix: String,
    },
    /// Matches all remaining segments joined by `/`. Must be the last segment.
    Wildcard(String),
}

impl Router {
    /// Create a new empty router.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a route into the trie.
    ///
    /// Path should be a template like "/users/{id}/orders".
    /// Method should be uppercase (e.g. "GET", "POST").
    pub fn insert(&mut self, path: &str, method: &str, entry: RouteEntry) {
        let segments = parse_path_template(path);
        let param_names = segments
            .iter()
            .filter_map(|segment| match segment {
                Segment::Param(name) | Segment::Wildcard(name) | Segment::Pattern { name, .. } => {
                    Some(name.clone())
                }
                Segment::Static(_) => None,
            })
            .collect();
        let node = self.traverse_or_create(&segments);
        node.methods
            .insert(method.to_uppercase(), Route { entry, param_names });
    }

    /// Look up a request path and method.
    ///
    /// Path should be an actual request path (not a template), in
    /// [`crate::validator::canonical_path`]'s form. Method should be uppercase.
    pub fn lookup(&self, path: &str, method: &str) -> RouteMatch {
        let normalized = normalize_path(path);
        let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();

        let mut values = Vec::new();
        match self.traverse_and_match(&self.root, &segments, &mut values) {
            Some(node) => {
                let method = method.to_uppercase();
                // A resource that answers GET answers HEAD the same way, with
                // no body (RFC 9110 section 9.1); the server drops the body.
                let route = node.methods.get(&method).or_else(|| {
                    (method == "HEAD")
                        .then(|| node.methods.get("GET"))
                        .flatten()
                });
                if let Some(route) = route {
                    RouteMatch::Found {
                        entry: route.entry.clone(),
                        params: route.param_names.iter().cloned().zip(values).collect(),
                    }
                } else {
                    let mut allowed: Vec<String> = node.methods.keys().cloned().collect();
                    allowed.sort();
                    RouteMatch::MethodNotAllowed { allowed }
                }
            }
            None => RouteMatch::NotFound,
        }
    }

    /// Traverse or create nodes for a path template.
    fn traverse_or_create(&mut self, segments: &[Segment]) -> &mut Node {
        let mut current = &mut self.root;

        for segment in segments {
            current = match segment {
                Segment::Static(name) => current.static_children.entry(name.clone()).or_default(),
                Segment::Pattern { prefix, suffix, .. } => {
                    let position = match current
                        .pattern_children
                        .iter()
                        .position(|c| &c.prefix == prefix && &c.suffix == suffix)
                    {
                        Some(position) => position,
                        None => {
                            current.pattern_children.push(PatternNode {
                                prefix: prefix.clone(),
                                suffix: suffix.clone(),
                                node: Node::default(),
                            });
                            current.pattern_children.sort_by_key(|c| {
                                std::cmp::Reverse(c.prefix.len() + c.suffix.len())
                            });
                            current
                                .pattern_children
                                .iter()
                                .position(|c| &c.prefix == prefix && &c.suffix == suffix)
                                .expect("just inserted")
                        }
                    };
                    &mut current.pattern_children[position].node
                }
                Segment::Param(_) => {
                    if current.param_child.is_none() {
                        current.param_child = Some(Box::new(ParamNode {
                            node: Node::default(),
                        }));
                    }
                    &mut current.param_child.as_mut().expect("just set above").node
                }
                Segment::Wildcard(_) => {
                    if current.wildcard_child.is_none() {
                        current.wildcard_child = Some(Box::new(WildcardNode {
                            node: Node::default(),
                        }));
                    }
                    &mut current
                        .wildcard_child
                        .as_mut()
                        .expect("just set above")
                        .node
                }
            };
        }

        current
    }

    /// Traverse the trie matching actual path segments, capturing parameter
    /// values in path order. Returns the node holding a route for the whole
    /// path, trying static children, then parameters with literal text around
    /// them, then a parameter, then a wildcard, and backtracking from a branch
    /// that ends on a node without a route.
    fn traverse_and_match<'a>(
        &'a self,
        node: &'a Node,
        segments: &[&str],
        params: &mut Vec<String>,
    ) -> Option<&'a Node> {
        if segments.is_empty() {
            return (!node.methods.is_empty()).then_some(node);
        }

        let segment = segments[0];
        let remaining = &segments[1..];

        // Static children take precedence (most specific match).
        if let Some(child) = node.static_children.get(segment) {
            if let Some(result) = self.traverse_and_match(child, remaining, params) {
                return Some(result);
            }
        }

        for pattern in &node.pattern_children {
            let Some(value) = pattern.capture(segment) else {
                continue;
            };
            let param_len = params.len();
            params.push(value.to_string());
            if let Some(result) = self.traverse_and_match(&pattern.node, remaining, params) {
                return Some(result);
            }
            params.truncate(param_len);
        }

        // Try single-segment parameter child.
        if let Some(param_child) = &node.param_child {
            let param_len = params.len();
            params.push(segment.to_string());

            if let Some(result) = self.traverse_and_match(&param_child.node, remaining, params) {
                return Some(result);
            }

            // Backtrack if this path didn't work.
            params.truncate(param_len);
        }

        // Try wildcard child — consumes all remaining segments (including the current one).
        if let Some(wildcard_child) = &node.wildcard_child {
            let joined = std::iter::once(segment)
                .chain(remaining.iter().copied())
                .collect::<Vec<_>>()
                .join("/");
            let param_len = params.len();
            params.push(joined);

            if let Some(result) = self.traverse_and_match(&wildcard_child.node, &[], params) {
                return Some(result);
            }

            params.truncate(param_len);
        }

        None
    }
}

/// Parse a path template into segments. A segment holding more than one
/// parameter is static; the compiler refuses one (E1054).
fn parse_path_template(path: &str) -> Vec<Segment> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let template = s
                .split_once('{')
                .and_then(|(prefix, rest)| {
                    let (name, suffix) = rest.split_once('}')?;
                    Some((prefix, name, suffix))
                })
                .filter(|(_, _, suffix)| !suffix.contains(['{', '}']));
            match template {
                Some(("", name, "")) => match name.strip_suffix('+') {
                    Some(base) => Segment::Wildcard(base.to_string()),
                    None => Segment::Param(name.to_string()),
                },
                Some((prefix, name, suffix)) => Segment::Pattern {
                    prefix: canonical_literal(prefix),
                    name: name.to_string(),
                    suffix: canonical_literal(suffix),
                },
                None => Segment::Static(canonical_literal(s)),
            }
        })
        .collect()
}

/// Normalize a request path: strip trailing slashes, collapse double slashes.
pub fn normalize_path(path: &str) -> String {
    let mut normalized = String::with_capacity(path.len());
    let mut prev_slash = false;

    for ch in path.chars() {
        if ch == '/' {
            if !prev_slash {
                normalized.push('/');
            }
            prev_slash = true;
        } else {
            normalized.push(ch);
            prev_slash = false;
        }
    }

    // Strip trailing slash (but keep root "/")
    if normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }

    if normalized.is_empty() {
        "/".to_string()
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validator::canonical_path;

    fn operation_of(router: &Router, path: &str) -> Option<usize> {
        match router.lookup(&canonical_path(path), "GET") {
            RouteMatch::Found { entry, .. } => Some(entry.operation_index),
            _ => None,
        }
    }

    // === Canonical paths ===

    /// A static segment written with escapes reaches the static route, not
    /// a parameter sibling with another middleware chain.
    #[test]
    fn an_escaped_static_segment_routes_to_the_static_route() {
        let mut router = Router::new();
        router.insert("/orders/export", "GET", RouteEntry { operation_index: 0 });
        router.insert("/orders/{id}", "GET", RouteEntry { operation_index: 1 });
        router.insert("/api/admin", "GET", RouteEntry { operation_index: 2 });
        router.insert("/api/{path+}", "GET", RouteEntry { operation_index: 3 });
        router.insert(
            "/v1/{name}:cancel",
            "GET",
            RouteEntry { operation_index: 4 },
        );
        router.insert("/v1/{name}", "GET", RouteEntry { operation_index: 5 });
        router.insert("/caf\u{e9}", "GET", RouteEntry { operation_index: 6 });

        for (path, operation) in [
            ("/orders/export", 0),
            ("/orders/%65xport", 0),
            ("/orders/%65%78%70%6F%72%74", 0),
            ("//orders//export/", 0),
            ("/orders/42", 1),
            ("/orders/%2Fexport", 1),
            ("/api/admin", 2),
            ("/api/%61dmin", 2),
            ("/api/admin/x", 3),
            ("/v1/job:cancel", 4),
            ("/v1/job%3Acancel", 4),
            ("/v1/job", 5),
            ("/caf%C3%A9", 6),
            ("/caf%c3%a9", 6),
        ] {
            assert_eq!(operation_of(&router, path), Some(operation), "{path}");
        }
    }

    // === Normalization tests ===

    #[test]
    fn normalize_strips_trailing_slash() {
        assert_eq!(normalize_path("/users/"), "/users");
    }

    #[test]
    fn normalize_collapses_double_slashes() {
        assert_eq!(normalize_path("/users//123"), "/users/123");
    }

    #[test]
    fn normalize_preserves_root() {
        assert_eq!(normalize_path("/"), "/");
    }

    #[test]
    fn normalize_combined() {
        assert_eq!(normalize_path("/users//123//orders/"), "/users/123/orders");
    }

    // === Routing tests ===

    /// Two templates naming the parameter at the same position differently:
    /// each route captures it under its own name.
    #[test]
    fn each_route_names_its_own_parameters() {
        let mut router = Router::new();
        router.insert("/users/{id}", "GET", RouteEntry { operation_index: 0 });
        router.insert(
            "/users/{userId}/orders",
            "GET",
            RouteEntry { operation_index: 1 },
        );
        router.insert("/users/{uid}", "DELETE", RouteEntry { operation_index: 2 });

        let found = |path: &str, method: &str| match router.lookup(path, method) {
            RouteMatch::Found { entry, params } => (entry.operation_index, params),
            other => panic!("{method} {path}: {other:?}"),
        };
        assert_eq!(
            found("/users/5", "GET"),
            (0, vec![("id".into(), "5".into())])
        );
        assert_eq!(
            found("/users/5/orders", "GET"),
            (1, vec![("userId".into(), "5".into())])
        );
        assert_eq!(
            found("/users/5", "DELETE"),
            (2, vec![("uid".into(), "5".into())])
        );
    }

    /// A static branch that holds no route at the request's end gives way to a
    /// parameter at the same position.
    #[test]
    fn a_static_branch_without_a_route_falls_back_to_a_parameter() {
        let mut router = Router::new();
        router.insert("/a/{x}", "GET", RouteEntry { operation_index: 0 });
        router.insert("/a/b/c", "GET", RouteEntry { operation_index: 1 });

        match router.lookup("/a/b", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(params, vec![("x".to_string(), "b".to_string())]);
            }
            other => panic!("expected /a/{{x}}, got {other:?}"),
        }
        match router.lookup("/a/b/c", "GET") {
            RouteMatch::Found { entry, .. } => assert_eq!(entry.operation_index, 1),
            other => panic!("expected /a/b/c, got {other:?}"),
        }
    }

    /// A parameter may share its segment with literal text (`{id}.pdf`).
    /// Static segments still come first, and a plain parameter catches what
    /// no pattern matches.
    #[test]
    fn a_parameter_may_have_literal_text_around_it() {
        let mut router = Router::new();
        let route = |i| RouteEntry { operation_index: i };
        router.insert("/reports/{id}.pdf", "GET", route(0));
        router.insert("/reports/{id}.tar.gz", "GET", route(1));
        router.insert("/reports/{id}", "GET", route(2));
        router.insert("/reports/latest.pdf", "GET", route(3));
        router.insert("/files/{file}/thumbnail.{ext}", "GET", route(4));

        let found = |path: &str| match router.lookup(path, "GET") {
            RouteMatch::Found { entry, params } => Some((entry.operation_index, params)),
            _ => None,
        };
        let param = |name: &str, value: &str| vec![(name.to_string(), value.to_string())];
        assert_eq!(found("/reports/42.pdf"), Some((0, param("id", "42"))));
        assert_eq!(found("/reports/42.tar.gz"), Some((1, param("id", "42"))));
        assert_eq!(found("/reports/a.b.pdf"), Some((0, param("id", "a.b"))));
        assert_eq!(found("/reports/42"), Some((2, param("id", "42"))));
        assert_eq!(found("/reports/.pdf"), Some((2, param("id", ".pdf"))));
        assert_eq!(found("/reports/latest.pdf"), Some((3, vec![])));
        assert_eq!(
            found("/files/7/thumbnail.png"),
            Some((
                4,
                vec![
                    ("file".to_string(), "7".to_string()),
                    ("ext".to_string(), "png".to_string())
                ]
            ))
        );
        assert_eq!(found("/files/7/thumbnail."), None);
    }

    #[test]
    fn route_static_path() {
        let mut router = Router::new();
        router.insert("/health", "GET", RouteEntry { operation_index: 0 });

        match router.lookup("/health", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert!(params.is_empty());
            }
            _ => panic!("expected Found"),
        }
    }

    #[test]
    fn route_with_parameter() {
        let mut router = Router::new();
        router.insert("/users/{id}", "GET", RouteEntry { operation_index: 0 });

        match router.lookup("/users/123", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(params, vec![("id".to_string(), "123".to_string())]);
            }
            _ => panic!("expected Found"),
        }
    }

    #[test]
    fn route_with_multiple_parameters() {
        let mut router = Router::new();
        router.insert(
            "/users/{userId}/orders/{orderId}",
            "GET",
            RouteEntry { operation_index: 0 },
        );

        match router.lookup("/users/42/orders/99", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(
                    params,
                    vec![
                        ("userId".to_string(), "42".to_string()),
                        ("orderId".to_string(), "99".to_string()),
                    ]
                );
            }
            _ => panic!("expected Found"),
        }
    }

    #[test]
    fn route_not_found() {
        let mut router = Router::new();
        router.insert("/users", "GET", RouteEntry { operation_index: 0 });

        match router.lookup("/posts", "GET") {
            RouteMatch::NotFound => {}
            _ => panic!("expected NotFound"),
        }
    }

    #[test]
    fn route_method_not_allowed() {
        let mut router = Router::new();
        router.insert("/users", "GET", RouteEntry { operation_index: 0 });
        router.insert("/users", "POST", RouteEntry { operation_index: 1 });

        match router.lookup("/users", "DELETE") {
            RouteMatch::MethodNotAllowed { allowed } => {
                assert!(allowed.contains(&"GET".to_string()));
                assert!(allowed.contains(&"POST".to_string()));
            }
            _ => panic!("expected MethodNotAllowed"),
        }
    }

    #[test]
    fn static_takes_precedence_over_param() {
        let mut router = Router::new();
        router.insert("/users/me", "GET", RouteEntry { operation_index: 0 });
        router.insert("/users/{id}", "GET", RouteEntry { operation_index: 1 });

        // "/users/me" should match the static route
        match router.lookup("/users/me", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert!(params.is_empty());
            }
            _ => panic!("expected Found for static"),
        }

        // "/users/123" should match the param route
        match router.lookup("/users/123", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 1);
                assert_eq!(params, vec![("id".to_string(), "123".to_string())]);
            }
            _ => panic!("expected Found for param"),
        }
    }

    #[test]
    fn route_root_path() {
        let mut router = Router::new();
        router.insert("/", "GET", RouteEntry { operation_index: 0 });

        match router.lookup("/", "GET") {
            RouteMatch::Found { entry, .. } => {
                assert_eq!(entry.operation_index, 0);
            }
            _ => panic!("expected Found for root"),
        }
    }

    #[test]
    fn route_normalizes_request_path() {
        let mut router = Router::new();
        router.insert("/users/{id}", "GET", RouteEntry { operation_index: 0 });

        // Trailing slash should still match
        match router.lookup("/users/123/", "GET") {
            RouteMatch::Found { params, .. } => {
                assert_eq!(params, vec![("id".to_string(), "123".to_string())]);
            }
            _ => panic!("expected Found"),
        }

        // Double slashes should still match
        match router.lookup("/users//456", "GET") {
            RouteMatch::Found { params, .. } => {
                assert_eq!(params, vec![("id".to_string(), "456".to_string())]);
            }
            _ => panic!("expected Found"),
        }
    }

    #[test]
    fn multiple_methods_same_path() {
        let mut router = Router::new();
        router.insert("/users", "GET", RouteEntry { operation_index: 0 });
        router.insert("/users", "POST", RouteEntry { operation_index: 1 });
        router.insert("/users", "DELETE", RouteEntry { operation_index: 2 });

        match router.lookup("/users", "GET") {
            RouteMatch::Found { entry, .. } => assert_eq!(entry.operation_index, 0),
            _ => panic!("expected Found for GET"),
        }

        match router.lookup("/users", "POST") {
            RouteMatch::Found { entry, .. } => assert_eq!(entry.operation_index, 1),
            _ => panic!("expected Found for POST"),
        }

        match router.lookup("/users", "DELETE") {
            RouteMatch::Found { entry, .. } => assert_eq!(entry.operation_index, 2),
            _ => panic!("expected Found for DELETE"),
        }
    }

    // === Wildcard parameter tests ===

    #[test]
    fn wildcard_matches_single_segment() {
        let mut router = Router::new();
        router.insert("/files/{name+}", "GET", RouteEntry { operation_index: 0 });

        match router.lookup("/files/readme.txt", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(params, vec![("name".to_string(), "readme.txt".to_string())]);
            }
            _ => panic!("expected Found"),
        }
    }

    #[test]
    fn wildcard_matches_multiple_segments() {
        let mut router = Router::new();
        router.insert("/files/{path+}", "GET", RouteEntry { operation_index: 0 });

        match router.lookup("/files/a/b/c/file.txt", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(
                    params,
                    vec![("path".to_string(), "a/b/c/file.txt".to_string())]
                );
            }
            _ => panic!("expected Found"),
        }
    }

    #[test]
    fn wildcard_with_prefix_param() {
        let mut router = Router::new();
        router.insert(
            "/files/{bucket}/{key+}",
            "GET",
            RouteEntry { operation_index: 0 },
        );

        // Multi-segment wildcard value
        match router.lookup("/files/my-bucket/folder/sub/file.txt", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(
                    params,
                    vec![
                        ("bucket".to_string(), "my-bucket".to_string()),
                        ("key".to_string(), "folder/sub/file.txt".to_string()),
                    ]
                );
            }
            _ => panic!("expected Found for multi-segment"),
        }

        // Single-segment wildcard value — this is the S3 proxy case
        match router.lookup("/files/my-bucket/file.txt", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(
                    params,
                    vec![
                        ("bucket".to_string(), "my-bucket".to_string()),
                        ("key".to_string(), "file.txt".to_string()),
                    ]
                );
            }
            _ => panic!("expected Found for single-segment"),
        }
    }

    #[test]
    fn static_takes_precedence_over_wildcard() {
        let mut router = Router::new();
        router.insert("/files/special", "GET", RouteEntry { operation_index: 0 });
        router.insert("/files/{path+}", "GET", RouteEntry { operation_index: 1 });

        // Static wins for exact match
        match router.lookup("/files/special", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert!(params.is_empty());
            }
            _ => panic!("expected Found for static"),
        }

        // Wildcard wins for multi-segment
        match router.lookup("/files/other/file.txt", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 1);
                assert_eq!(
                    params,
                    vec![("path".to_string(), "other/file.txt".to_string())]
                );
            }
            _ => panic!("expected Found for wildcard"),
        }
    }

    #[test]
    fn param_takes_precedence_over_wildcard() {
        let mut router = Router::new();
        router.insert("/files/{name}", "GET", RouteEntry { operation_index: 0 });
        router.insert("/files/{path+}", "GET", RouteEntry { operation_index: 1 });

        // Single segment: param wins (more specific)
        match router.lookup("/files/readme.txt", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 0);
                assert_eq!(params, vec![("name".to_string(), "readme.txt".to_string())]);
            }
            _ => panic!("expected Found for param"),
        }

        // Multi-segment: only wildcard can match
        match router.lookup("/files/a/b.txt", "GET") {
            RouteMatch::Found { entry, params } => {
                assert_eq!(entry.operation_index, 1);
                assert_eq!(params, vec![("path".to_string(), "a/b.txt".to_string())]);
            }
            _ => panic!("expected Found for wildcard"),
        }
    }
}

#[cfg(test)]
mod head_tests {
    use super::*;

    #[test]
    fn head_is_served_by_the_get_route_and_by_its_own_when_declared() {
        let mut router = Router::new();
        router.insert("/users", "GET", RouteEntry { operation_index: 0 });
        router.insert("/items", "GET", RouteEntry { operation_index: 1 });
        router.insert("/items", "HEAD", RouteEntry { operation_index: 2 });
        router.insert("/orders", "POST", RouteEntry { operation_index: 3 });

        assert!(
            matches!(router.lookup("/users", "HEAD"), RouteMatch::Found { entry, .. } if entry.operation_index == 0)
        );
        assert!(
            matches!(router.lookup("/items", "HEAD"), RouteMatch::Found { entry, .. } if entry.operation_index == 2)
        );
        assert!(matches!(
            router.lookup("/orders", "HEAD"),
            RouteMatch::MethodNotAllowed { .. }
        ));
    }
}
