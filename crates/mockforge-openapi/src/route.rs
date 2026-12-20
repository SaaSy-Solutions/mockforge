//! OpenAPI route generation from specifications
//!
//! This module provides functionality for generating Axum routes
//! from OpenAPI path definitions.

use crate::answers::{Answer, RequestOwned};
use crate::response_selection::{ResponseSelectionMode, ResponseSelector};
use crate::spec::OpenApiSpec;
use crate::state::State;
use mockforge_foundation::ai_response::AiResponseConfig;
use mockforge_foundation::error::Result;
use mockforge_foundation::intelligent_behavior::Persona;
use openapiv3::{Operation, PathItem, ReferenceOr};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Extract path parameters from an OpenAPI path template
fn extract_path_parameters(path_template: &str) -> Vec<String> {
    let mut params = Vec::new();
    let mut in_param = false;
    let mut current_param = String::new();

    for ch in path_template.chars() {
        match ch {
            '{' => {
                in_param = true;
                current_param.clear();
            }
            '}' => {
                if in_param {
                    params.push(current_param.clone());
                    in_param = false;
                }
            }
            ch if in_param => {
                current_param.push(ch);
            }
            _ => {}
        }
    }

    params
}

/// OpenAPI route wrapper with additional metadata
#[derive(Debug, Clone)]
pub struct OpenApiRoute {
    /// The HTTP method
    pub method: String,
    /// The path pattern
    pub path: String,
    /// The OpenAPI operation
    pub operation: Operation,
    /// Route-specific metadata
    pub metadata: BTreeMap<String, String>,
    /// Path parameters extracted from the path
    pub parameters: Vec<String>,
    /// Reference to the OpenAPI spec for response generation
    pub spec: Arc<OpenApiSpec>,
    /// AI response configuration (parsed from x-mockforge-ai extension)
    pub ai_config: Option<AiResponseConfig>,
    /// Response selection mode (parsed from x-mockforge-response-selection extension)
    pub response_selection_mode: ResponseSelectionMode,
    /// Response selector for sequential/random modes (shared across requests)
    pub response_selector: Arc<ResponseSelector>,
    /// Active persona for consistent data generation (optional)
    pub persona: Option<Arc<Persona>>,
    /// Whether the configuration turns the random and time tokens of an
    /// example on (`{{uuid}}`, `{{now}}`). The environment variable
    /// `MOCKFORGE_RESPONSE_TEMPLATE_EXPAND` decides when it is set.
    pub response_template_expand: bool,
    /// The answers the operation gives to requests it names, from its
    /// `x-mockforge-answers` extension ([`crate::answers`]). None for most.
    pub answers: Vec<Answer>,
    /// The state this route shares with every route of its spec, where the
    /// spec declares one ([`crate::state`]).
    remembered: Option<Arc<Mutex<State>>>,
}

/// A state that holds nothing, for a route whose spec declares none.
const NO_STATE: State = BTreeMap::new();

/// Whether the tokens of an example are expanded: the variable's value when
/// it is set, for (`1`, `true`) or against (anything else); else what the
/// configuration says.
fn tokens_on(variable: Option<&str>, configured: bool) -> bool {
    variable
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(configured)
}

impl OpenApiRoute {
    /// Create a new OpenApiRoute
    pub fn new(method: String, path: String, operation: Operation, spec: Arc<OpenApiSpec>) -> Self {
        Self::new_with_persona(method, path, operation, spec, None)
    }

    /// Create a new OpenApiRoute with persona
    pub fn new_with_persona(
        method: String,
        path: String,
        operation: Operation,
        spec: Arc<OpenApiSpec>,
        persona: Option<Arc<Persona>>,
    ) -> Self {
        let parameters = extract_path_parameters(&path);

        // Parse AI configuration from x-mockforge-ai vendor extension
        let ai_config = Self::parse_ai_config(&operation);

        // Parse response selection mode from x-mockforge-response-selection extension
        let response_selection_mode = Self::parse_response_selection_mode(&operation);
        let response_selector = Arc::new(ResponseSelector::new(response_selection_mode));
        // The answers by request of the x-mockforge-answers extension. One
        // that HTTP cannot give, or whose `when` names nothing, is left out.
        let who = operation.operation_id.as_deref().unwrap_or("unknown");
        let mut answers = Answer::of(&operation).unwrap_or_else(|reason| {
            tracing::warn!(
                "Failed to parse x-mockforge-answers extension for operation {who}: {reason}"
            );
            Vec::new()
        });
        answers.retain(|answer| match answer.problem() {
            None => true,
            Some(reason) => {
                tracing::warn!("An answer by request of operation {who} is left out: it {reason}");
                false
            }
        });

        let remembered = crate::state::store_of(&spec);
        Self {
            method,
            path,
            operation,
            metadata: BTreeMap::new(),
            parameters,
            spec,
            ai_config,
            response_selection_mode,
            response_selector,
            persona,
            response_template_expand: false,
            answers,
            remembered,
        }
    }

    /// Whether the random and time tokens of an example are expanded in what
    /// this route answers: the variable decides when it is set, else the
    /// configuration the route was built with.
    fn expands_tokens(&self) -> bool {
        tokens_on(
            std::env::var("MOCKFORGE_RESPONSE_TEMPLATE_EXPAND").ok().as_deref(),
            self.response_template_expand,
        )
    }

