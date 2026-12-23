//! Multitenant routing middleware for hosted mocks
//!
//! Routes requests to the correct mock service based on org/project/env.
//! Also handles custom-domain routing for `*.mocks.mockforge.dev`.
//!
//! A request the org's quota admits is written to the deployment's request
//! log with the response the client got, whether the mock answered it or the
//! registry refused it, so counted usage is never missing from the log. A
//! machine's response is recorded by the machine, which ships the record
//! here; the registry records only its own answers.

use axum::{
    body::HttpBody,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
    Json, Router,
};
use uuid::Uuid;

use crate::error::ApiError;
use crate::middleware::org_rate_limit::record_proxy_usage;
use crate::middleware::rate_limit::constant_time_eq;
use crate::models::{HostedMock, Organization, Plan, UsageCounter};
use crate::redis::{current_month_period, RedisPool};
use crate::AppState;

/// Fallback monthly request limit when an org's `limits_json` has no
/// `requests_per_30d` entry. Matches the Free plan default — conservative
/// enough that legacy orgs without the field don't get unbounded traffic.
const DEFAULT_REQUESTS_PER_30D: i64 = 10_000;

/// Default body cap (10 MB) when an org's `limits_json` has no
/// `mock_request_body_mb` entry. Conservative fail-safe — only triggers for
/// orgs created before the limit field existed; the migration intent is for
/// every org to carry an explicit plan default.
const DEFAULT_MOCK_REQUEST_BODY_MB: i64 = 10;

/// Default RPS cap when an org's `limits_json` has no `mock_rps_limit` entry.
/// Same rationale as the body cap default.
const DEFAULT_MOCK_RPS_LIMIT: i64 = 100;

/// Default overage-ceiling multiplier for hosted-mock monthly request quotas.
///
/// `0` means **no monthly cutoff**: once an org passes its `requests_per_30d`
/// allotment its mocks keep responding. This matches the public pricing
/// promise — "mocks keep responding if you exceed your request limit
/// (notification sent but no cutoff)". Usage is still metered and the
/// 75/90/100% usage alerts still fire (the "notification sent" half), while the
/// per-second RPS cap and request-body cap remain the always-on infra floors.
///
/// Operators can re-introduce a hard ceiling for abuse protection by setting
/// `MOCKFORGE_HOSTED_OVERAGE_CEILING_MULT` to a positive integer N, which cuts
/// off proxy traffic once monthly usage reaches `N ×` the plan limit.
const DEFAULT_OVERAGE_CEILING_MULT: i64 = 0;

/// Path-based hosted-mock URL with nothing after the slug.
const MOCK_ROUTE: &str = "/mocks/{org_id}/{slug}";
/// The same with a trailing slash; the wildcard below needs a non-empty path.
const MOCK_ROUTE_SLASH: &str = "/mocks/{org_id}/{slug}/";
/// Path-based hosted-mock URL with a sub-path proxied to the deployment.
const MOCK_SUBPATH_ROUTE: &str = "/mocks/{org_id}/{slug}/{*path}";

/// Captures shared by both mock routes. Extracted by name, so the wildcard
/// `path` capture is ignored here: a 2-tuple extractor rejected every
/// sub-path request with a 500 before the handler ran (#1280). The proxied
/// path comes from the raw URI so percent-encoding survives.
#[derive(serde::Deserialize)]
struct MockRoute {
    org_id: String,
    slug: String,
}

/// Multitenant router that routes requests to deployed mock services
pub struct MultitenantRouter;

impl MultitenantRouter {
    /// Create router for multitenant mock routing
    /// Routes are nested under `/mocks/` to avoid conflicts with API routes
    pub fn create_router() -> Router<AppState> {
        Router::new()
            .route(MOCK_SUBPATH_ROUTE, any(Self::route_request))
            .route(MOCK_ROUTE_SLASH, any(Self::route_request))
            .route(MOCK_ROUTE, any(Self::route_request))
    }

    /// Route request to the appropriate mock service
    async fn route_request(
        State(state): State<AppState>,
        method: Method,
        Path(MockRoute {
            org_id: org_id_str,
            slug,
        }): Path<MockRoute>,
        uri: Uri,
        headers: HeaderMap,
        body: axum::body::Body,
    ) -> Result<Response, StatusCode> {
        // Parse org_id
        let org_id = Uuid::parse_str(&org_id_str).map_err(|e| {
            tracing::warn!("Invalid org_id '{}': {}", org_id_str, e);
            StatusCode::BAD_REQUEST
        })?;

        // Find deployment
        let deployment = HostedMock::find_by_slug(state.db.pool(), org_id, &slug)
            .await
            .map_err(|e| {
                tracing::error!("Database error looking up deployment {}/{}: {}", org_id, slug, e);
                StatusCode::INTERNAL_SERVER_ERROR
            })?
            .ok_or(StatusCode::NOT_FOUND)?;

        // Check if deployment is active
        if !matches!(deployment.status(), crate::models::DeploymentStatus::Active) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }

        // Cloudflare-served mocks are metered and rate limited at the edge.
        // Proxying them here would count every request twice and drop
        // WebSocket upgrades, so send the client to the edge URL instead.
        if crate::deployment::cloudflare::is_cloudflare(&deployment) {
            if let Err(error) =
                super::cloudflare::require_paid_plan(state.db.pool(), deployment.org_id).await
            {
                return Ok(error.into_response());
            }
            if let Some(ref edge_url) = deployment.deployment_url {
                let path = uri.path();
                let rest =
                    path.strip_prefix(&format!("/mocks/{}/{}", org_id_str, slug)).unwrap_or("");
                let location = build_target_url(edge_url, rest, uri.query());
                return Ok((
                    StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, location)],
                )
                    .into_response());
            }
        }

        // Admit Free requests under their hard monthly cap. Paid requests keep
        // the existing soft-overage policy and optional abuse ceiling.
        let admission = match enforce_monthly_quota(&state, deployment.org_id).await {
            Ok(counted) => counted,
            Err(response) => return Ok(response),
        };

        let path_after_slug = uri
            .path()
            .strip_prefix(&format!("/mocks/{}/{}", org_id_str, slug))
            .unwrap_or("/");
        let path_after_slug = if path_after_slug.is_empty() {
            "/"
        } else {
            path_after_slug
        };

        Ok(serve_admitted(
            &state,
            &deployment,
            method,
            path_after_slug,
            uri.query(),
            headers,
            body,
            admission.limits,
            admission.request_already_counted,
        )
        .await)
    }
}

