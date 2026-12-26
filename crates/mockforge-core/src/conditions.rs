//! Condition evaluation system for override rules
//!
//! This module provides support for conditional application of overrides based on
//! JSONPath and XPath queries, as well as other conditional expressions.

use jsonpath_rust::JsonPath;
use roxmltree::{Document, Node};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use thiserror::Error;
use tracing::debug;

/// Errors that can occur during condition evaluation
#[derive(Debug, Error, PartialEq)]
pub enum ConditionError {
    /// JSONPath expression is invalid, cannot be parsed, or is one the evaluator cannot run
    #[error("Invalid JSONPath expression: {0}")]
    InvalidJsonPath(String),

    /// XPath expression is invalid or cannot be parsed
    #[error("Invalid XPath expression: {0}")]
    InvalidXPath(String),

    /// XML document is malformed or cannot be parsed
    #[error("Invalid XML: {0}")]
    InvalidXml(String),

    /// Condition type is not supported by the evaluator
    #[error("Unsupported condition type: {0}")]
    UnsupportedCondition(String),

    /// General condition evaluation failure with error message
    #[error("Condition evaluation failed: {0}")]
    EvaluationFailed(String),

    /// The condition nests more parentheses and brackets than the evaluator
    /// follows. Each of them is a frame of the stack it evaluates on
    #[error("Condition is nested too deeply")]
    NestedTooDeeply,

    /// The evaluation used up the budget it was given
    #[error("Condition evaluation ran out of its budget")]
    OutOfBudget,
}

/// What one evaluation of a rule set's conditions may use (#1972).
///
/// A process that serves many parties cannot give one party's rule set all
/// the time it likes to decide whether its rules apply to a response. One
/// JSONPath over a body costs by the size of the body, and a rule may hold
/// many of them. An evaluation is refused once it has evaluated
/// `evaluations` conditions or `time` has passed, whichever comes first.
#[derive(Debug, Clone, Copy)]
pub struct ConditionBudget {
    evaluations: u32,
    deadline: Instant,
}

impl ConditionBudget {
    /// A budget of `evaluations` conditions within `time`
    pub fn new(evaluations: u32, time: Duration) -> Self {
        Self {
            evaluations,
            deadline: Instant::now() + time,
        }
    }

    /// Take one evaluation, or say the budget is spent
    fn charge(&mut self) -> Result<(), ConditionError> {
        if self.evaluations == 0 || Instant::now() >= self.deadline {
            return Err(ConditionError::OutOfBudget);
        }
        self.evaluations -= 1;
        Ok(())
    }
}

/// The most parentheses and brackets a condition may nest.
///
/// The evaluator follows each one with a frame of the stack it runs on, and
/// so does the JSONPath parser. A condition of a hundred thousand nested
/// `NOT(` is half a megabyte, which fits anywhere, and overflowed the stack
/// of the shared registry that evaluated it (#1972).
const MAX_NESTING: usize = 64;

