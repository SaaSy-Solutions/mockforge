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
    body_limit: usize,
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
    let overlay_entries = super::validation_overlay::entries_from_config(config)?;
    if !overlay_entries.is_empty() {
        let raw_document = spec.raw_document.as_ref().ok_or_else(|| {
            "validation overlay requires the original OpenAPI document".to_string()
        })?;
        super::validation_overlay::validate_entries(&overlay_entries, raw_document)?;
    }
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
pub(crate) fn validate(deployment: &HostedMock) -> Result<(), String> {
    let spec = snapshot_spec(deployment)?;
    let config = bounded_config(&deployment.config_json)?;
    let overlay_entries = super::validation_overlay::entries_from_config(&deployment.config_json)?;
    let _ = build_router_with_validation_overlay(
        config,
        spec,
        deployment.enforce_auth,
        &HashMap::new(),
        &overlay_entries,
        usize::MAX,
    )?;
    Ok(())
}

/// The deployment's response router, compiled with its current webhook secrets.
pub(crate) async fn prepare(
    pool: &PgPool,
    deployment: &HostedMock,
    max_body_bytes: usize,
) -> Result<Router, String> {
    let key = (deployment.org_id, deployment.id);
    {
        let mut cache =
            ROUTERS.lock().map_err(|_| "Hosted response cache is unavailable".to_string())?;
        if let Some(cached) = cache
            .get_mut(&key)
            .filter(|c| c.revision == deployment.updated_at && c.body_limit == max_body_bytes)
        {
            cached.used = Instant::now();
            return Ok(cached.router.clone());
        }
    }
    let spec = snapshot_spec(deployment)?;
    let webhook_secrets = match spec.as_ref().is_some_and(carries_webhook_receiver) {
        true => load_webhook_secrets(pool, deployment).await?,
        false => HashMap::new(),
    };
    let config = bounded_config(&deployment.config_json)?;
    let overlay_entries = super::validation_overlay::entries_from_config(&deployment.config_json)?;
    let router = build_router_with_validation_overlay(
        config,
        spec,
        deployment.enforce_auth,
        &webhook_secrets,
        &overlay_entries,
        max_body_bytes,
    )?;
    let mut cache =
        ROUTERS.lock().map_err(|_| "Hosted response cache is unavailable".to_string())?;
    cache_router(&mut cache, key, deployment.updated_at, max_body_bytes, router.clone());
    Ok(router)
}

/// Drop a compiled router when deployment-scoped input outside `hosted_mocks` changes.
pub(crate) fn invalidate(org_id: Uuid, deployment_id: Uuid) {
    let mut cache = ROUTERS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.remove(&(org_id, deployment_id));
}

/// Whether the specification declares any inbound webhook receiver.
fn carries_webhook_receiver(spec: &mockforge_openapi::OpenApiSpec) -> bool {
    spec.raw_document
        .as_ref()
        .and_then(|document| document.get("paths"))
        .and_then(serde_json::Value::as_object)
        .is_some_and(|paths| {
            paths.values().filter_map(serde_json::Value::as_object).any(|item| {
                item.values().any(|operation| {
                    operation
                        .get(mockforge_http::webhook_receiver::VERIFY_WEBHOOK_EXTENSION)
                        .is_some()
                })
            })
        })
}

/// The deployment's decrypted webhook secrets, keyed by the name the extension uses.
async fn load_webhook_secrets(
    pool: &PgPool,
    deployment: &HostedMock,
) -> Result<HashMap<String, String>, String> {
    let org_id = deployment.org_id;
    let deployment_id = deployment.id;
    let rows = crate::store::with_org_context(pool, org_id, move |tx| {
        Box::pin(async move {
            let rows = sqlx::query_as::<_, (String, String)>(
                "SELECT name, secret_encrypted FROM hosted_mock_webhook_secrets \
                 WHERE deployment_id = $1 AND org_id = $2",
            )
            .bind(deployment_id)
            .bind(org_id)
            .fetch_all(&mut **tx)
            .await?;
            Ok(rows)
        })
    })
    .await
    .map_err(|error| {
        tracing::warn!(deployment_id = %deployment.id, %error, "Hosted webhook secrets could not be read");
        "Hosted webhook secrets are unavailable".to_string()
    })?;
    let mut secrets = HashMap::new();
    for (name, encrypted) in rows {
        match crate::secret_crypto::decrypt_api_key(&encrypted) {
            Ok(secret) => {
                secrets.insert(name, secret);
            }
            Err(_) => {
                // A secret that cannot be decrypted is treated as absent, so
                // verification fails closed without making the rest of the
                // deployment unavailable. Never log either stored form.
                tracing::warn!(
                    deployment_id = %deployment.id,
                    secret_name = %name,
                    "Hosted webhook secret could not be decrypted"
                );
            }
        }
    }
    Ok(secrets)
}

