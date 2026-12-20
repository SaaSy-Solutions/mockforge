//! Per-deployment HTTP response routers, with no public backend origin.

use crate::models::HostedMock;
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::Instant,
};
use tower::ServiceExt;
use uuid::Uuid;

const MAX_CACHED_DEPLOYMENTS: usize = 128;
const MAX_CONFIG_BYTES: usize = 1024 * 1024;
const MAX_ROUTES: usize = 256;

struct Cached {
    revision: DateTime<Utc>,
    router: Router,
    used: Instant,
}

static ROUTERS: LazyLock<Mutex<HashMap<(Uuid, Uuid), Cached>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

// Bound buffering and configured delays across all locally hosted requests.
static IN_FLIGHT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(64);

pub(crate) fn is_local(deployment: &HostedMock) -> bool {
    deployment.metadata_json.get("hosting_backend").and_then(|v| v.as_str()) == Some("multitenant")
}

pub(crate) fn validate_spec(
    spec: &mockforge_openapi::OpenApiSpec,
    config: &serde_json::Value,
) -> Result<(), String> {
    let document = serde_json::to_value(&spec.spec).map_err(|_| "Invalid OpenAPI document")?;
    super::spec_budget::validate_document_resources(&document)?;
    let paths = spec.all_paths_and_operations();
    let count: usize = paths.values().map(|ops| ops.len()).sum();
    let configured: mockforge_core::config::ServerConfig =
        serde_json::from_value(config.clone()).map_err(|e| e.to_string())?;
    if count + configured.routes.len() > MAX_ROUTES {
        return Err("Hosted mock configuration exceeds 256 operations".into());
    }
    // Reuse the CLI engine's path/method validation before Axum registration.
    // This catches conflicting parameter templates and configured overrides.
    let mut routes = configured.routes;
    for (path, operations) in paths {
        for method in operations.keys() {
            routes.push(mockforge_core::config::RouteConfig {
                path: path.clone(),
                method: method.to_uppercase(),
                request: None,
                response: mockforge_core::config::RouteResponseConfig {
                    status: 200,
                    headers: HashMap::new(),
                    body: None,
                },
                fault_injection: None,
                latency: None,
            });
        }
    }
    let _router = mockforge_http::configured_routes::build_configured_routes_router(routes, false)?;
    Ok(())
}

/// Compile persisted configuration before marking a local deployment active.
pub(crate) fn prepare(deployment: &HostedMock) -> Result<Router, String> {
    let mut cache =
        ROUTERS.lock().map_err(|_| "Hosted response cache is unavailable".to_string())?;
    let key = (deployment.org_id, deployment.id);
    if let Some(cached) = cache.get_mut(&key).filter(|c| c.revision == deployment.updated_at) {
        cached.used = Instant::now();
        return Ok(cached.router.clone());
    }
    let spec = snapshot_spec(deployment)?;
    let config = bounded_config(&deployment.config_json)?;
    let router = build_router(config, spec, deployment.enforce_auth)?;
    cache_router(&mut cache, key, deployment.updated_at, router.clone());
    Ok(router)
}

/// The deployed OpenAPI snapshot, only if it matches the configured source.
fn snapshot_spec(
    deployment: &HostedMock,
) -> Result<Option<mockforge_openapi::OpenApiSpec>, String> {
    let Some(source) = deployment.openapi_spec_url.as_deref() else {
        return Ok(None);
    };
    let fingerprint = deployment
        .metadata_json
        .get("runtime_openapi_source_sha256")
        .and_then(|v| v.as_str());
    if fingerprint != Some(super::spec_source::fingerprint(source).as_str()) {
        return Err(
            "OpenAPI specification must be refreshed by deploying this configuration".into()
        );
    }
    let document = deployment
        .metadata_json
        .get("runtime_openapi")
        .ok_or_else(|| "OpenAPI specification snapshot is missing".to_string())?;
    let spec = mockforge_openapi::OpenApiSpec::from_json(document.clone())
        .map_err(|_| "Invalid OpenAPI specification".to_string())?;
    validate_spec(&spec, &deployment.config_json)?;
    Ok(Some(spec))
}

