//! Per-deployment HTTP response routers, with no public backend origin.

use crate::handlers::hosted_mock_overrides::{stored_rules, within_limits};
use crate::models::HostedMock;
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Utc};
use mockforge_core::{Overrides, SharedOverrides};
use mockforge_openapi::openapi_routes::OVERRIDE_ERROR_HEADER;
use mockforge_openapi::response_rewriter::OverrideHook;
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
        response_overrides(deployment),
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
        response_overrides(deployment),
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

/// Whether a compiled router for the deployment is held, for tests.
#[cfg(test)]
pub(crate) fn is_cached(org_id: Uuid, deployment_id: Uuid) -> bool {
    ROUTERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&(org_id, deployment_id))
}

/// The response override rules the owner stored on the deployment, as the
/// rule set its router applies to every generated response.
///
/// A mock on a machine is given its rules through its environment when it
/// starts, and has them pushed when they change. This registry serves the
/// multitenant backend itself, so it reads the stored rules whenever it
/// builds the deployment's router instead. A stored set that does not
/// compile, which the API refuses to save, is logged and served without, as
/// a machine serves with none when it cannot load a rule file. A stored rule
/// past the limits the save API enforces, which the API also refuses, is
/// left out the same way, so a rule stored before the limits existed cannot
/// make this shared process build or evaluate anything unbounded. The set
/// that is served is a sandboxed one, since it is the tenant's and runs in
/// this process: what that bounds is said at
/// [`Overrides::new_sandboxed`].
fn response_overrides(deployment: &HostedMock) -> SharedOverrides {
    let stored = stored_rules(deployment);
    let (rules, skipped) = within_limits(&stored);
    if let Some(first) = skipped.first() {
        tracing::warn!(
            deployment_id = %deployment.id,
            skipped = skipped.len(),
            stored = stored.len(),
            first = %first,
            "Hosted override rules past the limits are not served"
        );
    }
    match Overrides::new_sandboxed(rules) {
        Ok(rules) => SharedOverrides::new(rules),
        Err(error) => {
            tracing::error!(
                deployment_id = %deployment.id,
                %error,
                "Hosted override rules are invalid, so the mock is served without them"
            );
            SharedOverrides::default()
        }
    }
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

/// What turning auth on protects for a deployment (#1981), read from the spec
/// snapshot it serves, by the same rules the runtime applies. `None` means
/// unknown: the registry can't see the spec this mock serves.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AuthReport {
    /// Auth is on and the spec declares a credential, so configured routes
    /// require one. False with auth off, or for a shared-runtime mock with no
    /// spec. Unknown for a mock outside the shared runtime (it loads its spec
    /// itself, so any registry snapshot is not what it serves) and for a
    /// snapshot that is missing or no longer matches the source (the runtime
    /// refuses to serve it until a redeploy).
    pub effective: Option<bool>,
    /// With auth on, the spec operations still served without credentials
    /// because the spec marks them public. 0 with auth off; unknown as above.
    pub public_operations: Option<usize>,
}

const NOTHING_ENFORCED: AuthReport = AuthReport {
    effective: Some(false),
    public_operations: Some(0),
};
const UNKNOWN: AuthReport = AuthReport {
    effective: None,
    public_operations: None,
};

/// Parses the served snapshot, so list responses pay one parse per shared
/// mock with auth on and a spec (snapshots are capped at 2 MiB). Isolated
/// mocks skip it. Cache by snapshot digest if list latency ever shows it.
pub(crate) fn auth_report(deployment: &HostedMock) -> AuthReport {
    if !deployment.enforce_auth {
        return NOTHING_ENFORCED;
    }
    // An isolated runtime may also take its spec from the config itself
    // (`mockforge serve` reads `MOCKFORGE_CONFIG` as one), so only the shared
    // runtime's coverage is known here.
    if !is_local(deployment) {
        return UNKNOWN;
    }
    if deployment.openapi_spec_url.is_none() {
        return NOTHING_ENFORCED;
    }
    let Ok(Some(spec)) = parsed_snapshot(deployment) else {
        return UNKNOWN;
    };
    AuthReport {
        effective: Some(mockforge_openapi::openapi_routes::declared_credentials(&spec).is_some()),
        public_operations: Some(mockforge_openapi::openapi_routes::public_operation_count(
            std::sync::Arc::new(spec),
        )),
    }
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
        SharedOverrides::default(),
        webhook_body_limit,
    )
}

/// The rule set as the hook the spec router calls, or `None` when the
/// deployment has no rules, so a rule-less response takes no lock at all.
fn override_hook(overrides: SharedOverrides) -> Option<std::sync::Arc<dyn OverrideHook>> {
    (!overrides.is_empty())
        .then(|| std::sync::Arc::new(overrides) as std::sync::Arc<dyn OverrideHook>)
}