/// Rewrite hosted webhook secret references in a runtime copy of the spec.
///
/// Locally the extension's `secret` is the value itself. A hosted mock must
/// not persist signing secrets inside its spec snapshot, so there the field
/// names a row in `hosted_mock_webhook_secrets`. Missing names get a random
/// value for this router alone: verification then fails closed rather than
/// silently accepting deliveries or using a guessable shared fallback.
fn spec_with_webhook_secrets(
    spec: &mockforge_openapi::OpenApiSpec,
    secrets: &HashMap<String, String>,
) -> Result<Option<mockforge_openapi::OpenApiSpec>, String> {
    let Some(mut document) = spec.raw_document.clone() else {
        return Ok(None);
    };
    let extension_name = mockforge_http::webhook_receiver::VERIFY_WEBHOOK_EXTENSION;
    let mut any_receiver = false;
    if let Some(paths) = document.get_mut("paths").and_then(serde_json::Value::as_object_mut) {
        for item in paths.values_mut() {
            let Some(operations) = item.as_object_mut() else {
                continue;
            };
            for operation in operations.values_mut() {
                if operation.get(extension_name).is_none() {
                    continue;
                }
                any_receiver = true;
                let reference = operation
                    .get(extension_name)
                    .and_then(|extension| extension.get("secret"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                if let Some(reference) = reference {
                    let secret = secrets
                        .get(reference.as_str())
                        .cloned()
                        .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
                    if let Some(extension) =
                        operation.get_mut(extension_name).and_then(serde_json::Value::as_object_mut)
                    {
                        extension.insert("secret".to_string(), serde_json::Value::String(secret));
                    }
                }
            }
        }
    }
    if !any_receiver {
        return Ok(None);
    }
    mockforge_openapi::OpenApiSpec::from_json(document)
        .map(Some)
        .map_err(|error| format!("Hosted webhook receiver specification is invalid: {error}"))
}

/// The deployed OpenAPI snapshot, only if it matches the configured source.
fn snapshot_spec(
    deployment: &HostedMock,
) -> Result<Option<mockforge_openapi::OpenApiSpec>, String> {
    let spec = parsed_snapshot(deployment)?;
    if let Some(spec) = spec.as_ref() {
        validate_spec(spec, &deployment.config_json)?;
    }
    Ok(spec)
}

/// Whether turning auth on protects anything (#1981): auth is on and the spec
/// snapshot this deployment serves declares a credential, by the same rule
/// the runtime applies to configured routes. False with no spec, no scheme,
/// top-level `security: []`, or no current snapshot (not yet deployed, or
/// the source changed since).
pub(crate) fn auth_effective(deployment: &HostedMock) -> bool {
    deployment.enforce_auth
        && parsed_snapshot(deployment).ok().flatten().is_some_and(|spec| {
            mockforge_openapi::openapi_routes::declared_credentials(&spec).is_some()
        })
}

/// The parsed snapshot for the configured source, without compiling routes.
fn parsed_snapshot(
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
    webhook_secrets: &HashMap<String, String>,
    webhook_body_limit: usize,
) -> Result<Router, String> {
    build_router_with_validation_overlay(
        config,
        spec,
        enforce_auth,
        webhook_secrets,
        &[],
        webhook_body_limit,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_router_with_validation_overlay(
    config: mockforge_core::config::ServerConfig,
    spec: Option<mockforge_openapi::OpenApiSpec>,
    enforce_auth: bool,
    webhook_secrets: &HashMap<String, String>,
    validation_overlay: &[super::validation_overlay::ValidationOverlayEntry],
    webhook_body_limit: usize,
) -> Result<Router, String> {
    let routes_empty = config.routes.is_empty() && spec.is_none();
    let has_health = config.routes.iter().any(|r| r.path == "/health/live")
        || spec
            .as_ref()
            .is_some_and(|spec| spec.all_paths_and_operations().contains_key("/health/live"));
    let mut router =
        mockforge_http::configured_routes::build_configured_routes_router(config.routes, false)?;
    // Configured routes have no operation security of their own, so when auth
    // is enforced they require the spec's declared credentials (#1981). GET
    // and HEAD of the platform's probe path stay open.
    if let (true, Some(spec)) = (enforce_auth, spec.as_ref()) {
        router = mockforge_openapi::openapi_routes::require_declared_credentials(
            router,
            std::sync::Arc::new(spec.clone()),
        );
    }
    if let Some(spec) = spec {
        let spec =
            super::validation_overlay::spec_with_validation_overlay(&spec, validation_overlay)?
                .unwrap_or(spec);
        let receiver_spec = spec_with_webhook_secrets(&spec, webhook_secrets)?;
        let served_spec = receiver_spec.unwrap_or_else(|| spec.clone());
        let receivers = mockforge_http::webhook_receiver::Receivers::from_spec(&served_spec)?;
        let registry = mockforge_openapi::openapi_routes::OpenApiRouteRegistry::new_with_options(
            served_spec,
            mockforge_openapi::openapi_routes::ValidationOptions::default(),
        );
        let spec_router = registry.build_hosted_router_with_auth(enforce_auth);
        let spec_router = match receivers {
            Some(receivers) => {
                spec_router.layer(receivers.layer_with_body_limit(webhook_body_limit))
            }
            None => spec_router,
        };
        router = router.merge(spec_router);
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
    body_limit: usize,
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
            body_limit,
            router,
            used: Instant::now(),
        },
    );
}

#[allow(clippy::too_many_arguments)]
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
    let router = prepare(pool, deployment, max_body_bytes).await.map_err(|error| {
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

/// Answer a platform probe from the deployment's own router, in this process.
///
/// The health checker used to request `/mocks/{org}/{slug}/health/live` like
/// any customer, and that route admits, meters and records every request, so
/// an idle Free mock spent its monthly allowance on the platform's own checks
/// (#1941). A probe dispatched here never crosses the public route: no quota
/// admission, usage counter, rate bucket or request capture sees it.
///
/// `Err(TOO_MANY_REQUESTS)` means the shared runtime was full, so the probe
/// did not reach the deployment and says nothing about it.
pub(crate) async fn probe(
    runtime: &PgPool,
    deployment: &HostedMock,
    path: &str,
    max_body_bytes: usize,
) -> Result<Response, StatusCode> {
    serve(
        runtime,
        deployment,
        Method::GET,
        path,
        None,
        HeaderMap::new(),
        Body::empty(),
        max_body_bytes,
    )
    .await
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
mod webhook_tests {
    use super::*;
    use axum::http::Request as HttpRequest;
    use hmac::{Hmac, Mac};
    use mockforge_core::config::ServerConfig;
    use sha2::Sha256;

    const SECRET: &str = "hosted github secret";
    const EVENT: &str = r#"{"type":"ping"}"#;

    fn github_signature(secret: &str, body: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
    }

    fn receiver_spec() -> mockforge_openapi::OpenApiSpec {
        mockforge_openapi::OpenApiSpec::from_json(serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Hosted webhooks", "version": "1" },
            "paths": {
                "/webhooks/github": {
                    "post": {
                        "requestBody": {
                            "required": true,
                            "content": { "application/json": { "schema": { "type": "object" } } }
                        },
                        "responses": {
                            "200": {
                                "description": "taken",
                                "content": { "application/json": { "example": { "received": true } } }
                            }
                        },
                        "x-mockforge-verify-webhook": {
                            "provider": "github",
                            "secret": "github",
                            "verify": true
                        }
                    }
                }
            }
        }))
        .unwrap()
    }

    async fn post_webhook(router: &Router, signature: Option<String>) -> StatusCode {
        let mut request = HttpRequest::builder()
            .method("POST")
            .uri("/webhooks/github")
            .header("content-type", "application/json");
        if let Some(signature) = signature {
            request = request.header("X-Hub-Signature-256", signature);
        }
        router
            .clone()
            .oneshot(request.body(Body::from(EVENT)).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn hosted_router_refuses_a_wrong_webhook_signature_and_accepts_the_providers_hmac() {
        let secrets = HashMap::from([("github".to_string(), SECRET.to_string())]);
        let router =
            build_router(ServerConfig::default(), Some(receiver_spec()), false, &secrets, 1024)
                .unwrap();

        assert_eq!(
            post_webhook(&router, Some(github_signature("the wrong secret", EVENT))).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post_webhook(&router, Some(github_signature(SECRET, EVENT))).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn hosted_router_caps_webhook_verification_reads_at_the_deployments_body_limit() {
        let secrets = HashMap::from([("github".to_string(), SECRET.to_string())]);
        let router =
            build_router(ServerConfig::default(), Some(receiver_spec()), false, &secrets, 8)
                .unwrap();

        assert_eq!(
            post_webhook(&router, Some(github_signature(SECRET, EVENT))).await,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }
}
#[cfg(test)]
mod validation_overlay_tests {
    use super::*;
    use axum::http::Request as HttpRequest;
    use mockforge_core::config::ServerConfig;

    fn vendor_spec() -> mockforge_openapi::OpenApiSpec {
        mockforge_openapi::OpenApiSpec::from_json(serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Vendor errata", "version": "1" },
            "components": {
                "schemas": {
                    "Claim": {
                        "type": "object",
                        "required": ["status", "created"],
                        "properties": {
                            "status": {
                                "type": "string",
                                "enum": ["open", "closed"]
                            },
                            "created": {
                                "type": "string",
                                "format": "date-time"
                            }
                        }
                    }
                }
            },
            "paths": {
                "/claims": {
                    "post": {
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/json": {
                                    "schema": {"$ref": "#/components/schemas/Claim"}
                                }
                            }
                        },
                        "responses": {
                            "200": {
                                "description": "accepted",
                                "content": {
                                    "application/json": {
                                        "example": {"accepted": true}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }))
        .unwrap()
    }

    fn entries(
        value: serde_json::Value,
    ) -> Vec<super::super::validation_overlay::ValidationOverlayEntry> {
        serde_json::from_value(value).unwrap()
    }

    async fn post_claim(router: &Router, body: serde_json::Value) -> StatusCode {
        router
            .clone()
            .oneshot(
                HttpRequest::builder()
                    .method("POST")
                    .uri("/claims")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn validation_overlay_accepts_a_vendor_enum_value_without_disabling_validation() {
        let spec = vendor_spec();
        let plain_router =
            build_router(ServerConfig::default(), Some(spec.clone()), false, &HashMap::new(), 1024)
                .unwrap();
        let errata = serde_json::json!({"status": "delinquent", "created": "2026-01-01T00:00:00Z"});
        assert!(post_claim(&plain_router, errata.clone()).await.is_client_error());

        let overlay = entries(serde_json::json!([
            {"schema": "Claim", "property": "status", "add_enum": ["delinquent"]}
        ]));
        let overlaid_router = build_router_with_validation_overlay(
            ServerConfig::default(),
            Some(spec),
            false,
            &HashMap::new(),
            &overlay,
            1024,
        )
        .unwrap();
        assert_eq!(post_claim(&overlaid_router, errata).await, StatusCode::OK);
        let still_invalid =
            serde_json::json!({"status": "fabricated", "created": "2026-01-01T00:00:00Z"});
        assert!(post_claim(&overlaid_router, still_invalid).await.is_client_error());
    }

    #[tokio::test]
    async fn validation_overlay_relaxes_one_vendor_date_time_format() {
        let spec = vendor_spec();
        let plain_router =
            build_router(ServerConfig::default(), Some(spec.clone()), false, &HashMap::new(), 1024)
                .unwrap();
        let errata = serde_json::json!({"status": "open", "created": "2026-01-01"});
        assert!(post_claim(&plain_router, errata.clone()).await.is_client_error());

        let overlay = entries(serde_json::json!([
            {"schema": "Claim", "property": "created", "relax_format": true}
        ]));
        let overlaid_router = build_router_with_validation_overlay(
            ServerConfig::default(),
            Some(spec),
            false,
            &HashMap::new(),
            &overlay,
            1024,
        )
        .unwrap();
        assert_eq!(post_claim(&overlaid_router, errata).await, StatusCode::OK);
    }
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

#[cfg(test)]
mod probe_tests {
    use super::*;

    fn hosted() -> HostedMock {
        let mut deployment =
            crate::deployment::cloudflare::tests::deployment(&["http"], serde_json::json!({}));
        deployment.metadata_json = serde_json::json!({ "hosting_backend": "multitenant" });
        // The public, metered address. It is never requested: nothing listens there.
        deployment.deployment_url = Some("https://api.mockforge.dev/mocks/o/s".into());
        deployment.health_check_url =
            Some("https://api.mockforge.dev/mocks/o/s/health/live".into());
        deployment
    }

    /// The pool is lazy and points nowhere: a probe that touched it would fail.
    fn unreachable_pool() -> PgPool {
        PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap()
    }

    fn route(index: i32) -> String {
        format!("/r{index}")
    }

    #[tokio::test]
    async fn probe_answers_the_liveness_route_from_the_deployments_own_router() {
        let response = probe(&unreachable_pool(), &hosted(), "/health/live", 1024).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"{\"status\":\"healthy\"}");
    }

    #[tokio::test]
    async fn probe_is_an_ordinary_request_to_the_deployment() {
        // A path the deployment does not serve is a 404, not an error: the
        // probe reports what the deployment answered.
        let response = probe(&unreachable_pool(), &hosted(), "/nowhere", 1024).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        // A configuration the runtime cannot compile is not served at all:
        // one route more than the shared runtime accepts.
        let mut broken = hosted();
        let routes: Vec<serde_json::Value> = (0..257)
            .map(|index| {
                serde_json::json!({ "path": route(index), "method": "GET", "response": { "status": 200 } })
            })
            .collect();
        broken.config_json = serde_json::json!({ "routes": routes });
        assert_eq!(
            probe(&unreachable_pool(), &broken, "/health/live", 1024).await.unwrap_err(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}

#[cfg(test)]
mod configured_route_auth_tests {
    use super::*;
    use axum::http::Request as HttpRequest;

    /// A spec whose operation and top-level `security` require an API key.
    fn key_spec(global: bool) -> mockforge_openapi::OpenApiSpec {
        let mut document = serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Secured", "version": "1" },
            "paths": {
                "/secure": { "get": {
                    "security": [{ "Key": [] }],
                    "responses": { "200": { "description": "ok" } }
                } }
            },
            "components": { "securitySchemes": {
                "Key": { "type": "apiKey", "in": "header", "name": "X-API-Key" },
                "Bearer": { "type": "http", "scheme": "bearer" }
            } }
        });
        if global {
            document["security"] = serde_json::json!([{ "Key": [] }]);
        }
        mockforge_openapi::OpenApiSpec::from_json(document).unwrap()
    }

    fn config(paths: &[&str]) -> mockforge_core::config::ServerConfig {
        let routes: Vec<serde_json::Value> = paths
            .iter()
            .map(|path| {
                serde_json::json!({
                    "path": path, "method": "GET",
                    "response": { "status": 200, "body": { "configured": true } }
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({ "routes": routes })).unwrap()
    }

    fn router(spec: Option<mockforge_openapi::OpenApiSpec>, enforce_auth: bool) -> Router {
        build_router(config(&["/configured"]), spec, enforce_auth, &HashMap::new(), 1024).unwrap()
    }

    async fn get(router: &Router, path: &str, header: Option<(&str, &str)>) -> Response {
        let mut request = HttpRequest::builder().uri(path);
        if let Some((name, value)) = header {
            request = request.header(name, value);
        }
        router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn enforced_auth_refuses_anonymous_configured_routes_like_spec_routes() {
        let router = router(Some(key_spec(true)), true);
        let spec_route = get(&router, "/secure", None).await;
        let configured = get(&router, "/configured", None).await;
        assert_eq!(spec_route.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(configured.status(), spec_route.status());
        let body = to_bytes(configured.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"error":"unauthorized","message":"Missing credential: Key"})
        );
    }

    #[tokio::test]
    async fn enforced_auth_serves_configured_routes_the_declared_credential() {
        let router = router(Some(key_spec(true)), true);
        let response = get(&router, "/configured", Some(("X-API-Key", "any"))).await;
        assert_eq!(response.status(), StatusCode::OK);
        // The top-level requirement is the key, so another scheme is not enough.
        let bearer = get(&router, "/configured", Some(("Authorization", "Bearer t"))).await;
        assert_eq!(bearer.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn without_top_level_security_configured_routes_take_any_declared_scheme() {
        let router = router(Some(key_spec(false)), true);
        let anonymous = get(&router, "/configured", None).await;
        assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
        let bearer = get(&router, "/configured", Some(("Authorization", "Bearer t"))).await;
        assert_eq!(bearer.status(), StatusCode::OK);
        let key = get(&router, "/configured", Some(("X-API-Key", "any"))).await;
        assert_eq!(key.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn auth_off_serves_configured_routes_anonymously() {
        let router = router(Some(key_spec(true)), false);
        assert_eq!(get(&router, "/configured", None).await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn health_stays_open_under_enforced_auth() {
        let router = router(Some(key_spec(true)), true);
        assert_eq!(get(&router, "/health/live", None).await.status(), StatusCode::OK);
        // A configured liveness route answers the platform probe too.
        let configured_health = build_router(
            config(&["/health/live", "/configured"]),
            Some(key_spec(true)),
            true,
            &HashMap::new(),
            1024,
        )
        .unwrap();
        assert_eq!(get(&configured_health, "/health/live", None).await.status(), StatusCode::OK);
        assert_eq!(
            get(&configured_health, "/configured", None).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    /// Operations declare their own security under a top-level `global`
    /// that requires nothing, as in a spec that is public by default.
    fn per_operation_spec(global: serde_json::Value) -> mockforge_openapi::OpenApiSpec {
        mockforge_openapi::OpenApiSpec::from_json(serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Per operation", "version": "1" },
            "security": global,
            "paths": {
                "/secure": { "get": {
                    "security": [{ "Key": [] }],
                    "responses": { "200": { "description": "ok" } }
                } }
            },
            "components": { "securitySchemes": {
                "Key": { "type": "apiKey", "in": "header", "name": "X-API-Key" }
            } }
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn an_empty_top_level_security_does_not_open_configured_routes() {
        for global in [serde_json::json!([]), serde_json::json!([{}])] {
            let router = router(Some(per_operation_spec(global.clone())), true);
            assert_eq!(
                get(&router, "/secure", None).await.status(),
                StatusCode::UNAUTHORIZED,
                "{global}"
            );
            assert_eq!(
                get(&router, "/configured", None).await.status(),
                StatusCode::UNAUTHORIZED,
                "{global}"
            );
            let keyed = get(&router, "/configured", Some(("X-API-Key", "any"))).await;
            assert_eq!(keyed.status(), StatusCode::OK, "{global}");
        }
    }

    #[tokio::test]
    async fn only_get_and_head_of_the_probe_path_skip_credentials() {
        let routes = serde_json::json!({ "routes": [
            { "path": "/health/live", "method": "GET", "response": { "status": 200 } },
            { "path": "/health/live", "method": "POST", "response": { "status": 200, "body": { "owner": true } } },
            { "path": "/health", "method": "GET", "response": { "status": 200, "body": { "owner": true } } }
        ] });
        let router = build_router(
            serde_json::from_value(routes).unwrap(),
            Some(key_spec(true)),
            true,
            &HashMap::new(),
            1024,
        )
        .unwrap();
        let send = |method: &'static str, path: &'static str| {
            let router = router.clone();
            async move {
                let request = HttpRequest::builder().method(method).uri(path);
                router.oneshot(request.body(Body::empty()).unwrap()).await.unwrap().status()
            }
        };
        assert_eq!(send("GET", "/health/live").await, StatusCode::OK);
        assert_eq!(send("HEAD", "/health/live").await, StatusCode::OK);
        assert_eq!(send("POST", "/health/live").await, StatusCode::UNAUTHORIZED);
        // Not a path the platform probes, so it is an ordinary configured route.
        assert_eq!(send("GET", "/health").await, StatusCode::UNAUTHORIZED);
    }

    /// A deployed mock serving `document` as its spec snapshot, if any.
    fn deployed(document: Option<serde_json::Value>, enforce_auth: bool) -> HostedMock {
        let mut deployment =
            crate::deployment::cloudflare::tests::deployment(&["http"], serde_json::json!({}));
        deployment.enforce_auth = enforce_auth;
        if let Some(document) = document {
            let source = "https://specs.example/api.json";
            deployment.openapi_spec_url = Some(source.into());
            deployment.metadata_json = serde_json::json!({
                "hosting_backend": "multitenant",
                "runtime_openapi": document,
                "runtime_openapi_source_sha256": crate::deployment::spec_source::fingerprint(source),
            });
        }
        deployment
    }

    fn document(
        schemes: serde_json::Value,
        global: Option<serde_json::Value>,
    ) -> serde_json::Value {
        let mut document = serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Doc", "version": "1" },
            "paths": { "/a": { "get": { "responses": { "200": { "description": "ok" } } } } },
            "components": { "securitySchemes": schemes }
        });
        if let Some(global) = global {
            document["security"] = global;
        }
        document
    }

    fn key_scheme() -> serde_json::Value {
        serde_json::json!({ "Key": { "type": "apiKey", "in": "header", "name": "X-API-Key" } })
    }

    #[test]
    fn auth_is_effective_only_when_on_and_a_credential_is_declared() {
        // Auth on, but nothing declared: publicly reachable.
        assert!(!auth_effective(&deployed(None, true)));
        assert!(!auth_effective(&deployed(Some(document(serde_json::json!({}), None)), true)));
        assert!(!auth_effective(&deployed(
            Some(document(serde_json::json!({}), Some(serde_json::json!([{}])))),
            true
        )));
        // A declared scheme with top-level `security: []` or `[{}]` still
        // protects configured routes, so auth is effective.
        for empty in [serde_json::json!([]), serde_json::json!([{}])] {
            assert!(auth_effective(&deployed(Some(document(key_scheme(), Some(empty))), true)));
        }
        // A declared scheme, with or without top-level security.
        assert!(auth_effective(&deployed(Some(document(key_scheme(), None)), true)));
        assert!(auth_effective(&deployed(
            Some(document(key_scheme(), Some(serde_json::json!([{ "Key": [] }])))),
            true
        )));
        // Auth off never protects.
        assert!(!auth_effective(&deployed(Some(document(key_scheme(), None)), false)));
    }

    #[test]
    fn auth_is_not_effective_until_the_served_snapshot_matches_the_source() {
        let mut stale = deployed(Some(document(key_scheme(), None)), true);
        stale.openapi_spec_url = Some("https://specs.example/changed.json".into());
        assert!(!auth_effective(&stale));
        let mut unfetched = deployed(None, true);
        unfetched.openapi_spec_url = Some("https://specs.example/api.json".into());
        assert!(!auth_effective(&unfetched));
    }

    #[test]
    fn deployment_responses_report_enforce_auth_and_auth_effective() {
        use crate::handlers::hosted_mocks::DeploymentResponse;
        let public = DeploymentResponse::from(deployed(None, true));
        assert!(public.enforce_auth);
        assert!(!public.auth_effective);
        let protected =
            DeploymentResponse::from(deployed(Some(document(key_scheme(), None)), true));
        assert!(protected.enforce_auth);
        assert!(protected.auth_effective);
        let json = serde_json::to_value(&protected).unwrap();
        assert_eq!(json["auth_effective"], serde_json::json!(true));
        assert_eq!(json["enforce_auth"], serde_json::json!(true));
    }

    #[tokio::test]
    async fn a_mock_without_declared_credentials_has_nothing_to_require() {
        // No spec: no credential is declared, as for a spec operation without
        // `security`, so enforcement has nothing to check.
        let router = router(None, true);
        assert_eq!(get(&router, "/configured", None).await.status(), StatusCode::OK);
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