/// Parse the persisted configuration within the shared runtime's limits.
fn bounded_config(
    config_json: &serde_json::Value,
) -> Result<mockforge_core::config::ServerConfig, String> {
    let encoded = serde_json::to_vec(config_json).map_err(|e| e.to_string())?;
    if encoded.len() > MAX_CONFIG_BYTES {
        return Err("Hosted mock configuration exceeds 1 MiB".into());
    }
    let config: mockforge_core::config::ServerConfig =
        serde_json::from_slice(&encoded).map_err(|e| e.to_string())?;
    if config.routes.len() > MAX_ROUTES {
        return Err("Hosted mock configuration exceeds 256 routes".into());
    }
    let sets_cookie = config
        .routes
        .iter()
        .flat_map(|route| route.response.headers.keys())
        .any(|name| name.eq_ignore_ascii_case("set-cookie"));
    if sets_cookie {
        return Err("Cookie-setting responses require an isolated deployment provider.".into());
    }
    Ok(config)
}

/// Configured routes plus spec routes, with default health and root routes.
/// Does not inherit process environment, global management APIs or provider
/// keys: this shared engine serves only this deployment's configured routes.
fn build_router(
    config: mockforge_core::config::ServerConfig,
    spec: Option<mockforge_openapi::OpenApiSpec>,
    enforce_auth: bool,
) -> Result<Router, String> {
    let routes_empty = config.routes.is_empty() && spec.is_none();
    let has_health = config.routes.iter().any(|r| r.path == "/health/live")
        || spec
            .as_ref()
            .is_some_and(|spec| spec.all_paths_and_operations().contains_key("/health/live"));
    let mut router =
        mockforge_http::configured_routes::build_configured_routes_router(config.routes, false)?;
    if let Some(spec) = spec {
        router = router.merge(
            mockforge_openapi::openapi_routes::OpenApiRouteRegistry::new_with_options(
                spec,
                mockforge_openapi::openapi_routes::ValidationOptions::default(),
            )
            .build_hosted_router_with_auth(enforce_auth),
        );
    }
    if !has_health {
        router = router
            .route("/health/live", get(|| async { Json(serde_json::json!({"status":"healthy"})) }));
    }
    if routes_empty {
        router = router.route(
            "/",
            get(|| async { Json(serde_json::json!({"message":"MockForge hosted mock is ready"})) }),
        );
    }
    Ok(router)
}

/// Insert a compiled router, evicting the least recently used deployment at capacity.
fn cache_router(
    cache: &mut HashMap<(Uuid, Uuid), Cached>,
    key: (Uuid, Uuid),
    revision: DateTime<Utc>,
    router: Router,
) {
    if cache.len() >= MAX_CACHED_DEPLOYMENTS && !cache.contains_key(&key) {
        if let Some(oldest) = cache.iter().min_by_key(|(_, value)| value.used).map(|(key, _)| *key)
        {
            cache.remove(&oldest);
        }
    }
    cache.insert(
        key,
        Cached {
            revision,
            router,
            used: Instant::now(),
        },
    );
}