/// Custom domain fallback handler.
///
/// When `MOCKFORGE_MOCKS_DOMAIN` is set (e.g., `mocks.mockforge.dev`), the
/// registry server handles requests to `<slug>.mocks.mockforge.dev` by looking
/// up the deployment by slug and proxying to its internal URL.
///
/// This is used as the router's fallback handler so it only fires when no
/// other route matches.
pub async fn custom_domain_fallback(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<Response, StatusCode> {
    let mocks_domain = match std::env::var("MOCKFORGE_MOCKS_DOMAIN") {
        Ok(d) => d,
        Err(_) => return Err(StatusCode::NOT_FOUND),
    };

    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let slug = custom_domain_slug(host, &mocks_domain).ok_or(StatusCode::NOT_FOUND)?;

    tracing::debug!("Custom domain proxy: {} -> slug '{}'", host, slug);

    // Find deployment by slug across all orgs
    let deployment = HostedMock::find_active_by_slug(state.db.pool(), slug)
        .await
        .map_err(|e| {
            tracing::error!("Database error looking up deployment by slug '{}': {}", slug, e);
            StatusCode::INTERNAL_SERVER_ERROR
        })?
        .ok_or(StatusCode::NOT_FOUND)?;

    if super::cloudflare::is_cloudflare(&deployment) {
        if let Err(error) =
            super::cloudflare::require_paid_plan(state.db.pool(), deployment.org_id).await
        {
            return Ok(error.into_response());
        }
    }

    // Apply the same Free hard cap and paid overage policy as path routing.
    let admission = match enforce_monthly_quota(&state, deployment.org_id).await {
        Ok(counted) => counted,
        Err(response) => return Ok(response),
    };

    Ok(serve_admitted(
        &state,
        &deployment,
        method,
        uri.path(),
        uri.query(),
        headers,
        body,
        admission.limits,
        admission.request_already_counted,
    )
    .await)
}

/// The mock a request's `Host` names with a domain of its own: the one
/// label before `MOCKFORGE_MOCKS_DOMAIN`, with the port taken off the host.
/// `None` for any other host, and for one with more than one label before
/// the domain, which would name no one mock.
pub(super) fn custom_domain_slug<'a>(host: &'a str, mocks_domain: &str) -> Option<&'a str> {
    let host = host.split(':').next().unwrap_or(host);
    host.strip_suffix(&format!(".{mocks_domain}"))
        .filter(|slug| !slug.is_empty() && !slug.contains('.'))
}

/// Why the registry answered an admitted request itself instead of the mock.
///
/// Also what the preflight limit answers a preflight it refuses (#1972).
#[derive(Debug, Clone, Copy)]
pub(super) struct Refused {
    pub(super) status: StatusCode,
    /// A stable name for the reason, for the client and the request log
    pub(super) reason: &'static str,
    /// What happened, for the client
    pub(super) message: &'static str,
}

impl Refused {
    /// More requests this second than the org's plan allows for one deployment
    pub(super) const RATE_LIMITED: Self = Self {
        status: StatusCode::TOO_MANY_REQUESTS,
        reason: "rate_limited",
        message: "This mock received more requests this second than the plan allows.",
    };

    /// No runtime is serving the mock right now
    const UNAVAILABLE: Self = Self {
        status: StatusCode::SERVICE_UNAVAILABLE,
        reason: "service_unavailable",
        message: "This mock is not serving requests right now.",
    };

    /// The refusal that stands for a status a serving step failed with.
    fn with_status(status: StatusCode) -> Self {
        let (reason, message) = match status {
            StatusCode::TOO_MANY_REQUESTS => {
                ("runtime_busy", "The shared mock runtime is at capacity. Try again in a moment.")
            }
            StatusCode::PAYLOAD_TOO_LARGE => {
                ("payload_too_large", "The request body is larger than the plan allows.")
            }
            StatusCode::SERVICE_UNAVAILABLE => return Self::UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT => ("timeout", "The mock took too long to answer."),
            StatusCode::BAD_REQUEST => ("bad_request", "The request could not be read."),
            StatusCode::METHOD_NOT_ALLOWED => {
                ("method_not_allowed", "This mock does not serve that method.")
            }
            StatusCode::BAD_GATEWAY => {
                ("bad_gateway", "The machine serving this mock could not be reached.")
            }
            StatusCode::INTERNAL_SERVER_ERROR => {
                ("internal_error", "The mock could not answer the request.")
            }
            _ => ("refused", "The registry refused the request."),
        };
        Self {
            status,
            reason,
            message,
        }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({
                "error": self.message,
                "reason": self.reason,
                "status": self.status.as_u16(),
            })),
        )
            .into_response()
    }
}

/// What the request log needs to know about an admitted request.
struct Admitted<'a> {
    method: &'a Method,
    path: &'a str,
    query: Option<&'a str>,
    /// The request's headers as the log stores them, credentials redacted
    headers: String,
    started: std::time::Instant,
}

/// Serve a request the org's quota has admitted, from this registry's own
/// runtime or from the deployment's machine.
///
/// Whatever this registry answers after admission is written to the
/// deployment's request log: the response of its own runtime, or its own
/// refusal (a rate limit, the body cap, a runtime that is full or down). A
/// Free org's request was counted at admission, so one that never reached
/// the log would be usage its owner cannot account for. A machine's
/// response is the exception: the machine records each request it serves
/// and ships the record here, so a record made here as well would be a
/// second entry for the same request. Of a machine's requests only a
/// refusal is recorded here, since the registry refused it before the
/// machine saw it and the machine has no record of it. An answer that
/// failed after the machine was sent the request is not a refusal: the
/// machine may have recorded it (#1972).
#[allow(clippy::too_many_arguments)]
async fn serve_admitted(
    state: &AppState,
    deployment: &HostedMock,
    method: Method,
    path: &str,
    query: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Body,
    limits: ProxyLimits,
    request_already_counted: bool,
) -> Response {
    let admitted = Admitted {
        method: &method,
        path,
        query,
        headers: crate::hosted_capture::capture_headers(&headers),
        started: std::time::Instant::now(),
    };

    // Enforce the RPS bucket before we touch the body. The body cap is
    // applied by whichever path reads it.
    let local = super::local_runtime::is_local(deployment);
    let served = match enforce_rps(state.redis.as_ref(), deployment.id, limits.rps).await {
        // Nothing bounds how many requests go past the rate limit, and each
        // is counted against the owner's quota. A few of them take an entry
        // in each second, standing for the rest (#1972).
        Err(_) => {
            let (entry, response) =
                entry_for(deployment, &admitted, None, Refused::RATE_LIMITED.into_response()).await;
            if let Some(entry) = crate::hosted_capture::refusal(entry) {
                crate::hosted_capture::enqueue(&state.hosted_capture_tx, entry);
            }
            return response;
        }
        Ok(()) if local => {
            serve_in_process(
                state,
                deployment,
                method.clone(),
                path,
                query,
                headers,
                body,
                limits.max_body_bytes,
            )
            .await
        }
        Ok(()) => match serve_from_machine(
            deployment,
            method.clone(),
            headers,
            body,
            path,
            query,
            limits.max_body_bytes,
        )
        .await
        {
            Ok(response) => Ok((response, None)),
            Err(MachineFailure::Before(refused)) => Err(refused),
            // The machine was sent the request, and may have served and
            // recorded it before the registry gave up on its answer. Its
            // record is the request's entry in the log: one made here as
            // well would be a second (#1972).
            Err(MachineFailure::After(refused)) => Ok((refused.into_response(), None)),
        },
    };
    let refused = served.is_err();
    let (response, request_body) = match served {
        Ok((response, request_body)) => (response, request_body),
        Err(refused) => (refused.into_response(), None),
    };

    let response = if local || refused {
        // A refusal held back for the deployment goes in first, so the log
        // keeps its order.
        for held in crate::hosted_capture::held_back(deployment.id) {
            crate::hosted_capture::enqueue(&state.hosted_capture_tx, held);
        }
        let (entry, response) = entry_for(deployment, &admitted, request_body, response).await;
        crate::hosted_capture::enqueue(&state.hosted_capture_tx, entry);
        response
    } else {
        response
    };
    bump_proxy_usage(state, deployment.org_id, &response, request_already_counted);
    response
}

