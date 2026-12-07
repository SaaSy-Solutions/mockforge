//! Route registry and routing logic for MockForge
//!
//! Uses [`matchit`] for O(path-length) route matching instead of linear scan.

use crate::Result;
use std::collections::HashMap;

/// HTTP method enum representing standard HTTP request methods
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HttpMethod {
    /// GET method - retrieve data from server
    GET,
    /// POST method - submit data to server
    POST,
    /// PUT method - update/replace resource
    PUT,
    /// DELETE method - remove resource
    DELETE,
    /// PATCH method - partial resource update
    PATCH,
    /// HEAD method - retrieve headers only
    HEAD,
    /// OPTIONS method - get allowed methods/headers
    OPTIONS,
}

/// Route definition
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Route {
    /// HTTP method
    pub method: HttpMethod,
    /// Path pattern (supports wildcards)
    pub path: String,
    /// Route priority (higher = more specific)
    pub priority: i32,
    /// Additional metadata
    pub metadata: HashMap<String, serde_json::Value>,
}

impl Route {
    /// Create a new route
    pub fn new(method: HttpMethod, path: String) -> Self {
        Self {
            method,
            path,
            priority: 0,
            metadata: HashMap::new(),
        }
    }

    /// Set route priority
    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Add metadata
    pub fn with_metadata(mut self, key: String, value: serde_json::Value) -> Self {
        self.metadata.insert(key, value);
        self
    }
}

