//! Bounded asynchronous persistence for requests served by the hosted local runtime.
//!
//! A request is counted against its org before it is served, and this is
//! where it is itemized. A capture the queue cannot take, or the writer
//! cannot store, is a counted request missing from the request log, so each
//! is counted and logged here.

use axum::{body::Body, http::HeaderMap, response::Response};
use chrono::{Datelike, NaiveDate, Utc};
use prometheus::IntCounter;
use serde_json::{Map, Value};
use sqlx::PgPool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use tokio::sync::mpsc;
use uuid::Uuid;

pub(crate) const BODY_LIMIT: usize = 16 * 1024;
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
            "[redacted]".to_string()
        } else {
            value.to_str().unwrap_or("[binary]").to_string()
        };
        result.insert(name.as_str().to_string(), Value::String(rendered));
    }
    Value::Object(result).to_string()
}

fn should_redact(name: &str, additional: &[&str]) -> bool {
    matches!(name, "authorization" | "cookie" | "set-cookie" | "x-api-key")
        || ["token", "secret", "key"].iter().any(|needle| name.contains(needle))
        || additional.iter().any(|extra| name == extra.to_ascii_lowercase())
}

pub fn capture_body(headers: &HeaderMap, body: &[u8]) -> Option<String> {
    let textual = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_text_content_type);
    if !textual {
        return None;
    }
    Some(String::from_utf8_lossy(&body[..body.len().min(BODY_LIMIT)]).into_owned())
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
    tokio::spawn(async move {
        let mut batch = Vec::with_capacity(100);
        while let Some(first) = rx.recv().await {
            batch.push(first);
            while batch.len() < 100 {
                match rx.try_recv() {
                    Ok(event) => batch.push(event),
                    Err(_) => break,
                }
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

pub async fn persist_event(pool: &PgPool, event: HostedCaptureEvent) -> Result<(), sqlx::Error> {
    let period = NaiveDate::from_ymd_opt(event.occurred_at.year(), event.occurred_at.month(), 1)
        .expect("valid month start");
    let response_bytes = event.response_size_bytes;
    let source = event.source.clone();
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
                VALUES ($1,$2,1,$3,$4,$5,$6,$7)
                ON CONFLICT (hosted_mock_id, period_start) DO UPDATE SET
                  requests = deployment_metrics.requests + 1,
                  requests_2xx = deployment_metrics.requests_2xx + EXCLUDED.requests_2xx,
                  requests_4xx = deployment_metrics.requests_4xx + EXCLUDED.requests_4xx,
                  requests_5xx = deployment_metrics.requests_5xx + EXCLUDED.requests_5xx,
                  egress_bytes = deployment_metrics.egress_bytes + EXCLUDED.egress_bytes,
                avg_response_time_ms = ROUND((deployment_metrics.requests * deployment_metrics.avg_response_time_ms + EXCLUDED.avg_response_time_ms)::numeric / (deployment_metrics.requests + 1))::bigint,
                  updated_at = NOW()"#,
            )
            .bind(event.deployment_id)
            .bind(period)
            .bind(i64::from((200..300).contains(&event.status)))
            .bind(i64::from((400..500).contains(&event.status)))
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
