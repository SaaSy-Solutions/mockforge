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
        { "path": "/health/live", "method": "GET", "response": { "status": 200, "body": { "live": true } } },
        { "path": "/health/live", "method": "POST", "response": { "status": 200, "body": { "owner": true } } },
        { "path": "/health", "method": "POST", "response": { "status": 200, "body": { "owner": true } } },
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
    send(app, "GET", path, header).await
}

async fn send(app: &Router, method: &str, path: &str, header: Option<(&str, &str)>) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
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

fn write_spec(dir: &std::path::Path, name: &str, global: serde_json::Value) -> String {
    let path = dir.join(name);
    std::fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Secured", "version": "1" },
            "security": global,
            "paths": { "/secure": { "get": {
                "security": [{ "Key": [] }],
                "responses": { "200": { "description": "ok" } }
            } } },
            "components": { "securitySchemes": {
                "Key": { "type": "apiKey", "in": "header", "name": "X-API-Key" }
            } }
        }))
        .unwrap(),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn enforced_auth_covers_configured_routes_and_leaves_only_the_probe_open() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("MOCKFORGE_ENFORCE_AUTH", "true");
    for (name, global) in [
        ("global.json", serde_json::json!([{ "Key": [] }])),
        // A spec that is public by default and secures operations one by one.
        ("empty.json", serde_json::json!([])),
        ("anonymous.json", serde_json::json!([{}])),
    ] {
        let enforced = served_app(write_spec(dir.path(), name, global)).await;
        assert_eq!(status(&enforced, "/secure", None).await, StatusCode::UNAUTHORIZED, "{name}");
        assert_eq!(
            status(&enforced, "/configured", None).await,
            StatusCode::UNAUTHORIZED,
            "{name}"
        );
        assert_eq!(
            status(&enforced, "/configured", Some(("X-API-Key", "any"))).await,
            StatusCode::OK,
            "{name}"
        );
        // The platform probes GET /health/live; nothing else is exempt.
        assert_eq!(status(&enforced, "/health/live", None).await, StatusCode::OK, "{name}");
        assert_eq!(send(&enforced, "HEAD", "/health/live", None).await, StatusCode::OK, "{name}");
        assert_eq!(
            send(&enforced, "POST", "/health/live", None).await,
            StatusCode::UNAUTHORIZED,
            "{name}"
        );
        assert_eq!(
            send(&enforced, "POST", "/health", None).await,
            StatusCode::UNAUTHORIZED,
            "{name}"
        );
        assert_eq!(
            status(&enforced, "/health/ready", None).await,
            StatusCode::UNAUTHORIZED,
            "{name}"
        );
    }

    std::env::set_var("MOCKFORGE_ENFORCE_AUTH", "false");
    let open =
        served_app(write_spec(dir.path(), "open.json", serde_json::json!([{ "Key": [] }]))).await;
    assert_eq!(status(&open, "/configured", None).await, StatusCode::OK);
    assert_eq!(send(&open, "POST", "/health", None).await, StatusCode::OK);
}
