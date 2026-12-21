//! The platform's own probes are not customer traffic (#1941).
//!
//! The health checker used to request each locally hosted mock through its
//! public route, and that route admits every request against the owner's Free
//! allowance and records it as a customer request. These tests send a real
//! Free mock through the same route its customers use, then run the platform's
//! own checks beside it.

use super::*;
use axum::{extract::State, http::HeaderMap, response::IntoResponse, Json};
use chrono::{DateTime, Utc};
use mockforge_registry_server::{
    deployment::health_check::HealthCheckWorker,
    deployment::metrics::MetricsCollector,
    deployment::orchestrator::DeploymentOrchestrator,
    handlers::hosted_mocks::{create_deployment, CreateDeploymentRequest},
    hosted_capture,
    middleware::AuthUser,
    models::HostedMock,
};
use std::sync::atomic::{AtomicBool, Ordering};

/// A Free mock provisioned the way a customer's is: created through the API
/// and deployed by the orchestrator to the registry's own runtime.
async fn provision_local(state: &AppState, org: &Organization, config_json: Value) -> HostedMock {
    let mut headers = HeaderMap::new();
    headers.insert("X-Organization-Id", org.id.to_string().parse().unwrap());
    let request: CreateDeploymentRequest =
        serde_json::from_value(json!({ "name": "Probed runtime", "config_json": config_json }))
            .unwrap();
    let created = CURRENT_ORG
        .scope(
            org.id,
            create_deployment(State(state.clone()), AuthUser(org.owner_id), headers, Json(request)),
        )
        .await
        .unwrap()
        .0;
    let worker =
        Arc::new(DeploymentOrchestrator::new(Arc::new(state.db.pool().clone()), None, None))
            .start();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (status, error): (String, Option<String>) =
            sqlx::query_as("SELECT status, error_message FROM hosted_mocks WHERE id = $1")
                .bind(created.id)
                .fetch_one(state.db.pool())
                .await
                .unwrap();
        if status == "active" {
            break;
        }
        assert!(status != "failed", "provisioning failed: {error:?}");
        assert!(tokio::time::Instant::now() < deadline, "provisioning timed out: {status}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    sqlx::query_as::<_, HostedMock>("SELECT * FROM hosted_mocks WHERE id = $1")
        .bind(created.id)
        .fetch_one(state.db.pool())
        .await
        .unwrap()
}

/// A mock served by a provider. This registry does not host it, so its probe
/// goes to the liveness address its row names. Its own address refuses
/// connections, so nothing that reads it waits on a network.
async fn provider_hosted(state: &AppState, org_id: Uuid, health_check_url: String) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hosted_mocks (id, org_id, name, slug, status, config_json, internal_url, health_check_url)
         VALUES ($1, $2, 'Provider fixture', $3, 'active', '{}'::jsonb, 'http://127.0.0.1:1', $4)",
    )
    .bind(id)
    .bind(org_id)
    .bind(format!("provider-{}", id.simple()))
    .bind(health_check_url)
    .execute(state.db.pool())
    .await
    .unwrap();
    id
}

/// A deployment row with the given backend and addresses.
async fn mock_at(
    state: &AppState,
    org_id: Uuid,
    metadata: Value,
    deployment_url: Option<String>,
    internal_url: Option<String>,
) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hosted_mocks (id, org_id, name, slug, status, config_json, metadata_json, deployment_url, internal_url)
         VALUES ($1, $2, 'Collector fixture', $3, 'active', '{}'::jsonb, $4, $5, $6)",
    )
    .bind(id)
    .bind(org_id)
    .bind(format!("collector-{}", id.simple()))
    .bind(metadata)
    .bind(deployment_url)
    .bind(internal_url)
    .execute(state.db.pool())
    .await
    .unwrap();
    id
}