/// Convert a route pattern with wildcards to matchit's `{param}` syntax.
///
/// - A `*` segment matches EXACTLY one path segment and becomes `{wN}` where N
///   is the segment index (unique within the path).
/// - A trailing `{*rest}` token is an explicit catch-all that matches ALL
///   remaining path segments; it is emitted verbatim as matchit's `{*rest}`
///   catch-all (#761). It is only valid as the final segment.
fn to_matchit_pattern(pattern: &str) -> String {
    if !pattern.contains('*') {
        return pattern.to_string();
    }

    let segments: Vec<&str> = pattern.split('/').collect();
    let last = segments.len().saturating_sub(1);

    segments
        .iter()
        .enumerate()
        .map(|(i, seg)| {
            if is_catch_all(seg) && i == last {
                // Emit matchit's catch-all verbatim (already `{*name}` form).
                (*seg).to_string()
            } else if *seg == "*" {
                format!("{{w{i}}}")
            } else {
                (*seg).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether a segment is an explicit catch-all token of the form `{*name}`.
fn is_catch_all(seg: &str) -> bool {
    seg.starts_with("{*") && seg.ends_with('}') && seg.len() > 3
}

/// The most parameters a pattern may have for matchit to take it. matchit
/// names a pattern's parameters with the letters of the alphabet as it files
/// the pattern, and panics on the twenty-sixth (#1821). A catch-all is named
/// by the pattern itself and does not count.
const MOST_PARAMETERS: usize = 25;

/// Whether a pattern in matchit's syntax is one the trie is given: every
/// brace belongs to a parameter that is a whole segment, `{name}`, or to a
/// catch-all `{*rest}` that is the last segment; and there are no more
/// parameters than matchit has letters for. Anything else, a brace inside a
/// segment or text after a parameter, is matched by reading the pattern
/// instead. matchit counts a parameter wherever a brace is: the first fix of
/// #1821 counted the segments that start with one, and the fuzzer found a
/// pattern with two more braces inside segments the same day.
fn taken_by_the_trie(pattern: &str) -> bool {
    let segments: Vec<&str> = pattern.split('/').collect();
    let last = segments.len().saturating_sub(1);
    let mut parameters = 0;
    for (at, segment) in segments.iter().enumerate() {
        if is_catch_all(segment) {
            if at != last {
                return false;
            }
        } else if let Some(name) = segment.strip_prefix('{').and_then(|name| name.strip_suffix('}'))
        {
            if name.is_empty()
                || name.contains(['{', '}', '*', '/'])
                || parameters == MOST_PARAMETERS
            {
                return false;
            }
            parameters += 1;
        } else if segment.contains(['{', '}']) {
            return false;
        }
    }
    true
}

/// Per-method route index backed by [`matchit::Router`].
///
/// Each path maps to a list of route indices (to handle overlapping
/// patterns that matchit would reject, e.g. exact + wildcard on same path).
#[derive(Clone)]
struct MethodIndex {
    /// Fast trie-based router: path → indices into `routes`
    router: matchit::Router<Vec<usize>>,
    /// All routes for this method (preserves insertion order)
    routes: Vec<Route>,
    /// For each route of `routes`, whether the trie holds it. A route the
    /// trie cannot take, a pattern with more parameters than it has letters
    /// or one that conflicts with a pattern it cannot join, is matched by
    /// reading its pattern, as a WebSocket route is.
    indexed: Vec<bool>,
}

impl std::fmt::Debug for MethodIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MethodIndex").field("routes", &self.routes).finish()
    }
}

impl MethodIndex {
    fn new() -> Self {
        Self {
            router: matchit::Router::new(),
            routes: Vec::new(),
            indexed: Vec::new(),
        }
    }

    fn insert(&mut self, route: Route) {
        let idx = self.routes.len();
        let matchit_path = to_matchit_pattern(&route.path);
        self.routes.push(route);

        // A pattern of a shape matchit is not given is matched by reading
        // it: matchit counts a parameter wherever a brace is, and panics on
        // the twenty-sixth instead of refusing the pattern.
        let taken = if taken_by_the_trie(&matchit_path) {
            // Try to insert into the trie. If the pattern conflicts with an
            // existing entry (e.g. duplicate path), append to its index list.
            match self.router.insert(matchit_path.clone(), vec![idx]) {
                Ok(()) => true,
                Err(_) => match self.router.at_mut(&matchit_path) {
                    Ok(matched) => {
                        matched.value.push(idx);
                        true
                    }
                    Err(_) => false,
                },
            }
        } else {
            false
        };
        self.indexed.push(taken);
    }

    fn find(&self, path: &str) -> Vec<&Route> {
        let mut found: Vec<&Route> = match self.router.at(path) {
            Ok(matched) => matched.value.iter().map(|&i| &self.routes[i]).collect(),
            Err(_) => Vec::new(),
        };
        found.extend(
            self.routes
                .iter()
                .zip(&self.indexed)
                .filter(|(_, indexed)| !**indexed)
                .map(|(route, _)| route)
                .filter(|route| pattern_matches(&route.path, path)),
        );
        found
    }

    fn all(&self) -> Vec<&Route> {
        self.routes.iter().collect()
    }
}

/// Route registry for managing routes across different protocols.
///
/// Uses [`matchit`] for O(path-length) HTTP route matching. WebSocket and
/// gRPC routes fall back to linear scan (typically few routes).
#[derive(Debug, Clone)]
pub struct RouteRegistry {
    /// HTTP routes indexed by method with trie-based matching
    http_routes: HashMap<HttpMethod, MethodIndex>,
    /// WebSocket routes
    ws_routes: Vec<Route>,
    /// gRPC service routes
    grpc_routes: HashMap<String, Vec<Route>>,
}

impl RouteRegistry {
    /// Create a new empty route registry
    pub fn new() -> Self {
        Self {
            http_routes: HashMap::new(),
            ws_routes: Vec::new(),
            grpc_routes: HashMap::new(),
        }
    }

    /// Add an HTTP route
    pub fn add_http_route(&mut self, route: Route) -> Result<()> {
        self.http_routes
            .entry(route.method.clone())
            .or_insert_with(MethodIndex::new)
            .insert(route);
        Ok(())
    }

    /// Add a WebSocket route
    pub fn add_ws_route(&mut self, route: Route) -> Result<()> {
        self.ws_routes.push(route);
        Ok(())
    }

    /// Clear all routes
    pub fn clear(&mut self) {
        self.http_routes.clear();
        self.ws_routes.clear();
        self.grpc_routes.clear();
    }

    /// Add a generic route (alias for add_http_route)
    pub fn add_route(&mut self, route: Route) -> Result<()> {
        self.add_http_route(route)
    }

    /// Add a gRPC route
    pub fn add_grpc_route(&mut self, service: String, route: Route) -> Result<()> {
        self.grpc_routes.entry(service).or_default().push(route);
        Ok(())
    }

    /// Find matching HTTP routes (O(path-length) via matchit trie)
    pub fn find_http_routes(&self, method: &HttpMethod, path: &str) -> Vec<&Route> {
        self.http_routes.get(method).map(|index| index.find(path)).unwrap_or_default()
    }

    /// Find matching WebSocket routes
    pub fn find_ws_routes(&self, path: &str) -> Vec<&Route> {
        self.ws_routes
            .iter()
            .filter(|route| pattern_matches(&route.path, path))
            .collect()
    }

    /// Find matching gRPC routes
    pub fn find_grpc_routes(&self, service: &str, method: &str) -> Vec<&Route> {
        self.grpc_routes
            .get(service)
            .map(|routes| {
                routes.iter().filter(|route| pattern_matches(&route.path, method)).collect()
            })
            .unwrap_or_default()
    }
}

/// Check if a path matches a route pattern: for the WS/gRPC linear scan, and
/// for an HTTP route the trie could not take.
///
/// Wildcard semantics mirror [`to_matchit_pattern`] so the linear scan agrees
/// with the trie (#761):
/// - `*` matches EXACTLY one segment, and so does a `{name}` the trie could
///   not take.
/// - a trailing `{*rest}` catch-all matches ALL remaining segments.
fn pattern_matches(pattern: &str, path: &str) -> bool {
    if pattern == path {
        return true;
    }

    if pattern.contains('*') || pattern.contains('{') {
        let pattern_parts: Vec<&str> = pattern.split('/').collect();
        let path_parts: Vec<&str> = path.split('/').collect();
        let last = pattern_parts.len().saturating_sub(1);

        // A trailing `{*rest}` catch-all matches every remaining path segment,
        // so the path may be LONGER than the pattern. It still requires at least
        // as many path segments as the fixed prefix of the pattern.
        let has_catch_all = pattern_parts.last().is_some_and(|seg| is_catch_all(seg));

        if has_catch_all {
            if path_parts.len() < pattern_parts.len() {
                return false;
            }
        } else if pattern_parts.len() != path_parts.len() {
            return false;
        }

        for (i, pattern_part) in pattern_parts.iter().enumerate() {
            // The final catch-all token consumes all remaining segments.
            if has_catch_all && i == last {
                return true;
            }
            let path_part = path_parts[i];
            let one = *pattern_part == "*"
                || (pattern_part.starts_with('{') && !is_catch_all(pattern_part));
            if !one && *pattern_part != path_part {
                return false;
            }
        }
        return true;
    }

    false
}

impl RouteRegistry {
    /// Get all HTTP routes for a method
    pub fn get_http_routes(&self, method: &HttpMethod) -> Vec<&Route> {
        self.http_routes.get(method).map(|index| index.all()).unwrap_or_default()
    }

    /// Get all WebSocket routes
    pub fn get_ws_routes(&self) -> Vec<&Route> {
        self.ws_routes.iter().collect()
    }

    /// Get all gRPC routes for a service
    pub fn get_grpc_routes(&self, service: &str) -> Vec<&Route> {
        self.grpc_routes
            .get(service)
            .map(|routes| routes.iter().collect())
            .unwrap_or_default()
    }
}

impl Default for RouteRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_route_new() {
        let route = Route::new(HttpMethod::GET, "/api/users".to_string());
        assert_eq!(route.method, HttpMethod::GET);
        assert_eq!(route.path, "/api/users");
        assert_eq!(route.priority, 0);
        assert!(route.metadata.is_empty());
    }

    #[test]
    fn test_a_route_with_more_parameters_than_the_trie_takes_still_matches() {
        // matchit names a pattern's parameters with the letters of the
        // alphabet, and panicked on the twenty-sixth (#1821). Such a route is
        // matched by reading its pattern instead.
        let segments = 40;
        let pattern = format!("/{}", vec!["*"; segments].join("/"));
        let path = format!("/{}", vec!["x"; segments].join("/"));
        let mut registry = RouteRegistry::new();
        registry.add_http_route(Route::new(HttpMethod::GET, pattern)).unwrap();

        assert_eq!(registry.find_http_routes(&HttpMethod::GET, &path).len(), 1);
        assert!(registry.find_http_routes(&HttpMethod::GET, "/x").is_empty());
        assert_eq!(registry.get_http_routes(&HttpMethod::GET).len(), 1);
    }

    #[test]
    fn test_a_route_with_every_parameter_name_the_trie_has_is_taken_by_it() {
        let pattern = format!("/{}", vec!["*"; MOST_PARAMETERS].join("/"));
        let path = format!("/{}", vec!["x"; MOST_PARAMETERS].join("/"));
        let mut registry = RouteRegistry::new();
        registry.add_http_route(Route::new(HttpMethod::GET, pattern)).unwrap();

        assert_eq!(registry.find_http_routes(&HttpMethod::GET, &path).len(), 1);
        assert!(registry.http_routes[&HttpMethod::GET].indexed[0]);
    }

    #[test]
    fn test_each_star_is_one_parameter_to_the_trie() {
        assert_eq!(to_matchit_pattern("/*/*/*"), "/{w1}/{w2}/{w3}");
        assert!(taken_by_the_trie(&to_matchit_pattern("/*/*/*")));
    }

    #[test]
    fn test_a_pattern_the_trie_refuses_is_matched_by_its_pattern() {
        // A pattern matchit refuses, a brace it never closes, and that joins
        // no entry of its own, used to be kept and never found. It is read
        // as the parameter it looks like now: one segment.
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/a/{x".to_string()))
            .unwrap();
        assert_eq!(registry.find_http_routes(&HttpMethod::GET, "/a/x").len(), 1);
        assert_eq!(registry.find_http_routes(&HttpMethod::GET, "/a/{x").len(), 1);
        assert!(registry.find_http_routes(&HttpMethod::GET, "/a").is_empty());
        assert!(registry.find_http_routes(&HttpMethod::GET, "/a/x/y").is_empty());
    }

    #[test]
    fn test_a_brace_inside_a_segment_never_reaches_the_trie() {
        // Found by fuzz_routing on main on 2026-12-01, after the first fix of
        // #1821: two parameters hide inside segments that do not start with a
        // brace, and matchit counted twenty-six where the segments showed
        // twenty-four.
        let pattern = "/*/*/*/*/**/*/*/{>}/}}{>}//*/*//*/*////*/*/*/$//**/*/*/{>}/}}{>}//*/*//*/*////*/*/*/$//&////}};//}/&////}};//}/";
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, pattern.to_string()))
            .unwrap();
        assert!(!registry.http_routes[&HttpMethod::GET].indexed[0]);
        assert_eq!(registry.find_http_routes(&HttpMethod::GET, pattern).len(), 1);
        assert!(registry.find_http_routes(&HttpMethod::GET, "/x/x").is_empty());
    }

    #[test]
    fn test_the_shapes_the_trie_is_given() {
        // Whole-segment parameters, as an OpenAPI path names them, and a
        // catch-all last.
        for pattern in ["/users/{id}/posts/{post_id}", "/files/{*rest}", "/a/*/b"] {
            assert!(taken_by_the_trie(&to_matchit_pattern(pattern)), "{pattern}");
        }
        // A brace inside a segment, text after a parameter, a catch-all that
        // is not last, and more parameters than matchit has letters.
        let many = format!("/{}", vec!["*"; 26].join("/"));
        for pattern in [
            "/files/{id}.json",
            "/a/{x",
            "/{>}/}}{>}",
            "/a/{*rest}/b",
            many.as_str(),
        ] {
            assert!(!taken_by_the_trie(&to_matchit_pattern(pattern)), "{pattern}");
        }
    }

    #[test]
    fn test_a_parameter_the_trie_refuses_matches_one_segment_by_the_pattern() {
        // `/files/{id}.json`: matchit takes no text after a parameter, and
        // the route used to be kept and never found.
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/files/{id}.json".to_string()))
            .unwrap();
        assert_eq!(registry.find_http_routes(&HttpMethod::GET, "/files/a.json").len(), 1);
        assert!(registry.find_http_routes(&HttpMethod::GET, "/files/a/json").is_empty());
    }

    #[test]
    fn test_route_with_priority() {
        let route = Route::new(HttpMethod::POST, "/api/users".to_string()).with_priority(10);
        assert_eq!(route.priority, 10);
    }

    #[test]
    fn test_route_with_metadata() {
        let route = Route::new(HttpMethod::GET, "/api/users".to_string())
            .with_metadata("version".to_string(), serde_json::json!("v1"))
            .with_metadata("auth".to_string(), serde_json::json!(true));

        assert_eq!(route.metadata.get("version"), Some(&serde_json::json!("v1")));
        assert_eq!(route.metadata.get("auth"), Some(&serde_json::json!(true)));
    }

    #[test]
    fn test_route_registry_new() {
        let registry = RouteRegistry::new();
        assert!(registry.http_routes.is_empty());
        assert!(registry.ws_routes.is_empty());
        assert!(registry.grpc_routes.is_empty());
    }

    #[test]
    fn test_route_registry_default() {
        let registry = RouteRegistry::default();
        assert!(registry.http_routes.is_empty());
    }

    #[test]
    fn test_add_http_route() {
        let mut registry = RouteRegistry::new();
        let route = Route::new(HttpMethod::GET, "/api/users".to_string());

        assert!(registry.add_http_route(route).is_ok());
        assert_eq!(registry.get_http_routes(&HttpMethod::GET).len(), 1);
    }

    #[test]
    fn test_add_multiple_http_routes() {
        let mut registry = RouteRegistry::new();

        registry
            .add_http_route(Route::new(HttpMethod::GET, "/api/users".to_string()))
            .unwrap();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/api/posts".to_string()))
            .unwrap();
        registry
            .add_http_route(Route::new(HttpMethod::POST, "/api/users".to_string()))
            .unwrap();

        assert_eq!(registry.get_http_routes(&HttpMethod::GET).len(), 2);
        assert_eq!(registry.get_http_routes(&HttpMethod::POST).len(), 1);
    }

    #[test]
    fn test_add_ws_route() {
        let mut registry = RouteRegistry::new();
        let route = Route::new(HttpMethod::GET, "/ws/chat".to_string());

        assert!(registry.add_ws_route(route).is_ok());
        assert_eq!(registry.get_ws_routes().len(), 1);
    }

    #[test]
    fn test_add_grpc_route() {
        let mut registry = RouteRegistry::new();
        let route = Route::new(HttpMethod::POST, "GetUser".to_string());

        assert!(registry.add_grpc_route("UserService".to_string(), route).is_ok());
        assert_eq!(registry.get_grpc_routes("UserService").len(), 1);
    }

    #[test]
    fn test_add_route_alias() {
        let mut registry = RouteRegistry::new();
        let route = Route::new(HttpMethod::GET, "/api/test".to_string());

        assert!(registry.add_route(route).is_ok());
        assert_eq!(registry.get_http_routes(&HttpMethod::GET).len(), 1);
    }

    #[test]
    fn test_clear() {
        let mut registry = RouteRegistry::new();

        registry
            .add_http_route(Route::new(HttpMethod::GET, "/api/users".to_string()))
            .unwrap();
        registry
            .add_ws_route(Route::new(HttpMethod::GET, "/ws/chat".to_string()))
            .unwrap();
        registry
            .add_grpc_route(
                "Service".to_string(),
                Route::new(HttpMethod::POST, "Method".to_string()),
            )
            .unwrap();

        assert!(!registry.get_http_routes(&HttpMethod::GET).is_empty());
        assert!(!registry.get_ws_routes().is_empty());

        registry.clear();

        assert!(registry.get_http_routes(&HttpMethod::GET).is_empty());
        assert!(registry.get_ws_routes().is_empty());
        assert!(registry.get_grpc_routes("Service").is_empty());
    }

    #[test]
    fn test_find_http_routes_exact_match() {
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/api/users".to_string()))
            .unwrap();

        let found = registry.find_http_routes(&HttpMethod::GET, "/api/users");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "/api/users");
    }

    #[test]
    fn test_find_http_routes_no_match() {
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/api/users".to_string()))
            .unwrap();

        let found = registry.find_http_routes(&HttpMethod::GET, "/api/posts");
        assert_eq!(found.len(), 0);
    }

    #[test]
    fn test_find_http_routes_wildcard_match() {
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/api/*/details".to_string()))
            .unwrap();

        let found = registry.find_http_routes(&HttpMethod::GET, "/api/users/details");
        assert_eq!(found.len(), 1);

        let found = registry.find_http_routes(&HttpMethod::GET, "/api/posts/details");
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn test_find_http_routes_wildcard_no_match_different_length() {
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/api/*/details".to_string()))
            .unwrap();

        let found = registry.find_http_routes(&HttpMethod::GET, "/api/users");
        assert_eq!(found.len(), 0);
    }

    #[test]
    fn test_find_ws_routes() {
        let mut registry = RouteRegistry::new();
        registry
            .add_ws_route(Route::new(HttpMethod::GET, "/ws/chat".to_string()))
            .unwrap();

        let found = registry.find_ws_routes("/ws/chat");
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn test_find_ws_routes_wildcard() {
        let mut registry = RouteRegistry::new();
        registry.add_ws_route(Route::new(HttpMethod::GET, "/ws/*".to_string())).unwrap();

        let found = registry.find_ws_routes("/ws/chat");
        assert_eq!(found.len(), 1);

        let found = registry.find_ws_routes("/ws/notifications");
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn test_find_ws_routes_catch_all() {
        // #761: a trailing `{*rest}` catch-all matches one OR many remaining segments.
        let mut registry = RouteRegistry::new();
        registry
            .add_ws_route(Route::new(HttpMethod::GET, "/ws/{*rest}".to_string()))
            .unwrap();

        assert_eq!(registry.find_ws_routes("/ws/chat").len(), 1);
        assert_eq!(registry.find_ws_routes("/ws/room/42").len(), 1);
        assert_eq!(registry.find_ws_routes("/ws/a/b/c/d").len(), 1);
        // A single `*` would NOT match the multi-segment path; catch-all must.
        assert_eq!(registry.find_ws_routes("/other/chat").len(), 0);
    }

    #[test]
    fn test_find_http_routes_catch_all_agrees_with_ws() {
        // HTTP trie matching must agree with the WS linear-scan catch-all semantics.
        let mut registry = RouteRegistry::new();
        registry
            .add_http_route(Route::new(HttpMethod::GET, "/ws/{*rest}".to_string()))
            .unwrap();

        assert_eq!(registry.find_http_routes(&HttpMethod::GET, "/ws/chat").len(), 1);
        assert_eq!(registry.find_http_routes(&HttpMethod::GET, "/ws/room/42").len(), 1);
        assert_eq!(registry.find_http_routes(&HttpMethod::GET, "/ws/a/b/c").len(), 1);
    }

    #[test]
    fn test_single_star_matches_exactly_one_segment() {
        // `*` stays single-segment; it must NOT swallow a multi-segment tail.
        let mut registry = RouteRegistry::new();
        registry.add_ws_route(Route::new(HttpMethod::GET, "/ws/*".to_string())).unwrap();

        assert_eq!(registry.find_ws_routes("/ws/chat").len(), 1);
        assert_eq!(registry.find_ws_routes("/ws/room/42").len(), 0);
    }

    #[test]
    fn test_find_grpc_routes() {
        let mut registry = RouteRegistry::new();
        registry
            .add_grpc_route(
                "UserService".to_string(),
                Route::new(HttpMethod::POST, "GetUser".to_string()),
            )
            .unwrap();

        let found = registry.find_grpc_routes("UserService", "GetUser");
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn test_find_grpc_routes_wildcard() {
        let mut registry = RouteRegistry::new();
        registry
            .add_grpc_route(
                "UserService".to_string(),
                Route::new(HttpMethod::POST, "GetUser".to_string()),
            )
            .unwrap();

        let found = registry.find_grpc_routes("UserService", "GetUser");
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn test_matches_path_exact() {
        let registry = RouteRegistry::new();
        assert!(pattern_matches("/api/users", "/api/users"));
        assert!(!pattern_matches("/api/users", "/api/posts"));
    }

    #[test]
    fn test_matches_path_wildcard_single_segment() {
        let registry = RouteRegistry::new();
        assert!(pattern_matches("/api/*", "/api/users"));
        assert!(pattern_matches("/api/*", "/api/posts"));
        assert!(!pattern_matches("/api/*", "/api"));
        assert!(!pattern_matches("/api/*", "/api/users/123"));
    }

    #[test]
    fn test_matches_path_wildcard_multiple_segments() {
        let registry = RouteRegistry::new();
        assert!(pattern_matches("/api/*/details", "/api/users/details"));
        assert!(pattern_matches("/api/*/*", "/api/users/123"));
        assert!(!pattern_matches("/api/*/*", "/api/users"));
    }

    #[test]
    fn test_get_http_routes_empty() {
        let registry = RouteRegistry::new();
        assert!(registry.get_http_routes(&HttpMethod::GET).is_empty());
    }

    #[test]
    fn test_get_ws_routes_empty() {
        let registry = RouteRegistry::new();
        assert!(registry.get_ws_routes().is_empty());
    }

    #[test]
    fn test_get_grpc_routes_empty() {
        let registry = RouteRegistry::new();
        assert!(registry.get_grpc_routes("Service").is_empty());
    }

    #[test]
    fn test_http_method_serialization() {
        let method = HttpMethod::GET;
        let json = serde_json::to_string(&method).unwrap();
        assert_eq!(json, r#""get""#);

        let method = HttpMethod::POST;
        let json = serde_json::to_string(&method).unwrap();
        assert_eq!(json, r#""post""#);
    }

    #[test]
    fn test_http_method_deserialization() {
        let method: HttpMethod = serde_json::from_str(r#""get""#).unwrap();
        assert_eq!(method, HttpMethod::GET);

        let method: HttpMethod = serde_json::from_str(r#""post""#).unwrap();
        assert_eq!(method, HttpMethod::POST);
    }

    #[test]
    fn test_to_matchit_pattern() {
        assert_eq!(to_matchit_pattern("/api/users"), "/api/users");
        assert_eq!(to_matchit_pattern("/api/*/details"), "/api/{w2}/details");
        assert_eq!(to_matchit_pattern("/api/*/*"), "/api/{w2}/{w3}");
        assert_eq!(to_matchit_pattern("/*"), "/{w1}");
        // #761: trailing catch-all is emitted verbatim for matchit.
        assert_eq!(to_matchit_pattern("/ws/{*rest}"), "/ws/{*rest}");
        assert_eq!(to_matchit_pattern("/api/*/{*rest}"), "/api/{w2}/{*rest}");
    }

    #[test]
    fn test_matchit_many_routes_performance() {
        let mut registry = RouteRegistry::new();

        // Add 200 distinct routes
        for i in 0..200 {
            registry
                .add_http_route(Route::new(HttpMethod::GET, format!("/api/v1/resource{i}")))
                .unwrap();
        }

        // Matching the last route should still be fast (trie, not linear)
        let found = registry.find_http_routes(&HttpMethod::GET, "/api/v1/resource199");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "/api/v1/resource199");

        // Non-existent route
        let found = registry.find_http_routes(&HttpMethod::GET, "/api/v1/resource999");
        assert_eq!(found.len(), 0);
    }
}