    /// The answer the spec gives a request by `x-mockforge-answers`: the
    /// first of the operation's answers whose `when` the request meets and
    /// the state holds ([`crate::state`]). `None` when the operation has
    /// none, or no answer is met.
    ///
    /// What the answer makes the state remember is remembered before this
    /// returns, so that the answer's own body, said after, sees it.
    pub fn answer_for<'a>(
        &'a self,
        request: &RequestOwned<'a>,
        path_params: &std::collections::HashMap<String, String>,
    ) -> Option<&'a Answer> {
        let met = |held: &State| Answer::first_in(&self.answers, &request.asked(), held);
        let Some(store) = &self.remembered else {
            return met(&NO_STATE);
        };
        // The answer is found and what it remembers written in one hold of
        // the state, so that what it was asked of the state is what it changed.
        let mut held = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let answer = met(&held)?;
        if answer.then.remember.is_empty() {
            return Some(answer);
        }
        let asked = crate::request_template::Asked::in_route(
            &self.method,
            &self.path,
            path_params,
            &request.query,
            &request.headers,
            request.body,
        );
        let remembered = crate::request_template::remembered(&answer.then.remember, &asked, &held);
        held.extend(remembered);
        Some(answer)
    }

    /// The state as it is now, or `None` when the spec declares none.
    fn state(&self) -> Option<State> {
        self.remembered
            .as_ref()
            .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone())
    }

    /// The body of an answer with the tokens that name the request and the
    /// state expanded: `{{request.body.role}}` is what the request sent, and
    /// `{{state.role}}` what the mock remembers.
    pub fn answer_body(
        &self,
        answer: &Answer,
        path_params: &std::collections::HashMap<String, String>,
        query: crate::request_template::Query<'_>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> serde_json::Value {
        let asked = crate::request_template::Asked::of(
            &self.method,
            &self.path,
            path_params,
            query,
            headers,
            body,
        );
        let held = self.state();
        crate::request_template::expand_with(
            answer.then.body(),
            &asked,
            held.as_ref().unwrap_or(&NO_STATE),
        )
    }

    /// The headers an answer sets, with the tokens that name the request
    /// expanded in their values, as the body's are: a redirect says back the
    /// address it was asked for.
    pub fn answer_headers(
        &self,
        answer: &Answer,
        path_params: &std::collections::HashMap<String, String>,
        query: crate::request_template::Query<'_>,
        headers: &axum::http::HeaderMap,
        body: &[u8],
    ) -> Vec<(String, String)> {
        let asked = crate::request_template::Asked::of(
            &self.method,
            &self.path,
            path_params,
            query,
            headers,
            body,
        );
        let held = self.state();
        answer
            .then
            .headers
            .iter()
            .map(|(name, value)| {
                let expanded = crate::request_template::expand_with(
                    serde_json::Value::String(value.clone()),
                    &asked,
                    held.as_ref().unwrap_or(&NO_STATE),
                );
                (name.clone(), expanded.as_str().unwrap_or(value).to_string())
            })
            .collect()
    }

    /// An answer as a response: its status and the body it is given with,
    /// the headers the spec declares for its status, and its own headers,
    /// expanded, over them.
    pub fn answer_response(
        &self,
        answer: &Answer,
        body: serde_json::Value,
        headers: Vec<(String, String)>,
    ) -> axum::http::Response<axum::body::Body> {
        answer.with_headers(
            self.mock_response_headers_for_status(answer.then.status),
            body,
            headers,
        )
    }

    /// Parse AI configuration from OpenAPI operation's vendor extensions
    fn parse_ai_config(operation: &Operation) -> Option<AiResponseConfig> {
        // Check for x-mockforge-ai extension
        if let Some(ai_config_value) = operation.extensions.get("x-mockforge-ai") {
            // Try to deserialize the AI config from the extension value
            match serde_json::from_value::<AiResponseConfig>(ai_config_value.clone()) {
                Ok(config) => {
                    if config.is_active() {
                        tracing::debug!(
                            "Parsed AI config for operation {}: mode={:?}, prompt={:?}",
                            operation.operation_id.as_deref().unwrap_or("unknown"),
                            config.mode,
                            config.prompt
                        );
                        return Some(config);
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to parse x-mockforge-ai extension for operation {}: {}",
                        operation.operation_id.as_deref().unwrap_or("unknown"),
                        e
                    );
                }
            }
        }
        None
    }

    /// Parse response selection mode from OpenAPI operation's vendor extensions
    fn parse_response_selection_mode(operation: &Operation) -> ResponseSelectionMode {
        // Check for environment variable override (per-operation or global)
        let op_id = operation.operation_id.as_deref().unwrap_or("unknown");

        // Try operation-specific env var first: MOCKFORGE_RESPONSE_SELECTION_<OPERATION_ID>
        if let Ok(op_env_var) = std::env::var(format!(
            "MOCKFORGE_RESPONSE_SELECTION_{}",
            op_id.to_uppercase().replace('-', "_")
        )) {
            if let Some(mode) = ResponseSelectionMode::from_str(&op_env_var) {
                tracing::debug!(
                    "Using response selection mode from env var for operation {}: {:?}",
                    op_id,
                    mode
                );
                return mode;
            }
        }

        // Check global env var: MOCKFORGE_RESPONSE_SELECTION_MODE
        if let Ok(global_mode_str) = std::env::var("MOCKFORGE_RESPONSE_SELECTION_MODE") {
            if let Some(mode) = ResponseSelectionMode::from_str(&global_mode_str) {
                tracing::debug!("Using global response selection mode from env var: {:?}", mode);
                return mode;
            }
        }

        Self::parse_spec_response_selection_mode(operation)
    }

    fn parse_spec_response_selection_mode(operation: &Operation) -> ResponseSelectionMode {
        let op_id = operation.operation_id.as_deref().unwrap_or("unknown");
        // Check for x-mockforge-response-selection extension
        if let Some(selection_value) = operation.extensions.get("x-mockforge-response-selection") {
            // Try to parse as string first
            if let Some(mode_str) = selection_value.as_str() {
                if let Some(mode) = ResponseSelectionMode::from_str(mode_str) {
                    tracing::debug!(
                        "Parsed response selection mode for operation {}: {:?}",
                        op_id,
                        mode
                    );
                    return mode;
                }
            }
            // Try to parse as object with mode field
            if let Some(obj) = selection_value.as_object() {
                if let Some(mode_str) = obj.get("mode").and_then(|v| v.as_str()) {
                    if let Some(mode) = ResponseSelectionMode::from_str(mode_str) {
                        tracing::debug!(
                            "Parsed response selection mode for operation {}: {:?}",
                            op_id,
                            mode
                        );
                        return mode;
                    }
                }
            }
            tracing::warn!(
                "Failed to parse x-mockforge-response-selection extension for operation {}",
                op_id
            );
        }
        // Default to First mode
        ResponseSelectionMode::First
    }

    /// Create an OpenApiRoute from an operation
    pub fn from_operation(
        method: &str,
        path: String,
        operation: &Operation,
        spec: Arc<OpenApiSpec>,
    ) -> Self {
        Self::from_operation_with_persona(method, path, operation, spec, None)
    }

    /// Create a new OpenApiRoute from an operation with optional persona
    pub fn from_operation_with_persona(
        method: &str,
        path: String,
        operation: &Operation,
        spec: Arc<OpenApiSpec>,
        persona: Option<Arc<Persona>>,
    ) -> Self {
        Self::new_with_persona(method.to_string(), path, operation.clone(), spec, persona)
    }

    /// Convert OpenAPI path to Axum-compatible path format
    pub fn axum_path(&self) -> String {
        // Strip query string if present (some non-standard OpenAPI specs embed query params in path)
        // Axum v0.7+ uses {param} format, same as OpenAPI
        let path = self.path.split('?').next().unwrap_or(&self.path);

        // Handle empty function call parens: functionName() → functionName
        if path.contains("()") {
            let path = path.replace("()", "");
            return path;
        }

        // Handle OData function call syntax: functionName(key='{param}',key2={param2})
        // Also handles Microsoft Graph style: functionName(key='{param}') where quotes wrap braces
        // Convert to: functionName/{param}/{param2}
        // This prevents Axum from panicking on multiple params per segment or invalid chars
        if path.contains('(') && path.contains('=') {
            let mut result = String::with_capacity(path.len());
            let mut chars = path.chars().peekable();

            while let Some(ch) = chars.next() {
                if ch == '(' {
                    // Extract params from inside parentheses
                    let mut paren_content = String::new();
                    for c in chars.by_ref() {
                        if c == ')' {
                            break;
                        }
                        paren_content.push(c);
                    }
                    // Parse key='{value}' or key={value} pairs
                    for part in paren_content.split(',') {
                        if let Some((_key, value)) = part.split_once('=') {
                            let param = value.trim_matches(|c| c == '\'' || c == '"');
                            result.push('/');
                            result.push_str(param);
                        }
                    }
                } else {
                    result.push(ch);
                }
            }
            return result;
        }

        path.to_string()
    }

    /// Returns true if this route's path can be registered with Axum's router.
    ///
    /// Paths that contain characters Axum can't handle (e.g., unmatched braces,
    /// multiple params per segment after conversion) are considered invalid.
    pub fn is_valid_axum_path(&self) -> bool {
        let path = self.axum_path();
        // If parentheses survived conversion, the path is invalid for Axum
        if path.contains('(') || path.contains(')') {
            return false;
        }
        // Each segment may contain at most one `{param}` capture
        for segment in path.split('/') {
            let brace_count = segment.matches('{').count();
            if brace_count > 1 {
                return false;
            }
            // A segment with a param must be ONLY the param (e.g. `{id}` not `prefix{id}suffix`)
            // unless it's a wildcard. Axum allows `{*rest}` as a catch-all.
            if brace_count == 1
                && segment
                    != format!(
                        "{{{}}}",
                        segment
                            .trim_matches(|c: char| c != '{' && c != '}')
                            .trim_matches(|c| c == '{' || c == '}')
                    )
            {
                // Segment has a param mixed with literal text — check if it's truly invalid
                // Axum 0.8 allows `{param}` as full segment only
                if !segment.starts_with('{') || !segment.ends_with('}') {
                    return false;
                }
            }
        }
        true
    }

    /// Add metadata to the route
    pub fn with_metadata(mut self, key: String, value: String) -> Self {
        self.metadata.insert(key, value);
        self
    }

    /// Generate a mock response with status code for this route (async version with AI support)
    ///
    /// This method checks if AI response generation is configured and uses it if available,
    /// otherwise falls back to standard OpenAPI response generation.
    ///
    /// # Arguments
    /// * `context` - The request context for AI prompt expansion
    /// * `ai_generator` - Optional AI generator implementation for actual LLM calls
    pub async fn mock_response_with_status_async(
        &self,
        context: &mockforge_foundation::ai_response::RequestContext,
        ai_generator: Option<&dyn crate::response::AiGenerator>,
    ) -> (u16, serde_json::Value) {
        use crate::response::ResponseGenerator;

        // Find the first available status code from the OpenAPI spec
        let status_code = self.find_first_available_status_code();

        // Check if AI response generation is configured
        if let Some(ai_config) = &self.ai_config {
            if ai_config.is_active() {
                tracing::info!(
                    "Using AI-assisted response generation for {} {}",
                    self.method,
                    self.path
                );

                match ResponseGenerator::generate_ai_response(ai_config, context, ai_generator)
                    .await
                {
                    Ok(response_body) => {
                        tracing::debug!(
                            "AI response generated successfully for {} {}: {:?}",
                            self.method,
                            self.path,
                            response_body
                        );
                        return (status_code, response_body);
                    }
                    Err(e) => {
                        tracing::warn!(
                            "AI response generation failed for {} {}: {}, falling back to standard generation",
                            self.method,
                            self.path,
                            e
                        );
                        // Continue to standard generation on error
                    }
                }
            }
        }

        // Standard OpenAPI-based response generation
        let expand_tokens = self.expands_tokens();

        // Use response selection mode for multiple examples
        let mode = Some(self.response_selection_mode);
        let selector = Some(self.response_selector.as_ref());

        // Get persona reference for response generation
        let persona_ref = self.persona.as_deref();

        match ResponseGenerator::generate_response_with_expansion_and_mode_and_persona(
            &self.spec,
            &self.operation,
            status_code,
            Some("application/json"),
            expand_tokens,
            mode,
            selector,
            persona_ref,
        ) {
            Ok(response_body) => {
                tracing::debug!(
                    "ResponseGenerator succeeded for {} {} with status {}: {:?}",
                    self.method,
                    self.path,
                    status_code,
                    response_body
                );
                (status_code, response_body)
            }
            Err(e) => {
                tracing::debug!(
                    "ResponseGenerator failed for {} {}: {}, using fallback",
                    self.method,
                    self.path,
                    e
                );
                // Fallback to simple mock response if schema-based generation fails
                let response_body = serde_json::json!({
                    "message": format!("Mock response for {} {}", self.method, self.path),
                    "operation_id": self.operation.operation_id,
                    "status": status_code
                });
                (status_code, response_body)
            }
        }
    }

    /// Generate a mock response with status code for this route (synchronous version)
    ///
    /// Note: This method does not support AI-assisted response generation.
    /// Use `mock_response_with_status_async` for AI features.
    pub fn mock_response_with_status(&self) -> (u16, serde_json::Value) {
        self.mock_response_with_status_and_scenario(None)
    }

    /// Generate a mock response with status code and scenario selection
    ///
    /// # Arguments
    /// * `scenario` - Optional scenario name to select from the OpenAPI examples
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// // Select the "error" scenario from examples
    /// let (status, body) = route.mock_response_with_status_and_scenario(Some("error"));
    /// ```
    pub fn mock_response_with_status_and_scenario(
        &self,
        scenario: Option<&str>,
    ) -> (u16, serde_json::Value) {
        self.mock_response_with_status_and_scenario_and_override(scenario, None)
    }

    /// Generate tenant responses without process environment or global recording.
    pub(crate) fn hosted_response(
        &self,
        scenario: Option<&str>,
        status_override: Option<u16>,
    ) -> (u16, serde_json::Value) {
        let status = status_override
            .filter(|code| self.has_response_for_status(*code))
            .unwrap_or_else(|| self.find_first_available_status_code());
        let body = crate::response::ResponseGenerator::generate_hosted_response(
            &self.spec,
            &self.operation,
            status,
            scenario,
            Self::parse_spec_response_selection_mode(&self.operation),
            &self.response_selector,
        )
        .unwrap_or_else(|error| {
            tracing::warn!(
                "Hosted response generation failed for {} {}: {}; using fallback",
                self.method,
                self.path,
                error
            );
            serde_json::json!({
                "message": format!("Mock response for {} {}", self.method, self.path),
                "operation_id": self.operation.operation_id,
                "status": status
            })
        });
        (status, body)
    }

    /// Generate a mock response with status code, scenario, and optional status override
    ///
    /// # Arguments
    /// * `scenario` - Optional scenario name to select from the OpenAPI examples
    /// * `status_override` - Optional HTTP status code to use instead of the default
    pub fn mock_response_with_status_and_scenario_and_override(
        &self,
        scenario: Option<&str>,
        status_override: Option<u16>,
    ) -> (u16, serde_json::Value) {
        let (status, body, _) =
            self.mock_response_with_status_and_scenario_and_trace(scenario, status_override);
        (status, body)
    }

    /// Generate a mock response with status code, scenario selection, and trace collection
    ///
    /// Returns a tuple of (status_code, response_body, trace_data)
    pub fn mock_response_with_status_and_scenario_and_trace(
        &self,
        scenario: Option<&str>,
        status_override: Option<u16>,
    ) -> (
        u16,
        serde_json::Value,
        mockforge_foundation::response_generation_trace::ResponseGenerationTrace,
    ) {
        use crate::response_trace;
        use mockforge_foundation::response_generation_trace::ResponseGenerationTrace;

        // Issue #79 round 13 — detect response-shape mismatches and
        // record to the conformance buffer with category
        // `response-shape`. Two failure modes worth surfacing:
        //  (a) the caller explicitly requested a status via
        //      `X-Mockforge-Response-Status` / status_override and the
        //      spec doesn't define a response for it. The mock falls
        //      back to a default, so the client gets a body that
        //      doesn't match what the spec promised.
        //  (b) The chosen status (after fallback) still has no
        //      defined response and the synthesiser returns `{}`.
        // Records once per request; useful when cross-checking the
        // server's view of a spec against a proxy's interpretation.
        if let Some(requested) = status_override {
            if !self.has_response_for_status(requested) {
                let available: Vec<String> =
                    self.operation.responses.responses.keys().map(|k| format!("{:?}", k)).collect();
                mockforge_foundation::conformance_violations::record(
                    mockforge_foundation::conformance_violations::ServerConformanceViolation {
                        timestamp: chrono::Utc::now(),
                        method: self.method.clone(),
                        path: self.path.clone(),
                        client_ip: "unknown".to_string(),
                        status: requested,
                        reason: format!(
                            "spec defines no response for status {} on {} {}; available: {}",
                            requested,
                            self.method,
                            self.path,
                            available.join(", ")
                        ),
                        category: "response-shape".to_string(),
                        occurrences: 1,
                        // Round 36 (#876) — response-shape mismatches are
                        // detected during response synthesis, after the
                        // inbound request headers are out of scope. The
                        // fields stay `None`; client correlation isn't
                        // meaningful here anyway (this is a server-side
                        // discovery, not a wire-level conformance issue).
                        client_mockforge_version: None,
                        client_sent_at: None,
                        summary: String::new(),
                        categories: Vec::new(),
                    },
                );
            }
        }

        // Use status override if the spec has a response for that code, otherwise default
        let status_code = status_override
            .filter(|code| self.has_response_for_status(*code))
            .unwrap_or_else(|| self.find_first_available_status_code());

        // Check if token expansion should be enabled
        let expand_tokens = self.expands_tokens();

        // Use response selection mode for multiple examples
        let mode = Some(self.response_selection_mode);
        let selector = Some(self.response_selector.as_ref());

        // Try to generate with trace collection
        match response_trace::generate_response_with_trace(
            &self.spec,
            &self.operation,
            status_code,
            Some("application/json"),
            expand_tokens,
            scenario,
            mode,
            selector,
            None, // No persona in basic route
        ) {
            Ok((response_body, trace)) => {
                tracing::debug!(
                    "ResponseGenerator succeeded for {} {} with status {} and scenario {:?}: {:?}",
                    self.method,
                    self.path,
                    status_code,
                    scenario,
                    response_body
                );
                (status_code, response_body, trace)
            }
            Err(e) => {
                tracing::debug!(
                    "ResponseGenerator failed for {} {}: {}, using fallback",
                    self.method,
                    self.path,
                    e
                );
                // Fallback to simple mock response if schema-based generation fails
                let response_body = serde_json::json!({
                    "message": format!("Mock response for {} {}", self.method, self.path),
                    "operation_id": self.operation.operation_id,
                    "status": status_code
                });
                // Create a minimal trace for fallback
                let mut trace = ResponseGenerationTrace::new();
                trace.set_final_payload(response_body.clone());
                trace.add_metadata("fallback".to_string(), serde_json::json!(true));
                trace.add_metadata("error".to_string(), serde_json::json!(e.to_string()));
                (status_code, response_body, trace)
            }
        }
    }

    /// Check if the operation declares a response for the given HTTP status code
    pub fn has_response_for_status(&self, code: u16) -> bool {
        self.operation
            .responses
            .responses
            .iter()
            .any(|(status, _)| matches!(status, openapiv3::StatusCode::Code(c) if *c == code))
    }

    /// Pick the status code to respond with for the success path.
    ///
    /// OpenAPI does not require responses to be listed in any order, and it's
    /// common to declare error responses (e.g. `400`, `404`) before `200`.
    /// Returning the *first listed* code therefore made a normal valid request
    /// answer with an error status (#756). Prefer, in order: the lowest
    /// explicit `2xx` code, then a `2XX` range, then the lowest other explicit
    /// code, then `default`, then `200`.
    pub fn find_first_available_status_code(&self) -> u16 {
        let mut lowest_2xx: Option<u16> = None;
        let mut has_2xx_range = false;
        let mut lowest_other: Option<u16> = None;

        for (status, _) in &self.operation.responses.responses {
            match status {
                openapiv3::StatusCode::Code(code) => {
                    if (200..300).contains(code) {
                        lowest_2xx = Some(lowest_2xx.map_or(*code, |c| c.min(*code)));
                    } else {
                        lowest_other = Some(lowest_other.map_or(*code, |c| c.min(*code)));
                    }
                }
                openapiv3::StatusCode::Range(2) => has_2xx_range = true,
                openapiv3::StatusCode::Range(_) => {}
            }
        }

        if let Some(code) = lowest_2xx {
            return code;
        }
        if has_2xx_range {
            return 200;
        }
        // No success response declared. A `default` response models success
        // here too, so prefer 200 before falling back to a declared error code.
        if self.operation.responses.default.is_some() {
            return 200;
        }
        lowest_other.unwrap_or(200)
    }

    /// Synthesize response headers declared in `responses.<code>.headers`.
    ///
    /// Round 43 (#79) — round 41's cookie chain work surfaced that a spec
    /// that declares `responses.200.headers.Set-Cookie` returns 200 OK from
    /// `mockforge serve` with no `Set-Cookie` header on the wire. The
    /// validator's `validate_response_headers` even knows the shape, but
    /// the synthesiser was never wired up. Returns a list of
    /// `(header_name, value)` pairs for the given status code, suitable
    /// for injecting straight into the axum response. The value is what the
    /// spec gives when it gives one ([`declared_header_value`]): the header's
    /// `example`, its schema's `example` or `default`, or the first of a
    /// string's `enum`. Otherwise it is schema-aware where the lift is cheap:
    /// - `Set-Cookie`: a cookie-shaped placeholder (`<sanitized-name>=mockforge-session; Path=/`)
    /// - `string`, `format: uuid`: a stable nil UUID so downstream parsing succeeds
    /// - `string`, `format: date-time`: an RFC-3339 zero timestamp
    /// - `integer` / `number` / `boolean`: minimal valid literals
    /// - everything else (plain string, no schema, ref): the literal `mockforge-mock-value`
    ///
    /// `default` response headers are NOT included; only the explicitly
    /// matched status's headers are emitted. The caller is expected to
    /// merge these into the response after status + body.
    pub fn mock_response_headers_for_status(&self, status_code: u16) -> Vec<(String, String)> {
        use openapiv3::{
            ParameterSchemaOrContent, ReferenceOr, SchemaKind, StatusCode, Type,
            VariantOrUnknownOrEmpty,
        };

        let response_ref =
            self.operation.responses.responses.iter().find_map(|(code, r)| match code {
                StatusCode::Code(c) if *c == status_code => Some(r),
                _ => None,
            });
        let Some(response_ref) = response_ref else {
            return Vec::new();
        };
        let Some(response_item) = response_ref.as_item() else {
            return Vec::new();
        };

        let mut out = Vec::new();
        for (name, header_ref) in &response_item.headers {
            let Some(header) = header_ref.as_item() else {
                out.push((name.clone(), "mockforge-mock-value".to_string()));
                continue;
            };
            if let Some(declared) = declared_header_value(header) {
                out.push((name.clone(), declared));
                continue;
            }

            let value = match &header.format {
                ParameterSchemaOrContent::Schema(ReferenceOr::Item(schema)) => {
                    match &schema.schema_kind {
                        SchemaKind::Type(Type::Integer(_)) => "0".to_string(),
                        SchemaKind::Type(Type::Number(_)) => "0".to_string(),
                        SchemaKind::Type(Type::Boolean(_)) => "true".to_string(),
                        SchemaKind::Type(Type::String(s)) => match &s.format {
                            VariantOrUnknownOrEmpty::Item(openapiv3::StringFormat::DateTime) => {
                                "1970-01-01T00:00:00Z".to_string()
                            }
                            VariantOrUnknownOrEmpty::Item(openapiv3::StringFormat::Date) => {
                                "1970-01-01".to_string()
                            }
                            VariantOrUnknownOrEmpty::Unknown(fmt) if fmt == "uuid" => {
                                "00000000-0000-0000-0000-000000000000".to_string()
                            }
                            _ => synthesize_string_header_value(name),
                        },
                        _ => synthesize_string_header_value(name),
                    }
                }
                _ => synthesize_string_header_value(name),
            };
            out.push((name.clone(), value));
        }
        out
    }
}