#[allow(clippy::too_many_arguments)]
fn build_router_with_validation_overlay(
    config: mockforge_core::config::ServerConfig,
    spec: Option<mockforge_openapi::OpenApiSpec>,
    enforce_auth: bool,
    webhook_secrets: &HashMap<String, String>,
    validation_overlay: &[super::validation_overlay::ValidationOverlayEntry],
    overrides: SharedOverrides,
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
        let spec_router = registry
            .build_hosted_router_with_auth_and_overrides(enforce_auth, override_hook(overrides));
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
                    harden_response(&mut response);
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
        harden_response(&mut response);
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
/// the path (if any), the body field that holds an item's id, the lowercase
/// method, and the spec route it matched.
struct StatefulTarget {
    collection: String,
    item_id: Option<String>,
    id_key: String,
    method: String,
    route: mockforge_openapi::OpenApiRoute,
}

/// The body field that identifies an item of `collection`: the name of the
/// path parameter the spec puts after the collection (`/claims/{claimId}` or
/// `/claims/{claimId}/status` give `claimId`), else `id`. A spec whose items
/// are keyed by `claimId` gets its duplicate check on `claimId` (#1971).
fn item_id_key<'a>(templates: impl IntoIterator<Item = &'a String>, collection: &str) -> String {
    templates
        .into_iter()
        .filter_map(|template| {
            let mut parts = template.trim_matches('/').split('/');
            (parts.next() == Some(collection)).then_some(())?;
            let param = parts.next()?.strip_prefix('{')?.strip_suffix('}')?;
            (!param.is_empty()).then(|| param.to_string())
        })
        .min()
        .unwrap_or_else(|| "id".to_string())
}