pub(crate) async fn serve(
    pool: &PgPool,
    deployment: &HostedMock,
    method: Method,
    path: &str,
    query: Option<&str>,
    headers: HeaderMap,
    body: Body,
    max_body_bytes: usize,
) -> Result<Response, StatusCode> {
    let _permit = IN_FLIGHT.try_acquire().map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let router = prepare(deployment).map_err(|error| {
        tracing::warn!(deployment_id = %deployment.id, %error, "Hosted response configuration is invalid");
        StatusCode::SERVICE_UNAVAILABLE
    })?;
    let dispatch = async {
        let body = to_bytes(body, max_body_bytes)
            .await
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        if deployment.stateful {
            if let Some(spec) =
                snapshot_spec(deployment).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            {
                let spec = std::sync::Arc::new(spec);
                if let Some(target) = infer_stateful_target(&spec, &method, path) {
                    let mut response =
                        stateful_or_unauthorized(pool, deployment, target, &headers, query, &body)
                            .await?;
                    harden_response_headers(response.headers_mut());
                    return Ok(response);
                }
            }
        }
        let uri = match query {
            Some(query) => format!("{path}?{query}"),
            None => path.to_string(),
        };
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body))
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        *request.headers_mut() = headers;
        let mut response =
            router.oneshot(request).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        harden_response_headers(response.headers_mut());
        Ok(response)
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), dispatch)
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
}

/// A request the stateful CRUD layer answers: the collection, the item id from
/// the path (if any), the lowercase method, and the spec route it matched.
struct StatefulTarget {
    collection: String,
    item_id: Option<String>,
    method: String,
    route: mockforge_openapi::OpenApiRoute,
}

fn infer_stateful_target(
    spec: &std::sync::Arc<mockforge_openapi::OpenApiSpec>,
    method: &Method,
    path: &str,
) -> Option<StatefulTarget> {
    let parts: Vec<_> = path.trim_matches('/').split('/').collect();
    if parts.is_empty() || parts[0].is_empty() || parts.len() > 2 {
        return None;
    }
    let collection = parts[0].to_string();
    let operation_method = method.as_str().to_ascii_lowercase();
    if !matches!(operation_method.as_str(), "get" | "post" | "put" | "patch" | "delete") {
        return None;
    }
    let paths = spec.all_paths_and_operations();
    let (template, operation) = paths.into_iter().find_map(|(template, mut ops)| {
        let template_parts: Vec<_> = template.trim_matches('/').split('/').collect();
        let fits = template_parts.len() == parts.len()
            && template_parts[0] == collection
            && (parts.len() == 1 || template_parts[1].starts_with('{'));
        if !fits {
            return None;
        }
        ops.remove(&operation_method.to_ascii_uppercase())
            .map(|operation| (template, operation))
    })?;
    Some(StatefulTarget {
        collection,
        item_id: parts.get(1).map(|id| id.to_string()),
        route: mockforge_openapi::OpenApiRoute::new(
            operation_method.to_ascii_uppercase(),
            template,
            operation,
            spec.clone(),
        ),
        method: operation_method,
    })
}

/// Stateful requests skip the generated router, so they enforce the declared
/// credentials themselves (#1921) before touching any stored state.
async fn stateful_or_unauthorized(
    pool: &PgPool,
    deployment: &HostedMock,
    target: StatefulTarget,
    headers: &HeaderMap,
    query: Option<&str>,
    body: &[u8],
) -> Result<Response, StatusCode> {
    if deployment.enforce_auth {
        if let Some(response) = mockforge_openapi::openapi_routes::missing_credentials_response(
            &target.route,
            headers,
            query,
        ) {
            return Ok(response);
        }
    }
    let payload = serde_json::from_slice(body).unwrap_or(serde_json::Value::Null);
    if matches!(target.method.as_str(), "post" | "put" | "patch") && !payload.is_object() {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "request body must be a JSON object"})),
        )
            .into_response());
    }
    stateful_response(
        pool,
        deployment,
        &target.collection,
        target.item_id.as_deref(),
        target.method,
        payload,
    )
    .await
}

fn merge_patch(stored: &mut serde_json::Value, patch: &serde_json::Value) {
    if let (Some(base), Some(changes)) = (stored.as_object_mut(), patch.as_object()) {
        for (key, value) in changes {
            base.insert(key.clone(), value.clone());
        }
    }
}