/// Answer from the runtime this registry runs for the deployment, with the
/// request body as the log stores it.
#[allow(clippy::too_many_arguments)]
async fn serve_in_process(
    state: &AppState,
    deployment: &HostedMock,
    method: Method,
    path: &str,
    query: Option<&str>,
    headers: HeaderMap,
    body: axum::body::Body,
    max_body_bytes: usize,
) -> Result<(Response, Option<String>), Refused> {
    ensure_local_reservation(state, deployment)
        .await
        .map_err(Refused::with_status)?;
    let owner = carries_management_token(deployment, &headers);
    let (headers, body, request_body) = capture_request_body(&headers, body, max_body_bytes)
        .await
        .map_err(Refused::with_status)?;
    let mut response = super::local_runtime::serve(
        state.db.runtime_pool(),
        deployment,
        method,
        path,
        query,
        headers,
        body,
        max_body_bytes,
    )
    .await
    .map_err(Refused::with_status)?;
    // The runtime took the names of the rules it could not apply off the
    // response, and left a marker for the caller. The owner's own call gets
    // the names back.
    if owner {
        if let Some(errors) = response.extensions().get::<super::local_runtime::OverrideErrors>() {
            if let Ok(named) = axum::http::HeaderValue::from_str(&errors.0) {
                response
                    .headers_mut()
                    .insert(mockforge_openapi::openapi_routes::OVERRIDE_ERROR_HEADER, named);
            }
        }
    }
    Ok((response, request_body))
}

