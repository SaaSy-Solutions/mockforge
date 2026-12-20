//! Outbound webhook simulations for hosted mocks.
//!
//! This endpoint deliberately makes the registry an egress client. Target
//! validation, signing, bounded delivery, redaction, and persistence are all
//! part of the feature rather than separate operational concerns.

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderName, HeaderValue},
    Json,
};
use futures_util::StreamExt;
use mockforge_bench::ssrf::{check_url, guarded_client_builder, validate_target_url, Policy};
use mockforge_contracts::webhook_signatures::{self, Delivery, Provider};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::{
    error::{ApiError, ApiResult},
    middleware::{
        permission_check::PermissionChecker, permissions::Permission, resolve_org_context, AuthUser,
    },
    models::{HostedMock, Plan},
    AppState,
};

const MAX_EVENTS: usize = 10;
const MAX_TOTAL_DELAY_MS: u64 = 30_000;
const MAX_PAYLOAD_BYTES: usize = 256 * 1024;
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
const WEBHOOK_SIMULATION_SOURCE: &str = "webhook_simulation";

const RECENT_WEBHOOK_SIMULATION_DELIVERIES_SQL: &str = r#"
SELECT COUNT(*)
FROM runtime_captures rc
JOIN hosted_mocks hm ON hm.id = rc.deployment_id
WHERE hm.org_id = $1
  AND rc.source = 'webhook_simulation'
  AND rc.occurred_at >= NOW() - INTERVAL '1 hour'
"#;

/// Request body for one ordered simulation sequence.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookSimulationRequest {
    /// Public HTTP or HTTPS endpoint that receives the events.
    pub target_url: String,
    /// Provider name from the webhook signing table.
    pub provider: String,
    /// Optional deployment secret reference. Without it deliveries are unsigned.
    pub secret_name: Option<String>,
    /// Events sent in the order given.
    pub events: Vec<WebhookSimulationEventRequest>,
}

/// One event in a simulation sequence.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookSimulationEventRequest {
    /// Caller-visible event type. GitHub and Shopify also carry it in their event header.
    pub event_type: String,
    /// JSON payload sent as the webhook body. Twilio payloads are encoded as forms.
    pub payload: serde_json::Value,
    /// Optional delay before this event, in milliseconds.
    pub delay_ms: Option<u64>,
}

/// What happened to one delivery.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WebhookSimulationEventResult {
    pub event_type: String,
    pub status: Option<u16>,
    pub error: Option<String>,
    pub duration_ms: u64,
}