/// The value a spec gives a response header, when it gives one: the
/// header's `example`, its schema's `example`, its schema's `default`, or the
/// first of a string's `enum`. A value that is not a string is written as
/// JSON. `None` when the spec declares the header without saying what it
/// holds, and the caller makes a value up.
fn declared_header_value(header: &openapiv3::Header) -> Option<String> {
    let text = |value: &serde_json::Value| match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if let Some(example) = &header.example {
        return Some(text(example));
    }
    let openapiv3::ParameterSchemaOrContent::Schema(ReferenceOr::Item(schema)) = &header.format
    else {
        return None;
    };
    if let Some(example) = &schema.schema_data.example {
        return Some(text(example));
    }
    if let Some(default) = &schema.schema_data.default {
        return Some(text(default));
    }
    match &schema.schema_kind {
        openapiv3::SchemaKind::Type(openapiv3::Type::String(string)) => string
            .enumeration
            .first()
            .and_then(|first| first.as_ref().map(|value| value.to_string())),
        _ => None,
    }
}

/// Pick a placeholder value for a generic string header, with a
/// cookie-shaped fallback for `Set-Cookie`. Lives at module scope so it
/// can be shared between `mock_response_headers_for_status` paths and
/// any future overrides; keeping it free of schema state keeps it cheap.
fn synthesize_string_header_value(header_name: &str) -> String {
    if header_name.eq_ignore_ascii_case("set-cookie") {
        // Use a fixed cookie name + value so downstream chains (the
        // round-41 `${cookie:NAME}` substitution) can grep for it
        // deterministically. The `Path=/` keeps it valid across paths.
        "mockforge_session=mockforge-synthetic; Path=/".to_string()
    } else {
        "mockforge-mock-value".to_string()
    }
}