/// Whether a request to a served mock carries the mock's management token.
///
/// Only the mock's owner can read that token (#1085), so a request that
/// carries it is the owner's: a call to debug the mock. Such a call is told
/// which override rules could not be applied to its response, as the
/// request log tells the owner of every call. A caller without the token is
/// told only that a rule was skipped, since a rule's name and the paths its
/// patches aim at are the owner's (#1972).
fn carries_management_token(deployment: &HostedMock, headers: &HeaderMap) -> bool {
    let Some(presented) = headers
        .get(crate::handlers::management_token::MANAGEMENT_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    crate::handlers::management_token::token_for(deployment.id)
        .is_some_and(|expected| constant_time_eq(presented.as_bytes(), expected.as_bytes()))
}

/// Why a machine's answer could not be passed on
#[derive(Debug, Clone, Copy)]
enum MachineFailure {
    /// The request never reached the machine, which has no record of it
    Before(Refused),
    /// The request was sent to the machine, which may have served and
    /// recorded it: its answer did not come back in time, or in full
    After(Refused),
}

/// How long the registry waits for a machine's answer
const MACHINE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Shorter than [`MACHINE_TIMEOUT`], so a stalled connect is reported as a
/// connect failure rather than as a timeout after the request was sent.
const MACHINE_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Answer from the deployment's own machine.
#[allow(clippy::too_many_arguments)]
async fn serve_from_machine(
    deployment: &HostedMock,
    method: Method,
    headers: HeaderMap,
    body: axum::body::Body,
    path: &str,
    query: Option<&str>,
    max_body_bytes: usize,
) -> Result<Response, MachineFailure> {
    // Prefer internal_url for Fly.io internal routing.
    let base_url = deployment
        .internal_url
        .as_ref()
        .or(deployment.deployment_url.as_ref())
        .ok_or(MachineFailure::Before(Refused::UNAVAILABLE))?;
    let target_url = build_target_url(base_url, path, query);
    proxy_request(method, headers, body, &target_url, max_body_bytes, MACHINE_TIMEOUT).await
}

async fn capture_request_body(
    headers: &HeaderMap,
    body: axum::body::Body,
    max_body_bytes: usize,
) -> Result<(HeaderMap, axum::body::Body, Option<String>), StatusCode> {
    let bytes = axum::body::to_bytes(body, max_body_bytes)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let captured = crate::hosted_capture::capture_body(headers, &bytes);
    Ok((headers.clone(), axum::body::Body::from(bytes), captured))
}

/// Capture an answered request for its deployment's request log: the entry
/// for the log, and the response for the client.
async fn entry_for(
    deployment: &HostedMock,
    admitted: &Admitted<'_>,
    request_body: Option<String>,
    response: Response,
) -> (crate::hosted_capture::HostedCaptureEvent, Response) {
    let (response, body, response_size_bytes) =
        crate::hosted_capture::capture_response_body(response).await;
    (
        crate::hosted_capture::HostedCaptureEvent {
            capture_id: Uuid::new_v4().to_string(),
            deployment_id: deployment.id,
            workspace_id: deployment.workspace_id,
            org_id: deployment.org_id,
            method: admitted.method.as_str().to_string(),
            path: admitted.path.to_string(),
            query: admitted.query.map(str::to_string),
            status: response.status().as_u16() as i32,
            latency_ms: admitted.started.elapsed().as_millis().min(i64::MAX as u128) as i64,
            request_headers: admitted.headers.clone(),
            response_headers: logged_response_headers(&response),
            request_body,
            response_body: body,
            response_size_bytes,
            occurred_at: chrono::Utc::now(),
            source: "hosted".to_string(),
            refused_requests: 0,
        },
        response,
    )
}

/// The response's headers as its entry in the request log stores them. The
/// log keeps what the caller was not told: the override rules the registry's
/// runtime could not apply, which it names for the owner alone (#1972).
fn logged_response_headers(response: &Response) -> String {
    let mut headers = response.headers().clone();
    if let Some(errors) = response.extensions().get::<super::local_runtime::OverrideErrors>() {
        if let Ok(named) = axum::http::HeaderValue::from_str(&errors.0) {
            headers.insert(mockforge_openapi::openapi_routes::OVERRIDE_ERROR_HEADER, named);
        }
    }
    crate::hosted_capture::capture_headers(&headers)
}

/// Build the full target URL from base, path, and optional query string
fn build_target_url(base_url: &str, path: &str, query: Option<&str>) -> String {
    let mut url = format!("{}{}", base_url, path);
    if let Some(q) = query {
        url = format!("{}?{}", url, q);
    }
    url
}

/// Whether an absolute URL is one of this registry's public hosted-mock
/// routes: `/mocks/{org_id}/{slug}/...`, or `<slug>.<MOCKFORGE_MOCKS_DOMAIN>`
/// through the custom-domain fallback. Every request there is admitted,
/// metered and recorded as customer traffic, so the platform's own probes must
/// never be sent to one (#1941).
pub(crate) fn is_public_hosted_route(target: &str) -> bool {
    is_public_hosted_route_in(target, std::env::var("MOCKFORGE_MOCKS_DOMAIN").ok().as_deref())
}

/// [`is_public_hosted_route`] with the mocks domain given, so the rule can be
/// tested without the process environment. An address that cannot be parsed
/// counts as public: an unknown target is not requested.
fn is_public_hosted_route_in(target: &str, mocks_domain: Option<&str>) -> bool {
    let Ok(parsed) = url::Url::parse(target) else {
        return true;
    };
    if parsed.path().starts_with("/mocks/") {
        return true;
    }
    // Same match as `custom_domain_fallback`: one label, then the domain.
    let suffix = mocks_domain.map(|domain| format!(".{domain}"));
    parsed.host_str().is_some_and(|host| {
        suffix
            .as_deref()
            .and_then(|suffix| host.strip_suffix(suffix))
            .is_some_and(|label| !label.is_empty() && !label.contains('.'))
    })
}

async fn ensure_local_reservation(
    state: &AppState,
    deployment: &HostedMock,
) -> Result<(), StatusCode> {
    let authorized: bool = sqlx::query_scalar("SELECT capacity_reserved AND deletion_requested_at IS NULL FROM hosted_mocks WHERE id = $1 AND org_id = $2")
        .bind(deployment.id).bind(deployment.org_id).fetch_optional(state.db.pool()).await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?.unwrap_or(false);
    if authorized {
        Ok(())
    } else {
        Err(StatusCode::SERVICE_UNAVAILABLE)
    }
}

/// Proxy an HTTP request to a target URL and return the response.
///
/// `max_body_bytes` caps how much of the inbound body we will read into memory
/// before proxying. Requests larger than the cap are rejected with 413 — this
/// prevents a malicious customer from forcing the registry to buffer arbitrary
/// payloads and from amplifying Fly.io egress (#450).
async fn proxy_request(
    method: Method,
    headers: HeaderMap,
    body: axum::body::Body,
    target_url: &str,
    max_body_bytes: usize,
    timeout: std::time::Duration,
) -> Result<Response, MachineFailure> {
    let before = |status| MachineFailure::Before(Refused::with_status(status));
    let after = |status| MachineFailure::After(Refused::with_status(status));
    // A connect stall must fail as a connect error (logged as a refusal the
    // machine never saw), not as the overall timeout, which reads as "the
    // machine got it" and leaves the counted request with no log row.
    let client = reqwest::Client::builder()
        .connect_timeout(MACHINE_CONNECT_TIMEOUT)
        .build()
        .map_err(|_| before(StatusCode::BAD_GATEWAY))?;

    // Fast-path: reject obvious oversize bodies before reading them
    if let Some(declared) = headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
    {
        if declared > max_body_bytes {
            tracing::warn!(
                "Rejecting oversized proxy body: declared={} max={}",
                declared,
                max_body_bytes
            );
            return Err(before(StatusCode::PAYLOAD_TOO_LARGE));
        }
    }

    // Read body with the plan-derived cap. axum's to_bytes returns Err if the
    // stream exceeds the limit, which we surface as 413.
    let body_bytes = match axum::body::to_bytes(body, max_body_bytes).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("Proxy body read failed (cap={} bytes): {}", max_body_bytes, e);
            return Err(before(StatusCode::PAYLOAD_TOO_LARGE));
        }
    };

    // Build request based on method
    let request_builder = match method.as_str() {
        "GET" => client.get(target_url),
        "HEAD" => client.head(target_url),
        "POST" => {
            let mut req = client.post(target_url);
            if !body_bytes.is_empty() {
                req = req.body(body_bytes.to_vec());
            }
            req
        }
        "PUT" => {
            let mut req = client.put(target_url);
            if !body_bytes.is_empty() {
                req = req.body(body_bytes.to_vec());
            }
            req
        }
        "PATCH" => {
            let mut req = client.patch(target_url);
            if !body_bytes.is_empty() {
                req = req.body(body_bytes.to_vec());
            }
            req
        }
        "DELETE" => client.delete(target_url),
        _ => return Err(before(StatusCode::METHOD_NOT_ALLOWED)),
    };

    let mut request = request_builder.timeout(timeout);

    // Forward relevant headers
    for header_name in ["accept", "content-type", "authorization", "x-request-id"] {
        if let Some(value) = headers.get(header_name) {
            if let Ok(value_str) = value.to_str() {
                request = request.header(header_name, value_str);
            }
        }
    }

    // A request that could not be built, or whose connection could not be
    // made, never reached the machine. Any other failure came after it was
    // sent: the machine may have served it.
    let response = request.send().await.map_err(|e| {
        tracing::error!("Failed to proxy request to {}: {}", target_url, e);
        if e.is_builder() || e.is_connect() {
            before(StatusCode::BAD_GATEWAY)
        } else if e.is_timeout() {
            after(StatusCode::GATEWAY_TIMEOUT)
        } else {
            after(StatusCode::BAD_GATEWAY)
        }
    })?;

    // Convert response
    let status = StatusCode::from_u16(response.status().as_u16())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);

    let mut response_headers = Vec::new();
    for (key, value) in response.headers() {
        if let (Ok(header_name), Ok(value_str)) =
            (key.as_str().parse::<axum::http::HeaderName>(), value.to_str())
        {
            if let Ok(header_value) = axum::http::HeaderValue::from_str(value_str) {
                response_headers.push((header_name, header_value));
            }
        }
    }

    let resp_body = response.bytes().await.map_err(|e| {
        tracing::error!("Failed to read proxy response body: {}", e);
        if e.is_timeout() {
            after(StatusCode::GATEWAY_TIMEOUT)
        } else {
            after(StatusCode::BAD_GATEWAY)
        }
    })?;

    let mut response_builder = Response::builder().status(status);
    for (header_name, header_value) in response_headers {
        response_builder = response_builder.header(header_name, header_value);
    }

    response_builder.body(axum::body::Body::from(resp_body.to_vec())).map_err(|e| {
        tracing::error!("Failed to build proxy response: {}", e);
        after(StatusCode::INTERNAL_SERVER_ERROR)
    })
}