/// The id a write names: the path's, else the body's id field (a string or
/// a number), else the body's `id`, else a new UUID.
fn requested_item_id(path_id: Option<&str>, body: &serde_json::Value, id_key: &str) -> String {
    let from_body = |key: &str| match body.get(key) {
        Some(serde_json::Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(serde_json::Value::Number(id)) => Some(id.to_string()),
        _ => None,
    };
    path_id
        .map(str::to_owned)
        .or_else(|| from_body(id_key))
        .or_else(|| from_body("id"))
        .unwrap_or_else(|| Uuid::new_v4().to_string())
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
    let id_key = item_id_key(paths.keys(), &collection);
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
        id_key,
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
        &target.id_key,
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
    id_key: &str,
    method: String,
    mut body: serde_json::Value,
) -> Result<Response, StatusCode> {
    let org_id = deployment.org_id;
    let deployment_id = deployment.id;
    let id_key = id_key.to_string();
    let result = crate::store::with_org_context(pool, org_id, move |tx| Box::pin(async move {
        let plan: String = sqlx::query_scalar("SELECT plan FROM organizations WHERE id=$1")
            .bind(org_id).fetch_one(&mut **tx).await?;
        let limit = match plan.as_str() { "team" => 10_000_i64, "pro" => 1_000_i64, _ => 100_i64 };
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))").bind(deployment_id.to_string()).execute(&mut **tx).await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hosted_mock_state WHERE deployment_id=$1").bind(deployment_id).fetch_one(&mut **tx).await?;
        let id = requested_item_id(path_id, &body, &id_key);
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
                if let Some(object) = body.as_object_mut() { object.insert(id_key.clone(), id.clone().into()); }
                sqlx::query("INSERT INTO hosted_mock_state(deployment_id,org_id,collection,item_id,body) VALUES($1,$2,$3,$4,$5)").bind(deployment_id).bind(org_id).bind(collection).bind(&id).bind(&body).execute(&mut **tx).await?;
                Ok((201, body))
            }
            "put" | "patch" => {
                let existing: Option<serde_json::Value> = sqlx::query_scalar("SELECT body FROM hosted_mock_state WHERE deployment_id=$1 AND collection=$2 AND item_id=$3 FOR UPDATE").bind(deployment_id).bind(collection).bind(&id).fetch_optional(&mut **tx).await?;
                let Some(mut stored) = existing else { return Ok((404, serde_json::json!({"error":"not found"}))); };
                if method == "patch" { merge_patch(&mut stored, &body); } else { stored = body; }
                if let Some(object) = stored.as_object_mut() { object.insert(id_key.clone(), id.clone().into()); }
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
            SharedOverrides::default(),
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
            SharedOverrides::default(),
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

    /// Dana's claims spec (#1971): items keyed by `claimId`, with only a
    /// deeper `/claims/{claimId}/status` path naming the key.
    fn keyed_claims_spec() -> std::sync::Arc<mockforge_openapi::OpenApiSpec> {
        std::sync::Arc::new(mockforge_openapi::OpenApiSpec::from_json(serde_json::json!({
            "openapi":"3.1.0", "info":{"title":"claims","version":"1"}, "paths":{
                "/claims":{"get":{"responses":{"200":{"description":"ok"}}},"post":{"responses":{"201":{"description":"created"}}}},
                "/claims/{claimId}/status":{"get":{"responses":{"200":{"description":"ok"}}}}
            }
        })).unwrap())
    }

    #[test]
    fn the_item_key_is_the_path_parameter_after_the_collection() {
        let spec = keyed_claims_spec();
        let create = infer_stateful_target(&spec, &Method::POST, "/claims").unwrap();
        assert_eq!(create.id_key, "claimId");
        let list = infer_stateful_target(&spec, &Method::GET, "/claims").unwrap();
        assert_eq!(list.id_key, "claimId");

        let templates = ["/orders/{id}".to_string(), "/claims".to_string()];
        assert_eq!(item_id_key(&templates, "orders"), "id");
        assert_eq!(item_id_key(&templates, "claims"), "id", "no item path falls back to id");
        let mixed = [
            "/claims/{claimId}".to_string(),
            "/claims/{other}/x".to_string(),
        ];
        assert_eq!(item_id_key(&mixed, "claims"), "claimId", "the choice is deterministic");
        assert_eq!(item_id_key(&["/claims/static".to_string()], "claims"), "id");
    }

    #[test]
    fn a_write_takes_its_id_from_the_path_then_the_key_then_id() {
        let body = serde_json::json!({"claimId":"CLM-1001","id":"other"});
        assert_eq!(requested_item_id(Some("p-1"), &body, "claimId"), "p-1");
        assert_eq!(requested_item_id(None, &body, "claimId"), "CLM-1001");
        assert_eq!(requested_item_id(None, &body, "id"), "other");
        assert_eq!(requested_item_id(None, &serde_json::json!({"claimId":42}), "claimId"), "42");
        assert_eq!(requested_item_id(None, &serde_json::json!({"id":"x"}), "claimId"), "x");
        let generated = requested_item_id(None, &serde_json::json!({"claimId":""}), "claimId");
        assert!(Uuid::parse_str(&generated).is_ok(), "{generated}");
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
            stateful_response(pool, &deployment, "claims", id, "id", method.to_string(), body)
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

        // A spec keyed by `{claimId}` collides on the body's claimId (#1971).
        let by_claim_id = |body: serde_json::Value| {
            stateful_response(pool, &deployment, "claims", None, "claimId", "post".into(), body)
        };
        let created = by_claim_id(serde_json::json!({"claimId":"CLM-1001"})).await.unwrap();
        assert_eq!(status(created), 201);
        let duplicate = by_claim_id(serde_json::json!({"claimId":"CLM-1001"})).await.unwrap();
        assert_eq!(status(duplicate), 409);
        let stored: serde_json::Value = sqlx::query_scalar(
            "SELECT body FROM hosted_mock_state WHERE deployment_id=$1 AND item_id='CLM-1001'",
        )
        .bind(deployment.id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(stored, serde_json::json!({"claimId":"CLM-1001"}), "no id field is added");
        assert_eq!(
            status(call("get", Some("CLM-1001"), serde_json::Value::Null).await.unwrap()),
            200
        );
        assert_eq!(
            status(call("delete", Some("CLM-1001"), serde_json::Value::Null).await.unwrap()),
            204
        );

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
        let mut deployment = crate::deployment::cloudflare::tests::deployment(
            &["http"],
            serde_json::json!({ "hosting_backend": "multitenant" }),
        );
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

    fn effective(deployment: &HostedMock) -> bool {
        auth_report(deployment).effective.expect("a shared mock's coverage is known")
    }

    /// Three operations: one secured, one public by `security: []`, and one
    /// that falls back to the top-level `global`.
    fn mixed_document(global: Option<serde_json::Value>) -> serde_json::Value {
        let mut document = serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "Mixed", "version": "1" },
            "paths": {
                "/secure": { "get": {
                    "security": [{ "Key": [] }],
                    "responses": { "200": { "description": "ok" } }
                } },
                "/open": { "get": {
                    "security": [],
                    "responses": { "200": { "description": "ok" } }
                } },
                "/default": { "post": { "responses": { "200": { "description": "ok" } } } }
            },
            "components": { "securitySchemes": key_scheme() }
        });
        if let Some(global) = global {
            document["security"] = global;
        }
        document
    }

    #[test]
    fn public_operations_are_counted_by_the_routers_own_rule() {
        let count = |document, enforce_auth| auth_report(&deployed(Some(document), enforce_auth));
        // Every operation secured, directly or by the top-level requirement.
        let all_secured = document(key_scheme(), Some(serde_json::json!([{ "Key": [] }])));
        assert_eq!(count(all_secured, true).public_operations, Some(0));
        // `/open` opts out; `/default` takes the top-level requirement.
        let report = count(mixed_document(Some(serde_json::json!([{ "Key": [] }]))), true);
        assert_eq!(report.public_operations, Some(1));
        // With no top-level requirement `/default` is public too, though
        // configured routes still need the declared key.
        let report = count(mixed_document(None), true);
        assert_eq!(
            report,
            AuthReport {
                effective: Some(true),
                public_operations: Some(2)
            }
        );
        assert_eq!(
            count(mixed_document(Some(serde_json::json!([]))), true).public_operations,
            Some(2)
        );
        // An optional requirement leaves the operation public.
        let optional = Some(serde_json::json!([{ "Key": [] }, {}]));
        assert_eq!(count(mixed_document(optional), true).public_operations, Some(2));
        // Meaningful only with auth on: 0 when off.
        assert_eq!(count(mixed_document(None), false), NOTHING_ENFORCED);
    }

    #[tokio::test]
    async fn spec_operations_marked_public_stay_open_while_configured_routes_need_credentials() {
        for global in [None, Some(serde_json::json!([]))] {
            let spec =
                mockforge_openapi::OpenApiSpec::from_json(mixed_document(global.clone())).unwrap();
            let router = router(Some(spec), true);
            let label = format!("{global:?}");
            assert_eq!(get(&router, "/open", None).await.status(), StatusCode::OK, "{label}");
            let default = HttpRequest::builder().method("POST").uri("/default");
            let default = router.clone().oneshot(default.body(Body::empty()).unwrap()).await;
            assert_eq!(default.unwrap().status(), StatusCode::OK, "{label}");
            assert_eq!(
                get(&router, "/secure", None).await.status(),
                StatusCode::UNAUTHORIZED,
                "{label}"
            );
            assert_eq!(
                get(&router, "/configured", None).await.status(),
                StatusCode::UNAUTHORIZED,
                "{label}"
            );
        }
    }

    #[test]
    fn auth_is_effective_only_when_on_and_a_credential_is_declared() {
        // Auth on, but nothing declared: publicly reachable.
        assert!(!effective(&deployed(None, true)));
        assert!(!effective(&deployed(Some(document(serde_json::json!({}), None)), true)));
        assert!(!effective(&deployed(
            Some(document(serde_json::json!({}), Some(serde_json::json!([{}])))),
            true
        )));
        // A declared scheme with top-level `security: []` or `[{}]` still
        // protects configured routes, so auth is effective.
        for empty in [serde_json::json!([]), serde_json::json!([{}])] {
            assert!(effective(&deployed(Some(document(key_scheme(), Some(empty))), true)));
        }
        // A declared scheme, with or without top-level security.
        assert!(effective(&deployed(Some(document(key_scheme(), None)), true)));
        assert!(effective(&deployed(
            Some(document(key_scheme(), Some(serde_json::json!([{ "Key": [] }])))),
            true
        )));
        // Auth off never protects.
        assert!(!effective(&deployed(Some(document(key_scheme(), None)), false)));
    }

    #[test]
    fn coverage_is_unknown_while_the_served_snapshot_does_not_match_the_source() {
        // The URL changed without a redeploy: the runtime answers 503 until
        // one, so neither "protected" nor "publicly reachable" is true.
        let mut stale = deployed(Some(document(key_scheme(), None)), true);
        stale.openapi_spec_url = Some("https://specs.example/changed.json".into());
        assert_eq!(auth_report(&stale), UNKNOWN);
        let mut no_scheme = deployed(Some(document(serde_json::json!({}), None)), true);
        no_scheme.openapi_spec_url = Some("https://specs.example/changed.json".into());
        assert_eq!(auth_report(&no_scheme), UNKNOWN);
        let mut unfetched = deployed(None, true);
        unfetched.openapi_spec_url = Some("https://specs.example/api.json".into());
        assert_eq!(auth_report(&unfetched), UNKNOWN);
    }

    #[test]
    fn coverage_is_unknown_for_a_mock_outside_the_shared_runtime() {
        // An isolated runtime loads the spec itself, and may keep a snapshot
        // from an earlier shared deploy that the metadata merge left behind.
        for backend in [serde_json::json!("flyio"), serde_json::json!("cloudflare")] {
            for document in [
                document(key_scheme(), None),
                document(serde_json::json!({}), None),
            ] {
                let mut isolated = deployed(Some(document), true);
                isolated.metadata_json["hosting_backend"] = backend.clone();
                assert_eq!(auth_report(&isolated), UNKNOWN, "{backend}");
            }
            // Even without a spec URL: `mockforge serve` can read the config
            // itself as the spec.
            let mut isolated = deployed(None, true);
            isolated.metadata_json["hosting_backend"] = backend.clone();
            assert_eq!(auth_report(&isolated), UNKNOWN, "{backend}");
            // Auth off protects nothing on any runtime.
            isolated.enforce_auth = false;
            assert_eq!(auth_report(&isolated), NOTHING_ENFORCED, "{backend}");
        }
        // Not deployed yet: no backend recorded.
        let mut undeployed = deployed(Some(document(key_scheme(), None)), true);
        undeployed.metadata_json = serde_json::json!({});
        assert_eq!(auth_report(&undeployed), UNKNOWN);
    }

    #[test]
    fn deployment_responses_report_enforce_auth_and_auth_effective() {
        use crate::handlers::hosted_mocks::DeploymentResponse;
        let public = DeploymentResponse::from(deployed(None, true));
        assert!(public.enforce_auth);
        assert_eq!(public.auth_effective, Some(false));
        let protected =
            DeploymentResponse::from(deployed(Some(document(key_scheme(), None)), true));
        assert!(protected.enforce_auth);
        assert_eq!(protected.auth_effective, Some(true));
        assert_eq!(protected.public_operation_count, Some(1));
        let json = serde_json::to_value(&protected).unwrap();
        assert_eq!(json["auth_effective"], serde_json::json!(true));
        assert_eq!(json["enforce_auth"], serde_json::json!(true));
        assert_eq!(json["public_operation_count"], serde_json::json!(1));
        let mut isolated = deployed(Some(document(key_scheme(), None)), true);
        isolated.metadata_json["hosting_backend"] = serde_json::json!("flyio");
        let json = serde_json::to_value(DeploymentResponse::from(isolated)).unwrap();
        assert_eq!(json["auth_effective"], serde_json::Value::Null);
        assert_eq!(json["public_operation_count"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn a_spec_only_mock_builds_and_enforces_with_no_configured_routes() {
        let router = build_router(
            serde_json::from_value(serde_json::json!({})).unwrap(),
            Some(key_spec(true)),
            true,
            &HashMap::new(),
            1024,
        )
        .unwrap();
        assert_eq!(get(&router, "/secure", None).await.status(), StatusCode::UNAUTHORIZED);
        let keyed = get(&router, "/secure", Some(("X-API-Key", "any"))).await;
        assert_eq!(keyed.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_mock_without_declared_credentials_has_nothing_to_require() {
        // No spec: no credential is declared, as for a spec operation without
        // `security`, so enforcement has nothing to check.
        let router = router(None, true);
        assert_eq!(get(&router, "/configured", None).await.status(), StatusCode::OK);
    }
}

#[cfg(test)]
mod override_tests {
    use super::*;
    use crate::handlers::hosted_mock_overrides::{
        deliver_to_runtime, stored_rules, RuntimeSync, MAX_PATH_SEGMENTS,
    };
    use mockforge_openapi::openapi_routes::OVERRIDE_ERROR_HEADER;
    use serde_json::json;

    const SOURCE: &str = "owned-specs/users.json";
    const OVERRIDES: &str = "override_rules";

    /// The pool is lazy and points nowhere: the spec declares no webhook
    /// receiver, so a router is built without reading it.
    fn unreachable_pool() -> PgPool {
        PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap()
    }

    /// A mock this registry serves, with an OpenAPI snapshot and whatever
    /// else the caller stores in its metadata.
    fn hosted(metadata: serde_json::Value) -> HostedMock {
        let mut metadata = metadata;
        let stored = metadata.as_object_mut().expect("a JSON object");
        stored.insert("hosting_backend".into(), json!("multitenant"));
        stored.insert(
            "runtime_openapi".into(),
            json!({
                "openapi": "3.0.0",
                "info": {"title": "Tiers", "version": "1"},
                "paths": {"/users/{id}": {"get": {
                    "operationId": "getUser",
                    "responses": {"200": {"description": "ok", "content": {
                        "application/json": {"example": {"id": "1", "tier": "standard"}}}}}
                }}}
            }),
        );
        stored.insert(
            "runtime_openapi_source_sha256".into(),
            json!(super::super::spec_source::fingerprint(SOURCE)),
        );
        let mut deployment = crate::deployment::cloudflare::tests::deployment(&["http"], metadata);
        deployment.openapi_spec_url = Some(SOURCE.to_string());
        deployment.enforce_auth = false;
        deployment
    }

    fn rule(enabled: bool) -> serde_json::Value {
        json!({
            "name": "gold tier",
            "enabled": enabled,
            "targets": ["operation:getUser"],
            "patch": [{"op": "replace", "path": "/tier", "value": "gold"}]
        })
    }

    /// The mock's answer: its status, its body, and the header that names the
    /// rules that could not be applied to it (empty when every rule could).
    async fn answer(deployment: &HostedMock) -> (StatusCode, serde_json::Value, String) {
        let response = serve(
            &unreachable_pool(),
            deployment,
            Method::GET,
            "/users/1",
            None,
            HeaderMap::new(),
            Body::empty(),
            1024,
        )
        .await
        .expect("the mock answers");
        let status = response.status();
        let named = response
            .headers()
            .get(&OVERRIDE_ERROR_HEADER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap(), named)
    }

    async fn tier(deployment: &HostedMock) -> serde_json::Value {
        let (status, body, named) = answer(deployment).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(named, "", "every rule applied");
        body["tier"].clone()
    }

    #[tokio::test]
    async fn an_enabled_stored_rule_is_served_and_a_disabled_one_is_not() {
        assert_eq!(tier(&hosted(json!({}))).await, "standard");
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [rule(true)] }))).await, "gold");
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [rule(false)] }))).await, "standard");
        // A rule for another operation leaves this response alone.
        let other =
            json!({"targets": ["operation:listUsers"], "patch": rule(true)["patch"].clone()});
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [other] }))).await, "standard");
    }

    /// A claims mock as Dana deployed it, with the one rule she saved from
    /// the dashboard: `claimId` is `dana-qa-{{uuid}}`, and `post_templating`
    /// is off because the editor leaves it off.
    fn claims_mock() -> HostedMock {
        let rule = json!({
            "name": "dana claim id",
            "enabled": true,
            "targets": ["operation:createClaim"],
            "patch": [{"op": "replace", "path": "/claimId", "value": "dana-qa-{{uuid}}"}],
            "mode": "replace",
            "post_templating": false
        });
        let mut deployment = hosted(json!({ OVERRIDES: [rule] }));
        deployment.metadata_json["runtime_openapi"] = json!({
            "openapi": "3.0.0",
            "info": {"title": "Claims", "version": "1"},
            "paths": {"/claims": {"post": {
                "operationId": "createClaim",
                "responses": {"201": {"description": "accepted", "content": {
                    "application/json": {"schema": {
                        "type": "object",
                        "required": ["claimId", "status"],
                        "properties": {
                            "claimId": {"type": "string"},
                            "status": {"type": "string", "enum": ["received"]}
                        }
                    }}}}}
            }}}
        });
        deployment
    }

    async fn claim_id(deployment: &HostedMock) -> String {
        let response = serve(
            &unreachable_pool(),
            deployment,
            Method::POST,
            "/claims",
            None,
            HeaderMap::new(),
            Body::empty(),
            1024,
        )
        .await
        .expect("the mock answers");
        assert_eq!(response.status(), StatusCode::CREATED);
        assert!(response.headers().get(&OVERRIDE_ERROR_HEADER).is_none(), "the rule applied");
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "received", "{body}");
        body["claimId"].as_str().expect("a claim id").to_string()
    }

    /// The rule's template is answered on every response, with a fresh
    /// UUID each time, not with the spec's generated value and not as the
    /// literal template.
    #[tokio::test]
    async fn a_saved_rule_with_a_uuid_template_answers_each_claim_with_a_fresh_id() {
        let deployment = claims_mock();
        let (first, second) = (claim_id(&deployment).await, claim_id(&deployment).await);
        for made in [&first, &second] {
            let id = made.strip_prefix("dana-qa-").unwrap_or_else(|| panic!("{made}"));
            assert!(Uuid::parse_str(id).is_ok(), "{made}");
        }
        assert_ne!(first, second);
    }

    /// A save stores the rule set, bumps the row's `updated_at`, and hands
    /// the deployment to `deliver_to_runtime`. Nothing is redeployed: the
    /// next request is served with the rules just saved.
    #[tokio::test]
    async fn a_saved_rule_set_is_served_by_the_next_request_without_a_redeploy() {
        let mut deployment = hosted(json!({ OVERRIDES: [rule(true)] }));
        assert_eq!(tier(&deployment).await, "gold");
        assert!(is_cached(deployment.org_id, deployment.id));

        deployment.metadata_json[OVERRIDES] = json!([rule(false)]);
        deployment.updated_at += chrono::Duration::seconds(1);
        assert_eq!(
            deliver_to_runtime(&deployment, &stored_rules(&deployment)).await,
            RuntimeSync::Applied
        );
        assert!(!is_cached(deployment.org_id, deployment.id));
        assert_eq!(tier(&deployment).await, "standard");
        assert!(is_cached(deployment.org_id, deployment.id));

        // Turning the rule back on is another save, served the same way.
        deployment.metadata_json[OVERRIDES] = json!([rule(true)]);
        deployment.updated_at += chrono::Duration::seconds(1);
        assert_eq!(
            deliver_to_runtime(&deployment, &stored_rules(&deployment)).await,
            RuntimeSync::Applied
        );
        assert_eq!(tier(&deployment).await, "gold");

        // Removing every rule is a save too.
        deployment.metadata_json[OVERRIDES] = json!([]);
        deployment.updated_at += chrono::Duration::seconds(1);
        assert_eq!(
            deliver_to_runtime(&deployment, &stored_rules(&deployment)).await,
            RuntimeSync::Applied
        );
        assert_eq!(tier(&deployment).await, "standard");
    }

    /// Another replica of this registry never sees the save. It serves the
    /// new rules all the same: it keys the cached router on the row's
    /// `updated_at`, which the save bumped.
    #[tokio::test]
    async fn a_replica_that_never_saw_the_save_serves_the_new_rules_too() {
        let mut deployment = hosted(json!({ OVERRIDES: [rule(true)] }));
        assert_eq!(tier(&deployment).await, "gold");

        deployment.metadata_json[OVERRIDES] = json!([]);
        deployment.updated_at += chrono::Duration::seconds(1);
        assert!(is_cached(deployment.org_id, deployment.id), "this replica was not told");
        assert_eq!(tier(&deployment).await, "standard");
    }

    /// A rule written for a field the response does not have is not passed
    /// over in silence, and does not fail the request: the response is the
    /// spec's own. A caller of the mock is told only that a rule was
    /// skipped: the rule's name and the path its patch aimed at are the
    /// owner's, so those go to the request log, where only the owner reads
    /// (#1972).
    #[tokio::test]
    async fn a_caller_is_told_a_rule_was_skipped_and_the_request_log_names_it() {
        let broken = json!({
            "name": "acme partner secret",
            "targets": ["operation:getUser"],
            "patch": [{"op": "replace", "path": "/internal/v2/admin/flags", "value": 1}]
        });
        let response = serve(
            &unreachable_pool(),
            &hosted(json!({ OVERRIDES: [broken] })),
            Method::GET,
            "/users/1",
            None,
            HeaderMap::new(),
            Body::empty(),
            1024,
        )
        .await
        .expect("the mock answers");
        let status = response.status();
        let told_to_caller = response
            .headers()
            .get(&OVERRIDE_ERROR_HEADER)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let kept_for_owner =
            response.extensions().get::<OverrideErrors>().map(|errors| errors.0.clone());
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        let served: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(served, json!({"id": "1", "tier": "standard"}));
        assert_eq!(told_to_caller, OVERRIDE_SKIPPED);
        assert_eq!(
            kept_for_owner.as_deref(),
            Some(
                "override rule 0 (\"acme partner secret\"): replace \
                 \"/internal/v2/admin/flags\" does not apply to this response"
            )
        );
        // Every rule that applied leaves nothing to tell either of them.
        let response = serve(
            &unreachable_pool(),
            &hosted(json!({ OVERRIDES: [rule(true)] })),
            Method::GET,
            "/users/1",
            None,
            HeaderMap::new(),
            Body::empty(),
            1024,
        )
        .await
        .unwrap();
        assert!(!response.headers().contains_key(&OVERRIDE_ERROR_HEADER));
        assert!(response.extensions().get::<OverrideErrors>().is_none());
    }

    /// The templating a served rule asks for after its patch cannot reach a
    /// file of this process (#1972). The registry is one process that may
    /// have a fixtures root of its own, and a tenant's rule must not read
    /// through it, whatever the root holds. The tokens that generate a
    /// value work as they do for a rule on a machine.
    #[tokio::test]
    async fn a_served_rules_post_templating_reads_no_file_and_still_generates_values() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("secret.txt"), "top-secret").unwrap();
        mockforge_core::template_fs::set_default_root(Some(dir.path().to_path_buf()));
        let mut templating = rule(true);
        templating["post_templating"] = json!(true);
        templating["patch"] = json!([{"op": "add", "path": "/made", "value": {
            "id": "{{uuid}}",
            "from_file": "{{fs.readFile \"secret.txt\"}}"
        }}]);
        let (status, body, named) = answer(&hosted(json!({ OVERRIDES: [templating] }))).await;
        mockforge_core::template_fs::set_default_root(None);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(named, "", "every rule applied");
        assert_eq!(body["made"]["from_file"], "{{fs.readFile \"secret.txt\"}}", "{body}");
        assert!(Uuid::parse_str(body["made"]["id"].as_str().unwrap()).is_ok(), "{body}");
        assert!(!body.to_string().contains("top-secret"));
    }

    /// Only a rule set written past the API fails to compile. The mock is
    /// still served, as a machine that cannot load a rule file starts with
    /// no rules.
    #[tokio::test]
    async fn a_stored_rule_set_that_does_not_compile_is_served_without() {
        let unsaved = json!({"targets": ["nonsense"], "patch": []});
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [unsaved] }))).await, "standard");
        assert_eq!(tier(&hosted(json!({ OVERRIDES: "not a rule list" }))).await, "standard");
    }

    /// The mock's whole answer to `GET /users/1`, whatever the rules made of
    /// its size.
    async fn whole_body(deployment: &HostedMock) -> serde_json::Value {
        let response = serve(
            &unreachable_pool(),
            deployment,
            Method::GET,
            "/users/1",
            None,
            HeaderMap::new(),
            Body::empty(),
            1024,
        )
        .await
        .expect("the mock answers");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// A rule that adds `/n{index}`.
    fn harmless(index: usize) -> serde_json::Value {
        json!({"targets": ["operation:getUser"], "patch": [
            {"op": "add", "path": format!("/n{index}"), "value": index}
        ]})
    }

    /// A rule that adds a value nested `deep` objects deep at `/deep`.
    fn nested(depth: usize) -> serde_json::Value {
        let mut value = json!(1);
        for _ in 0..depth {
            value = json!({ "n": value });
        }
        json!({"targets": ["operation:getUser"], "patch": [
            {"op": "add", "path": "/deep", "value": value}
        ]})
    }

    /// A merge rule that adds 1 at a path of `segments` segments.
    fn merge_at(segments: usize) -> serde_json::Value {
        json!({
            "mode": "merge",
            "targets": ["operation:getUser"],
            "patch": [{"op": "add", "path": "/a".repeat(segments), "value": 1}]
        })
    }

    /// A rule with a condition of `clauses` clauses, all true.
    fn conditional(clauses: usize) -> serde_json::Value {
        let mut conditional = rule(true);
        conditional["when"] =
            json!(format!("AND({})", vec!["operation=getUser"; clauses].join(",")));
        conditional
    }

    /// The rules a router is built from need not have passed the save API:
    /// they may have been stored before the limits existed. Each limit the
    /// API enforces is enforced again here, so no stored rule can make this
    /// shared process build or evaluate anything unbounded. The rules past
    /// a limit are left out wherever they are in the set, the others still
    /// run, and the mock answers all the same.
    #[tokio::test]
    async fn a_stored_rule_set_past_the_limits_is_served_without_the_rules_past_them() {
        // Count: the first 50 rules run, and the 51st does not.
        let mut rules: Vec<serde_json::Value> = (0..50).map(harmless).collect();
        rules.push(rule(true));
        let body = whole_body(&hosted(json!({ OVERRIDES: rules }))).await;
        assert_eq!(body["n49"], 49);
        assert_eq!(body["tier"], "standard", "the 51st rule is past the limit");

        // Size of one rule: a value under the limit is served.
        let mut fitting = rule(true);
        fitting["patch"] =
            json!([{"op": "replace", "path": "/tier", "value": "x".repeat(63 * 1024)}]);
        let body = whole_body(&hosted(json!({ OVERRIDES: [fitting] }))).await;
        assert_eq!(body["tier"], "x".repeat(63 * 1024));
        let mut large = rule(true);
        large["patch"] =
            json!([{"op": "replace", "path": "/tier", "value": "x".repeat(64 * 1024)}]);
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [large] }))).await, "standard");

        // Size of the set: eight rules a little under 64 KiB are within
        // 512 KiB, and the ninth is not. A tenth, a small one, fits again.
        let pad = |index: usize| {
            json!({"targets": ["operation:getUser"], "patch": [
                {"op": "add", "path": format!("/pad{index}"), "value": "x".repeat(65_300)}
            ]})
        };
        let mut rules: Vec<serde_json::Value> = (0..9).map(pad).collect();
        rules.push(rule(true));
        let body = whole_body(&hosted(json!({ OVERRIDES: rules }))).await;
        assert_eq!(body["pad7"], "x".repeat(65_300));
        assert!(body.get("pad8").is_none(), "the ninth is past the limit");
        assert_eq!(body["tier"], "gold");

        // Nesting: 32 deep is served and 33 is not.
        let innermost = format!("/deep{}", "/n".repeat(31));
        let body = whole_body(&hosted(json!({ OVERRIDES: [nested(32)] }))).await;
        assert_eq!(body.pointer(&innermost), Some(&json!({"n": 1})));
        assert!(whole_body(&hosted(json!({ OVERRIDES: [nested(33)] })))
            .await
            .get("deep")
            .is_none());

        // Path: 32 segments are served and 33 are not.
        let body = whole_body(&hosted(json!({ OVERRIDES: [merge_at(32)] }))).await;
        // The rule put 1 at the end of the path, 32 objects deep.
        assert_eq!(body.pointer(&"/a".repeat(MAX_PATH_SEGMENTS)), Some(&json!(1)));
        let body = whole_body(&hosted(json!({ OVERRIDES: [merge_at(33)] }))).await;
        assert!(body.get("a").is_none());

        // Condition: 508 bytes are evaluated and 526 are not.
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [conditional(28)] }))).await, "gold");
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [conditional(29)] }))).await, "standard");
    }

    /// A merge rule with a path of more segments than any object could hold
    /// builds an object of that depth, which nothing can serialize or drop
    /// without overflowing the stack (#1972). It is left out, and the rules
    /// before it still run.
    #[tokio::test]
    async fn a_stored_rule_with_a_path_no_object_could_hold_is_left_out() {
        let mut rules = vec![rule(true)];
        rules.push(merge_at(500_000));
        assert_eq!(
            tier(&hosted(json!({ OVERRIDES: rules }))).await,
            "gold",
            "the mock answers, with its first rule"
        );
    }

    /// A condition nested deeper than any stack could evaluate is left out
    /// the same way.
    #[tokio::test]
    async fn a_stored_rule_with_a_condition_no_stack_could_evaluate_is_left_out() {
        let mut deep = rule(true);
        deep["when"] =
            json!(format!("{}operation=getUser{}", "NOT(".repeat(100_000), ")".repeat(100_000)));
        assert_eq!(tier(&hosted(json!({ OVERRIDES: [deep] }))).await, "standard");
    }
}

