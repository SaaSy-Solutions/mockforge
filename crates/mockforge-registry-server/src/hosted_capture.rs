//! Bounded asynchronous persistence for requests served by the hosted local runtime.
//!
//! A request is counted against its org before it is served, and this is
//! where it is itemized. A capture the queue cannot take, or the writer
//! cannot store, is a counted request missing from the request log, so each
//! is counted and logged here.
//!
//! The queue is every deployment's. Requests past a deployment's
//! requests-per-second limit are the one traffic nothing bounds the number
//! of, so a few entries a second are taken for them and the rest go in with
//! a later entry of their deployment, each entry standing for all it was
//! held back with (#1972).

use axum::{body::Body, http::HeaderMap, response::Response};
use chrono::{Datelike, NaiveDate, Utc};
use prometheus::IntCounter;
use serde_json::{Map, Value};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::middleware::request_id::decode_query_component;

pub(crate) const BODY_LIMIT: usize = 16 * 1024;

/// What a stored capture says in place of a credential
const REDACTED: &str = "[redacted]";
const CHANNEL_CAPACITY: usize = 10_000;

#[derive(Debug, Clone)]
pub struct HostedCaptureEvent {
    pub capture_id: String,
    pub deployment_id: Uuid,
    pub workspace_id: Option<Uuid>,
    pub org_id: Uuid,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub status: i32,
    pub latency_ms: i64,
    pub request_headers: String,
    pub response_headers: String,
    pub request_body: Option<String>,
    pub response_body: Option<String>,
    pub response_size_bytes: i64,
    pub occurred_at: chrono::DateTime<Utc>,
    pub source: String,
    /// Requests besides its own that this entry stands for. They were
    /// refused by the registry's rate limit and counted with this entry
    /// instead of in entries of their own (#1972)
    pub refused_requests: i64,
}

#[cfg(test)]
pub(crate) fn test_event(deployment_id: Uuid, org_id: Uuid) -> HostedCaptureEvent {
    HostedCaptureEvent {
        capture_id: Uuid::new_v4().to_string(),
        deployment_id,
        workspace_id: None,
        org_id,
        method: "GET".into(),
        path: "/captured".into(),
        query: None,
        status: 201,
        latency_ms: 12,
        request_headers: "{}".into(),
        response_headers: "{}".into(),
        request_body: None,
        response_body: None,
        response_size_bytes: 0,
        occurred_at: Utc::now(),
        source: "hosted".to_string(),
        refused_requests: 0,
    }
}

pub fn channel() -> (mpsc::Sender<HostedCaptureEvent>, mpsc::Receiver<HostedCaptureEvent>) {
    mpsc::channel(CHANNEL_CAPACITY)
}

pub fn capture_headers(headers: &HeaderMap) -> String {
    capture_headers_redacting(headers, &[])
}

pub fn capture_headers_redacting(headers: &HeaderMap, additional: &[&str]) -> String {
    let mut result = Map::new();
    for (name, value) in headers {
        let name_lower = name.as_str().to_ascii_lowercase();
        let rendered = if should_redact(&name_lower, additional) {
            REDACTED.to_string()
        } else {
            value.to_str().unwrap_or("[binary]").to_string()
        };
        result.insert(name.as_str().to_string(), Value::String(rendered));
    }
    Value::Object(result).to_string()
}

fn should_redact(name: &str, additional: &[&str]) -> bool {
    matches!(
        name,
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
    ) || ["token", "secret", "key"].iter().any(|needle| name.contains(needle))
        || additional.iter().any(|extra| name == extra.to_ascii_lowercase())
}

/// Query parameters whose values are credentials. None of them is stored in
/// the request log (#1972).
const CREDENTIAL_QUERY_PARAMETERS: &[&str] = &[
    "api_key",
    "apikey",
    "api-key",
    "x-api-key",
    "subscription-key",
    "access_token",
    "refresh_token",
    "id_token",
    "auth_token",
    "token",
    "client_secret",
    "secret",
    "password",
    "passwd",
    "signature",
    "sig",
];

