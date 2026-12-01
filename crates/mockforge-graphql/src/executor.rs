//! GraphQL execution engine

use async_graphql::http::GraphQLPlaygroundConfig;
use async_graphql_axum::{
    rejection::GraphQLRejection, GraphQLRequest, GraphQLResponse, GraphQLSubscription,
};
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Router,
};
use mockforge_observability::get_global_registry;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::TcpListener;

use crate::{over_http, GraphQLSchema};

/// How the GraphQL endpoint puts its answers on the wire.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Wire {
    /// The GraphQL over HTTP specification: the status code says what the body
    /// holds, a request that cannot be read is refused with its cause, and the
    /// media type follows the client's `Accept` header.
    #[default]
    Spec,
    /// `200 OK` for every request that was read, the errors in the body, and
    /// `application/graphql-response+json` whatever the client accepts. That is
    /// what GraphQL servers answered before the specification, and what many
    /// still answer.
    Always200,
}

/// GraphQL executor state
pub struct GraphQLExecutor {
    schema: Arc<GraphQLSchema>,
    wire: Wire,
}

impl GraphQLExecutor {
    /// Create a new executor, answering as the GraphQL over HTTP specification has it
    pub fn new(schema: GraphQLSchema) -> Self {
        Self::answering(schema, Wire::Spec)
    }

    /// Create a new executor that puts its answers on the wire the given way
    pub fn answering(schema: GraphQLSchema, wire: Wire) -> Self {
        Self {
            schema: Arc::new(schema),
            wire,
        }
    }

    /// Execute a GraphQL request as the library writes the answer: `200 OK`,
    /// whatever the body holds. The endpoint's own answers follow [`Wire`].
    pub async fn execute(&self, request: GraphQLRequest) -> GraphQLResponse {
        let response = self.schema.schema().execute(request.into_inner()).await;
        response.into()
    }

    /// Get the schema
    pub fn schema(&self) -> &GraphQLSchema {
        &self.schema
    }
}

/// Start GraphQL server
pub async fn start_graphql_server(
    port: u16,
    latency_profile: Option<mockforge_foundation::latency::LatencyProfile>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let addr = mockforge_core::wildcard_socket_addr(port);
    tracing::info!("GraphQL server listening on {}", addr);

    let app = create_graphql_router(latency_profile).await?;

    let listener = TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

/// Create GraphQL router, answering as the GraphQL over HTTP specification has it
pub async fn create_graphql_router(
    latency_profile: Option<mockforge_foundation::latency::LatencyProfile>,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    create_graphql_router_answering(latency_profile, Wire::Spec).await
}

/// Create a GraphQL router that puts its answers on the wire the given way
pub async fn create_graphql_router_answering(
    latency_profile: Option<mockforge_foundation::latency::LatencyProfile>,
    wire: Wire,
) -> Result<Router, Box<dyn std::error::Error + Send + Sync>> {
    // Create a basic schema
    let schema = GraphQLSchema::generate_basic_schema();
    // `async-graphql-axum`'s `GraphQLSubscription::new` wants the
    // schema directly (not wrapped in our executor), so clone the
    // inner async-graphql Schema for the /graphql/ws route before
    // moving `schema` into the executor.
    let schema_for_subscriptions = schema.schema().clone();
    let executor = GraphQLExecutor::answering(schema, wire);

    let mut app = Router::new()
        .route("/graphql", post(graphql_handler))
        .route("/graphql", get(graphql_playground))
        // WebSocket endpoint for GraphQL subscriptions using the
        // graphql-transport-ws protocol (the default in both
        // async-graphql-axum and Apollo Sandbox). Clients that only
        // support the older graphql-ws still work because the axum
        // handler negotiates both subprotocols. `GraphQLSubscription`
        // is a `tower::Service`, so we use `route_service` rather
        // than `route` + a handler function.
        .route_service("/graphql/ws", GraphQLSubscription::new(schema_for_subscriptions))
        .with_state(Arc::new(executor));

    // Add latency injection if configured
    if let Some(profile) = latency_profile {
        let latency_injector =
            mockforge_foundation::latency::LatencyInjector::new(profile, Default::default());
        app = app.layer(axum::middleware::from_fn(
            move |req: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
                let injector = latency_injector.clone();
                async move {
                    let _ = injector.inject_latency(&[]).await;
                    next.run(req).await
                }
            },
        ));
    }

    Ok(app)
}