/// Read `requests_per_30d` from `limits_json`, treating `-1` as "unlimited"
/// and missing / wrong-type / non-positive values as the conservative Free-tier
/// default. Splitting this out keeps the JSON-parsing rules unit-testable
/// without needing a Postgres fixture.
fn monthly_request_limit(limits_json: &serde_json::Value) -> Option<i64> {
    match limits_json.get("requests_per_30d").and_then(|v| v.as_i64()) {
        Some(-1) => None, // -1 = unlimited (matches the sentinel used on Team plan)
        Some(n) if n > 0 => Some(n),
        // 0 ("disabled"), wrong JSON type, or missing → fall back so we never
        // accidentally open the gate.
        _ => Some(DEFAULT_REQUESTS_PER_30D),
    }
}

/// Read the configured hosted-mock overage-ceiling multiplier from
/// `MOCKFORGE_HOSTED_OVERAGE_CEILING_MULT`. Unset / unparsable / non-positive
/// values mean "no cutoff" (the default that honors the published pricing copy).
fn overage_ceiling_mult() -> i64 {
    std::env::var("MOCKFORGE_HOSTED_OVERAGE_CEILING_MULT")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_OVERAGE_CEILING_MULT)
}

/// Given the plan's monthly request limit and the configured overage-ceiling
/// multiplier, return the hard cutoff threshold, or `None` for "no cutoff".
///
/// A multiplier `<= 0` disables the cutoff entirely (mocks keep responding past
/// the plan limit). A positive `mult` caps proxy traffic at `mult × limit`,
/// saturating instead of overflowing on extreme inputs.
fn overage_cutoff(limit: i64, ceiling_mult: i64) -> Option<i64> {
    if ceiling_mult <= 0 {
        None
    } else {
        Some(limit.saturating_mul(ceiling_mult))
    }
}

/// Free plans have a hard monthly quota: admission is counted atomically
/// before forwarding, including accepted attempts that return upstream errors.
/// Paid plans retain response metering and optional overage ceilings.
/// Returns the effective body/RPS caps and whether admission counted the request.
async fn enforce_monthly_quota(state: &AppState, org_id: Uuid) -> Result<QuotaAdmission, Response> {
    let org = Organization::find_by_id(state.db.pool(), org_id)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?
        .ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let plan = crate::handlers::entitlements::effective_plan(state, &org)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let limits = crate::handlers::usage::limits_for_plan(state, &org, plan)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let admission = QuotaAdmission {
        request_already_counted: false,
        limits: proxy_limits_from_json(&limits),
    };
    // Free administrator overrides may explicitly disable requests with 0.
    let limit = if plan == Plan::Free {
        match limits.get("requests_per_30d").and_then(|v| v.as_i64()) {
            Some(-1) => None,
            Some(n) if n >= 0 => Some(n),
            _ => Some(DEFAULT_REQUESTS_PER_30D),
        }
    } else {
        monthly_request_limit(&limits)
    };
    if plan == Plan::Free {
        let limit = limit.unwrap_or(-1);
        let (admitted, used) =
            crate::store::with_org_context(state.db.runtime_pool(), org_id, |tx| {
                Box::pin(
                    async move { super::account_allowance::admit_request(tx, org_id, limit).await },
                )
            })
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
        if !admitted {
            return Err(ApiError::UsageLimitExceeded {
                limit_type: "requests".into(),
                current: used,
                max: limit,
                period: current_month_period(),
            }
            .into_response());
        }
        return Ok(QuotaAdmission {
            request_already_counted: true,
            ..admission
        });
    }

    let Some(limit) = limit else {
        return Ok(admission);
    };

    let mult = overage_ceiling_mult();
    let Some(cutoff) = overage_cutoff(limit, mult) else {
        return Ok(admission);
    };

    let used = match UsageCounter::get_or_create_current(state.db.pool(), org_id).await {
        Ok(counter) => counter.requests,
        Err(e) => {
            tracing::error!("Failed to read usage counter for org {}: {}", org_id, e);
            return Ok(admission); // fail open on DB read errors
        }
    };

    if used >= cutoff {
        tracing::warn!(
            "Hosted-mock overage ceiling reached for org {}: {}/{} ({}× plan limit {})",
            org_id,
            used,
            cutoff,
            mult,
            limit
        );
        Err(ApiError::UsageLimitExceeded {
            limit_type: "requests".to_string(),
            current: used,
            max: cutoff,
            period: current_month_period(),
        }
        .into_response())
    } else {
        Ok(admission)
    }
}

/// `Some((used, cutoff))` when the org has hit the opt-in hosted-mock overage
/// ceiling (`MOCKFORGE_HOSTED_OVERAGE_CEILING_MULT`), otherwise `None`. Fails
/// open on database errors, like the rest of the hot path.
pub(crate) async fn quota_ceiling_reached(pool: &sqlx::PgPool, org_id: Uuid) -> Option<(i64, i64)> {
    // No ceiling configured → no cutoff, and no need to touch the DB on the
    // hot path. This is the default that matches the pricing copy.
    let mult = overage_ceiling_mult();
    if mult <= 0 {
        return None;
    }

    let org = match Organization::find_by_id(pool, org_id).await {
        Ok(Some(org)) => org,
        Ok(None) => {
            tracing::warn!("Org {} not found while enforcing monthly quota", org_id);
            return None;
        }
        Err(e) => {
            tracing::error!("DB error loading org {} for monthly quota check: {}", org_id, e);
            return None;
        }
    };

    // Unlimited plan (Team), or a multiplier that yields no cutoff.
    let cutoff = overage_cutoff(monthly_request_limit(&org.limits())?, mult)?;

    let used = match UsageCounter::get_or_create_current(pool, org_id).await {
        Ok(counter) => counter.requests,
        Err(e) => {
            tracing::error!("Failed to read usage counter for org {}: {}", org_id, e);
            return None; // fail open on DB read errors
        }
    };

    if used >= cutoff {
        tracing::warn!(
            "Hosted-mock overage ceiling reached for org {}: {}/{} ({}x plan limit)",
            org_id,
            used,
            cutoff,
            mult
        );
        Some((used, cutoff))
    } else {
        None
    }
}

/// Bump the org's monthly request counter after a successful proxy response.
///
/// Only response-metered requests count 2xx; Free admission was already
/// persisted. This matches the convention in the auth-route rate-limit
/// middleware so error responses don't burn quota for the customer. Spawned
/// detached so the response isn't blocked on the counter write.
///
/// Synchronous fn (no `.await` here) so the caller can drop `&Response` before
/// returning it — the upstream `axum::body::Body` is not `Sync`, and holding
/// the reference across a suspension point would break the `Handler` Send
/// bound on `route_request`.
fn bump_proxy_usage(
    state: &AppState,
    org_id: Uuid,
    response: &Response,
    request_already_counted: bool,
) {
    if !response.status().is_success() {
        return;
    }

    let response_size = response
        .headers()
        .get("content-length")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| response.body().size_hint().exact().and_then(|size| i64::try_from(size).ok()))
        .unwrap_or(256);

    let pool = state.db.runtime_pool().clone();
    let redis = state.redis.clone();
    tokio::spawn(async move {
        if let Err(e) = record_proxy_usage(
            &pool,
            redis.as_ref(),
            org_id,
            response_size,
            request_already_counted,
        )
        .await
        {
            tracing::error!("Failed to increment proxy usage for org {}: {:?}", org_id, e);
        }
    });
}