/// OpenAPI operation wrapper with path context
#[derive(Debug, Clone)]
pub struct OpenApiOperation {
    /// The HTTP method
    pub method: String,
    /// The path this operation belongs to
    pub path: String,
    /// The OpenAPI operation
    pub operation: Operation,
}

impl OpenApiOperation {
    /// Create a new OpenApiOperation
    pub fn new(method: String, path: String, operation: Operation) -> Self {
        Self {
            method,
            path,
            operation,
        }
    }
}

/// Route generation utilities
pub struct RouteGenerator;

impl RouteGenerator {
    /// Generate routes from an OpenAPI path item
    pub fn generate_routes_from_path(
        path: &str,
        path_item: &ReferenceOr<PathItem>,
        spec: &Arc<OpenApiSpec>,
    ) -> Result<Vec<OpenApiRoute>> {
        Self::generate_routes_from_path_with_persona(path, path_item, spec, None)
    }

    /// Generate routes from an OpenAPI path item with optional persona
    pub fn generate_routes_from_path_with_persona(
        path: &str,
        path_item: &ReferenceOr<PathItem>,
        spec: &Arc<OpenApiSpec>,
        persona: Option<Arc<Persona>>,
    ) -> Result<Vec<OpenApiRoute>> {
        let mut routes = Vec::new();

        if let Some(item) = path_item.as_item() {
            // Generate route for each HTTP method
            if let Some(op) = &item.get {
                routes.push(OpenApiRoute::new_with_persona(
                    "GET".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
            if let Some(op) = &item.post {
                routes.push(OpenApiRoute::new_with_persona(
                    "POST".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
            if let Some(op) = &item.put {
                routes.push(OpenApiRoute::new_with_persona(
                    "PUT".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
            if let Some(op) = &item.delete {
                routes.push(OpenApiRoute::new_with_persona(
                    "DELETE".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
            if let Some(op) = &item.patch {
                routes.push(OpenApiRoute::new_with_persona(
                    "PATCH".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
            if let Some(op) = &item.head {
                routes.push(OpenApiRoute::new_with_persona(
                    "HEAD".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
            if let Some(op) = &item.options {
                routes.push(OpenApiRoute::new_with_persona(
                    "OPTIONS".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
            if let Some(op) = &item.trace {
                routes.push(OpenApiRoute::new_with_persona(
                    "TRACE".to_string(),
                    path.to_string(),
                    op.clone(),
                    spec.clone(),
                    persona.clone(),
                ));
            }
        }

        Ok(routes)
    }
}

#[cfg(test)]
mod status_code_selection_tests {
    use super::OpenApiRoute;
    use crate::answers::RequestOwned;
    use crate::spec::OpenApiSpec;
    use axum::http::HeaderMap;
    use serde_json::json;
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Arc;

    fn route_from_responses(responses: serde_json::Value) -> OpenApiRoute {
        route_from(json!({ "responses": responses }))
    }

    fn route_from(operation: serde_json::Value) -> OpenApiRoute {
        let operation: openapiv3::Operation =
            serde_json::from_value(operation).expect("valid operation");
        let spec = OpenApiSpec::from_json(json!({
            "openapi": "3.0.0",
            "info": {"title": "t", "version": "1.0.0"},
            "paths": {}
        }))
        .expect("valid spec");
        OpenApiRoute::new("GET".to_string(), "/x".to_string(), operation, Arc::new(spec))
    }

    #[test]
    fn prefers_2xx_over_earlier_listed_error_codes() {
        // Error responses declared before the success response — must still
        // return 200, not the first-listed 400 (#756).
        let r = route_from_responses(json!({
            "400": {"description": "bad"},
            "404": {"description": "missing"},
            "200": {"description": "ok"},
        }));
        assert_eq!(r.find_first_available_status_code(), 200);
    }

    #[test]
    fn prefers_lowest_2xx() {
        let r = route_from_responses(json!({
            "204": {"description": "no content"},
            "201": {"description": "created"},
        }));
        assert_eq!(r.find_first_available_status_code(), 201);
    }

    #[test]
    fn uses_2xx_range_when_no_explicit_2xx() {
        let r = route_from_responses(json!({ "2XX": {"description": "ok-ish"} }));
        assert_eq!(r.find_first_available_status_code(), 200);
    }

    #[test]
    fn default_only_returns_200() {
        let r = route_from_responses(json!({ "default": {"description": "any"} }));
        assert_eq!(r.find_first_available_status_code(), 200);
    }

    #[test]
    fn error_only_returns_lowest_error() {
        // No success path declared at all → fall back to the lowest declared code.
        let r = route_from_responses(json!({
            "500": {"description": "err"},
            "404": {"description": "err"},
        }));
        assert_eq!(r.find_first_available_status_code(), 404);
    }

    #[test]
    fn synthesises_set_cookie_when_declared_in_spec() {
        // Round 43 (#79) — spec declares `responses.200.headers.Set-Cookie`;
        // synthesiser must surface a cookie-shaped value instead of skipping
        // the header. The exact value is opaque from the caller's view; we
        // only assert it's a `name=value` cookie line so future changes to
        // the placeholder text don't break the test.
        let r = route_from_responses(json!({
            "200": {
                "description": "ok",
                "headers": {
                    "Set-Cookie": {"schema": {"type": "string"}}
                }
            }
        }));
        let headers = r.mock_response_headers_for_status(200);
        let (_, value) = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("Set-Cookie"))
            .expect("Set-Cookie header should be synthesised");
        assert!(
            value.contains('=') && value.contains("Path="),
            "expected cookie shape `name=value; Path=...`, got: {value:?}"
        );
    }

    #[test]
    fn synthesises_uuid_format_value_for_string_header() {
        let r = route_from_responses(json!({
            "200": {
                "description": "ok",
                "headers": {
                    "X-Request-Id": {"schema": {"type": "string", "format": "uuid"}}
                }
            }
        }));
        let headers = r.mock_response_headers_for_status(200);
        let (_, value) = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("X-Request-Id"))
            .expect("X-Request-Id header should be synthesised");
        assert_eq!(value, "00000000-0000-0000-0000-000000000000");
    }

    #[test]
    fn a_header_is_answered_with_the_value_the_spec_gives_it() {
        // The header's `example` first, then its schema's `example`, its
        // `default`, and the first of a string's `enum`. A string is sent as
        // it is written and anything else as JSON. A header the spec gives no
        // value is made up as before.
        let r = route_from_responses(json!({
            "200": {
                "description": "ok",
                "headers": {
                    "Access-Control-Allow-Origin": {"schema": {"type": "string"}, "example": "*"},
                    "X-Rate-Limit-Remaining": {"schema": {"type": "string", "example": "42"}},
                    "X-Rate-Limit-Limit": {"schema": {"type": "integer", "default": 100}},
                    "X-Format": {"schema": {"type": "string", "enum": ["csv", "json"]}},
                    "X-Format-Deprecated": {"schema": {"type": "string", "format": "uuid"}, "example": "mine"},
                    "X-Made-Up": {"schema": {"type": "string", "format": "uuid"}}
                }
            }
        }));
        let mut headers: Vec<(String, String)> = r
            .mock_response_headers_for_status(200)
            .into_iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();
        headers.sort();
        assert_eq!(
            headers,
            [
                ("access-control-allow-origin", "*".to_string()),
                ("x-format", "csv".to_string()),
                ("x-format-deprecated", "mine".to_string()),
                ("x-made-up", "00000000-0000-0000-0000-000000000000".to_string()),
                ("x-rate-limit-limit", "100".to_string()),
                ("x-rate-limit-remaining", "42".to_string()),
            ]
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_answer_that_names_no_request_or_cannot_be_given_is_left_out() {
        // The first names nothing, so it would be given to every request; the
        // second carries a header HTTP has no name for.
        let r = route_from(json!({
            "responses": { "200": { "description": "ok" } },
            "x-mockforge-answers": [
                { "when": {}, "then": { "status": 418 } },
                { "when": { "query": { "a": "1" } }, "then": { "status": 201, "headers": { "bad name": "x" } } },
                { "when": { "query": { "debug": "1" } }, "then": { "status": 500 } }
            ]
        }));
        assert_eq!(r.answers.len(), 1);
        // The request it names is given it, and no other is.
        let asked = RequestOwned::of("debug=1", &HeaderMap::new(), b"");
        assert_eq!(
            r.answer_for(&asked, &HashMap::new()).map(|answer| answer.then.status),
            Some(500)
        );
        let other = RequestOwned::of("debug=0", &HeaderMap::new(), b"");
        assert!(r.answer_for(&other, &HashMap::new()).is_none());
        assert!(route_from_responses(json!({ "200": { "description": "ok" } }))
            .answers
            .is_empty());
    }

    /// A spec that declares state at its root.
    fn spec_declaring(state: serde_json::Value) -> Arc<OpenApiSpec> {
        Arc::new(
            OpenApiSpec::from_json(json!({
                "openapi": "3.0.0",
                "info": {"title": "t", "version": "1.0.0"},
                "x-mockforge-state": state,
                "paths": {}
            }))
            .expect("valid spec"),
        )
    }

    /// A route of a spec.
    fn route_of(spec: &Arc<OpenApiSpec>, path: &str, operation: serde_json::Value) -> OpenApiRoute {
        let operation: openapiv3::Operation =
            serde_json::from_value(operation).expect("valid operation");
        OpenApiRoute::new("POST".to_string(), path.to_string(), operation, Arc::clone(spec))
    }

    /// What the route answers a request with: its status, its body and its
    /// headers, as the handlers give them.
    type Given = (u16, serde_json::Value, Vec<(String, String)>);

    fn given(route: &OpenApiRoute, path_params: &[(&str, &str)], body: &[u8]) -> Option<Given> {
        let params: HashMap<String, String> = path_params
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let request = RequestOwned::of("", &HeaderMap::new(), body);
        let answer = route.answer_for(&request, &params)?;
        let answered = route.answer_body(
            answer,
            &params,
            crate::request_template::Query::Text(None),
            &HeaderMap::new(),
            body,
        );
        let headers = route.answer_headers(
            answer,
            &params,
            crate::request_template::Query::Text(None),
            &HeaderMap::new(),
            body,
        );
        Some((answer.then.status, answered, headers))
    }

    #[test]
    fn an_answer_is_given_by_what_the_state_holds_and_makes_it_remember() {
        let spec = spec_declaring(json!({ "open": false }));
        let setting = route_of(
            &spec,
            "/setting",
            json!({
                "responses": { "200": { "description": "ok" } },
                "x-mockforge-answers": [
                    { "when": { "body": { "open": "true" } },
                      "then": { "status": 200, "body": {"open": true}, "remember": {"open": true} } },
                    { "when": { "body": { "open": "false" } },
                      "then": { "status": 200, "body": {"open": false}, "remember": {"open": false} } }
                ]
            }),
        );
        let page = route_of(
            &spec,
            "/setting/page",
            json!({
                "responses": { "200": { "description": "ok" } },
                "x-mockforge-answers": [
                    { "when": { "state": { "open": "false" } },
                      "then": { "status": 200, "body": {"open": false, "said": "no"} } },
                    { "when": { "state": { "open": "true" } },
                      "then": { "status": 200, "body": {"open": true, "said": "yes"} } }
                ]
            }),
        );
        let page_says = || given(&page, &[], b"").map(|(_, body, _)| body);
        // The page answers from the state as it was declared.
        assert_eq!(page_says(), Some(json!({"open": false, "said": "no"})));
        // The setting is changed, and the page says so from then on.
        assert_eq!(
            given(&setting, &[], br#"{"open": true}"#).map(|(status, ..)| status),
            Some(200)
        );
        assert_eq!(page_says(), Some(json!({"open": true, "said": "yes"})));
        assert_eq!(
            given(&setting, &[], br#"{"open": false}"#).map(|(status, ..)| status),
            Some(200)
        );
        assert_eq!(page_says(), Some(json!({"open": false, "said": "no"})));
        // A request no answer names changes nothing.
        assert_eq!(given(&setting, &[], br#"{"open": "maybe"}"#), None);
        assert_eq!(page.state(), Some(BTreeMap::from([("open".to_string(), json!(false))])));
    }

    #[test]
    fn what_an_answer_remembers_is_said_by_it_and_by_every_route_of_its_spec() {
        let spec = spec_declaring(json!({ "last": "" }));
        let visit = route_of(
            &spec,
            "/orders/{id}",
            json!({
                "responses": { "200": { "description": "ok" } },
                "x-mockforge-answers": [
                    { "when": {}, "then": {
                        "status": 200,
                        "body": {"id": "{{request.path.id}}", "last": "{{state.last}}"},
                        "headers": {"X-Last": "{{state.last}}"},
                        "remember": {
                            "last": "{{request.path.id}}",
                            "seen": {"id": "{{request.path.id}}", "n": 1}
                        }
                    } }
                ]
            }),
        );
        let last = route_of(
            &spec,
            "/last",
            json!({
                "responses": { "200": { "description": "ok" } },
                "x-mockforge-answers": [
                    { "when": { "body": { "ask": "last" } }, "then": {
                        "status": 200,
                        "body": {"last": "{{state.last}}", "seen": "{{json:state.seen}}"}
                    } }
                ]
            }),
        );
        let last_says = || given(&last, &[], br#"{"ask":"last"}"#).map(|(_, body, _)| body);
        // What the answer makes the state remember is remembered before its
        // own body and headers are said: they say it.
        assert_eq!(
            given(&visit, &[("id", "5000")], b""),
            Some((
                200,
                json!({"id": "5000", "last": "5000"}),
                vec![("X-Last".to_string(), "5000".to_string())]
            ))
        );
        // Another route of the same spec says what was remembered, the
        // object kept as an object.
        assert_eq!(last_says(), Some(json!({"last": "5000", "seen": {"id": "5000", "n": 1}})));
        assert_eq!(
            given(&visit, &[("id", "7")], b"").map(|(_, body, _)| body),
            Some(json!({"id": "7", "last": "7"}))
        );
        assert_eq!(last_says(), Some(json!({"last": "7", "seen": {"id": "7", "n": 1}})));
    }

    #[test]
    fn a_spec_that_declares_no_state_remembers_nothing_and_is_asked_none() {
        // `route_from` builds a spec with no `x-mockforge-state`.
        let page = route_from(json!({
            "responses": { "200": { "description": "ok" } },
            "x-mockforge-answers": [
                { "when": { "state": { "open": "true" } }, "then": { "body": {"open": "yes"} } },
                { "when": {}, "then": {
                    "body": {"open": "{{state.open}}"},
                    "remember": {"open": true}
                } }
            ]
        }));
        assert_eq!(
            given(&page, &[], b"").map(|(status, body, _)| (status, body)),
            Some((200, json!({"open": "{{state.open}}"})))
        );
        // After an answer that would have remembered, no state is held.
        assert_eq!(page.state(), None);
        assert_eq!(
            given(&page, &[], b"").map(|(_, body, _)| body),
            Some(json!({"open": "{{state.open}}"}))
        );
    }

    #[test]
    fn what_is_remembered_is_a_value_as_the_request_carried_it_or_as_it_is_written() {
        // A spec that declares `last` and `n`; the other names it comes to
        // hold are new.
        let spec = spec_declaring(json!({ "last": "", "n": 0 }));
        let ask = route_of(
            &spec,
            "/ask",
            json!({
                "responses": { "200": { "description": "ok" } },
                "x-mockforge-answers": [
                    { "when": { "body": { "ask": "last" } }, "then": {
                        "status": 200,
                        "remember": {
                            "last": "{{request.path.id}} of {{request.body.ask}}",
                            "n": "{{request.body.n}}",
                            "many": "{{request.body.many}}",
                            "kept": { "as": "written", "done": true },
                            "none": "{{request.body.nothing}}",
                            "part": { "id": "{{request.path.id}}", "when": "{{request.body.when}}" }
                        }
                    } }
                ]
            }),
        );
        given(&ask, &[("id", "7")], br#"{"ask":"last","n":5000,"many":[1,2]}"#);
        assert_eq!(
            ask.state(),
            Some(BTreeMap::from([
                // As text, whatever the request sent, and several tokens in
                // one string.
                ("last".to_string(), json!("7 of last")),
                ("n".to_string(), json!("5000")),
                ("many".to_string(), json!("[1,2]")),
                // As it is written.
                ("kept".to_string(), json!({ "as": "written", "done": true })),
            ]))
        );
        // A name whose value names what the request did not carry is not
        // remembered, and keeps what the spec declared or an earlier request
        // made it hold; an object with one such token inside is not remembered
        // whole.
        let held = ask.state().unwrap();
        assert!(!held.contains_key("none") && !held.contains_key("part"), "{held:?}");
        // A request that sets one thing leaves the others as they were.
        given(&ask, &[], br#"{"ask":"last"}"#);
        let held = ask.state().unwrap();
        assert_eq!(held["last"], json!("7 of last"));
        assert_eq!(held["n"], json!("5000"));
        assert_eq!(held["many"], json!("[1,2]"));
    }

    #[test]
    fn omits_headers_for_unmatched_status() {
        // Spec declares headers on 200 only; asking for a 404 should produce nothing.
        let r = route_from_responses(json!({
            "200": {
                "description": "ok",
                "headers": {"Set-Cookie": {"schema": {"type": "string"}}}
            }
        }));
        assert!(r.mock_response_headers_for_status(404).is_empty());
    }
}

#[cfg(test)]
mod tokens_tests {
    use super::tokens_on;

    #[test]
    fn the_variable_decides_when_it_is_set_and_else_the_configuration() {
        assert!(tokens_on(None, true));
        assert!(!tokens_on(None, false));
        for value in ["1", "true", "TRUE", "True"] {
            assert!(tokens_on(Some(value), false), "{value} turns them on");
        }
        for value in ["false", "0", "", "yes"] {
            assert!(!tokens_on(Some(value), true), "{value} turns them off");
        }
    }
}