/// How deeply a condition's parentheses and brackets nest, outside its
/// quoted text
fn nesting(condition: &str) -> usize {
    let mut quote = None;
    let mut depth = 0_usize;
    let mut deepest = 0_usize;
    for character in condition.chars() {
        match (quote, character) {
            (None, '\'' | '"') => quote = Some(character),
            (Some(open), _) if open == character => quote = None,
            (Some(_), _) => {}
            (None, '(' | '[') => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            (None, ')' | ']') => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// Context for evaluating conditions
#[derive(Debug, Clone)]
pub struct ConditionContext {
    /// Request body (JSON)
    pub request_body: Option<Value>,
    /// Response body (JSON)
    pub response_body: Option<Value>,
    /// Request body as XML string
    pub request_xml: Option<String>,
    /// Response body as XML string
    pub response_xml: Option<String>,
    /// Request headers
    pub headers: HashMap<String, String>,
    /// Query parameters
    pub query_params: HashMap<String, String>,
    /// Request path
    pub path: String,
    /// HTTP method
    pub method: String,
    /// Operation ID
    pub operation_id: Option<String>,
    /// Tags
    pub tags: Vec<String>,
}

impl Default for ConditionContext {
    fn default() -> Self {
        Self::new()
    }
}

impl ConditionContext {
    /// Create a new empty condition context
    pub fn new() -> Self {
        Self {
            request_body: None,
            response_body: None,
            request_xml: None,
            response_xml: None,
            headers: HashMap::new(),
            query_params: HashMap::new(),
            path: String::new(),
            method: String::new(),
            operation_id: None,
            tags: Vec::new(),
        }
    }

    /// Set the request body as JSON
    pub fn with_request_body(mut self, body: Value) -> Self {
        self.request_body = Some(body);
        self
    }

    /// Set the response body as JSON
    pub fn with_response_body(mut self, body: Value) -> Self {
        self.response_body = Some(body);
        self
    }

    /// Set the request body as XML string
    pub fn with_request_xml(mut self, xml: String) -> Self {
        self.request_xml = Some(xml);
        self
    }

    /// Set the response body as XML string
    pub fn with_response_xml(mut self, xml: String) -> Self {
        self.response_xml = Some(xml);
        self
    }

    /// Set the request headers
    pub fn with_headers(mut self, headers: HashMap<String, String>) -> Self {
        self.headers = headers;
        self
    }

    /// Set the query parameters
    pub fn with_query_params(mut self, params: HashMap<String, String>) -> Self {
        self.query_params = params;
        self
    }

    /// Set the request path
    pub fn with_path(mut self, path: String) -> Self {
        self.path = path;
        self
    }

    /// Set the HTTP method
    pub fn with_method(mut self, method: String) -> Self {
        self.method = method;
        self
    }

    /// Set the OpenAPI operation ID
    pub fn with_operation_id(mut self, operation_id: String) -> Self {
        self.operation_id = Some(operation_id);
        self
    }

    /// Set the OpenAPI tags
    pub fn with_tags(mut self, tags: Vec<String>) -> Self {
        self.tags = tags;
        self
    }
}

/// Evaluate a condition expression
pub fn evaluate_condition(
    condition: &str,
    context: &ConditionContext,
) -> Result<bool, ConditionError> {
    evaluate_condition_within(condition, context, None)
}

/// [`evaluate_condition`] that gives up, with [`ConditionError::OutOfBudget`],
/// once `budget` is spent
pub fn evaluate_condition_within(
    condition: &str,
    context: &ConditionContext,
    mut budget: Option<&mut ConditionBudget>,
) -> Result<bool, ConditionError> {
    let condition = condition.trim();

    if condition.is_empty() {
        return Ok(true); // Empty condition always evaluates to true
    }

    if nesting(condition) > MAX_NESTING {
        return Err(ConditionError::NestedTooDeeply);
    }
    if let Some(budget) = budget.as_deref_mut() {
        budget.charge()?;
    }

    // Handle logical operators
    if let Some(and_conditions) = condition.strip_prefix("AND(") {
        if let Some(inner) = and_conditions.strip_suffix(")") {
            return evaluate_and_condition(inner, context, budget);
        }
    }

    if let Some(or_conditions) = condition.strip_prefix("OR(") {
        if let Some(inner) = or_conditions.strip_suffix(")") {
            return evaluate_or_condition(inner, context, budget);
        }
    }

    if let Some(not_condition) = condition.strip_prefix("NOT(") {
        if let Some(inner) = not_condition.strip_suffix(")") {
            return evaluate_not_condition(inner, context, budget);
        }
    }

    // Handle JSONPath queries
    if condition.starts_with("$.") || condition.starts_with("$[") {
        return evaluate_jsonpath(condition, context);
    }

    // Handle XPath queries
    if condition.starts_with("/") || condition.starts_with("//") {
        return evaluate_xpath(condition, context);
    }

    // Handle simple comparisons
    evaluate_simple_condition(condition, context)
}

/// Evaluate AND condition with multiple sub-conditions
fn evaluate_and_condition(
    conditions: &str,
    context: &ConditionContext,
    mut budget: Option<&mut ConditionBudget>,
) -> Result<bool, ConditionError> {
    for part in conditions.split(',').map(|s| s.trim()) {
        if !evaluate_condition_within(part, context, budget.as_deref_mut())? {
            return Ok(false);
        }
    }

    Ok(true)
}

/// Evaluate OR condition with multiple sub-conditions
fn evaluate_or_condition(
    conditions: &str,
    context: &ConditionContext,
    mut budget: Option<&mut ConditionBudget>,
) -> Result<bool, ConditionError> {
    for part in conditions.split(',').map(|s| s.trim()) {
        if evaluate_condition_within(part, context, budget.as_deref_mut())? {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Evaluate NOT condition
fn evaluate_not_condition(
    condition: &str,
    context: &ConditionContext,
    budget: Option<&mut ConditionBudget>,
) -> Result<bool, ConditionError> {
    Ok(!evaluate_condition_within(condition, context, budget)?)
}

/// Run a JSONPath query over a value and return everything it finds, or an
/// error when the query is not one `jsonpath-rust` can parse.
///
/// Every query the workspace runs goes through here: in conditions, in the
/// mutation rules of VBR and in the WebSocket handlers. The query is the
/// user's and the crate is not ours, so a panic in it is read as a query that
/// cannot be run, which leaves the thread that runs it alive (#1972). Nothing
/// is known to make this crate panic: the query that made the one before it
/// panic, a filter compared from the root, is answered now (#1833). The
/// fuzzers are not shielded from a panic, though: under them it is left to be
/// found (`fuzz_conditions`).
pub fn find_jsonpath<'a>(query: &str, value: &'a Value) -> Result<Vec<&'a Value>, ConditionError> {
    // The parser follows every bracket of a nested filter with a frame of the stack.
    if nesting(query) > MAX_NESTING {
        return Err(ConditionError::NestedTooDeeply);
    }
    let find = || {
        value
            .query(query)
            .map_err(|_| ConditionError::InvalidJsonPath(query.to_string()))
    };
    // Under the fuzzers a panic is left to be found.
    #[cfg(fuzzing)]
    {
        find()
    }
    // Anywhere else the thread survives it, and the panic is reported like any other.
    #[cfg(not(fuzzing))]
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(find))
            .unwrap_or_else(|_| Err(ConditionError::InvalidJsonPath(query.to_string())))
    }
}

/// Evaluate JSONPath query
fn evaluate_jsonpath(query: &str, context: &ConditionContext) -> Result<bool, ConditionError> {
    // Check if this is a comparison expression (e.g., $.user.role == 'admin')
    // Supported operators: ==, !=
    let (jsonpath_expr, comparison_op, expected_value) =
        if let Some((path, value)) = query.split_once("==") {
            let path = path.trim();
            let value = value.trim().trim_matches('\'').trim_matches('"');
            (path, Some("=="), Some(value))
        } else if let Some((path, value)) = query.split_once("!=") {
            let path = path.trim();
            let value = value.trim().trim_matches('\'').trim_matches('"');
            (path, Some("!="), Some(value))
        } else {
            (query, None, None)
        };

    // Determine if this is a request or response query
    let (_is_request, json_value) = if jsonpath_expr.starts_with("$.request.") {
        let _query = jsonpath_expr.replace("$.request.", "$.");
        (true, &context.request_body)
    } else if jsonpath_expr.starts_with("$.response.") {
        let _query = jsonpath_expr.replace("$.response.", "$.");
        (false, &context.response_body)
    } else {
        // Default to response body if available, otherwise request body
        if context.response_body.is_some() {
            (false, &context.response_body)
        } else {
            (true, &context.request_body)
        }
    };

    let Some(json_value) = json_value else {
        return Ok(false); // No body to query
    };

    match find_jsonpath(jsonpath_expr, json_value) {
        Ok(results) => {
            // If there's a comparison, check the value
            if let (Some(op), Some(expected)) = (comparison_op, expected_value) {
                if results.is_empty() {
                    return Ok(false);
                }

                // Compare the first result with the expected value
                let actual_value = match &results[0] {
                    Value::String(s) => s.as_str(),
                    Value::Number(n) => {
                        return Ok(match op {
                            "==" => n.to_string() == expected,
                            "!=" => n.to_string() != expected,
                            _ => false,
                        })
                    }
                    Value::Bool(b) => {
                        return Ok(match op {
                            "==" => b.to_string() == expected,
                            "!=" => b.to_string() != expected,
                            _ => false,
                        })
                    }
                    Value::Null => {
                        return Ok(match op {
                            "==" => expected == "null",
                            "!=" => expected != "null",
                            _ => false,
                        })
                    }
                    _ => return Ok(false),
                };

                return Ok(match op {
                    "==" => actual_value == expected,
                    "!=" => actual_value != expected,
                    _ => false,
                });
            }

            // No comparison, just check if results exist
            Ok(!results.is_empty())
        }
        Err(_) => Err(ConditionError::InvalidJsonPath(jsonpath_expr.to_string())),
    }
}

/// Evaluate XPath query
fn evaluate_xpath(query: &str, context: &ConditionContext) -> Result<bool, ConditionError> {
    // Determine if this is a request or response query
    let (_is_request, xml_content) = if query.starts_with("/request/") {
        let _query = query.replace("/request/", "/");
        (true, &context.request_xml)
    } else if query.starts_with("/response/") {
        let _query = query.replace("/response/", "/");
        (false, &context.response_xml)
    } else {
        // Default to response XML if not specified
        (false, &context.response_xml)
    };

    let Some(xml_content) = xml_content else {
        debug!("No XML content available for query: {}", query);
        return Ok(false); // No XML content to query
    };

    debug!("Evaluating XPath '{}' against XML content: {}", query, xml_content);

    match Document::parse(xml_content) {
        Ok(doc) => {
            // Simple XPath evaluation - check if any nodes match
            let root = doc.root_element();
            debug!("XML root element: {}", root.tag_name().name());
            let matches = evaluate_xpath_simple(&root, query);
            debug!("XPath result: {}", matches);
            Ok(matches)
        }
        Err(e) => {
            debug!("Failed to parse XML: {}", e);
            Err(ConditionError::InvalidXml(xml_content.clone()))
        }
    }
}

/// Simple XPath evaluator (basic implementation)
fn evaluate_xpath_simple(node: &Node, xpath: &str) -> bool {
    // This is a simplified XPath implementation
    // For production use, consider a more complete XPath library

    // Handle descendant-or-self axis: //element (check this FIRST before stripping //)
    if let Some(element_name) = xpath.strip_prefix("//") {
        debug!(
            "Checking descendant-or-self for element '{}' on node '{}'",
            element_name,
            node.tag_name().name()
        );
        if node.tag_name().name() == element_name {
            debug!("Found match: {} == {}", node.tag_name().name(), element_name);
            return true;
        }
        // Check descendants
        for child in node.children() {
            if child.is_element() {
                debug!("Checking child element: {}", child.tag_name().name());
                if evaluate_xpath_simple(&child, &format!("//{}", element_name)) {
                    return true;
                }
            }
        }
        return false; // If no descendant found, return false
    }

    let xpath = xpath.trim_start_matches('/');

    if xpath.is_empty() {
        return true;
    }

    // Handle attribute queries: element[@attribute='value']
    if let Some((element_part, attr_part)) = xpath.split_once('[') {
        if let Some(attr_query) = attr_part.strip_suffix(']') {
            if let Some((attr_name, attr_value)) = attr_query.split_once("='") {
                if let Some(expected_value) = attr_value.strip_suffix('\'') {
                    if let Some(attr_val) = attr_name.strip_prefix('@') {
                        if node.tag_name().name() == element_part {
                            if let Some(attr) = node.attribute(attr_val) {
                                return attr == expected_value;
                            }
                        }
                    }
                }
            }
        }
        return false;
    }

    // Handle element name matching with optional predicates
    if let Some((element_name, rest)) = xpath.split_once('/') {
        if node.tag_name().name() == element_name {
            if rest.is_empty() {
                return true;
            }
            // Check child elements recursively
            for child in node.children() {
                if child.is_element() && evaluate_xpath_simple(&child, rest) {
                    return true;
                }
            }
        }
    } else if node.tag_name().name() == xpath {
        return true;
    }

    // Handle text content queries: element/text()
    if let Some(text_query) = xpath.strip_suffix("/text()") {
        if node.tag_name().name() == text_query {
            return node.text().is_some_and(|t| !t.trim().is_empty());
        }
    }

    false
}

/// Evaluate simple conditions like header checks, query param checks, etc.
fn evaluate_simple_condition(
    condition: &str,
    context: &ConditionContext,
) -> Result<bool, ConditionError> {
    // Handle header conditions: header[name]=value or header[name]!=value
    if let Some(header_condition) = condition.strip_prefix("header[") {
        if let Some((header_name, rest)) = header_condition.split_once("]") {
            // Headers are stored in lowercase in the context
            let header_name_lower = header_name.to_lowercase();
            let rest_trimmed = rest.trim();
            // Check for != operator (with optional whitespace)
            if let Some(expected_value) = rest_trimmed.strip_prefix("!=") {
                let expected_value = expected_value.trim().trim_matches('\'').trim_matches('"');
                if let Some(actual_value) = context.headers.get(&header_name_lower) {
                    // Header exists: return true if actual value != expected value
                    return Ok(actual_value != expected_value);
                }
                // Header doesn't exist: treat as empty string for comparison
                // For != '' check, return false because missing header is treated as empty
                return Ok(!expected_value.is_empty());
            }
            // Check for = operator (with optional whitespace)
            if let Some(expected_value) = rest_trimmed.strip_prefix("=") {
                let expected_value = expected_value.trim().trim_matches('\'').trim_matches('"');
                if let Some(actual_value) = context.headers.get(&header_name_lower) {
                    return Ok(actual_value == expected_value);
                }
                return Ok(false);
            }
        }
    }

    // Handle query parameter conditions: query[name]=value or query[name]==value
    if let Some(query_condition) = condition.strip_prefix("query[") {
        if let Some((param_name, rest)) = query_condition.split_once("]") {
            let rest_trimmed = rest.trim();
            // Check for == operator (with optional whitespace and quotes)
            if let Some(expected_value) = rest_trimmed.strip_prefix("==") {
                let expected_value = expected_value.trim().trim_matches('\'').trim_matches('"');
                if let Some(actual_value) = context.query_params.get(param_name) {
                    return Ok(actual_value == expected_value);
                }
                return Ok(false);
            }
            // Check for = operator (with optional whitespace)
            if let Some(expected_value) = rest_trimmed.strip_prefix("=") {
                let expected_value = expected_value.trim();
                if let Some(actual_value) = context.query_params.get(param_name) {
                    return Ok(actual_value == expected_value);
                }
                return Ok(false);
            }
        }
    }

    // Handle method conditions: method=POST
    if let Some(method_condition) = condition.strip_prefix("method=") {
        return Ok(context.method == method_condition);
    }

    // Handle path conditions: path=/api/users
    if let Some(path_condition) = condition.strip_prefix("path=") {
        return Ok(context.path == path_condition);
    }

    // Handle tag conditions: has_tag[admin]
    if let Some(tag_condition) = condition.strip_prefix("has_tag[") {
        if let Some(tag) = tag_condition.strip_suffix("]") {
            return Ok(context.tags.contains(&tag.to_string()));
        }
    }

    // Handle operation conditions: operation=getUser
    if let Some(op_condition) = condition.strip_prefix("operation=") {
        if let Some(operation_id) = &context.operation_id {
            return Ok(operation_id == op_condition);
        }
        return Ok(false);
    }

    Err(ConditionError::UnsupportedCondition(condition.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_jsonpath_condition() {
        let context = ConditionContext::new().with_response_body(json!({
            "user": {
                "name": "John",
                "role": "admin"
            },
            "items": [1, 2, 3]
        }));

        // Test simple path existence
        assert!(evaluate_condition("$.user", &context).unwrap());

        // Test specific value matching
        assert!(evaluate_condition("$.user.role", &context).unwrap());

        // Test array access
        assert!(evaluate_condition("$.items[0]", &context).unwrap());

        // Test non-existent path
        assert!(!evaluate_condition("$.nonexistent", &context).unwrap());
    }

    #[test]
    fn a_filter_compared_from_the_root_is_answered() {
        // Found by fuzz_conditions on 2026-12-11 (#1833): the crate in use then
        // parsed the query and gave up on the comparison by panicking. The one
        // in use now compares the root with the number and finds nothing.
        let context = ConditionContext::new().with_request_body(json!({
            "items": [{"price": 5}, {"price": 15}]
        }));
        let body = context.request_body.as_ref().unwrap();

        assert!(!evaluate_condition("$[?($ > 116)]", &context).unwrap());
        for query in ["$[?($ > 116)]", "$[?($>116)]", "$.items[?($.price < 10)]"] {
            assert!(
                matches!(find_jsonpath(query, body), Ok(ref found) if found.is_empty()),
                "{query}"
            );
        }

        // A filter that compares each element runs.
        assert!(evaluate_condition("$.items[?(@.price < 10)]", &context).unwrap());
        assert_eq!(find_jsonpath("$.items.*.price", body).unwrap().len(), 2);
    }

    #[test]
    fn a_query_that_is_not_jsonpath_is_refused() {
        let body = json!({"items": [{"price": 5}]});
        for query in ["$.items[?(@.price >)]", "$[", "$.items[*] ", "items", ""] {
            assert!(
                matches!(
                    find_jsonpath(query, &body),
                    Err(ConditionError::InvalidJsonPath(ref refused)) if refused == query
                ),
                "{query}"
            );
        }
    }

    #[test]
    fn wildcards_descent_and_filters_find_what_they_should() {
        // The crate that ran these before, jsonpath 0.1.1, refused most of them
        // as invalid and found nothing for the rest.
        let body = json!({
            "items": [
                {"name": "a", "price": 5, "stock": 0},
                {"name": "b", "price": 25, "stock": 4}
            ]
        });
        let names = |query: &str| {
            find_jsonpath(query, &body)
                .unwrap()
                .iter()
                .map(|found| found.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        let numbers = |query: &str| {
            find_jsonpath(query, &body)
                .unwrap()
                .iter()
                .map(|found| found.as_u64().unwrap())
                .collect::<Vec<_>>()
        };

        assert_eq!(numbers("$.items[*].price"), [5, 25]);
        assert_eq!(numbers("$..price"), [5, 25]);
        assert_eq!(numbers("$['items'][*]['price']"), [5, 25]);
        assert_eq!(names("$.items[-1].name"), ["b"]);
        // One element, where the crate before gave two.
        assert_eq!(names("$.items[0:1].name"), ["a"]);
        assert_eq!(names("$.items[?(@.price == 5)].name"), ["a"]);
        assert_eq!(names("$.items[?(@.price > 20 && @.stock > 0)].name"), ["b"]);
        assert_eq!(names("$.items[?(@.price)].name"), ["a", "b"]);

        let array = json!([1, 5, 10, 20]);
        let found = find_jsonpath("$[?(@ > 10)]", &array).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0], &json!(20));
        assert_eq!(find_jsonpath("$[0:2]", &array).unwrap(), [&json!(1), &json!(5)]);
    }

    #[test]
    fn test_simple_conditions() {
        let mut headers = HashMap::new();
        headers.insert("authorization".to_string(), "Bearer token123".to_string());

        let mut query_params = HashMap::new();
        query_params.insert("limit".to_string(), "10".to_string());

        let context = ConditionContext::new()
            .with_headers(headers)
            .with_query_params(query_params)
            .with_method("POST".to_string())
            .with_path("/api/users".to_string());

        // Test header condition
        assert!(evaluate_condition("header[authorization]=Bearer token123", &context).unwrap());
        assert!(!evaluate_condition("header[authorization]=Bearer wrong", &context).unwrap());

        // Test query parameter condition
        assert!(evaluate_condition("query[limit]=10", &context).unwrap());
        assert!(!evaluate_condition("query[limit]=20", &context).unwrap());

        // Test method condition
        assert!(evaluate_condition("method=POST", &context).unwrap());
        assert!(!evaluate_condition("method=GET", &context).unwrap());

        // Test path condition
        assert!(evaluate_condition("path=/api/users", &context).unwrap());
        assert!(!evaluate_condition("path=/api/posts", &context).unwrap());
    }

    #[test]
    fn test_logical_conditions() {
        let context = ConditionContext::new()
            .with_method("POST".to_string())
            .with_path("/api/users".to_string());

        // Test AND condition
        assert!(evaluate_condition("AND(method=POST,path=/api/users)", &context).unwrap());
        assert!(!evaluate_condition("AND(method=GET,path=/api/users)", &context).unwrap());

        // Test OR condition
        assert!(evaluate_condition("OR(method=POST,path=/api/posts)", &context).unwrap());
        assert!(!evaluate_condition("OR(method=GET,path=/api/posts)", &context).unwrap());

        // Test NOT condition
        assert!(!evaluate_condition("NOT(method=POST)", &context).unwrap());
        assert!(evaluate_condition("NOT(method=GET)", &context).unwrap());
    }

    #[test]
    fn test_xpath_condition() {
        let xml_content = r#"
            <user id="123">
                <name>John Doe</name>
                <role>admin</role>
                <preferences>
                    <theme>dark</theme>
                    <notifications>true</notifications>
                </preferences>
            </user>
        "#;

        let context = ConditionContext::new().with_response_xml(xml_content.to_string());

        // Test basic element existence
        assert!(evaluate_condition("/user", &context).unwrap());

        // Test nested element
        assert!(evaluate_condition("/user/name", &context).unwrap());

        // Test attribute query
        assert!(evaluate_condition("/user[@id='123']", &context).unwrap());
        assert!(!evaluate_condition("/user[@id='456']", &context).unwrap());

        // Test text content
        assert!(evaluate_condition("/user/name/text()", &context).unwrap());

        // Test descendant axis
        assert!(evaluate_condition("//theme", &context).unwrap());

        // Test non-existent element
        assert!(!evaluate_condition("/nonexistent", &context).unwrap());
    }

    /// A condition nested past the limit is refused before anything follows
    /// it down the stack (#1972): the evaluator with each parenthesis, the
    /// JSONPath parser with each bracket.
    #[test]
    fn a_condition_nested_past_the_limit_is_refused_without_being_evaluated() {
        let context = ConditionContext::new();
        let nested = |depth: usize| format!("{}true{}", "NOT(".repeat(depth), ")".repeat(depth));
        assert!(!matches!(
            evaluate_condition(&nested(MAX_NESTING), &context),
            Err(ConditionError::NestedTooDeeply)
        ));
        assert_eq!(
            evaluate_condition(&nested(MAX_NESTING + 1), &context),
            Err(ConditionError::NestedTooDeeply)
        );

        let filters = |depth: usize| format!("$.a{}", "[?(@.a".repeat(depth));
        assert_eq!(
            find_jsonpath(&filters(MAX_NESTING + 1), &json!({})),
            Err(ConditionError::NestedTooDeeply)
        );

        // Quoted text is not nesting, and a closed bracket is not open.
        assert_eq!(nesting(&format!("header[note]=\"{}\"", "(".repeat(100))), 1);
        assert_eq!(nesting("AND(a, OR(b, [c]))"), 3);
        assert_eq!(nesting("']'"), 0);
    }

    /// An evaluation is refused once its budget is spent, by count or by
    /// time, and not before (#1972).
    #[test]
    fn an_evaluation_is_refused_once_its_budget_is_spent() {
        let context = ConditionContext::new().with_operation_id("op".to_string());
        let mut budget = ConditionBudget::new(2, Duration::from_secs(60));
        assert_eq!(
            evaluate_condition_within("operation=op", &context, Some(&mut budget)),
            Ok(true)
        );
        // The combination takes one, and its first part the next.
        assert_eq!(
            evaluate_condition_within(
                "AND(operation=other, operation=op)",
                &context,
                Some(&mut budget)
            ),
            Err(ConditionError::OutOfBudget)
        );

        let mut none = ConditionBudget::new(0, Duration::from_secs(60));
        assert_eq!(
            evaluate_condition_within("operation=op", &context, Some(&mut none)),
            Err(ConditionError::OutOfBudget)
        );
        let mut spent = ConditionBudget::new(64, Duration::ZERO);
        assert_eq!(
            evaluate_condition_within("operation=op", &context, Some(&mut spent)),
            Err(ConditionError::OutOfBudget)
        );

        // Without a budget nothing is limited, and an empty condition costs
        // nothing.
        assert_eq!(evaluate_condition_within("operation=op", &context, None), Ok(true));
        let mut empty = ConditionBudget::new(0, Duration::ZERO);
        assert_eq!(evaluate_condition_within("  ", &context, Some(&mut empty)), Ok(true));
    }

    /// The query that made the crate before `jsonpath-rust` panic runs on many
    /// threads at once, as tenants' rules are evaluated for concurrent
    /// responses. It is answered, and the process's panic hook is left as it
    /// was: a panic anywhere else still reaches it, and is not swallowed (#1972).
    #[test]
    fn concurrent_evaluations_leave_the_panic_hook_installed() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        const PROBE: &str = "conditions panic-hook probe";
        static PROBED: AtomicBool = AtomicBool::new(false);

        let previous: Arc<dyn Fn(&std::panic::PanicHookInfo<'_>) + Send + Sync> =
            Arc::from(std::panic::take_hook());
        let forward = Arc::clone(&previous);
        std::panic::set_hook(Box::new(move |info| {
            if info.payload().downcast_ref::<&str>() == Some(&PROBE) {
                PROBED.store(true, Ordering::SeqCst);
            } else {
                forward(info);
            }
        }));

        let body = json!({"items": [{"price": 5}, {"price": 15}]});
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    for _ in 0..200 {
                        // A filter compared from the root finds nothing here:
                        // the root is the body, not one of its items.
                        assert!(find_jsonpath("$.items[?($.price < 10)]", &body)
                            .unwrap()
                            .is_empty());
                        assert_eq!(
                            find_jsonpath("$.items[?(@.price < 10)].price", &body).unwrap().len(),
                            1
                        );
                    }
                });
            }
        });

        PROBED.store(false, Ordering::SeqCst);
        let probed = std::panic::catch_unwind(|| std::panic::panic_any(PROBE));
        assert!(probed.is_err());
        let reached = PROBED.load(Ordering::SeqCst);
        std::panic::set_hook(Box::new(move |info| previous(info)));
        assert!(reached, "a panic after the evaluations did not reach the installed hook");
    }
}