/// A provider that answers every route with `status` and `body` while
/// `failing` is set, and 200 otherwise.
async fn provider(failing: Arc<AtomicBool>, status: StatusCode, body: Value) -> Server {
    serve(Router::new().fallback(get(move || {
        let failing = failing.clone();
        let body = body.clone();
        async move {
            if failing.load(Ordering::SeqCst) {
                (status, Json(body)).into_response()
            } else {
                StatusCode::OK.into_response()
            }
        }
    })))
    .await
}

fn checker(state: &AppState) -> HealthCheckWorker {
    HealthCheckWorker::new(
        Arc::new(state.db.pool().clone()),
        Arc::new(state.db.runtime_pool().clone()),
    )
}

/// The lifecycle status, status message and health the registry has recorded
/// for a deployment.
async fn recorded(state: &AppState, deployment_id: Uuid) -> (String, Option<String>, String) {
    sqlx::query_as::<_, (String, Option<String>, String)>(
        "SELECT status, error_message, health_status FROM hosted_mocks WHERE id = $1",
    )
    .bind(deployment_id)
    .fetch_one(state.db.pool())
    .await
    .unwrap()
}

/// The deployment's log, oldest first.
async fn log_entries(state: &AppState, deployment_id: Uuid) -> Vec<(String, String)> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT level, message FROM deployment_logs WHERE hosted_mock_id = $1
         ORDER BY created_at, id",
    )
    .bind(deployment_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap()
}

/// An active deployment with no status message and the given health.
fn up_and(health: &str) -> (String, Option<String>, String) {
    (String::from("active"), None, String::from(health))
}

fn up_and_healthy() -> (String, Option<String>, String) {
    up_and("healthy")
}

/// A deployment log entry: its level, then its message.
fn entry(level: &str, message: &str) -> (String, String) {
    (String::from(level), String::from(message))
}

/// Requests the registry has recorded as served by a deployment (#1933).
async fn captured(state: &AppState, deployment_id: Uuid) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runtime_captures WHERE deployment_id = $1")
        .bind(deployment_id)
        .fetch_one(state.db.pool())
        .await
        .unwrap()
}

/// Requests counted against the allowance the owner's organizations share.
async fn owner_requests(state: &AppState, owner: Uuid) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(SUM(requests), 0)::bigint FROM free_hosted_request_periods
         WHERE owner_user_id = $1",
    )
    .bind(owner)
    .fetch_one(state.db.pool())
    .await
    .unwrap()
}

/// Take the turn the tests that run the metrics collector hold. The collector
/// reads every active deployment there is, so one test's collector must not
/// poll the fixtures of another while it is asserting what was asked of them.
async fn collectors_turn() -> tokio::sync::MutexGuard<'static, ()> {
    static TURNS: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
    TURNS.lock().await
}

/// A deployment's row as it stands.
async fn current(state: &AppState, deployment: Uuid) -> HostedMock {
    sqlx::query_as::<_, HostedMock>("SELECT * FROM hosted_mocks WHERE id = $1")
        .bind(deployment)
        .fetch_one(state.db.pool())
        .await
        .unwrap()
}