type EncodedPayload = (Vec<u8>, Vec<(String, String)>, &'static str);

struct PreparedDelivery {
    body: Vec<u8>,
    headers: HeaderMap,
}

struct DeliveryExecution {
    result: WebhookSimulationEventResult,
    capture_id: String,
    occurred_at: chrono::DateTime<chrono::Utc>,
    request_headers: String,
    request_body: Option<String>,
    response_headers: String,
    response_body: Option<String>,
    response_size_bytes: i64,
}

fn validate_event_limits(events: &[WebhookSimulationEventRequest]) -> ApiResult<()> {
    if events.is_empty() {
        return Err(ApiError::ValidationFailed(
            "At least one webhook event is required".to_string(),
        ));
    }
    if events.len() > MAX_EVENTS {
        return Err(ApiError::ValidationFailed(format!(
            "At most {MAX_EVENTS} webhook events may be sent in one simulation"
        )));
    }
    let total_delay = events
        .iter()
        .fold(0_u64, |total, event| total.saturating_add(event.delay_ms.unwrap_or(0)));
    if total_delay > MAX_TOTAL_DELAY_MS {
        return Err(ApiError::ValidationFailed(format!(
            "Webhook event delays may total at most {MAX_TOTAL_DELAY_MS} milliseconds"
        )));
    }
    for event in events {
        let size = serde_json::to_vec(&event.payload)
            .map_err(|_| {
                ApiError::ValidationFailed(format!(
                    "Payload for event '{}' is not valid JSON",
                    event.event_type
                ))
            })?
            .len();
        if size > MAX_PAYLOAD_BYTES {
            return Err(ApiError::ValidationFailed(format!(
                "Payload for event '{}' exceeds 256 KiB",
                event.event_type
            )));
        }
    }
    Ok(())
}

async fn validated_target_url(raw: &str, policy: Policy) -> ApiResult<url::Url> {
    let url = url::Url::parse(raw)
        .map_err(|_| ApiError::ValidationFailed("Invalid webhook target URL".to_string()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ApiError::ValidationFailed(
            "Webhook target URLs must not contain login credentials".to_string(),
        ));
    }
    check_url(&url, policy).map_err(|_| {
        ApiError::ValidationFailed(
            "Webhook target URL must use a public HTTP or HTTPS endpoint".to_string(),
        )
    })?;
    validate_target_url(raw, policy).await.map_err(|_| {
        ApiError::ValidationFailed(
            "Webhook target URL must resolve only to public HTTP or HTTPS addresses".to_string(),
        )
    })?;
    Ok(url)
}

async fn signing_secret(
    state: &AppState,
    deployment: &HostedMock,
    secret_name: Option<&str>,
) -> ApiResult<Option<String>> {
    let Some(name) = secret_name else {
        return Ok(None);
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::ValidationFailed("Webhook secret name may not be empty".to_string()));
    }
    let org_id = deployment.org_id;
    let deployment_id = deployment.id;
    let lookup_name = name.to_string();
    let encrypted = crate::store::with_org_context(state.db.runtime_pool(), org_id, move |tx| {
        Box::pin(async move {
            let encrypted = sqlx::query_scalar::<_, String>(
                "SELECT secret_encrypted FROM hosted_mock_webhook_secrets \
                 WHERE deployment_id = $1 AND org_id = $2 AND name = $3",
            )
            .bind(deployment_id)
            .bind(org_id)
            .bind(lookup_name)
            .fetch_optional(&mut **tx)
            .await?;
            Ok(encrypted)
        })
    })
    .await?;
    let Some(encrypted) = encrypted else {
        return Err(ApiError::InvalidRequest("Webhook secret not found".to_string()));
    };
    crate::secret_crypto::decrypt_api_key(&encrypted).map(Some)
}

fn form_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn encode_payload(
    provider: Provider,
    payload: &serde_json::Value,
) -> Result<EncodedPayload, String> {
    if provider.scheme() != webhook_signatures::Scheme::UrlAndParameters {
        let body = serde_json::to_vec(payload)
            .map_err(|_| "the payload could not be encoded as JSON".to_string())?;
        return Ok((body, Vec::new(), "application/json"));
    }
    let object = payload
        .as_object()
        .ok_or_else(|| "a Twilio payload must be a JSON object".to_string())?;
    let mut form: Vec<(String, String)> =
        object.iter().map(|(name, value)| (name.clone(), form_value(value))).collect();
    form.sort();
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form.iter().map(|(name, value)| (name.as_str(), value.as_str())))
        .finish()
        .into_bytes();
    Ok((encoded, form, "application/x-www-form-urlencoded"))
}

fn form_signing_url(target: &url::Url) -> String {
    let mut url = target.clone();
    url.set_fragment(None);
    url.to_string()
}

fn event_type_header(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::Github => Some("x-github-event"),
        Provider::Shopify => Some("x-shopify-topic"),
        _ => None,
    }
}

fn insert_header(headers: &mut HeaderMap, name: &str, value: &str) -> Result<(), String> {
    let lower = name.to_ascii_lowercase();
    let name = HeaderName::from_bytes(lower.as_bytes())
        .map_err(|_| "a webhook header name is invalid".to_string())?;
    let value = HeaderValue::from_str(value)
        .map_err(|_| "a webhook header value is invalid".to_string())?;
    headers.insert(name, value);
    Ok(())
}

