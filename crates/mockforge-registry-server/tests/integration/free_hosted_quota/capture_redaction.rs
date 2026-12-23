//! Credentials are redacted where a capture is stored, whoever made the
//! capture (#1972).

use super::hosted_overrides::{provision, tiers_document};
use super::request_log::{state_with_request_log, wait_for_log};
use super::*;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use mockforge_registry_server::handlers::hosted_mocks::{
    ingest_runtime_captures, CaptureIngestPayload,
};

/// A stored capture's query string, request headers and response headers
async fn stored(
    state: &AppState,
    deployment: Uuid,
    capture_id: Option<&str>,
) -> (Option<String>, String, String) {
    sqlx::query_as(
        "SELECT query_params, request_headers, response_headers FROM runtime_captures
         WHERE deployment_id = $1 AND ($2::text IS NULL OR capture_id = $2)",
    )
    .bind(deployment)
    .bind(capture_id)
    .fetch_one(state.db.pool())
    .await
    .unwrap()
}

/// The request this registry served itself had a credential for a proxy in
/// its headers and two in its query string. They were stored as they were
/// sent: the header was not one the registry redacted, and the query string
/// was not looked at at all. A machine's own record of a request was stored
/// as the machine sent it. Both are redacted now, and nothing else in the
/// capture is changed.
#[tokio::test]
#[ignore = "requires isolated Postgres with NOBYPASSRLS runtime role and local HTTP listeners"]
async fn credentials_are_redacted_before_a_capture_is_stored() {
    let state = state_with_request_log().await;
    let org = organization(&state, Plan::Free).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let client = reqwest::Client::new();

    // A request this registry serves itself.
    let served = client
        .get(format!(
            "{}/mocks/{}/{}/users/1?api_key=sk-live&page=2&token=tok",
            proxy.url, org.id, deployment.slug
        ))
        .header("Proxy-Authorization", "Basic c2VjcmV0LXJlZ2lzdHJ5")
        .header("X-Scenario", "demo")
        .send()
        .await
        .unwrap();
    assert_eq!(served.status(), StatusCode::OK);

    // A capture a machine shipped of a request it served.
    let machine = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hosted_mocks (id, org_id, name, slug, config_json, status, metadata_json)
         VALUES ($1, $2, 'Machine fixture', $3, '{}'::jsonb, 'active', $4)",
    )
    .bind(machine)
    .bind(org.id)
    .bind(format!("red-{}", machine.simple()))
    .bind(json!({ "flyio_machine_id": "m-fixture" }))
    .execute(state.db.pool())
    .await
    .unwrap();
    let token = mockforge_registry_core::auth::create_deployment_ingest_token(
        machine,
        &state.config.jwt_secret,
        30,
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let shipped = Uuid::new_v4().to_string();
    let payload: CaptureIngestPayload = serde_json::from_value(json!({"exchanges": [{
        "request": {
            "id": shipped,
            "protocol": "http",
            "timestamp": chrono::Utc::now(),
            "method": "GET",
            "path": "/users/1",
            "query_params": "access_token=tok-machine&limit=5",
            "headers": "{\"Proxy-Authorization\":\"Basic c2VjcmV0LW1hY2hpbmU=\",\"authorization\":\"Bearer from-machine\",\"x-scenario\":\"demo\"}",
            "body_encoding": "utf8"
        },
        "response": {
            "status_code": 200,
            "headers": "{\"content-type\":\"application/json\",\"set-cookie\":\"sid=abc\"}",
            "body_encoding": "utf8",
            "size_bytes": 2,
            "timestamp": chrono::Utc::now()
        }
    }]}))
    .unwrap();
    let accepted =
        ingest_runtime_captures(State(state.clone()), Path(machine), headers, Json(payload))
            .await
            .unwrap();
    assert_eq!(accepted.0.accepted, 1);

    // The registry's own capture, stored through the writer.
    wait_for_log(&state, deployment.id, 1).await;
    let (query, request_headers, _) = stored(&state, deployment.id, None).await;
    assert_eq!(query.as_deref(), Some("api_key=[redacted]&page=2&token=[redacted]"));
    let request_headers: Value = serde_json::from_str(&request_headers).unwrap();
    assert_eq!(request_headers["proxy-authorization"], "[redacted]");
    assert_eq!(request_headers["x-scenario"], "demo");

    // The machine's capture, stored through the ingest endpoint.
    let (query, request_headers, response_headers) = stored(&state, machine, Some(&shipped)).await;
    assert_eq!(query.as_deref(), Some("access_token=[redacted]&limit=5"));
    let request_headers: Value = serde_json::from_str(&request_headers).unwrap();
    assert_eq!(request_headers["Proxy-Authorization"], "[redacted]");
    assert_eq!(request_headers["authorization"], "[redacted]");
    assert_eq!(request_headers["x-scenario"], "demo");
    let response_headers: Value = serde_json::from_str(&response_headers).unwrap();
    assert_eq!(response_headers["content-type"], "application/json");
    assert_eq!(response_headers["set-cookie"], "[redacted]");
    for text in [
        query.unwrap(),
        request_headers.to_string(),
        response_headers.to_string(),
    ] {
        for secret in [
            "sk-live",
            "c2VjcmV0",
            "tok-machine",
            "from-machine",
            "sid=abc",
        ] {
            assert!(!text.contains(secret), "{secret} is stored: {text}");
        }
    }
}