/// Resolved per-deployment proxy limits sourced from the owning org's
/// `limits_json`. See `get_default_limits` in mockforge-registry-core for the
/// per-plan defaults.
#[derive(Debug, Clone, Copy)]
struct QuotaAdmission {
    request_already_counted: bool,
    limits: ProxyLimits,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProxyLimits {
    /// Max inbound request body size in bytes (cap → HTTP 413)
    pub(crate) max_body_bytes: usize,
    /// Per-deployment requests-per-second cap (overage → HTTP 429)
    pub(crate) rps: i64,
}

/// Derive proxy caps from a raw `limits_json` value. Pure helper — extracted
/// so the parsing rules can be unit-tested without
/// a Postgres fixture.
///
/// Missing, non-integer, or non-positive entries fall back to the conservative
/// `DEFAULT_*` constants above. Non-positive values are treated as "field
/// absent" rather than "disabled" because a stored `0` (or sentinel `-1` used
/// elsewhere for "unlimited") would otherwise unlock unbounded bodies/RPS,
/// defeating the entire point of this limit set.
fn proxy_limits_from_json(limits_json: &serde_json::Value) -> ProxyLimits {
    let body_mb = limits_json
        .get("mock_request_body_mb")
        .and_then(|v| v.as_i64())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_MOCK_REQUEST_BODY_MB);
    let rps = limits_json
        .get("mock_rps_limit")
        .and_then(|v| v.as_i64())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_MOCK_RPS_LIMIT);

    ProxyLimits {
        max_body_bytes: (body_mb as usize).saturating_mul(1024 * 1024),
        rps,
    }
}

/// Look up the org's `limits_json` and derive the per-deployment proxy caps.
///
/// On any DB error or missing org we return the conservative built-in defaults
/// rather than failing the request — the caps exist to *prevent* runaway cost,
/// so an unavailable database shouldn't open the floodgates.
pub(crate) async fn resolve_proxy_limits(pool: &sqlx::PgPool, org_id: Uuid) -> ProxyLimits {
    let limits_json = match Organization::find_by_id(pool, org_id).await {
        Ok(Some(org)) => org.limits(),
        Ok(None) => {
            tracing::warn!("Org {} not found while resolving proxy limits", org_id);
            serde_json::Value::Null
        }
        Err(e) => {
            tracing::error!("DB error resolving proxy limits for org {}: {}", org_id, e);
            serde_json::Value::Null
        }
    };

    proxy_limits_from_json(&limits_json)
}