fn prepare_delivery(
    provider: Provider,
    secret: Option<&str>,
    target: &url::Url,
    event: &WebhookSimulationEventRequest,
    delivery_id: &str,
    at: u64,
) -> Result<PreparedDelivery, String> {
    let (body, form, content_type) = encode_payload(provider, &event.payload)?;
    if body.len() > 3 * MAX_PAYLOAD_BYTES {
        return Err("the encoded webhook body is too large".to_string());
    }
    let form_refs: Vec<(&str, &str)> =
        form.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
    let signing_url = form_signing_url(target);
    let mut delivery = Delivery::now(&body).at(at).with_id(delivery_id);
    if provider.scheme() == webhook_signatures::Scheme::UrlAndParameters {
        delivery = delivery.with_form(&signing_url, &form_refs);
    }
    let signed = match secret {
        Some(secret) if provider.scheme().with_shared_secret() => {
            webhook_signatures::headers(provider, secret, &delivery)
        }
        Some(secret) => {
            let key = webhook_signatures::key_pair(provider, secret)
                .map_err(|why| format!("the provider cannot use the named secret: {why}"))?;
            webhook_signatures::headers_with_key_pair(provider, &key, &delivery)
        }
        None => Ok(Default::default()),
    }
    .map_err(|why| format!("the provider cannot sign this delivery: {why}"))?;

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(match content_type {
            "application/json" => "application/json",
            _ => "application/x-www-form-urlencoded",
        }),
    );
    if let Some(name) = event_type_header(provider) {
        insert_header(&mut headers, name, &event.event_type)?;
    }
    for (name, value) in signed {
        insert_header(&mut headers, name, &value)?;
    }
    Ok(PreparedDelivery { body, headers })
}

fn delivery_client(policy: Policy) -> Result<reqwest::Client, reqwest::Error> {
    // No redirect is stricter than the guarded redirect policy: a 3xx answer
    // is the delivery result rather than a second egress request.
    guarded_client_builder(policy)
        .connect_timeout(DELIVERY_TIMEOUT)
        .timeout(DELIVERY_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

fn short_delivery_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "delivery timed out".to_string()
    } else if error.is_connect() {
        "could not connect to the target".to_string()
    } else if error.is_request() {
        "the webhook request could not be sent".to_string()
    } else {
        "webhook delivery failed".to_string()
    }
}

fn failed_execution(
    event: &WebhookSimulationEventRequest,
    capture_id: String,
    occurred_at: chrono::DateTime<chrono::Utc>,
    started: Instant,
    error: String,
) -> DeliveryExecution {
    let empty = HeaderMap::new();
    DeliveryExecution {
        result: WebhookSimulationEventResult {
            event_type: event.event_type.clone(),
            status: None,
            error: Some(error),
            duration_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        },
        capture_id,
        occurred_at,
        request_headers: crate::hosted_capture::capture_headers(&empty),
        request_body: None,
        response_headers: crate::hosted_capture::capture_headers(&empty),
        response_body: None,
        response_size_bytes: 0,
    }
}

async fn capture_response(response: reqwest::Response) -> (String, Option<String>, i64) {
    let headers = response.headers().clone();
    let rendered_headers = crate::hosted_capture::capture_headers(&headers);
    let declared_size = response.content_length();
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    let mut received = 0_u64;
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        received = received.saturating_add(chunk.len() as u64);
        let remaining = crate::hosted_capture::BODY_LIMIT.saturating_sub(bytes.len());
        if remaining > 0 {
            let take = remaining.min(chunk.len());
            bytes.extend_from_slice(&chunk[..take]);
        }
        if received >= crate::hosted_capture::BODY_LIMIT as u64 {
            break;
        }
    }
    let body = crate::hosted_capture::capture_body(&headers, &bytes);
    let size = declared_size.unwrap_or(received).min(i64::MAX as u64) as i64;
    (rendered_headers, body, size)
}