/// What the response's router reported about the override rules it could not
/// apply, kept for the owner (#1972).
///
/// A rule's name and the paths its patches aim at are the mock owner's. A
/// caller of the mock is told only that a rule was skipped
/// ([`OVERRIDE_SKIPPED`]). Which one is put on the response's entry in the
/// request log, where only the owner reads, and back on the response for a
/// call that carries the mock's management token, which only the owner
/// holds (`router::serve_in_process`).
#[derive(Debug, Clone)]
pub(crate) struct OverrideErrors(pub(crate) String);

/// What a served mock's response says of the override rules it could not
/// apply: that one was skipped, and nothing about it
pub(crate) const OVERRIDE_SKIPPED: &str = "override-rule-skipped";

/// The path gateway shares the registry origin. Customer-controlled content
/// must not execute with its browser credentials or override this document
/// sandbox, even when it supplies an HTML content type. JSON bodies have a
/// known actual length, so customer-supplied framing must not truncate
/// responses or inflate metered egress.
fn harden_response(response: &mut Response) {
    // The engine names each rule it could not apply on the response. That
    // is for the owner's request log, not for whoever called the mock.
    if let Some(named) = response.headers_mut().remove(&OVERRIDE_ERROR_HEADER) {
        if let Ok(text) = named.to_str() {
            response.extensions_mut().insert(OverrideErrors(text.to_string()));
        }
        response
            .headers_mut()
            .insert(OVERRIDE_ERROR_HEADER, HeaderValue::from_static(OVERRIDE_SKIPPED));
    }
    let headers = response.headers_mut();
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