/// Per-deployment RPS check using a fixed 1-second Redis window.
///
/// Returns 429 if the deployment has already served `>= rps` requests in the
/// current epoch second. If Redis is unavailable we log and allow the request —
/// the body cap remains an absolute safety floor even without Redis.
///
/// A preflight at a hosted mock goes through it too (#1972).
pub(super) async fn enforce_rps(
    redis: Option<&RedisPool>,
    deployment_id: Uuid,
    rps: i64,
) -> Result<(), StatusCode> {
    let Some(pool) = redis else {
        tracing::debug!(
            "Redis not configured — skipping RPS enforcement for deployment {}",
            deployment_id
        );
        return Ok(());
    };

    let bucket = chrono::Utc::now().timestamp();
    let key = format!("mock_rps:{}:{}", deployment_id, bucket);

    // 2s expiry so the key clears itself; current bucket only lives for ~1s
    // but a 2s TTL covers clock skew on read.
    match pool.increment_with_expiry(&key, 2).await {
        Ok(count) if count > rps => {
            tracing::info!("RPS cap hit for deployment {}: {}/{}", deployment_id, count, rps);
            Err(StatusCode::TOO_MANY_REQUESTS)
        }
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::error!("Redis RPS check failed for deployment {}: {}", deployment_id, e);
            // Fail open: don't take the whole proxy offline if Redis hiccups
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Both mock routes, with the real patterns, reach a handler using the
    /// real extractor (#1280).
    #[tokio::test]
    async fn mock_routes_extract_org_and_slug_with_and_without_a_subpath() {
        use tower::ServiceExt;
        async fn echo(Path(route): Path<MockRoute>) -> String {
            format!("{}|{}", route.org_id, route.slug)
        }
        let app = Router::new()
            .route(MOCK_SUBPATH_ROUTE, any(echo))
            .route(MOCK_ROUTE_SLASH, any(echo))
            .route(MOCK_ROUTE, any(echo));
        for uri in [
            "/mocks/org-1/shop",
            "/mocks/org-1/shop/",
            "/mocks/org-1/shop/__mockforge/health",
            "/mocks/org-1/shop/api/v1/users/42?x=1",
        ] {
            let response = app
                .clone()
                .oneshot(axum::http::Request::get(uri).body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{uri}");
            let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(&body[..], b"org-1|shop", "{uri}");
        }
    }

    #[test]
    fn monthly_limit_pro_plan_default() {
        assert_eq!(monthly_request_limit(&json!({ "requests_per_30d": 250_000 })), Some(250_000));
    }

    #[test]
    fn monthly_limit_team_plan_default() {
        assert_eq!(
            monthly_request_limit(&json!({ "requests_per_30d": 1_000_000 })),
            Some(1_000_000)
        );
    }

    #[test]
    fn monthly_limit_unlimited_sentinel() {
        // -1 is the "unlimited" sentinel used elsewhere in limits_json
        assert_eq!(monthly_request_limit(&json!({ "requests_per_30d": -1 })), None);
    }

    #[test]
    fn monthly_limit_zero_falls_back_to_default() {
        // 0 would mean "no requests allowed ever" — almost certainly a
        // misconfiguration, fall back instead of bricking the proxy.
        assert_eq!(
            monthly_request_limit(&json!({ "requests_per_30d": 0 })),
            Some(DEFAULT_REQUESTS_PER_30D)
        );
    }

    #[test]
    fn monthly_limit_missing_field_falls_back() {
        assert_eq!(monthly_request_limit(&json!({})), Some(DEFAULT_REQUESTS_PER_30D));
    }

    #[test]
    fn monthly_limit_null_json_falls_back() {
        assert_eq!(monthly_request_limit(&serde_json::Value::Null), Some(DEFAULT_REQUESTS_PER_30D));
    }

    #[test]
    fn monthly_limit_wrong_json_type_falls_back() {
        // Defensive against limits_json corruption — string "250000" should
        // not be parsed as an integer here, fall back to the default.
        assert_eq!(
            monthly_request_limit(&json!({ "requests_per_30d": "250000" })),
            Some(DEFAULT_REQUESTS_PER_30D)
        );
    }

    // ───────────────── #748 soft overage / no-cutoff ─────────────────

    #[test]
    fn overage_cutoff_disabled_by_default() {
        // mult <= 0 → no cutoff: mocks keep responding past the plan limit,
        // honoring the "no cutoff" pricing promise.
        assert_eq!(overage_cutoff(10_000, DEFAULT_OVERAGE_CEILING_MULT), None);
        assert_eq!(overage_cutoff(10_000, 0), None);
        assert_eq!(overage_cutoff(10_000, -5), None);
    }

    #[test]
    fn overage_cutoff_positive_multiplier_caps_at_multiple() {
        // A positive ceiling caps at mult × plan limit — an abuse ceiling well
        // above the plan allotment, not the allotment itself.
        assert_eq!(overage_cutoff(10_000, 10), Some(100_000));
        assert_eq!(overage_cutoff(250_000, 2), Some(500_000));
        assert_eq!(overage_cutoff(1_000_000, 1), Some(1_000_000));
    }

    #[test]
    fn billing_exempt_org_has_no_monthly_limit_or_overage_cutoff() {
        let free = Plan::Free.default_limits();
        let exempt = mockforge_registry_core::models::organization::billing_exempt_limits();
        // Free has a finite monthly limit, so a positive ceiling cuts it off.
        let free_limit = monthly_request_limit(&free).expect("Free is metered");
        assert_eq!(overage_cutoff(free_limit, 2), Some(20_000));
        // Exempt has none, so no ceiling multiplier can produce a cutoff.
        assert_eq!(monthly_request_limit(&exempt), None);
        // The body and RPS caps stay at Team's values for exempt orgs.
        let caps = proxy_limits_from_json(&exempt);
        assert_eq!(caps.max_body_bytes, 50 * 1024 * 1024);
        assert_eq!(caps.rps, 1000);
    }

    #[test]
    fn overage_cutoff_saturates_on_overflow() {
        // Hostile/extreme inputs saturate rather than wrap.
        assert_eq!(overage_cutoff(i64::MAX, 2), Some(i64::MAX));
    }

    // ───────────────── #1941 platform probes are not customer traffic ─────────────────

    #[test]
    fn public_hosted_mock_routes_are_never_probe_targets() {
        let domain = Some("mocks.mockforge.dev");
        for target in [
            "https://api.mockforge.dev/mocks/5b0e7d64-9cb2-4cf5-a2c2-6a5f4b2ff7f1/meridian-claims-api/health/live",
            "http://127.0.0.1:3000/mocks/5b0e7d64/meridian-claims-api/metrics",
            "https://meridian-claims-api.mocks.mockforge.dev/health/live",
            "https://meridian-claims-api.mocks.mockforge.dev",
            "https://meridian-claims-api.mocks.mockforge.dev:8443/health/live",
            "not a url",
        ] {
            assert!(is_public_hosted_route_in(target, domain), "{target}");
        }
        // A provider's own address serves the mock without metering it.
        for target in [
            "https://mockforge-5b0e7d64-meridian-claims-api.fly.dev/health/live",
            "https://mocks.mockforge.dev/5b0e7d64/meridian-claims-api/metrics",
            "https://mockforge.dev/api/v1/health",
        ] {
            assert!(!is_public_hosted_route_in(target, domain), "{target}");
        }
    }

    #[test]
    fn a_custom_domain_is_a_public_route_only_when_the_registry_serves_it() {
        let target = "https://meridian-claims-api.mocks.example/health/live";
        assert!(is_public_hosted_route_in(target, Some("mocks.example")));
        // Without the setting the fallback answers nothing, so this is an
        // ordinary external address.
        assert!(!is_public_hosted_route_in(target, None));
        assert!(!is_public_hosted_route_in(target, Some("")));
    }

    // ───────────────── #450 body cap + RPS ─────────────────

    #[test]
    fn proxy_limits_pro_plan_defaults() {
        let limits = proxy_limits_from_json(&json!({
            "mock_request_body_mb": 10,
            "mock_rps_limit": 100,
        }));
        assert_eq!(limits.max_body_bytes, 10 * 1024 * 1024);
        assert_eq!(limits.rps, 100);
    }

    #[test]
    fn proxy_limits_team_plan_defaults() {
        let limits = proxy_limits_from_json(&json!({
            "mock_request_body_mb": 50,
            "mock_rps_limit": 1000,
        }));
        assert_eq!(limits.max_body_bytes, 50 * 1024 * 1024);
        assert_eq!(limits.rps, 1000);
    }

    #[test]
    fn proxy_limits_missing_fields_fall_back_to_built_in_defaults() {
        // Legacy orgs without these fields must NOT get unbounded proxies.
        let limits = proxy_limits_from_json(&json!({}));
        assert_eq!(limits.max_body_bytes, DEFAULT_MOCK_REQUEST_BODY_MB as usize * 1024 * 1024);
        assert_eq!(limits.rps, DEFAULT_MOCK_RPS_LIMIT);
    }

    #[test]
    fn proxy_limits_null_json_falls_back() {
        // DB error / org-not-found path
        let limits = proxy_limits_from_json(&serde_json::Value::Null);
        assert_eq!(limits.max_body_bytes, DEFAULT_MOCK_REQUEST_BODY_MB as usize * 1024 * 1024);
        assert_eq!(limits.rps, DEFAULT_MOCK_RPS_LIMIT);
    }

    #[test]
    fn proxy_limits_non_positive_values_treated_as_missing() {
        // -1 ("unlimited" sentinel used elsewhere) and 0 ("disabled") would
        // both bypass the cost ceiling — explicitly reject them.
        let limits = proxy_limits_from_json(&json!({
            "mock_request_body_mb": -1,
            "mock_rps_limit": 0,
        }));
        assert_eq!(limits.max_body_bytes, DEFAULT_MOCK_REQUEST_BODY_MB as usize * 1024 * 1024);
        assert_eq!(limits.rps, DEFAULT_MOCK_RPS_LIMIT);
    }

    #[test]
    fn proxy_limits_string_values_treated_as_missing() {
        // Defensive against `limits_json` corruption — wrong JSON types fall
        // through to defaults rather than panic.
        let limits = proxy_limits_from_json(&json!({
            "mock_request_body_mb": "10",
            "mock_rps_limit": "100",
        }));
        assert_eq!(limits.max_body_bytes, DEFAULT_MOCK_REQUEST_BODY_MB as usize * 1024 * 1024);
        assert_eq!(limits.rps, DEFAULT_MOCK_RPS_LIMIT);
    }

    #[test]
    fn proxy_limits_extreme_body_mb_does_not_overflow() {
        // saturating_mul guards against a hostile i64 → usize blow-up
        let limits = proxy_limits_from_json(&json!({
            "mock_request_body_mb": i64::MAX,
            "mock_rps_limit": 100,
        }));
        assert_eq!(limits.max_body_bytes, usize::MAX);
    }

    /// A machine that accepts a connection and answers it with `answer`, or
    /// holds it open without answering when `answer` is `None`.
    async fn machine(answer: Option<&'static [u8]>) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await;
            match answer {
                Some(answer) => {
                    socket.write_all(answer).await.unwrap();
                    // Closed with the body short of its length.
                }
                None => tokio::time::sleep(std::time::Duration::from_secs(60)).await,
            }
        });
        (url, task)
    }

    async fn ask(url: &str, timeout: std::time::Duration) -> Result<Response, MachineFailure> {
        proxy_request(
            Method::GET,
            HeaderMap::new(),
            axum::body::Body::empty(),
            &format!("{url}/users/1"),
            1024,
            timeout,
        )
        .await
    }

    /// A machine that was sent the request may have served and recorded it,
    /// though its answer never came back: a timeout, or a body cut short, is
    /// not a refusal the registry records (#1972). A machine that could not
    /// be reached has no record, so that one is.
    #[tokio::test]
    async fn a_machine_failure_says_whether_the_machine_was_sent_the_request() {
        let (silent, task) = machine(None).await;
        match ask(&silent, std::time::Duration::from_millis(200)).await {
            Err(MachineFailure::After(refused)) => {
                assert_eq!(refused.status, StatusCode::GATEWAY_TIMEOUT)
            }
            other => panic!("a timeout after sending: {:?}", other.map(|r| r.status())),
        }
        task.abort();

        let (cut_short, task) =
            machine(Some(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nshort")).await;
        match ask(&cut_short, std::time::Duration::from_secs(5)).await {
            Err(MachineFailure::After(refused)) => {
                assert_eq!(refused.status, StatusCode::BAD_GATEWAY)
            }
            other => panic!("a body cut short: {:?}", other.map(|r| r.status())),
        }
        task.await.unwrap();

        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unreachable = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        match ask(&unreachable, std::time::Duration::from_secs(5)).await {
            Err(MachineFailure::Before(refused)) => {
                assert_eq!(refused.status, StatusCode::BAD_GATEWAY)
            }
            other => panic!("a machine not reached: {:?}", other.map(|r| r.status())),
        }
    }

    #[tokio::test]
    async fn enforce_rps_without_redis_is_allow_through() {
        // The proxy must keep serving when Redis isn't configured. The body
        // cap remains an absolute safety floor in that scenario.
        let result = enforce_rps(None, Uuid::new_v4(), 100).await;
        assert!(result.is_ok());
    }

    // ───────────────── counted requests are in the log ─────────────────

    #[test]
    fn a_custom_domain_names_the_mock_in_its_one_label() {
        let domain = "mocks.mockforge.dev";
        for (host, slug) in [
            ("meridian.mocks.mockforge.dev", Some("meridian")),
            ("meridian.mocks.mockforge.dev:8443", Some("meridian")),
        ] {
            assert_eq!(custom_domain_slug(host, domain), slug, "{host}");
        }
        for other in [
            "meridian.mocks.mockforge.dev.evil.example",
            "a.b.mocks.mockforge.dev",
            ".mocks.mockforge.dev",
            "mocks.mockforge.dev",
            "api.mockforge.dev",
            "",
        ] {
            assert_eq!(custom_domain_slug(other, domain), None, "{other}");
        }
    }

    /// A call passes for the owner's only with the mock's management token
    /// (#1972). The token it passes with is the owner's to read; that a call
    /// with it is told the skipped rules is said by the integration tests.
    #[test]
    fn a_call_is_the_owners_only_with_the_mocks_management_token() {
        let deployment =
            crate::deployment::cloudflare::tests::deployment(&["http"], serde_json::json!({}));
        assert!(!carries_management_token(&deployment, &HeaderMap::new()));
        let mut headers = HeaderMap::new();
        headers.insert(
            crate::handlers::management_token::MANAGEMENT_TOKEN_HEADER,
            "not-the-mocks-token".parse().unwrap(),
        );
        assert!(!carries_management_token(&deployment, &headers));
    }

    /// The request log keeps what a caller of a mock is not told: the
    /// override rules its response's router could not apply, by name
    /// (#1972). The caller has the marker, and a response that skipped
    /// nothing logs the headers it has.
    #[test]
    fn the_request_log_keeps_the_rule_names_a_caller_is_not_told() {
        use mockforge_openapi::openapi_routes::OVERRIDE_ERROR_HEADER;

        let mut response = StatusCode::OK.into_response();
        response
            .headers_mut()
            .insert(OVERRIDE_ERROR_HEADER.clone(), "override-rule-skipped".parse().unwrap());
        response.extensions_mut().insert(super::super::local_runtime::OverrideErrors(
            "override rule 0 (\"gold tier\"): replace \"/tier\" does not apply to this response"
                .to_string(),
        ));
        let logged: serde_json::Value =
            serde_json::from_str(&logged_response_headers(&response)).unwrap();
        assert_eq!(
            logged["x-mockforge-override-error"],
            "override rule 0 (\"gold tier\"): replace \"/tier\" does not apply to this response"
        );
        assert_eq!(
            response.headers()[&OVERRIDE_ERROR_HEADER],
            "override-rule-skipped",
            "what the caller was given is not changed"
        );

        let plain = StatusCode::OK.into_response();
        assert_eq!(logged_response_headers(&plain), "{}");
    }

    async fn refusal_body(refused: Refused) -> (StatusCode, serde_json::Value) {
        let response = refused.into_response();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// The client and the request log read the same reason from a refusal,
    /// and it keeps the status the serving step failed with.
    #[tokio::test]
    async fn every_refusal_keeps_its_status_and_names_its_reason() {
        let (status, body) = refusal_body(Refused::RATE_LIMITED).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body["reason"], "rate_limited");
        assert_eq!(body["status"], 429);
        assert!(body["error"].as_str().unwrap().ends_with('.'));

        for (code, reason) in [
            // A full shared runtime is not the plan's rate limit.
            (429, "runtime_busy"),
            (400, "bad_request"),
            (405, "method_not_allowed"),
            (413, "payload_too_large"),
            (500, "internal_error"),
            (502, "bad_gateway"),
            (503, "service_unavailable"),
            (504, "timeout"),
            (418, "refused"),
        ] {
            let (status, body) =
                refusal_body(Refused::with_status(StatusCode::from_u16(code).unwrap())).await;
            assert_eq!(status.as_u16(), code);
            assert_eq!(body["reason"], reason, "{code}");
            assert_eq!(body["status"], code);
            assert!(body["error"].as_str().unwrap().ends_with('.'), "{code}");
        }
    }
}