/// A request's query string with the values of credentials replaced, as the
/// request log stores it.
///
/// A parameter is matched by name, case-insensitively and after
/// percent-decoding the name, as the request log's own redaction of a URI
/// does. The rest of the string is kept as written.
///
/// A capture's query may also be a JSON object of names to values: the
/// recorder stores a broker message's metadata that way. Its members are
/// matched by the same names, at any depth (#1972).
pub fn redact_query(query: &str) -> String {
    if query.trim_start().starts_with('{') {
        if let Ok(Value::Object(mut fields)) = serde_json::from_str::<Value>(query) {
            return if redact_credential_members(&mut fields) {
                Value::Object(fields).to_string()
            } else {
                query.to_string()
            };
        }
    }
    query
        .split('&')
        .map(|pair| {
            let name = pair.split('=').next().unwrap_or_default();
            if is_credential_parameter(&decode_query_component(name)) {
                format!("{name}={REDACTED}")
            } else {
                pair.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn is_credential_parameter(name: &str) -> bool {
    CREDENTIAL_QUERY_PARAMETERS.contains(&name.to_ascii_lowercase().as_str())
}

/// Replace the value of every member of `fields` named as a credential, and
/// look inside the others. Whether anything was replaced.
fn redact_credential_members(fields: &mut serde_json::Map<String, Value>) -> bool {
    let mut redacted = false;
    for (name, value) in fields.iter_mut() {
        if is_credential_parameter(name) {
            if value.as_str() != Some(REDACTED) {
                *value = Value::String(REDACTED.to_string());
                redacted = true;
            }
        } else {
            redacted |= redact_credential_values(value);
        }
    }
    redacted
}

fn redact_credential_values(value: &mut Value) -> bool {
    match value {
        Value::Object(fields) => redact_credential_members(fields),
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |redacted, item| redact_credential_values(item) | redacted),
        _ => false,
    }
}

/// Whether a `Content-Type` is a form's, whose body is a query string
fn is_form_content_type(value: &str) -> bool {
    value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .eq_ignore_ascii_case("application/x-www-form-urlencoded")
}

/// A form body as the request log stores it: its credentials redacted by the
/// names a query's are, when the stored headers say it is a form (#1972).
/// Any other body is kept as it was.
pub fn redact_stored_form_body(stored_headers: &str, body: &str) -> String {
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(stored_headers) else {
        return body.to_string();
    };
    let form = fields.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-type")
            && value.as_str().is_some_and(is_form_content_type)
    });
    if form {
        redact_query(body)
    } else {
        body.to_string()
    }
}

/// A stored capture's headers with credentials redacted (#1972).
///
/// Headers come to the request log as a JSON object of names to values from
/// whoever made the capture: a request this registry served, a webhook
/// simulation, or a machine that recorded the request itself. Each redacts
/// what it knows of; this runs where every capture is stored, so that one
/// which redacted nothing, or did not know a name, stores no credential.
pub fn redact_stored_headers(headers: &str) -> String {
    let Ok(Value::Object(mut fields)) = serde_json::from_str(headers) else {
        return headers.to_string();
    };
    let mut redacted = false;
    for (name, value) in &mut fields {
        if should_redact(&name.to_ascii_lowercase(), &[]) && value.as_str() != Some(REDACTED) {
            *value = Value::String(REDACTED.to_string());
            redacted = true;
        }
    }
    if redacted {
        Value::Object(fields).to_string()
    } else {
        headers.to_string()
    }
}

pub fn capture_body(headers: &HeaderMap, body: &[u8]) -> Option<String> {
    let textual = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_text_content_type);
    if !textual {
        return None;
    }
    let text = String::from_utf8_lossy(&body[..body.len().min(BODY_LIMIT)]).into_owned();
    // A form's body is a query string, and its credentials are redacted the
    // same way (#1972).
    let form = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_form_content_type);
    Some(if form { redact_query(&text) } else { text })
}

pub async fn capture_response_body(response: Response) -> (Response, Option<String>, i64) {
    // Never buffer a streaming response: the client would wait for the end.
    let streaming = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.trim_start().to_ascii_lowercase().starts_with("text/event-stream")
        });
    if streaming {
        return (response, None, 0);
    }
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
    let size = bytes.len().min(i64::MAX as usize) as i64;
    let captured = capture_body(&parts.headers, &bytes);
    (Response::from_parts(parts, Body::from(bytes)), captured, size)
}

fn is_text_content_type(value: &str) -> bool {
    let mime = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    mime.starts_with("text/")
        || mime == "application/json"
        || mime.ends_with("+json")
        || mime == "application/xml"
        || mime.ends_with("+xml")
        || mime == "application/javascript"
        || mime == "application/x-www-form-urlencoded"
}

/// Captures this process dropped since it started, because its queue was full.
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// `DROPPED` as a metric, on the registry the `/metrics` endpoint scrapes.
static DROPPED_METRIC: LazyLock<IntCounter> = LazyLock::new(|| {
    loss_counter(
        "mockforge_hosted_capture_dropped_total",
        "Hosted mock requests that were counted but are missing from the request \
         log, because the capture queue was full",
    )
});

/// Captures this process took off its queue since it started but could not
/// write to the request log.
static UNWRITTEN: AtomicU64 = AtomicU64::new(0);

/// `UNWRITTEN` as a metric, on the registry the `/metrics` endpoint scrapes.
static UNWRITTEN_METRIC: LazyLock<IntCounter> = LazyLock::new(|| {
    loss_counter(
        "mockforge_hosted_capture_unwritten_total",
        "Hosted mock requests that were counted but are missing from the request \
         log, because their capture could not be stored",
    )
});

/// A counter for request-log entries this process lost, exported to
/// `/metrics`. Registration fails only when the counter is already there, and
/// the counter still counts.
fn loss_counter(name: &str, help: &str) -> IntCounter {
    let counter = IntCounter::new(name, help).expect("a fixed, valid name and help");
    if let Err(error) = mockforge_observability::get_global_registry()
        .registry()
        .register(Box::new(counter.clone()))
    {
        tracing::warn!(%error, "A request-log loss counter is not exported to /metrics");
    }
    counter
}