async fn deliver_one(
    target: &url::Url,
    provider: Provider,
    secret: Option<&str>,
    event: &WebhookSimulationEventRequest,
    policy: Policy,
) -> DeliveryExecution {
    let capture_uuid = Uuid::new_v4();
    let capture_id = capture_uuid.to_string();
    let delivery_id = format!("msg_{}", capture_uuid.simple());
    let occurred_at = chrono::Utc::now();
    let started = Instant::now();
    if check_url(target, policy).is_err() {
        return failed_execution(
            event,
            capture_id,
            occurred_at,
            started,
            "target URL is not permitted".to_string(),
        );
    }
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let prepared = match prepare_delivery(provider, secret, target, event, &delivery_id, at) {
        Ok(prepared) => prepared,
        Err(error) => {
            return failed_execution(event, capture_id, occurred_at, started, error);
        }
    };
    let client = match delivery_client(policy) {
        Ok(client) => client,
        Err(_) => {
            return failed_execution(
                event,
                capture_id,
                occurred_at,
                started,
                "the webhook delivery client is unavailable".to_string(),
            );
        }
    };

    let request_headers =
        crate::hosted_capture::capture_headers_redacting(&prepared.headers, &[provider.header()]);
    let request_body = crate::hosted_capture::capture_body(&prepared.headers, &prepared.body);
    let request = client
        .post(target.clone())
        .headers(prepared.headers.clone())
        .body(prepared.body.clone());

    let (status, error, response_headers, response_body, response_size_bytes) =
        match request.send().await {
            Ok(response) => {
                let status = Some(response.status().as_u16());
                let (headers, body, size) = capture_response(response).await;
                (status, None, headers, body, size)
            }
            Err(send_error) => {
                let empty = HeaderMap::new();
                (
                    None,
                    Some(short_delivery_error(&send_error)),
                    crate::hosted_capture::capture_headers(&empty),
                    None,
                    0,
                )
            }
        };
    let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    DeliveryExecution {
        result: WebhookSimulationEventResult {
            event_type: event.event_type.clone(),
            status,
            error,
            duration_ms,
        },
        capture_id,
        occurred_at,
        request_headers,
        request_body,
        response_headers,
        response_body,
        response_size_bytes,
    }
}

/// Orgs with a simulation in flight on this replica. Captures are persisted
/// asynchronously, so parallel requests would all see the same hourly count;
/// one simulation per org at a time keeps the limit meaningful.
static IN_FLIGHT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<Uuid>>> =
    std::sync::LazyLock::new(Default::default);

struct InFlightGuard(Uuid);

impl InFlightGuard {
    fn acquire(org_id: Uuid) -> Option<Self> {
        let mut set = IN_FLIGHT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        set.insert(org_id).then(|| Self(org_id))
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.0);
    }
}

fn hourly_delivery_limit(plan: Plan) -> i64 {
    match plan {
        Plan::Free => 20,
        Plan::Pro => 500,
        Plan::Team => 5000,
    }
}

async fn recent_simulation_deliveries(state: &AppState, org_id: Uuid) -> ApiResult<i64> {
    crate::store::with_org_context(state.db.runtime_pool(), org_id, move |tx| {
        Box::pin(async move {
            let count = sqlx::query_scalar::<_, i64>(RECENT_WEBHOOK_SIMULATION_DELIVERIES_SQL)
                .bind(org_id)
                .fetch_one(&mut **tx)
                .await?;
            Ok(count)
        })
    })
    .await
    .map_err(Into::into)
}