async fn stateful_response(
    pool: &PgPool,
    deployment: &HostedMock,
    collection: &str,
    path_id: Option<&str>,
    method: String,
    mut body: serde_json::Value,
) -> Result<Response, StatusCode> {
    let org_id = deployment.org_id;
    let deployment_id = deployment.id;
    let result = crate::store::with_org_context(pool, org_id, move |tx| Box::pin(async move {
        let plan: String = sqlx::query_scalar("SELECT plan FROM organizations WHERE id=$1")
            .bind(org_id).fetch_one(&mut **tx).await?;
        let limit = match plan.as_str() { "team" => 10_000_i64, "pro" => 1_000_i64, _ => 100_i64 };
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))").bind(deployment_id.to_string()).execute(&mut **tx).await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hosted_mock_state WHERE deployment_id=$1").bind(deployment_id).fetch_one(&mut **tx).await?;
        let id = path_id.map(str::to_owned).or_else(|| body.get("id").and_then(serde_json::Value::as_str).map(str::to_owned)).unwrap_or_else(|| Uuid::new_v4().to_string());
        match method.as_str() {
            "get" if path_id.is_none() => {
                let rows: Vec<serde_json::Value> = sqlx::query_scalar("SELECT body FROM hosted_mock_state WHERE deployment_id=$1 AND collection=$2 ORDER BY created_at").bind(deployment_id).bind(collection).fetch_all(&mut **tx).await?;
                Ok((200, serde_json::Value::Array(rows)))
            }
            "get" => {
                let row = sqlx::query_scalar("SELECT body FROM hosted_mock_state WHERE deployment_id=$1 AND collection=$2 AND item_id=$3").bind(deployment_id).bind(collection).bind(&id).fetch_optional(&mut **tx).await?;
                Ok(row.map(|v| (200, v)).unwrap_or((404, serde_json::json!({"error":"not found"}))))
            }
            "post" => {
                if count >= limit { return Ok((507, serde_json::json!({"error":"state row limit exceeded"}))); }
                let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM hosted_mock_state WHERE deployment_id=$1 AND collection=$2 AND item_id=$3)").bind(deployment_id).bind(collection).bind(&id).fetch_one(&mut **tx).await?;
                if exists { return Ok((409, serde_json::json!({"error":"duplicate id"}))); }
                if let Some(object) = body.as_object_mut() { object.insert("id".to_string(), id.clone().into()); }
                sqlx::query("INSERT INTO hosted_mock_state(deployment_id,org_id,collection,item_id,body) VALUES($1,$2,$3,$4,$5)").bind(deployment_id).bind(org_id).bind(collection).bind(&id).bind(&body).execute(&mut **tx).await?;
                Ok((201, body))
            }
            "put" | "patch" => {
                let existing: Option<serde_json::Value> = sqlx::query_scalar("SELECT body FROM hosted_mock_state WHERE deployment_id=$1 AND collection=$2 AND item_id=$3 FOR UPDATE").bind(deployment_id).bind(collection).bind(&id).fetch_optional(&mut **tx).await?;
                let Some(mut stored) = existing else { return Ok((404, serde_json::json!({"error":"not found"}))); };
                if method == "patch" { merge_patch(&mut stored, &body); } else { stored = body; }
                if let Some(object) = stored.as_object_mut() { object.insert("id".to_string(), id.clone().into()); }
                sqlx::query("UPDATE hosted_mock_state SET body=$4, updated_at=NOW() WHERE deployment_id=$1 AND collection=$2 AND item_id=$3").bind(deployment_id).bind(collection).bind(&id).bind(&stored).execute(&mut **tx).await?;
                Ok((200, stored))
            }
            "delete" => {
                let deleted = sqlx::query("DELETE FROM hosted_mock_state WHERE deployment_id=$1 AND collection=$2 AND item_id=$3").bind(deployment_id).bind(collection).bind(&id).execute(&mut **tx).await?.rows_affected() > 0;
                Ok(if deleted { (204, serde_json::Value::Null) } else { (404, serde_json::json!({"error":"not found"})) })
            }
            _ => Ok((405, serde_json::json!({"error":"method not allowed"}))),
        }
    })).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let (status, value) = result;
    let mut response = if status == 204 {
        StatusCode::NO_CONTENT.into_response()
    } else {
        (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(value),
        )
            .into_response()
    };
    if status == 201 {
        *response.status_mut() = StatusCode::CREATED;
    }
    Ok(response)
}