/// Entries the request log takes of one deployment's rate-limit refusals in
/// one second (#1972).
///
/// Every request past a deployment's requests-per-second limit is refused,
/// and counted against the owner's quota all the same, so it belongs in the
/// log. Nothing bounds how many there are: a caller may send any rate. One
/// entry each, they would fill the capture queue, which every deployment
/// shares, and push other tenants' requests out of their logs. So a
/// deployment's refusals take this many entries a second. The others are
/// held back, and go in with the deployment's next entry or on the writer's
/// next pass, each entry standing for all it was held back with.
pub const REFUSAL_ENTRIES_PER_SECOND: u32 = 10;

/// How long the writer goes at most before writing the entries held back
const HELD_BACK_FOR: std::time::Duration = std::time::Duration::from_secs(1);

/// The most deployments whose refusals are remembered before those with
/// nothing held back are forgotten
const MAX_REMEMBERED_DEPLOYMENTS: usize = 4096;

/// A deployment's rate-limit refusals in the second its entries were taken
#[derive(Debug, Default)]
struct Refusals {
    /// The second the entries were taken in
    second: i64,
    /// Entries taken in `second`
    entries: u32,
    /// The last refusal that took no entry. It stands for every refusal
    /// held back since the deployment's last entry, until that entry or the
    /// writer's next pass takes it.
    held_back: Option<HostedCaptureEvent>,
}

static REFUSALS: LazyLock<Mutex<HashMap<Uuid, Refusals>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn refusals() -> std::sync::MutexGuard<'static, HashMap<Uuid, Refusals>> {
    REFUSALS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The entry the request log takes of a request the rate limit refused
/// (#1972): `Some` when the log takes it now, and `None` when it is held
/// back for the deployment's next entry or the writer's next pass.
///
/// An entry that is taken stands for every refusal held back since the
/// deployment's last one. So does one that is held back, which replaces the
/// one held before it.
pub fn refusal(entry: HostedCaptureEvent) -> Option<HostedCaptureEvent> {
    let mut refusals = refusals();
    let taken = hold_back_or_take(&mut refusals, entry);
    if taken.is_none() {
        COALESCED_METRIC.inc();
    }
    taken
}

/// [`refusal`] on a given table, counting nothing anywhere else
fn hold_back_or_take(
    refusals: &mut HashMap<Uuid, Refusals>,
    mut entry: HostedCaptureEvent,
) -> Option<HostedCaptureEvent> {
    if !refusals.contains_key(&entry.deployment_id) && refusals.len() >= MAX_REMEMBERED_DEPLOYMENTS
    {
        refusals.retain(|_, remembered| remembered.held_back.is_some());
    }
    let second = entry.occurred_at.timestamp();
    let remembered = refusals.entry(entry.deployment_id).or_default();
    if remembered.second != second {
        remembered.second = second;
        remembered.entries = 0;
    }
    // The entry stands for itself and for every refusal held back since the
    // deployment's last entry.
    entry.refused_requests +=
        remembered.held_back.take().map_or(0, |held| held.refused_requests + 1);
    if remembered.entries >= REFUSAL_ENTRIES_PER_SECOND {
        remembered.held_back = Some(entry);
        return None;
    }
    remembered.entries += 1;
    stands_for_requests(&mut entry);
    Some(entry)
}

/// The entries held back for a deployment, each standing for the refusals
/// it was held back with, for the entry about to be written for it
pub fn held_back(deployment_id: Uuid) -> Vec<HostedCaptureEvent> {
    refusals()
        .get_mut(&deployment_id)
        .and_then(|remembered| remembered.held_back.take())
        .into_iter()
        .map(|mut entry| {
            stands_for_requests(&mut entry);
            entry
        })
        .collect()
}

/// Every entry held back, for the writer's next pass
pub fn held_back_by_any() -> Vec<HostedCaptureEvent> {
    refusals()
        .values_mut()
        .filter_map(|remembered| remembered.held_back.take())
        .map(|mut entry| {
            stands_for_requests(&mut entry);
            entry
        })
        .collect()
}

/// Say on the log's copy of a refusal how many requests its entry stands
/// for. The client's own response was not changed.
fn stands_for_requests(entry: &mut HostedCaptureEvent) {
    let stands_for = 1 + entry.refused_requests.max(0);
    let Some(text) = entry.response_body.as_mut() else {
        return;
    };
    if stands_for <= 1 {
        return;
    }
    if let Ok(Value::Object(mut refusal)) = serde_json::from_str(text) {
        refusal.insert("requests".to_string(), serde_json::json!(stands_for));
        *text = Value::Object(refusal).to_string();
    }
}