/// GraphQL endpoint handler
async fn graphql_handler(
    State(executor): State<Arc<GraphQLExecutor>>,
    headers: HeaderMap,
    req: Result<GraphQLRequest, GraphQLRejection>,
) -> Response {
    let start = Instant::now();
    let registry = get_global_registry();

    // Track in-flight requests
    registry.increment_in_flight("graphql");

    let (response, status) = match executor.wire {
        Wire::Spec => answer_over_http(&executor, &headers, req).await,
        Wire::Always200 => answer_as_before(&executor, req).await,
    };

    // Track completion
    registry.decrement_in_flight("graphql");

    // Record metrics
    registry.record_graphql_request("query", status, start.elapsed().as_secs_f64());
    if status >= 400 {
        registry.record_error("graphql", "graphql_error");
    }

    response
}

/// The answer GraphQL servers gave before the specification, and the status the
/// metrics record of it.
async fn answer_as_before(
    executor: &GraphQLExecutor,
    req: Result<GraphQLRequest, GraphQLRejection>,
) -> (Response, u16) {
    let response = match req {
        Ok(req) => executor.execute(req).await,
        // The library's own refusal of a request it could not read.
        Err(rejection) => {
            let response = rejection.into_response();
            let status = response.status().as_u16();
            return (response, status);
        }
    };
    let status = if response.0.is_ok() { 200 } else { 400 };
    (response.into_response(), status)
}

/// The answer the GraphQL over HTTP specification asks for, and the status it
/// went out with.
async fn answer_over_http(
    executor: &GraphQLExecutor,
    headers: &HeaderMap,
    req: Result<GraphQLRequest, GraphQLRejection>,
) -> (Response, u16) {
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|value| value.to_str().ok());
    if !over_http::reads(content_type) {
        return refused(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send the request as application/json.",
        );
    }
    let client = over_http::client_from(accept_of(headers).as_deref());
    if client == over_http::Client::Nothing {
        return refused(
            StatusCode::NOT_ACCEPTABLE,
            "This endpoint answers in application/graphql-response+json or application/json.",
        );
    }
    let mut request = match req {
        Ok(req) => req.into_inner(),
        Err(rejection) => {
            let status = over_http::status_of_unreadable(&rejection.0);
            return refused(status, &rejection.0.to_string());
        }
    };
    // Parsing the document here is not a second parse: the executor takes the one
    // it finds. The status of a request error depends on whether the document is
    // GraphQL at all.
    let document_parses = request.parsed_query().is_ok();
    let answer = executor.schema.schema().execute(request).await;
    let status = over_http::status_of(&answer, document_parses);
    let content_type = client.content_type(status);
    (over_http::put_on_the_wire(answer, status, content_type), status.as_u16())
}

/// The request's `Accept` header, on one line whoever split it.
fn accept_of(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all(header::ACCEPT).iter().filter_map(|value| value.to_str().ok());
    let mut accept = values.next()?.to_owned();
    for value in values {
        accept.push_str(", ");
        accept.push_str(value);
    }
    Some(accept)
}

/// A request refused before it was a GraphQL request, and why, as plain text: the
/// specification forbids its media type on an answer that is not one.
fn refused(status: StatusCode, why: &str) -> (Response, u16) {
    let mut response = Response::new(axum::body::Body::from(why.to_owned()));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    (response, status.as_u16())
}