#[cfg(test)]
mod stateful_tests {
    use super::*;

    #[test]
    fn infers_only_collection_and_item_paths_from_spec() {
        let spec = std::sync::Arc::new(mockforge_openapi::OpenApiSpec::from_json(serde_json::json!({
            "openapi":"3.0.0", "info":{"title":"test","version":"1"}, "paths":{
                "/claims":{"get":{"responses":{"200":{"description":"ok"}}},"post":{"responses":{"201":{"description":"created"}}}},
                "/claims/{claimId}":{"get":{"responses":{"200":{"description":"ok"}}}}
            }
        })).unwrap());
        let create = infer_stateful_target(&spec, &Method::POST, "/claims").unwrap();
        assert_eq!(
            (create.collection.as_str(), create.item_id, create.method.as_str()),
            ("claims", None, "post")
        );
        let read = infer_stateful_target(&spec, &Method::GET, "/claims/c-1").unwrap();
        assert_eq!(
            (read.collection.as_str(), read.item_id.as_deref(), read.route.path.as_str()),
            ("claims", Some("c-1"), "/claims/{claimId}")
        );
        assert!(infer_stateful_target(&spec, &Method::DELETE, "/claims/c-1").is_none());
        assert!(infer_stateful_target(&spec, &Method::GET, "/claims/c-1/extra").is_none());
        assert!(infer_stateful_target(&spec, &Method::GET, "/other").is_none());
    }

    fn secured_claims_spec() -> std::sync::Arc<mockforge_openapi::OpenApiSpec> {
        std::sync::Arc::new(
            mockforge_openapi::OpenApiSpec::from_json(serde_json::json!({
                "openapi":"3.0.0", "info":{"title":"test","version":"1"},
                "components":{"securitySchemes":{"bearer":{"type":"http","scheme":"bearer"}}},
                "security":[{"bearer":[]}],
                "paths":{"/claims":{"post":{"responses":{"201":{"description":"created"}}}}}
            }))
            .unwrap(),
        )
    }

    // The pool is lazy and points nowhere: any query would fail with 500, so a
    // 401 proves the credential check runs before stored state is touched.
    fn unreachable_pool() -> PgPool {
        PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap()
    }