/// Rate-limit refusals held back to go in with a later request-log entry of
/// their deployment, instead of an entry of their own.
static COALESCED_METRIC: LazyLock<IntCounter> = LazyLock::new(|| {
    loss_counter(
        "mockforge_hosted_refusals_coalesced_total",
        "Hosted mock requests the registry refused at its rate limit and counted with a later \
         request-log entry of their deployment, instead of an entry of their own",
    )
});

/// Captures this process dropped because its queue was full.
pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

/// Captures this process could not write to the request log.
pub fn unwritten() -> u64 {
    UNWRITTEN.load(Ordering::Relaxed)
}

pub fn enqueue(tx: &mpsc::Sender<HostedCaptureEvent>, event: HostedCaptureEvent) {
    if let Err(error) = tx.try_send(event) {
        let count = DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
        DROPPED_METRIC.inc();
        if count == 1 || count.is_power_of_two() {
            tracing::warn!(
                dropped = count,
                queue_full = matches!(error, mpsc::error::TrySendError::Full(_)),
                "Hosted request capture queue dropped events: requests are counted but \
                 missing from the request log"
            );
        }
    }
}

pub fn start_writer(pool: PgPool, mut rx: mpsc::Receiver<HostedCaptureEvent>) {
    // Export both loss counters from the start, at zero: a scrape can then
    // tell that nothing was lost from the counters never having been made.
    LazyLock::force(&DROPPED_METRIC);
    LazyLock::force(&UNWRITTEN_METRIC);
    LazyLock::force(&COALESCED_METRIC);
    tokio::spawn(async move {
        let mut batch = Vec::with_capacity(100);
        let mut passed = std::time::Instant::now();
        loop {
            // The next capture, or a pass with none once HELD_BACK_FOR has
            // gone by: the entries held back go in on every pass that is
            // that far from the last, whether or not anything came in
            // (#1972).
            let wait = HELD_BACK_FOR.saturating_sub(passed.elapsed());
            let first = match tokio::time::timeout(wait, rx.recv()).await {
                Ok(Some(first)) => Some(first),
                Ok(None) => break,
                Err(_) => None,
            };
            if let Some(first) = first {
                batch.push(first);
                while batch.len() < 100 {
                    match rx.try_recv() {
                        Ok(event) => batch.push(event),
                        Err(_) => break,
                    }
                }
            }
            if passed.elapsed() >= HELD_BACK_FOR {
                batch.extend(held_back_by_any());
                passed = std::time::Instant::now();
            }
            for event in batch.drain(..) {
                if let Err(error) = persist_event(&pool, event).await {
                    UNWRITTEN.fetch_add(1, Ordering::Relaxed);
                    UNWRITTEN_METRIC.inc();
                    tracing::warn!(%error, "Failed to persist hosted request capture");
                }
            }
        }
    });
}

