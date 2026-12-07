//! The GraphQL endpoint as the GraphQL over HTTP specification has it answer, and
//! as servers answered before the specification.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use mockforge_graphql::{create_graphql_router_answering, create_router, Wire};
use serde_json::Value;
use tower::ServiceExt;

const SPECIFICATION: &str = "application/graphql-response+json; charset=utf-8";
const JSON: &str = "application/json; charset=utf-8";

/// POST a body to `/graphql`, and read the status, the `Content-Type` and the body.
async fn post(
    router: &axum::Router,
    body: &str,
    accept: Option<&str>,
    content_type: Option<&str>,
) -> (StatusCode, String, Value) {
    let mut request = Request::builder().method("POST").uri("/graphql");
    if let Some(accept) = accept {
        request = request.header(header::ACCEPT, accept);
    }
    if let Some(content_type) = content_type {
        request = request.header(header::CONTENT_TYPE, content_type);
    }
    let request = request.body(Body::from(body.to_owned())).unwrap();

    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, content_type, body)
}

const TYPENAME: &str = r#"{"query":"{ __typename }"}"#;

#[tokio::test]
async fn a_client_that_reads_the_specifications_media_type_gets_it() {
    let router = create_router(None).await.unwrap();

    let (status, content_type, body) = post(
        &router,
        TYPENAME,
        Some("application/graphql-response+json, application/json;q=0.9"),
        Some("application/json"),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, SPECIFICATION);
    assert_eq!(body["data"]["__typename"], "QueryRoot");
    assert!(body.get("errors").is_none());
}

#[tokio::test]
async fn a_client_that_reads_anything_gets_the_specifications_media_type() {
    let router = create_router(None).await.unwrap();

    let (_, content_type, _) = post(&router, TYPENAME, Some("*/*"), Some("application/json")).await;
    assert_eq!(content_type, SPECIFICATION);

    let router = create_router(None).await.unwrap();
    let (status, content_type, _) = post(&router, TYPENAME, None, Some("application/json")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, SPECIFICATION);
}

#[tokio::test]
async fn a_client_from_before_the_specification_gets_json() {
    let router = create_router(None).await.unwrap();

    let (status, content_type, body) = post(
        &router,
        TYPENAME,
        Some("application/json, text/plain, */*"),
        Some("application/json"),
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, JSON);
    assert_eq!(body["data"]["__typename"], "QueryRoot");
}

#[tokio::test]
async fn a_document_that_is_not_graphql_is_refused_as_400() {
    let router = create_router(None).await.unwrap();

    // The client reads JSON only, and still learns that the body is a GraphQL answer.
    let (status, content_type, body) =
        post(&router, r#"{"query":"{"}"#, Some("application/json"), Some("application/json")).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(content_type, SPECIFICATION);
    assert!(!body["errors"].as_array().unwrap().is_empty());
    // Nothing was executed, so there is no data to send.
    assert!(body.get("data").is_none());
}

#[tokio::test]
async fn a_document_that_does_not_validate_is_refused_as_422() {
    let router = create_router(None).await.unwrap();

    let (status, content_type, body) = post(
        &router,
        r#"{"query":"{ noSuchField }"}"#,
        Some("application/graphql-response+json"),
        Some("application/json"),
    )
    .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(content_type, SPECIFICATION);
    let message = body["errors"][0]["message"].as_str().unwrap();
    assert!(message.contains("noSuchField"), "{message}");
    assert!(body.get("data").is_none());
}

#[tokio::test]
async fn an_operation_that_cannot_be_chosen_is_refused_as_422() {
    let router = create_router(None).await.unwrap();

    let (status, _, body) = post(
        &router,
        r#"{"query":"query Named { __typename }","operationName":"Other"}"#,
        None,
        Some("application/json"),
    )
    .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!body["errors"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn variables_that_cannot_be_coerced_are_refused_as_422() {
    let router = create_router(None).await.unwrap();

    let (status, _, body) = post(
        &router,
        r#"{"query":"query($limit: Int!) { users(limit: $limit) { id } }","variables":{"limit":"many"}}"#,
        None,
        Some("application/json"),
    )
    .await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!body["errors"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_request_without_a_content_type_is_not_read() {
    let router = create_router(None).await.unwrap();

    let (status, content_type, _) = post(&router, TYPENAME, None, None).await;

    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(content_type.starts_with("text/plain"));
}

#[tokio::test]
async fn a_request_in_a_media_type_the_endpoint_does_not_read_is_not_read() {
    let router = create_router(None).await.unwrap();

    for content_type in ["text/plain", "application/x-www-form-urlencoded"] {
        let (status, _, _) = post(&router, TYPENAME, None, Some(content_type)).await;
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{content_type}");
    }

    let router = create_router(None).await.unwrap();
    let (status, _, _) =
        post(&router, TYPENAME, None, Some("Application/JSON; charset=utf-8")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_client_that_reads_neither_media_type_is_refused() {
    let router = create_router(None).await.unwrap();

    let (status, content_type, _) =
        post(&router, TYPENAME, Some("text/html"), Some("application/json")).await;

    assert_eq!(status, StatusCode::NOT_ACCEPTABLE);
    assert!(content_type.starts_with("text/plain"));
}

#[tokio::test]
async fn a_body_that_is_not_json_is_400_and_a_batch_is_422() {
    let router = create_router(None).await.unwrap();

    let (status, _, _) = post(&router, "not json at all", None, Some("application/json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let router = create_router(None).await.unwrap();
    let (status, _, _) = post(
        &router,
        r#"[{"query":"{ __typename }"},{"query":"{ __typename }"}]"#,
        None,
        Some("application/json"),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_server_from_before_the_specification_can_be_mocked() {
    let router = create_graphql_router_answering(None, Wire::Always200).await.unwrap();

    // Whatever the client asks for, the answer is the library's: 200, and its media type.
    let (status, content_type, body) =
        post(&router, r#"{"query":"{"}"#, Some("application/json"), Some("application/json")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/graphql-response+json");
    assert!(!body["errors"].as_array().unwrap().is_empty());
    assert_eq!(body["data"], Value::Null);

    let router = create_graphql_router_answering(None, Wire::Always200).await.unwrap();
    let (status, _, body) =
        post(&router, r#"{"query":"{ noSuchField }"}"#, None, Some("application/json")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body["errors"].as_array().unwrap().is_empty());

    // A content type the specification has refused was read anyway.
    let router = create_graphql_router_answering(None, Wire::Always200).await.unwrap();
    let (status, _, _) = post(&router, TYPENAME, None, Some("text/plain")).await;
    assert_eq!(status, StatusCode::OK);
}