/// `POST /api/v1/hosted-mocks/{deployment_id}/webhook-simulations`
pub async fn simulate_webhooks(
    State(state): State<AppState>,
    AuthUser(user_id): AuthUser,
    headers: HeaderMap,
    Path(deployment_id): Path<Uuid>,
    Json(request): Json<WebhookSimulationRequest>,
) -> ApiResult<Json<Vec<WebhookSimulationEventResult>>> {
    let org_ctx = resolve_org_context(&state, user_id, &headers, None)
        .await
        .map_err(|_| ApiError::InvalidRequest("Organization not found".to_string()))?;
    PermissionChecker::new(&state)
        .require_permission(user_id, org_ctx.org_id, Permission::HostedMockUpdate)
        .await?;
    let deployment = state
        .store
        .find_hosted_mock_by_id(deployment_id)
        .await?
        .ok_or_else(|| ApiError::InvalidRequest("Deployment not found".to_string()))?;
    if deployment.org_id != org_ctx.org_id {
        return Err(ApiError::InvalidRequest("Deployment not found".to_string()));
    }

    validate_event_limits(&request.events)?;
    let provider = Provider::named(&request.provider).ok_or_else(|| {
        ApiError::ValidationFailed(format!("Unknown webhook provider '{}'", request.provider))
    })?;
    let target = validated_target_url(&request.target_url, Policy::strict()).await?;
    let secret = signing_secret(&state, &deployment, request.secret_name.as_deref()).await?;

    // Validate every delivery before any network traffic leaves the registry.
    // Signing failures are request failures, not partial event sequences.
    for event in &request.events {
        prepare_delivery(provider, secret.as_deref(), &target, event, "msg_probe", 0).map_err(
            |why| {
                ApiError::ValidationFailed(format!(
                    "Event '{}' cannot be delivered: {why}",
                    event.event_type
                ))
            },
        )?;
    }

    let _in_flight = InFlightGuard::acquire(org_ctx.org_id).ok_or_else(|| {
        ApiError::RateLimitExceeded(
            "A webhook simulation is already running for this organization".to_string(),
        )
    })?;
    let plan = crate::handlers::entitlements::effective_plan(&state, &org_ctx.org).await?;
    let limit = hourly_delivery_limit(plan);
    let used = recent_simulation_deliveries(&state, org_ctx.org_id).await?;
    let planned = i64::try_from(request.events.len()).unwrap_or(i64::MAX);
    if used.saturating_add(planned) > limit {
        return Err(ApiError::RateLimitExceeded(format!(
            "Webhook simulation limit reached for this plan: {used}/{limit} deliveries in the last hour"
        )));
    }

    let mut results = Vec::with_capacity(request.events.len());
    for event in &request.events {
        if let Some(delay_ms) = event.delay_ms {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        let execution =
            deliver_one(&target, provider, secret.as_deref(), event, Policy::strict()).await;
        crate::hosted_capture::enqueue(
            &state.hosted_capture_tx,
            crate::hosted_capture::HostedCaptureEvent {
                capture_id: execution.capture_id,
                deployment_id: deployment.id,
                workspace_id: deployment.workspace_id,
                org_id: deployment.org_id,
                method: "POST".to_string(),
                path: target.path().to_string(),
                query: target.query().map(str::to_string),
                status: execution.result.status.map(i32::from).unwrap_or(0),
                latency_ms: execution.result.duration_ms.min(i64::MAX as u64) as i64,
                request_headers: execution.request_headers,
                response_headers: execution.response_headers,
                request_body: execution.request_body,
                response_body: execution.response_body,
                response_size_bytes: execution.response_size_bytes,
                occurred_at: execution.occurred_at,
                source: WEBHOOK_SIMULATION_SOURCE.to_string(),
            },
        );
        results.push(execution.result);
    }

    Ok(Json(results))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Bytes,
        extract::State,
        http::{HeaderMap, StatusCode},
        response::Redirect,
        routing::post,
        Router,
    };
    use mockforge_contracts::webhook_signatures::{received, Key, Provider, Received, Verdict};
    use serde_json::json;
    use tokio::sync::mpsc;

    fn event(
        event_type: &str,
        payload: serde_json::Value,
        delay_ms: Option<u64>,
    ) -> WebhookSimulationEventRequest {
        WebhookSimulationEventRequest {
            event_type: event_type.to_string(),
            payload,
            delay_ms,
        }
    }

    #[tokio::test]
    async fn webhook_simulation_refuses_private_local_and_credentialed_targets_before_connecting() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        for target in [
            "http://127.0.0.1/".to_string(),
            "http://169.254.169.254/latest/meta-data".to_string(),
            "http://10.0.0.1/hook".to_string(),
            format!("http://localhost:{port}/hook"),
            format!("http://user:password@127.0.0.1:{port}/hook"),
        ] {
            assert!(
                validated_target_url(&target, Policy::strict()).await.is_err(),
                "{target} must be refused"
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "a refused target was connected to"
        );
    }

    #[tokio::test]
    async fn webhook_simulation_loopback_delivery_uses_test_policy_and_verifiable_signature() {
        let (seen_tx, mut seen_rx) = mpsc::channel::<(HeaderMap, Bytes)>(2);
        let app = Router::new()
            .route("/redirect", post(|| async { Redirect::temporary("/hook") }))
            .route(
                "/hook",
                post(
                    move |State(sender): State<mpsc::Sender<(HeaderMap, Bytes)>>,
                          headers: HeaderMap,
                          body: Bytes| async move {
                        sender.send((headers, body)).await.unwrap();
                        StatusCode::CREATED
                    },
                ),
            )
            .with_state(seen_tx);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let target_text = format!("http://{address}/hook");
        let target = url::Url::parse(&target_text).unwrap();
        let payload = json!({"zen": "test", "hook_id": 42});
        let test_event = event("ping", payload.clone(), None);
        let secret = "test signing secret";

        let strict =
            deliver_one(&target, Provider::Github, Some(secret), &test_event, Policy::strict())
                .await;
        assert!(strict.result.status.is_none());
        assert!(strict.result.error.is_some());
        assert!(
            tokio::time::timeout(Duration::from_millis(100), seen_rx.recv())
                .await
                .is_err(),
            "the strict policy delivered to loopback"
        );

        let delivered =
            deliver_one(&target, Provider::Github, Some(secret), &test_event, Policy::for_test())
                .await;
        assert_eq!(delivered.result.status, Some(201));
        assert_eq!(delivered.result.error, None);
        let (headers, body) =
            tokio::time::timeout(Duration::from_secs(2), seen_rx.recv())
                .await
                .unwrap()
                .unwrap();
        assert!(headers.contains_key(Provider::Github.header()));
        assert_eq!(body.as_ref(), serde_json::to_vec(&payload).unwrap());

        let wire_headers: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| {
                (name.as_str().to_string(), value.to_str().unwrap_or_default().to_string())
            })
            .collect();
        let received_event = Received {
            headers: &wire_headers,
            body: &body,
            form: None,
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(
            received(Provider::Github, Key::Shared(secret), &received_event, now),
            Ok(Verdict::TheProviders)
        );

        let redirect_target = url::Url::parse(&format!("http://{address}/redirect")).unwrap();
        let redirected = deliver_one(
            &redirect_target,
            Provider::Github,
            Some(secret),
            &test_event,
            Policy::for_test(),
        )
        .await;
        assert_eq!(redirected.result.status, Some(307));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), seen_rx.recv())
                .await
                .is_err(),
            "a redirect was followed"
        );
        server.abort();
    }

    #[test]
    fn webhook_simulation_allows_one_in_flight_run_per_org() {
        let org = Uuid::new_v4();
        let first = InFlightGuard::acquire(org).expect("first run starts");
        assert!(InFlightGuard::acquire(org).is_none(), "parallel run must be refused");
        assert!(InFlightGuard::acquire(Uuid::new_v4()).is_some(), "other orgs are unaffected");
        drop(first);
        assert!(InFlightGuard::acquire(org).is_some(), "guard releases on drop");
    }

    #[test]
    fn webhook_simulation_event_limits_are_enforced() {
        let valid = event("ping", json!({"ok": true}), None);
        assert!(validate_event_limits(&vec![valid.clone(); 10]).is_ok());
        assert!(validate_event_limits(&vec![valid.clone(); 11]).is_err());

        let delayed = vec![
            event("first", json!({}), Some(20_000)),
            event("second", json!({}), Some(10_000)),
        ];
        assert!(validate_event_limits(&delayed).is_ok());
        let too_slow = vec![
            event("first", json!({}), Some(20_000)),
            event("second", json!({}), Some(10_001)),
        ];
        assert!(validate_event_limits(&too_slow).is_err());

        let oversized = event("oversized", json!({"data": "x".repeat(256 * 1024)}), None);
        assert!(validate_event_limits(&[oversized]).is_err());
    }

    #[test]
    fn webhook_simulation_rate_limit_query_counts_only_this_org_and_source() {
        let normalized = RECENT_WEBHOOK_SIMULATION_DELIVERIES_SQL
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        assert!(normalized.contains("from runtime_captures rc"));
        assert!(normalized.contains("join hosted_mocks hm on hm.id = rc.deployment_id"));
        assert!(normalized.contains("hm.org_id = $1"));
        assert!(normalized.contains("rc.source = 'webhook_simulation'"));
        assert!(normalized.contains("interval '1 hour'"));
        assert!(!normalized.contains("rc.source = 'hosted'"));
    }
}