pub async fn persist_event(
    pool: &PgPool,
    mut event: HostedCaptureEvent,
) -> Result<(), sqlx::Error> {
    // Credentials are redacted here, where every capture is stored, whatever
    // produced it (#1972).
    event.query = event.query.as_deref().map(redact_query);
    event.request_headers = redact_stored_headers(&event.request_headers);
    event.response_headers = redact_stored_headers(&event.response_headers);
    let period = NaiveDate::from_ymd_opt(event.occurred_at.year(), event.occurred_at.month(), 1)
        .expect("valid month start");
    let response_bytes = event.response_size_bytes;
    let source = event.source.clone();
    // An entry stands for the requests it was counted with (#1972). They
    // were all refused with 429, so they count as 4xx.
    let refused = event.refused_requests.max(0);
    let stands_for = 1 + refused;
    crate::store::with_org_context(pool, event.org_id, move |tx| {
        Box::pin(async move {
            let inserted = sqlx::query(
                r#"INSERT INTO runtime_captures
                (deployment_id, workspace_id, capture_id, protocol, occurred_at, method, path,
                 query_params, request_headers, request_body, request_body_encoding, status_code,
                 response_status_code, response_headers, response_body, response_body_encoding,
                 duration_ms, response_size_bytes, response_timestamp, source)
                VALUES ($1,$2,$3,'http',$4,$5,$6,$7,$8,$9,'utf8',$10,$10,$11,$12,'utf8',$13,$14,$4,$15)
                ON CONFLICT (deployment_id, capture_id) DO NOTHING"#,
            )
            .bind(event.deployment_id)
            .bind(event.workspace_id)
            .bind(event.capture_id)
            .bind(event.occurred_at)
            .bind(event.method)
            .bind(event.path)
            .bind(event.query)
            .bind(event.request_headers)
            .bind(event.request_body)
            .bind(event.status)
            .bind(event.response_headers)
            .bind(event.response_body)
            .bind(event.latency_ms)
            .bind(response_bytes)
            .bind(&source)
            .execute(&mut **tx)
            .await?.rows_affected() == 1;

            // Only inbound traffic served by the mock counts toward its
            // request metrics. Outbound simulations are logged, not served.
            if !inserted || source != "hosted" {
                return Ok(());
            }

            sqlx::query(
                r#"INSERT INTO deployment_metrics
                (hosted_mock_id, period_start, requests, requests_2xx, requests_4xx, requests_5xx,
                 egress_bytes, avg_response_time_ms)
                VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
                ON CONFLICT (hosted_mock_id, period_start) DO UPDATE SET
                  requests = deployment_metrics.requests + $3,
                  requests_2xx = deployment_metrics.requests_2xx + $4,
                  requests_4xx = deployment_metrics.requests_4xx + $5,
                  requests_5xx = deployment_metrics.requests_5xx + $6,
                  egress_bytes = deployment_metrics.egress_bytes + $7,
                avg_response_time_ms = ROUND((deployment_metrics.requests * deployment_metrics.avg_response_time_ms + $3 * $8)::numeric / (deployment_metrics.requests + $3))::bigint,
                  updated_at = NOW()"#,
            )
            .bind(event.deployment_id)
            .bind(period)
            .bind(stands_for)
            .bind(i64::from((200..300).contains(&event.status)))
            .bind(i64::from((400..500).contains(&event.status)) + refused)
            .bind(i64::from((500..600).contains(&event.status)))
            .bind(response_bytes)
            .bind(event.latency_ms)
            .execute(&mut **tx)
            .await?;
            Ok(())
        })
    })
    .await.map_err(|error| match error {
        crate::store::StoreError::Database(db_error) => db_error,
        other => sqlx::Error::Protocol(other.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_sensitive_headers_case_insensitively() {
        let headers = [
            ("Authorization", "Bearer abc"),
            ("Cookie", "session=abc"),
            ("Set-Cookie", "sid=abc"),
            ("X-Api-Key", "abc"),
            ("X-Refresh-Token", "abc"),
            ("X-Client-Secret", "abc"),
            ("X-Private-Key", "abc"),
            ("User-Agent", "test"),
        ];
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.insert(name, value.parse().unwrap());
        }
        let value: Value = serde_json::from_str(&capture_headers(&map)).unwrap();
        for name in [
            "authorization",
            "cookie",
            "set-cookie",
            "x-api-key",
            "x-refresh-token",
            "x-client-secret",
            "x-private-key",
        ] {
            assert_eq!(value[name], "[redacted]");
        }
        assert_eq!(value["user-agent"], "test");
    }

    /// A proxy's credential is a credential: the header a client authenticates
    /// to a proxy with was stored as it was sent (#1972). The header that
    /// names a proxy's scheme in a response is not one.
    #[test]
    fn a_proxy_credential_is_redacted_in_captured_headers() {
        let mut map = HeaderMap::new();
        map.insert("Proxy-Authorization", "Basic c2VjcmV0".parse().unwrap());
        map.insert("proxy-authenticate", "Basic realm=\"proxy\"".parse().unwrap());
        let value: Value = serde_json::from_str(&capture_headers(&map)).unwrap();
        assert_eq!(value["proxy-authorization"], REDACTED);
        assert_eq!(value["proxy-authenticate"], "Basic realm=\"proxy\"");
    }

    /// Credentials in a query string are redacted by the name of their
    /// parameter, and nothing else in the string is touched (#1972).
    #[test]
    fn credential_query_values_are_redacted_and_nothing_else_is() {
        let redacted = redact_query(
            "api_key=sk-live&x-api-key=k&access_token=tok&refresh_token=r&sig=s&page=2",
        );
        assert_eq!(
            redacted,
            "api_key=[redacted]&x-api-key=[redacted]&access_token=[redacted]&refresh_token=[redacted]&sig=[redacted]&page=2"
        );
        // Every name on the list, in either case and however the name is spelled.
        for name in CREDENTIAL_QUERY_PARAMETERS {
            let upper = name.to_ascii_uppercase();
            let encoded = name.replace('_', "%5F").replace('-', "%2D");
            for spelled in [*name, upper.as_str(), encoded.as_str()] {
                assert_eq!(
                    redact_query(&format!("{spelled}=secret")),
                    format!("{spelled}={REDACTED}")
                );
            }
        }
        // A parameter that is not on the list is kept as it was written.
        assert_eq!(
            redact_query("tokens=keep&my_token=keep&monkey=keep&key_id=1&q=a%20b"),
            "tokens=keep&my_token=keep&monkey=keep&key_id=1&q=a%20b"
        );
        // A credential with no value is still one.
        assert_eq!(redact_query("token"), format!("token={REDACTED}"));
        assert_eq!(redact_query("token="), format!("token={REDACTED}"));
        assert_eq!(redact_query(""), "");
    }

    /// A query stored as a JSON object, as the recorder stores a broker
    /// message's metadata, has its credentials redacted member by member, at
    /// any depth, by the names a query string's are (#1972).
    #[test]
    fn credentials_in_a_json_query_are_redacted() {
        let stored = r#"{"topic":"orders","partition":3,"API_KEY":"sk-live","headers":{"access_token":"tok","trace":"t1"},"list":[{"signature":"s"}]}"#;
        let redacted: Value = serde_json::from_str(&redact_query(stored)).unwrap();
        assert_eq!(
            redacted,
            serde_json::json!({
                "topic": "orders",
                "partition": 3,
                "API_KEY": REDACTED,
                "headers": {"access_token": REDACTED, "trace": "t1"},
                "list": [{"signature": REDACTED}],
            })
        );
        // Nothing to redact: kept exactly as written.
        let clean = r#"{"topic":"orders", "key_id":1}"#;
        assert_eq!(redact_query(clean), clean);
        // Not JSON after all: read as a query string.
        assert_eq!(redact_query("{token=abc"), "{token=abc");
        assert_eq!(redact_query("{x=1&token=abc"), format!("{{x=1&token={REDACTED}"));
    }

    /// A form's body is a query string, and its credentials are redacted the
    /// same way, whether the registry captured it or a machine did (#1972).
    #[test]
    fn credentials_in_a_form_body_are_redacted() {
        let body = b"username=ada&password=hunter2&client_secret=cs&remember=1";
        let mut form = HeaderMap::new();
        form.insert(
            axum::http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded; charset=utf-8".parse().unwrap(),
        );
        let expected =
            format!("username=ada&password={REDACTED}&client_secret={REDACTED}&remember=1");
        assert_eq!(capture_body(&form, body).as_deref(), Some(expected.as_str()));

        // A body of another type is kept as it was.
        let mut json = HeaderMap::new();
        json.insert(axum::http::header::CONTENT_TYPE, "text/plain".parse().unwrap());
        assert_eq!(
            capture_body(&json, body).as_deref(),
            Some("username=ada&password=hunter2&client_secret=cs&remember=1")
        );

        // A machine's record: the stored headers say what the body is.
        let text = std::str::from_utf8(body).unwrap();
        assert_eq!(
            redact_stored_form_body(
                r#"{"Content-Type":"application/x-www-form-urlencoded"}"#,
                text
            ),
            expected
        );
        assert_eq!(redact_stored_form_body(r#"{"content-type":"text/plain"}"#, text), text);
        assert_eq!(redact_stored_form_body("not json", text), text);
    }

    /// Headers are redacted where a capture is stored, whoever wrote them
    /// (#1972): a machine's own record of a request reached the request log
    /// with its credentials as they were sent.
    #[test]
    fn stored_headers_are_redacted_whatever_wrote_them() {
        let written = r#"{"Proxy-Authorization":"Basic c2VjcmV0","Authorization":"Bearer x","x-api-key":"k","X-Refresh-Token":"t","content-type":"application/json","set-cookie":"sid=abc"}"#;
        let stored: Value = serde_json::from_str(&redact_stored_headers(written)).unwrap();
        // Each keeps the name it was written with.
        for name in [
            "Proxy-Authorization",
            "Authorization",
            "x-api-key",
            "X-Refresh-Token",
            "set-cookie",
        ] {
            assert_eq!(stored[name], REDACTED, "{name}");
        }
        assert_eq!(stored["content-type"], "application/json");
        assert!(!stored.to_string().contains("c2VjcmV0"));

        // Headers with nothing to redact are stored exactly as written, and
        // so is anything that is not an object of names to values.
        for written in [
            r#"{"content-type":"application/json"}"#,
            r#"{"authorization":"[redacted]"}"#,
            r#"[["authorization","x"]]"#,
            "not json",
            "",
        ] {
            assert_eq!(redact_stored_headers(written), written, "{written}");
        }
    }

    #[test]
    fn text_body_is_truncated_and_binary_body_is_omitted() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "text/plain".parse().unwrap());
        assert_eq!(capture_body(&headers, &vec![b'a'; BODY_LIMIT + 5]).unwrap().len(), BODY_LIMIT);
        headers.insert("content-type", "application/octet-stream".parse().unwrap());
        assert!(capture_body(&headers, b"binary").is_none());
    }

    #[test]
    fn webhook_simulation_signature_header_is_explicitly_redacted() {
        let mut map = HeaderMap::new();
        map.insert("stripe-signature", "t=1,v1=abc".parse().unwrap());
        map.insert("content-type", "application/json".parse().unwrap());
        let value: Value =
            serde_json::from_str(&capture_headers_redacting(&map, &["stripe-signature"])).unwrap();
        assert_eq!(value["stripe-signature"], "[redacted]");
        assert_eq!(value["content-type"], "application/json");
    }

    #[test]
    fn webhook_simulation_capture_source_can_be_set() {
        let mut event = test_event(Uuid::new_v4(), Uuid::new_v4());
        event.source = "webhook_simulation".to_string();
        assert_eq!(event.source, "webhook_simulation");
    }

    #[test]
    fn event_keeps_deployment_and_workspace_attribution() {
        let deployment = Uuid::new_v4();
        let workspace = Uuid::new_v4();
        let org = Uuid::new_v4();
        let (tx, mut rx) = channel();
        let mut event = test_event(deployment, org);
        event.workspace_id = Some(workspace);
        event.path = "/items".into();
        event.query = Some("page=2".into());
        enqueue(&tx, event);
        let event = rx.try_recv().unwrap();
        assert_eq!(event.deployment_id, deployment);
        assert_eq!(event.workspace_id, Some(workspace));
        assert_eq!(event.org_id, org);
        assert_eq!(event.method, "GET");
        assert_eq!(event.path, "/items");
        assert_eq!(event.query.as_deref(), Some("page=2"));
    }

    /// A queue with room for one takes the first capture and drops the next
    /// two: each drop is counted, in the process's total and in the metric.
    #[test]
    fn a_full_queue_counts_the_captures_it_drops() {
        let (tx, _receiver) = mpsc::channel(1);
        let org = Uuid::new_v4();
        enqueue(&tx, test_event(Uuid::new_v4(), org));
        let before = (dropped(), DROPPED_METRIC.get(), unwritten(), UNWRITTEN_METRIC.get());
        assert_eq!(unwritten(), UNWRITTEN_METRIC.get());

        enqueue(&tx, test_event(Uuid::new_v4(), org));
        enqueue(&tx, test_event(Uuid::new_v4(), org));
        assert_eq!(dropped() - before.0, 2);
        assert_eq!(DROPPED_METRIC.get() - before.1, 2);
        // A drop happens before the writer, so it is not a failed write.
        assert_eq!((unwritten(), UNWRITTEN_METRIC.get()), (before.2, before.3));
    }

    /// An entry the request log would take of a refusal of `deployment`
    fn refusal_of(deployment: Uuid, at: chrono::DateTime<Utc>) -> HostedCaptureEvent {
        let mut entry = test_event(deployment, Uuid::new_v4());
        entry.status = 429;
        entry.occurred_at = at;
        entry.response_body =
            Some(r#"{"error":"none","reason":"rate_limited","status":429}"#.to_string());
        entry
    }

    /// The entry as the log stores its body, and how many requests it says
    /// it stands for
    fn stands_for(entry: &HostedCaptureEvent) -> (Value, Option<u64>) {
        let body: Value = serde_json::from_str(entry.response_body.as_deref().unwrap()).unwrap();
        let requests = body["requests"].as_u64();
        (body, requests)
    }

    /// A deployment's refusals take a few entries in one second. The others
    /// are held back, and the next entry taken stands for all of them
    /// (#1972). Another deployment's refusals are its own.
    #[test]
    fn a_deployments_refusals_take_a_few_entries_a_second_and_the_rest_are_held_back() {
        let deployment = Uuid::new_v4();
        let second = Utc::now();
        let mut refusals = HashMap::new();
        fn taken(
            refusals: &mut HashMap<Uuid, Refusals>,
            deployment: Uuid,
            at: chrono::DateTime<Utc>,
            requests: usize,
        ) -> usize {
            (0..requests)
                .filter(|_| hold_back_or_take(refusals, refusal_of(deployment, at)).is_some())
                .count()
        }

        assert_eq!(taken(&mut refusals, deployment, second, 10), 10);
        assert_eq!(
            taken(&mut refusals, deployment, second, 990),
            0,
            "held back past the second's entries"
        );

        // The next second's entries are counted afresh, and its first
        // stands for itself and for the 990 held back before it.
        let next = second + chrono::Duration::seconds(1);
        let entry = hold_back_or_take(&mut refusals, refusal_of(deployment, next)).unwrap();
        let (body, requests) = stands_for(&entry);
        assert_eq!((body["reason"].clone(), requests), (json!("rate_limited"), Some(991)));
        assert_eq!(taken(&mut refusals, deployment, next, 200), 9);

        // What is still held back is the deployment's: the last of the 191
        // refusals since its last entry, standing for each of them once it
        // is written. It is written once.
        let held = refusals.get_mut(&deployment).unwrap().held_back.take().unwrap();
        assert_eq!(held.refused_requests, 190);
        assert!(refusals[&deployment].held_back.is_none());
        assert!(
            hold_back_or_take(&mut refusals, refusal_of(Uuid::new_v4(), next)).is_some(),
            "another deployment's refusals are its own"
        );
    }

    /// Through the process's own table: a flood takes a few entries, the
    /// rest are held back, once, in the metric and for the next pass.
    #[test]
    fn a_flood_of_refusals_takes_a_few_entries_and_the_rest_are_held_back_once() {
        let deployment = Uuid::new_v4();
        let metric_before = COALESCED_METRIC.get();
        let mut entries = 0;
        for _ in 0..100 {
            if refusal(refusal_of(deployment, Utc::now())).is_some() {
                entries += 1;
            }
        }
        // One second's worth of entries for each second the loop spans,
        // which is one or two.
        assert!((10..=20).contains(&entries), "{entries}");
        let held_back = 100 - entries;
        assert_eq!(COALESCED_METRIC.get() - metric_before, held_back as u64);
        let (_, requests) = stands_for(&held_back_by_any().pop().unwrap());
        assert_eq!(requests, Some(held_back as u64));
        assert!(held_back_by_any().is_empty(), "held back for one pass only");
    }

    /// An entry stands for the refusals held back with it on the log's copy
    /// of the refusal. The client's own copy never said so, and a body that
    /// is not a refusal's is left alone.
    #[test]
    fn an_entry_of_a_refusal_says_how_many_requests_it_stands_for() {
        let refusal = r#"{"error":"none","reason":"rate_limited","status":429}"#;
        for (held, said) in [(0, None), (1, Some(2)), (149, Some(150))] {
            let mut entry = test_event(Uuid::new_v4(), Uuid::new_v4());
            entry.response_body = Some(refusal.to_string());
            entry.refused_requests = held;
            stands_for_requests(&mut entry);
            let body: Value =
                serde_json::from_str(entry.response_body.as_deref().unwrap()).unwrap();
            assert_eq!(body["requests"].as_u64(), said, "{held} held back");
            assert_eq!(body["status"], 429);
        }
        let mut other = test_event(Uuid::new_v4(), Uuid::new_v4());
        other.response_body = Some("<html>".to_string());
        other.refused_requests = 149;
        stands_for_requests(&mut other);
        assert_eq!(other.response_body.as_deref(), Some("<html>"));
    }

    /// An entry of a refusal stands for the refusals counted with it, in
    /// the log and in the deployment's counters (#1972).
    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL with NOBYPASSRLS runtime role"]
    async fn an_entry_stands_for_the_refusals_counted_with_it() {
        let db = crate::database::Database::connect(
            &std::env::var("TEST_DATABASE_URL").expect("owned DB required"),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        let pool = db.pool().clone();
        let deployment = Uuid::new_v4();
        let org = Uuid::new_v4();
        let tag = Uuid::new_v4().simple().to_string();
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,username,email,password_hash) VALUES($1,$2,$3,'disabled-test-login')")
            .bind(owner).bind(&tag).bind(format!("{tag}@example.invalid")).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO organizations(id,name,slug,owner_id,plan) VALUES($1,'Stand fixture',$2,$3,'free')")
            .bind(org).bind(&tag).bind(owner).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO hosted_mocks(id,org_id,name,slug,config_json,status) VALUES($1,$2,'Stand fixture',$3,'{}','active')")
            .bind(deployment).bind(org).bind(Uuid::new_v4().to_string()).execute(&pool).await.unwrap();

        let mut refusal = test_event(deployment, org);
        refusal.status = 429;
        refusal.latency_ms = 5;
        refusal.refused_requests = 149;
        persist_event(&pool, refusal).await.unwrap();
        let metrics: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT requests, requests_2xx, requests_4xx, avg_response_time_ms FROM deployment_metrics WHERE hosted_mock_id=$1",
        )
        .bind(deployment)
        .fetch_one(&pool)
        .await
        .unwrap();
        // 150 requests: the one refused and the 149 counted with it.
        assert_eq!(metrics, (150, 0, 150, 5));

        persist_event(&pool, test_event(deployment, org)).await.unwrap();
        let metrics: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT requests, requests_2xx, requests_4xx, avg_response_time_ms FROM deployment_metrics WHERE hosted_mock_id=$1",
        )
        .bind(deployment)
        .fetch_one(&pool)
        .await
        .unwrap();
        // (150 * 5 + 1 * 12) / 151
        assert_eq!(metrics, (151, 1, 150, 5));
    }

    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL with NOBYPASSRLS runtime role"]
    async fn writer_inserts_capture_and_accumulates_metrics() {
        let db = crate::database::Database::connect(
            &std::env::var("TEST_DATABASE_URL").expect("owned DB required"),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        let pool = db.pool().clone();
        let deployment = Uuid::new_v4();
        let org = Uuid::new_v4();
        let tag = Uuid::new_v4().simple().to_string();
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,username,email,password_hash) VALUES($1,$2,$3,'disabled-test-login')")
            .bind(owner).bind(&tag).bind(format!("{tag}@example.invalid")).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO organizations(id,name,slug,owner_id,plan) VALUES($1,'Capture fixture',$2,$3,'free')")
            .bind(org).bind(&tag).bind(owner).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO hosted_mocks(id,org_id,name,slug,config_json,status) VALUES($1,$2,'Capture fixture',$3,'{}','active')")
            .bind(deployment).bind(org).bind(Uuid::new_v4().to_string()).execute(&pool).await.unwrap();
        let event = test_event(deployment, org);
        let retry = event.clone();
        persist_event(&pool, event).await.unwrap();
        persist_event(&pool, retry).await.unwrap();
        let captures: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM runtime_captures WHERE deployment_id=$1")
                .bind(deployment)
                .fetch_one(&pool)
                .await
                .unwrap();
        let metrics: (i64, i64, i64) = sqlx::query_as("SELECT requests, requests_2xx, avg_response_time_ms FROM deployment_metrics WHERE hosted_mock_id=$1 AND period_start=DATE_TRUNC('month',CURRENT_DATE)::date").bind(deployment).fetch_one(&pool).await.unwrap();
        assert_eq!(captures, 1);
        assert_eq!(metrics, (1, 1, 12));
    }
}