/// Check one deployment as if each check were a minute apart, from `from`
/// up to `to`.
///
/// The checker's own sweep covers every deployment there is, and other
/// tests in this database create their own, so these tests call it for one
/// deployment at a time.
async fn sweep(
    state: &AppState,
    checker: &HealthCheckWorker,
    deployment: Uuid,
    start: DateTime<Utc>,
    from: i64,
    to: i64,
) {
    for minutes in from..=to {
        let row = current(state, deployment).await;
        checker
            .check_deployment(&row, start + chrono::Duration::minutes(minutes))
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn platform_probes_never_spend_the_free_request_allowance() {
    let _turn = collectors_turn().await;
    let mut state = state().await;
    // Request capture is what records a served request for its owner (#1933).
    // Its writer is started here, so a probe recorded as a request would show.
    let (capture, captured_requests) = hosted_capture::channel();
    hosted_capture::start_writer(state.db.runtime_pool().clone(), captured_requests);
    state.hosted_capture_tx = capture;

    let org = organization(&state, Plan::Free).await;
    set_limit(&state, &org, 6).await;
    let deployment = provision_local(
        &state,
        &org,
        json!({ "routes": [
            { "path": "/claims", "method": "GET", "response": { "status": 200, "body": { "ok": true } } }
        ] }),
    )
    .await;
    assert_eq!(deployment.metadata_json["hosting_backend"], "multitenant");

    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let base = format!("{}/mocks/{}/{}", proxy.url, org.id, deployment.slug);
    let client = reqwest::Client::new();

    // Control. Over the public route a request to the liveness path is
    // customer traffic and is counted, whoever sends it. This is the request
    // the platform's own probes used to make, every 30 seconds.
    for _ in 0..2 {
        let response = client.get(format!("{base}/health/live")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while captured(&state, deployment.id).await < 2 {
        assert!(tokio::time::Instant::now() < deadline, "the control requests were not recorded");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(requests(&state, org.id).await, 2);

    // The platform's own checks, for as long as an idle mock waits: 200
    // checks 30 seconds apart (100 minutes), with collector passes between.
    let checker = checker(&state);
    let collector = MetricsCollector::new(Arc::new(state.db.pool().clone()));
    let start = Utc::now();
    for pass in 0..200 {
        let row = current(&state, deployment.id).await;
        checker
            .check_deployment(&row, start + chrono::Duration::seconds(30 * pass))
            .await
            .unwrap();
        assert_eq!(recorded(&state, deployment.id).await, up_and_healthy(), "after check {pass}");
        if pass % 50 == 0 {
            collector.collect_all().await.unwrap();
        }
    }

    // Not metered, not counted, not recorded.
    assert_eq!(requests(&state, org.id).await, 2);
    assert_eq!(owner_requests(&state, org.owner_id).await, 2);
    assert_eq!(captured(&state, deployment.id).await, 2);

    // A real customer request still counts.
    let response = client.get(format!("{base}/claims")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap(), json!({ "ok": true }));
    assert_eq!(requests(&state, org.id).await, 3);

    // Nothing sent from outside takes a request off the meter: not the
    // liveness or metrics path, and not a header or user agent that looks
    // like the platform's own.
    for _ in 0..3 {
        let response = client.get(format!("{base}/claims")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let disguises: [Option<(&str, &str)>; 6] = [
        None,
        Some(("user-agent", "mockforge-health-check")),
        Some(("user-agent", "mockforge-registry-server metrics collector")),
        Some(("x-mockforge-probe", "true")),
        Some(("x-mockforge-internal", "1")),
        Some(("x-forwarded-for", "127.0.0.1")),
    ];
    for path in ["/claims", "/health/live", "/metrics"] {
        for disguise in disguises {
            let mut call = client.get(format!("{base}{path}"));
            if let Some((name, value)) = disguise {
                call = call.header(name, value);
            }
            let response = call.send().await.unwrap();
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS, "{path} {disguise:?}");
        }
    }
    assert_eq!(requests(&state, org.id).await, 6);
    // The refusal itself says why.
    let response = client.get(format!("{base}/claims")).send().await.unwrap();
    let refusal: Value = response.json().await.unwrap();
    assert_eq!(refusal["error"], "usage_limit_exceeded");
    assert_eq!(refusal["current"], 6);
    assert_eq!(refusal["max"], 6);

    // Out of allowance, the local mock reports the same customer-visible cap.
    sweep(&state, &checker, deployment.id, start, 200, 201).await;
    assert_eq!(recorded(&state, deployment.id).await, up_and("quota_exhausted"));
    let complaints: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM deployment_logs
         WHERE hosted_mock_id = $1 AND level IN ('warning', 'error')",
    )
    .bind(deployment.id)
    .fetch_one(state.db.pool())
    .await
    .unwrap();
    assert_eq!(complaints, 1);

    // Reservation and deletion eligibility match the public local route.
    sqlx::query("UPDATE hosted_mocks SET capacity_reserved = FALSE WHERE id = $1")
        .bind(deployment.id)
        .execute(state.db.pool())
        .await
        .unwrap();
    checker
        .check_deployment(&current(&state, deployment.id).await, start)
        .await
        .unwrap();
    assert_eq!(recorded(&state, deployment.id).await.2, "quota_exhausted");
    sqlx::query("UPDATE hosted_mocks SET capacity_reserved = TRUE, deletion_requested_at = NOW() WHERE id = $1")
        .bind(deployment.id).execute(state.db.pool()).await.unwrap();
    checker
        .check_deployment(&current(&state, deployment.id).await, start)
        .await
        .unwrap();
    assert_eq!(recorded(&state, deployment.id).await.2, "quota_exhausted");
}

#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn a_probe_refused_by_the_allowance_reports_the_allowance_and_never_fails_the_mock() {
    let state = state().await;
    let org = organization(&state, Plan::Free).await;
    let refusing = Arc::new(AtomicBool::new(true));
    // The platform's own refusal, as a metered route answers once an
    // allowance is spent.
    let service = provider(
        refusing.clone(),
        StatusCode::TOO_MANY_REQUESTS,
        json!({
            "error": "usage_limit_exceeded",
            "error_code": "USAGE_LIMIT_EXCEEDED",
            "status": 429,
            "limit": "requests",
            "current": 10000,
            "max": 10000,
        }),
    )
    .await;
    let id = provider_hosted(&state, org.id, format!("{}/health/live", service.url)).await;
    let checker = checker(&state);

    // Half an hour of sweeps: twice the 15 minutes that used to fail a
    // deployment whose probe was refused.
    let start = Utc::now();
    sweep(&state, &checker, id, start, 0, 30).await;
    assert_eq!(recorded(&state, id).await, up_and("quota_exhausted"));

    // The owner is told why, once.
    assert_eq!(
        log_entries(&state, id).await,
        vec![entry(
            "warning",
            "Requests to this mock are refused with HTTP 429 because the organization's \
             request allowance for this period is used up (10000 of 10000 requests used). \
             This is an allowance limit, not a health failure: the mock is not marked \
             unhealthy or failed. It answers again once the allowance resets or the \
             plan is upgraded."
        )]
    );

    // Once the allowance is back the mock is healthy again, and that is news.
    refusing.store(false, Ordering::SeqCst);
    sweep(&state, &checker, id, start, 31, 31).await;
    assert_eq!(recorded(&state, id).await, up_and_healthy());
    let entries = log_entries(&state, id).await;
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[1],
        entry(
            "info",
            "Health checks pass again: the request allowance is no longer exhausted."
        )
    );
}

#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn an_unhealthy_mock_is_failed_with_its_reason_where_its_owner_can_read_it() {
    let state = state().await;
    let org = organization(&state, Plan::Pro).await;
    let failing = Arc::new(AtomicBool::new(true));
    let service = provider(
        failing.clone(),
        StatusCode::SERVICE_UNAVAILABLE,
        json!({ "detail": "no upstream" }),
    )
    .await;
    let id = provider_hosted(&state, org.id, format!("{}/health/live", service.url)).await;
    let checker = checker(&state);
    let start = Utc::now();
    let failing_reason =
        "the mock answered /health/live with HTTP 503 Service Unavailable".to_string();
    let announced = entry(
        "warning",
        &format!(
            "Health check failing: {failing_reason}. The mock stays active for now. \
             It is marked failed if this continues for more than 15 minutes."
        ),
    );
    let recovered = entry(
        "info",
        "Service recovered: the mock is answering /health/live again. \
         It had been unhealthy for 2 minutes.",
    );

    // Down for two minutes. The reason is in the log at once, not after five.
    sweep(&state, &checker, id, start, 0, 1).await;
    assert_eq!(recorded(&state, id).await, up_and("unhealthy"));
    assert_eq!(log_entries(&state, id).await, vec![announced.clone()]);

    // Back. The owner is told, and for how long it was down.
    failing.store(false, Ordering::SeqCst);
    sweep(&state, &checker, id, start, 2, 2).await;
    assert_eq!(recorded(&state, id).await, up_and_healthy());
    assert_eq!(log_entries(&state, id).await, vec![announced.clone(), recovered.clone()]);

    // Down again, this time for good. Each step of the ladder is written once,
    // so the reason is not buried under repeats.
    failing.store(true, Ordering::SeqCst);
    sweep(&state, &checker, id, start, 3, 18).await;
    assert_eq!(recorded(&state, id).await, up_and("unhealthy"));
    sweep(&state, &checker, id, start, 19, 22).await;
    assert_eq!(
        recorded(&state, id).await,
        (
            String::from("failed"),
            Some(format!(
                "Unhealthy for more than 15 minutes: {failing_reason}. Redeploy the mock to try again."
            )),
            String::from("unhealthy")
        )
    );
    assert_eq!(
        log_entries(&state, id).await,
        vec![
            announced.clone(),
            recovered,
            announced,
            entry(
                "warning",
                &format!("Service has been unhealthy for 6 minutes: {failing_reason}.")
            ),
            entry(
                "error",
                &format!(
                    "Service marked as failed after being unhealthy for more than 15 minutes: \
                     {failing_reason}. Redeploy the mock to try again."
                )
            ),
        ]
    );
}

#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn the_metrics_collector_reads_only_a_deployments_own_address() {
    let _turn = collectors_turn().await;
    let state = state().await;
    let org = organization(&state, Plan::Pro).await;
    // One server stands in for every address, and remembers what was asked.
    let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = asked.clone();
    let addresses = serve(Router::new().fallback(get(move |uri: axum::http::Uri| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(uri.path().to_string());
            "http_requests_total 5\n"
        }
    })))
    .await;
    let public_route = |slug: &str| Some(format!("{}/mocks/o/{slug}", addresses.url));

    // Served by this registry. Its public route is the metered one.
    let local = mock_at(
        &state,
        org.id,
        json!({ "hosting_backend": "multitenant" }),
        public_route("local"),
        None,
    )
    .await;
    // Served at the edge, where every request is metered and wakes the mock.
    let edge = mock_at(
        &state,
        org.id,
        json!({ "hosting_backend": "cloudflare", "backend": "cloudflare" }),
        Some(format!("{}/edge/o/shop", addresses.url)),
        None,
    )
    .await;
    // Served by a machine. Its public address is this registry's own route,
    // and its own address is the machine's.
    let machine = mock_at(
        &state,
        org.id,
        json!({ "hosting_backend": "flyio", "backend": "flyio", "flyio_machine_id": "m1" }),
        public_route("shop"),
        Some(format!("{}/machine", addresses.url)),
    )
    .await;

    MetricsCollector::new(Arc::new(state.db.pool().clone()))
        .collect_all()
        .await
        .unwrap();

    assert_eq!(*asked.lock().unwrap(), vec!["/machine/metrics".to_string()]);
    // A deployment that is not polled gets no collector row of its own.
    for unpolled in [local, edge] {
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM deployment_metrics WHERE hosted_mock_id = $1")
                .bind(unpolled)
                .fetch_one(state.db.pool())
                .await
                .unwrap();
        assert_eq!(rows, 0, "{unpolled}");
    }
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deployment_metrics WHERE hosted_mock_id = $1")
            .bind(machine)
            .fetch_one(state.db.pool())
            .await
            .unwrap();
    assert_eq!(rows, 1);
}
