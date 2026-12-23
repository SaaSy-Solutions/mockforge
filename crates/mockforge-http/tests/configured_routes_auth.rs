//! `MOCKFORGE_ENFORCE_AUTH` covers the routes a config file defines, not only
//! the spec's operations (#1981). Hosted Fly mocks run `mockforge serve` with
//! the variable set from the deployment's auth setting.
//!
//! The variable is process-wide, so this file holds a single test.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use mockforge_core::SharedOverrides;
use mockforge_http::{build_router_with_chains_and_multi_tenant, HealthManager};
use std::sync::Arc;
use tower::ServiceExt;

async fn served_app(spec_path: String) -> Router {
    let health = Arc::new(HealthManager::new());
    health.set_ready().await;
    let routes: Vec<mockforge_core::config::RouteConfig> = serde_json::from_value(serde_json::json!([
        { "path": "/configured", "method": "GET", "response": { "status": 200, "body": { "configured": true } } },
        { "path": "/health/ready", "method": "GET", "response": { "status": 200, "body": { "ready": true } } }
    ]))
    .unwrap();
    build_router_with_chains_and_multi_tenant(
        Some(spec_path),
        None,
        None,
        None,
        Some(routes),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        false,
        Some(health),
        None,
        None,
        None,
        SharedOverrides::load(Vec::new()).await,
    )
    .await
}

async fn status(app: &Router, path: &str, header: Option<(&str, &str)>) -> StatusCode {
    let mut request = Request::builder()
        .uri(path)
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 40000))));
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn enforced_auth_covers_configured_routes_and_leaves_health_open() {
    let dir = tempfile::tempdir().unwrap();
    let spec_path = dir.path().join("spec.json");
    std::fs::write(
        &spec_path,
        serde_json::to_vec(&serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Secured", "version": "1" },
            "security": [{ "Key": [] }],
            "paths": { "/secure": { "get": { "responses": { "200": { "description": "ok" } } } } },
            "components": { "securitySchemes": {
                "Key": { "type": "apiKey", "in": "header", "name": "X-API-Key" }
            } }
        }))
        .unwrap(),
    )
    .unwrap();
    let spec_path = spec_path.to_string_lossy().into_owned();

    std::env::set_var("MOCKFORGE_ENFORCE_AUTH", "true");
    let enforced = served_app(spec_path.clone()).await;
    assert_eq!(status(&enforced, "/secure", None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(&enforced, "/configured", None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        status(&enforced, "/configured", Some(("X-API-Key", "any"))).await,
        StatusCode::OK
    );
    assert_eq!(status(&enforced, "/health/ready", None).await, StatusCode::OK);
    assert_eq!(status(&enforced, "/health/live", None).await, StatusCode::OK);

    std::env::set_var("MOCKFORGE_ENFORCE_AUTH", "false");
    let open = served_app(spec_path).await;
    assert_eq!(status(&open, "/configured", None).await, StatusCode::OK);
}