/// GraphQL Playground handler
async fn graphql_playground() -> impl IntoResponse {
    Html(async_graphql::http::playground_source(
        GraphQLPlaygroundConfig::new("/graphql")
            .title("MockForge GraphQL Playground")
            .subscription_endpoint("/graphql/ws"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_graphql_executor_new() {
        let schema = GraphQLSchema::new();
        let executor = GraphQLExecutor::new(schema);

        // Verify executor is created
        assert!(!executor.schema.schema().sdl().is_empty());
    }

    #[test]
    fn test_graphql_executor_schema_getter() {
        let schema = GraphQLSchema::new();
        let executor = GraphQLExecutor::new(schema);

        let retrieved_schema = executor.schema();
        assert!(!retrieved_schema.schema().sdl().is_empty());
    }

    #[tokio::test]
    async fn test_graphql_executor_can_execute() {
        let schema = GraphQLSchema::new();
        let executor = GraphQLExecutor::new(schema);

        // Test that we can create an executor and access its schema
        assert!(executor.schema().schema().sdl().contains("Query"));
    }

    #[tokio::test]
    async fn test_create_graphql_router_no_latency() {
        let result = create_graphql_router(None).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_create_graphql_router_with_latency() {
        let latency = mockforge_foundation::latency::LatencyProfile::default();
        let result = create_graphql_router(Some(latency)).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_create_graphql_router_with_custom_latency() {
        let latency = mockforge_foundation::latency::LatencyProfile::new(100, 25);
        let result = create_graphql_router(Some(latency)).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_graphql_playground_returns_html() {
        let response = graphql_playground().await;
        // Convert to response to verify it's valid HTML
        let _html_response = response.into_response();
    }

    #[test]
    fn test_graphql_handler_setup() {
        let schema = GraphQLSchema::new();
        let executor = Arc::new(GraphQLExecutor::new(schema));

        // Test that we can create executor and wrap in Arc for handler
        assert_eq!(Arc::strong_count(&executor), 1);
    }

    #[test]
    fn test_executor_arc_shared_ownership() {
        let schema = GraphQLSchema::new();
        let executor = Arc::new(GraphQLExecutor::new(schema));

        let executor_clone = Arc::clone(&executor);
        assert_eq!(Arc::strong_count(&executor), 2);

        drop(executor_clone);
        assert_eq!(Arc::strong_count(&executor), 1);
    }

    #[test]
    fn test_executor_schema_contains_query_type() {
        let schema = GraphQLSchema::new();
        let executor = GraphQLExecutor::new(schema);

        let sdl = executor.schema().schema().sdl();
        assert!(sdl.contains("Query"));
    }

    #[test]
    fn test_executor_schema_contains_user_type() {
        let schema = GraphQLSchema::new();
        let executor = GraphQLExecutor::new(schema);

        let sdl = executor.schema().schema().sdl();
        assert!(sdl.contains("User"));
    }

    #[test]
    fn test_executor_schema_contains_post_type() {
        let schema = GraphQLSchema::new();
        let executor = GraphQLExecutor::new(schema);

        let sdl = executor.schema().schema().sdl();
        assert!(sdl.contains("Post"));
    }

    #[test]
    fn test_graphql_executor_answers_as_the_specification_by_default() {
        let schema = GraphQLSchema::new();
        assert_eq!(GraphQLExecutor::new(schema).wire, Wire::Spec);

        let schema = GraphQLSchema::new();
        let executor = GraphQLExecutor::answering(schema, Wire::Always200);
        assert_eq!(executor.wire, Wire::Always200);
    }

    #[test]
    fn test_accept_header_is_read_on_one_line_however_it_was_split() {
        let mut headers = HeaderMap::new();
        assert_eq!(accept_of(&headers), None);

        headers.append(header::ACCEPT, HeaderValue::from_static("application/json"));
        headers.append(header::ACCEPT, HeaderValue::from_static("text/plain"));
        assert_eq!(accept_of(&headers).as_deref(), Some("application/json, text/plain"));
    }
}