    #[tokio::test]
    async fn stateful_writes_require_declared_credentials_when_enforced() {
        let mut deployment =
            crate::deployment::cloudflare::tests::deployment(&["http"], serde_json::json!({}));
        deployment.stateful = true;
        deployment.enforce_auth = true;
        let spec = secured_claims_spec();
        let target = infer_stateful_target(&spec, &Method::POST, "/claims").unwrap();
        let response = stateful_or_unauthorized(
            &unreachable_pool(),
            &deployment,
            target,
            &HeaderMap::new(),
            None,
            br#"{"id":"c1"}"#,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn stateful_writes_reject_non_object_bodies() {
        let mut deployment =
            crate::deployment::cloudflare::tests::deployment(&["http"], serde_json::json!({}));
        deployment.stateful = true;
        deployment.enforce_auth = false;
        let spec = secured_claims_spec();
        let target = infer_stateful_target(&spec, &Method::POST, "/claims").unwrap();
        let response = stateful_or_unauthorized(
            &unreachable_pool(),
            &deployment,
            target,
            &HeaderMap::new(),
            None,
            b"[1,2]",
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL with NOBYPASSRLS runtime role"]
    async fn stateful_crud_round_trip_duplicate_and_cap() {
        let db = crate::database::Database::connect(
            &std::env::var("TEST_DATABASE_URL").expect("owned DB required"),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        let tag = Uuid::new_v4().simple().to_string();
        let owner = Uuid::new_v4();
        let org = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,username,email,password_hash) VALUES($1,$2,$3,'disabled-test-login')")
            .bind(owner).bind(&tag).bind(format!("{tag}@example.invalid")).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO organizations(id,name,slug,owner_id,plan) VALUES($1,'State fixture',$2,$3,'free')")
            .bind(org).bind(&tag).bind(owner).execute(db.pool()).await.unwrap();
        let mut deployment =
            crate::deployment::cloudflare::tests::deployment(&["http"], serde_json::json!({}));
        deployment.org_id = org;
        deployment.stateful = true;
        sqlx::query("INSERT INTO hosted_mocks(id,org_id,name,slug,config_json,status,stateful) VALUES($1,$2,'State fixture',$3,'{}','active',true)")
            .bind(deployment.id).bind(org).bind(&tag).execute(db.pool()).await.unwrap();
        let pool = db.runtime_pool();
        let call = |method: &str, id: Option<&'static str>, body: serde_json::Value| {
            stateful_response(pool, &deployment, "claims", id, method.to_string(), body)
        };
        let status = |r: Response| r.status().as_u16();

        assert_eq!(
            status(call("post", None, serde_json::json!({"id":"c1","title":"a"})).await.unwrap()),
            201
        );
        assert_eq!(status(call("post", None, serde_json::json!({"id":"c1"})).await.unwrap()), 409);
        assert_eq!(status(call("get", Some("c1"), serde_json::Value::Null).await.unwrap()), 200);
        assert_eq!(
            status(call("patch", Some("c1"), serde_json::json!({"title":"b"})).await.unwrap()),
            200
        );
        let stored: serde_json::Value = sqlx::query_scalar(
            "SELECT body FROM hosted_mock_state WHERE deployment_id=$1 AND item_id='c1'",
        )
        .bind(deployment.id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(stored, serde_json::json!({"id":"c1","title":"b"}));
        assert_eq!(status(call("delete", Some("c1"), serde_json::Value::Null).await.unwrap()), 204);
        assert_eq!(status(call("get", Some("c1"), serde_json::Value::Null).await.unwrap()), 404);

        for i in 0..100 {
            sqlx::query("INSERT INTO hosted_mock_state(deployment_id,org_id,collection,item_id,body) VALUES($1,$2,'claims',$3,'{}')")
                .bind(deployment.id).bind(org).bind(format!("fill-{i}")).execute(db.pool()).await.unwrap();
        }
        assert_eq!(
            status(call("post", None, serde_json::json!({"id":"over"})).await.unwrap()),
            507
        );
    }

    #[test]
    fn patch_shallow_merges_json_objects() {
        let mut stored = serde_json::json!({"id":"c1","nested":{"old":true},"title":"old"});
        merge_patch(&mut stored, &serde_json::json!({"title":"new","nested":{"new":true}}));
        assert_eq!(stored, serde_json::json!({"id":"c1","nested":{"new":true},"title":"new"}));
    }
}

/// The path gateway shares the registry origin. Customer-controlled content
/// must not execute with its browser credentials or override this document
/// sandbox, even when it supplies an HTML content type. JSON bodies have a
/// known actual length, so customer-supplied framing must not truncate
/// responses or inflate metered egress.
fn harden_response_headers(headers: &mut HeaderMap) {
    use axum::http::HeaderValue;
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static("sandbox; default-src 'none'; frame-ancestors 'none'"),
    );
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    for name in [
        "set-cookie",
        "content-length",
        "transfer-encoding",
        "connection",
        "upgrade",
        "keep-alive",
        "trailer",
    ] {
        headers.remove(name);
    }
}
