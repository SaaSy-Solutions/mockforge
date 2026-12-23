//! The request log of every request the Free quota counts, served or refused.

use super::hosted_overrides::{provision, tiers_document};
use super::*;
use mockforge_registry_server::hosted_capture;
use mockforge_registry_server::middleware::rate_limit::RateLimiterState;
use mockforge_registry_server::models::HostedMock;
use mockforge_registry_server::redis::RedisPool;

/// Wait until the request log holds `count` requests of the deployment.
pub(super) async fn wait_for_log(state: &AppState, deployment: Uuid, count: i64) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let written: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM runtime_captures WHERE deployment_id = $1")
                .bind(deployment)
                .fetch_one(state.db.pool())
                .await
                .unwrap();
        if written >= count {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "only {written} of {count} requests reached the log"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The deployment's request log, oldest first: method, path, the status the
/// client got, and why the registry refused it (`None` when the mock answered).
async fn request_log(
    state: &AppState,
    deployment: Uuid,
) -> Vec<(String, String, i32, Option<String>)> {
    sqlx::query_as::<_, (String, String, i32, Option<String>)>(
        "SELECT method, path, response_status_code, response_body::json->>'reason'
         FROM runtime_captures WHERE deployment_id = $1 ORDER BY id",
    )
    .bind(deployment)
    .fetch_all(state.db.pool())
    .await
    .unwrap()
}

/// Run the request log's writer, as the registry does, so a recorded
/// request reaches the log.
pub(super) async fn state_with_request_log() -> AppState {
    let mut state = state().await;
    let (capture, captured_requests) = hosted_capture::channel();
    hosted_capture::start_writer(state.db.runtime_pool().clone(), captured_requests);
    state.hosted_capture_tx = capture;
    state
}

#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn every_request_the_free_quota_counts_is_in_the_request_log() {
    let state = state_with_request_log().await;
    let org = organization(&state, Plan::Free).await;
    set_limit(&state, &org, 5).await;
    let deployment = provision(&state, &org, tiers_document(), true).await;
    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let base = format!("{}/mocks/{}/{}", proxy.url, org.id, deployment.slug);
    let client = reqwest::Client::new();

    // The mock answers.
    let served = client.get(format!("{base}/users/1")).send().await.unwrap();
    assert_eq!(served.status(), StatusCode::OK);

    // The registry refuses: the body is over the plan's one-megabyte cap.
    let oversized = client
        .post(format!("{base}/users/1"))
        .header("content-type", "application/json")
        .body(vec![b'x'; 1024 * 1024 + 1])
        .send()
        .await
        .unwrap();
    let status = oversized.status();
    let body: Value = oversized.json().await.unwrap();
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(body["reason"], "payload_too_large", "{body}");
    assert_eq!(body["status"], 413, "{body}");

    // The mock answers again: its credential is missing.
    let unauthorized = client.get(format!("{base}/account")).send().await.unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    // The registry refuses: the mock has no capacity to serve right now.
    sqlx::query("UPDATE hosted_mocks SET capacity_reserved = FALSE WHERE id = $1")
        .bind(deployment.id)
        .execute(state.db.pool())
        .await
        .unwrap();
    let paused = client.get(format!("{base}/users/1")).send().await.unwrap();
    let status = paused.status();
    let body: Value = paused.json().await.unwrap();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["reason"], "service_unavailable", "{body}");
    sqlx::query("UPDATE hosted_mocks SET capacity_reserved = TRUE WHERE id = $1")
        .bind(deployment.id)
        .execute(state.db.pool())
        .await
        .unwrap();

    // The mock answers with the fifth of the org's five requests.
    let served = client.get(format!("{base}/users/1")).send().await.unwrap();
    assert_eq!(served.status(), StatusCode::OK);

    // The sixth is refused before it is counted, so there is nothing of it
    // to account for.
    let refused = client.get(format!("{base}/users/1")).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.json::<Value>().await.unwrap()["error"], "usage_limit_exceeded");

    // Every counted request is itemized with what its client got.
    assert_eq!(requests(&state, org.id).await, 5);
    wait_for_log(&state, deployment.id, 5).await;
    assert_eq!(
        request_log(&state, deployment.id).await,
        vec![
            ("GET".to_string(), "/users/1".to_string(), 200, None),
            (
                "POST".to_string(),
                "/users/1".to_string(),
                413,
                Some("payload_too_large".to_string())
            ),
            ("GET".to_string(), "/account".to_string(), 401, None),
            (
                "GET".to_string(),
                "/users/1".to_string(),
                503,
                Some("service_unavailable".to_string())
            ),
            ("GET".to_string(), "/users/1".to_string(), 200, None),
        ]
    );
}

/// Send a CORS preflight: the check a browser sends before a cross-origin
/// request.
async fn preflight(client: &reqwest::Client, url: &str, host: Option<String>) -> StatusCode {
    let mut request = client
        .request(reqwest::Method::OPTIONS, url)
        .header("Origin", "https://app.example")
        .header("Access-Control-Request-Method", "GET")
        .header("Access-Control-Request-Headers", "authorization");
    if let Some(host) = host {
        request = request.header("Host", host);
    }
    request.send().await.unwrap().status()
}

/// The registry's CORS layer answers a preflight itself, before any handler,
/// so a preflight costs its owner no request. It used to be answered at any
/// rate too: no handler saw it, so neither limit did (#1972). A preflight is
/// now held to the mock's own requests-per-second limit, at either of the
/// mock's addresses, and still costs no request, in or out of allowance.
#[tokio::test]
#[ignore = "requires isolated Postgres, Redis, MOCKFORGE_MOCKS_DOMAIN and local HTTP listeners"]
async fn a_preflight_at_a_hosted_mock_is_rate_limited_and_costs_no_request() {
    let mut state = state_with_request_log().await;
    let redis = std::env::var("REDIS_URL").expect("isolated REDIS_URL required");
    state.redis = Some(RedisPool::connect(&redis).await.unwrap());
    let org = organization(&state, Plan::Free).await;
    set_limit(&state, &org, 1).await;
    set_rps(&state, &org, 2).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    // The registry as the binary assembles it, the CORS layer included.
    let registry = serve(mockforge_registry_server::app::create_app(
        state.clone(),
        RateLimiterState::with_limits(1_000_000, 1_000_000),
    ))
    .await;
    let domain = std::env::var("MOCKFORGE_MOCKS_DOMAIN").expect("fixture mocks domain required");
    let client = reqwest::Client::new();
    let by_path = format!("{}/mocks/{}/{}", registry.url, org.id, deployment.slug);
    // The mock's address by path, and by its own domain.
    let addresses = [
        (format!("{by_path}/users/1"), None, format!("{by_path}/users/1")),
        (
            format!("{}/users/1", registry.url),
            Some(format!("{}.{}", deployment.slug, domain)),
            format!("{by_path}/users/1"),
        ),
    ];

    // A burst at each address is rate limited after the mock's two a second.
    for (url, host, _) in &addresses {
        let mut statuses = Vec::new();
        for _ in 0..20 {
            statuses.push(preflight(&client, url, host.clone()).await);
        }
        assert_eq!(statuses[0], StatusCode::OK, "{statuses:?}");
        assert!(
            statuses.contains(&StatusCode::TOO_MANY_REQUESTS),
            "the burst was not rate limited: {statuses:?}"
        );
        assert_eq!(requests(&state, org.id).await, 0, "a preflight costs no request");
        // Let the mock's second pass before the next address is asked.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }

    // An OPTIONS that names no method is answered the same way and counted
    // once: two in the same second are within the mock's two a second.
    for n in 0..2 {
        let bare = client.request(reqwest::Method::OPTIONS, &by_path).send().await.unwrap();
        assert_eq!(bare.status(), StatusCode::OK, "bare OPTIONS {n}");
    }
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;

    // The request a preflight announces is the one that counts.
    let served = client.get(format!("{by_path}/users/1")).send().await.unwrap();
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(requests(&state, org.id).await, 1);

    // Out of allowance, the request is refused and a preflight is still
    // answered: it asks the mock for nothing.
    let refused = client.get(format!("{by_path}/users/1")).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let (url, host, _) = &addresses[1];
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(preflight(&client, url, host.clone()).await, StatusCode::OK);
    assert_eq!(requests(&state, org.id).await, 1);

    // Only the counted request is in the log.
    wait_for_log(&state, deployment.id, 1).await;
    assert_eq!(
        request_log(&state, deployment.id).await,
        vec![("GET".to_string(), "/users/1".to_string(), 200, None)]
    );
}

/// A preflight never spends the registry's API limiter. That limiter's
/// global budget is shared by every caller of the API, logins and the
/// dashboard included, and a mock route never spent it: a tenant's browser
/// app sending preflights to its mock would otherwise refuse every other
/// tenant's API calls (#1972). Preflights to the API itself are answered
/// unlimited, as they always were. An `OPTIONS` that names no method is
/// answered by the CORS layer too, so it is held to the same limits.
#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn preflights_never_spend_the_api_rate_limit() {
    let state = state().await;
    let org = organization(&state, Plan::Free).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    // A global budget of five requests a minute, for every caller at once.
    let limiter = RateLimiterState::with_limits(5, 5);
    let registry =
        serve(mockforge_registry_server::app::create_app(state.clone(), limiter.clone())).await;
    let client = reqwest::Client::new();
    let urls = [
        format!("{}/mocks/{}/{}/users/1", registry.url, org.id, deployment.slug),
        format!("{}/mocks/{}/no-such-mock/users/1", registry.url, org.id),
        format!("{}/api/v1/auth/login", registry.url),
    ];

    for url in &urls {
        for asks in [true, false] {
            for _ in 0..20 {
                let mut request = client
                    .request(reqwest::Method::OPTIONS, url)
                    .header("Origin", "https://app.example");
                if asks {
                    request = request.header("Access-Control-Request-Method", "POST");
                }
                let status = request.send().await.unwrap().status();
                assert_eq!(status, StatusCode::OK, "{url} asks={asks}");
            }
        }
    }

    // The whole global budget is still there.
    for n in 0..5 {
        assert!(limiter.check_user(&format!("ip:203.0.113.{n}")).await, "request {n}");
    }
    assert!(!limiter.check_user("ip:203.0.113.99").await, "the budget is five");
    assert_eq!(requests(&state, org.id).await, 0, "a preflight costs no request");
}

/// Cap what a plan allows one deployment's requests per second.
async fn set_rps(state: &AppState, org: &Organization, rps: i64) {
    sqlx::query(
        "UPDATE organizations SET limits_json = jsonb_set(limits_json, '{mock_rps_limit}', \
         to_jsonb($2::bigint)) WHERE id = $1",
    )
    .bind(org.id)
    .bind(rps)
    .execute(state.db.pool())
    .await
    .unwrap();
}

/// Wait until the request log accounts for `requests` requests of the
/// deployment: an entry stands for one request, or for the rate-limit
/// refusals counted with it.
async fn wait_for_accounted(state: &AppState, deployment: Uuid, requests: i64) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let accounted: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(reqs), 0)::bigint FROM (SELECT COALESCE((response_body::json->>'requests')::bigint, 1) AS reqs
             FROM runtime_captures WHERE deployment_id = $1) entries",
        )
        .bind(deployment)
        .fetch_one(state.db.pool())
        .await
        .unwrap();
        if accounted == requests {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the log accounts for {accounted} of {requests} requests"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Nothing bounds how many requests a caller sends past a deployment's
/// requests-per-second limit. Each is counted against the Free quota, so
/// each belongs in the log; one entry each would fill the capture queue
/// that every deployment shares. A deployment's refusals take a few entries
/// a second, and each entry says how many requests it stands for, so the
/// log and the counters still account for every one of them (#1972).
#[tokio::test]
#[ignore = "requires isolated Postgres, Redis and local HTTP listeners"]
async fn a_flood_past_the_rate_limit_takes_a_few_entries_in_the_request_log() {
    let mut state = state_with_request_log().await;
    let redis = std::env::var("REDIS_URL").expect("isolated REDIS_URL required");
    state.redis = Some(RedisPool::connect(&redis).await.unwrap());
    let org = organization(&state, Plan::Free).await;
    set_limit(&state, &org, 1_000_000).await;
    set_rps(&state, &org, 3).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let url = format!("{}/mocks/{}/{}/users/1", proxy.url, org.id, deployment.slug);
    let client = reqwest::Client::new();

    let flood = std::time::Instant::now();
    let mut refused = 0_i64;
    for _ in 0..300 {
        if client.get(&url).send().await.unwrap().status() == StatusCode::TOO_MANY_REQUESTS {
            refused += 1;
        }
    }
    let seconds = flood.elapsed().as_secs() as i64;
    // The limit is three a second, and the flood touches at most one
    // second more than it takes.
    assert!(
        300 - refused <= 3 * (seconds + 2),
        "the flood was past the limit: {refused} of 300 refused in {seconds} seconds"
    );

    wait_for_accounted(&state, deployment.id, 300).await;
    let (entries, refusal_entries): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE response_status_code = 429)
         FROM runtime_captures WHERE deployment_id = $1",
    )
    .bind(deployment.id)
    .fetch_one(state.db.pool())
    .await
    .unwrap();
    // A second's entries, and one more for each pass of the writer. The
    // flood touches at most one second more than it takes.
    let per_second = hosted_capture::REFUSAL_ENTRIES_PER_SECOND as i64;
    assert!(
        refusal_entries <= (per_second + 1) * (seconds + 2),
        "{refusal_entries} entries for {refused} refusals in under {} seconds",
        seconds + 1
    );
    assert_eq!(entries - refusal_entries, 300 - refused, "the served requests");

    // The counters follow the log, and the quota counted every request.
    let counted: (i64, i64, i64) = sqlx::query_as(
        "SELECT requests, requests_2xx, requests_4xx FROM deployment_metrics
         WHERE hosted_mock_id = $1",
    )
    .bind(deployment.id)
    .fetch_one(state.db.pool())
    .await
    .unwrap();
    assert_eq!(counted, (300, 300 - refused, refused));
    assert_eq!(requests(&state, org.id).await, 300);
}

/// A machine that reads each request and answers it with a body cut short
/// of its length: it served the request, and the registry could not pass
/// its answer on.
async fn machine_cut_short() -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\nshort").await;
        }
    });
    (url, task)
}

/// A deployment served by a machine at `machine`
async fn machine_hosted(state: &AppState, org: &Organization, machine: &str) -> HostedMock {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hosted_mocks (id, org_id, name, slug, status, config_json, metadata_json, internal_url)
         VALUES ($1, $2, 'Machine fixture', $3, 'active', '{}'::jsonb, '{}'::jsonb, $4)",
    )
    .bind(id)
    .bind(org.id)
    .bind(format!("machine-{}", id.simple()))
    .bind(machine)
    .execute(state.db.pool())
    .await
    .unwrap();
    sqlx::query_as::<_, HostedMock>("SELECT * FROM hosted_mocks WHERE id = $1")
        .bind(id)
        .fetch_one(state.db.pool())
        .await
        .unwrap()
}

/// A machine that was sent a request records it itself and ships the record
/// here, even when the registry could not pass its answer on. The registry
/// recorded a refusal of its own too, so the log had two entries for one
/// request (#1972). Now the machine's record is the only one, and the
/// quota counts the request once. A machine that could not be reached has
/// no record, so the registry's refusal is the one entry.
#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn a_request_a_machine_was_sent_is_in_the_log_once() {
    let state = state_with_request_log().await;
    let org = organization(&state, Plan::Free).await;
    set_limit(&state, &org, 100).await;
    let (machine, _machine) = machine_cut_short().await;
    let served = machine_hosted(&state, &org, &machine).await;
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unreachable = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let down = machine_hosted(&state, &org, &unreachable).await;
    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let client = reqwest::Client::new();

    let cut_short = client
        .get(format!("{}/mocks/{}/{}/users/1", proxy.url, org.id, served.slug))
        .send()
        .await
        .unwrap();
    assert_eq!(cut_short.status(), StatusCode::BAD_GATEWAY);
    let not_reached = client
        .get(format!("{}/mocks/{}/{}/users/1", proxy.url, org.id, down.slug))
        .send()
        .await
        .unwrap();
    assert_eq!(not_reached.status(), StatusCode::BAD_GATEWAY);

    // The unreached machine's request is the registry's to record.
    wait_for_log(&state, down.id, 1).await;
    assert_eq!(
        request_log(&state, down.id).await,
        vec![("GET".to_string(), "/users/1".to_string(), 502, Some("bad_gateway".to_string()))]
    );
    // The served one is not: the registry wrote nothing of it.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(request_log(&state, served.id).await.is_empty());

    // The machine's own record arrives, and is the request's one entry.
    let shipped = hosted_capture::HostedCaptureEvent {
        capture_id: Uuid::new_v4().to_string(),
        deployment_id: served.id,
        workspace_id: served.workspace_id,
        org_id: org.id,
        method: "GET".to_string(),
        path: "/users/1".to_string(),
        query: None,
        status: 200,
        latency_ms: 1,
        request_headers: "{}".to_string(),
        response_headers: "{}".to_string(),
        request_body: None,
        response_body: None,
        response_size_bytes: 5,
        occurred_at: chrono::Utc::now(),
        source: "machine".to_string(),
        refused_requests: 0,
    };
    hosted_capture::persist_event(state.db.runtime_pool(), shipped).await.unwrap();
    assert_eq!(
        request_log(&state, served.id).await,
        vec![("GET".to_string(), "/users/1".to_string(), 200, None)]
    );

    // Each request was counted once.
    assert_eq!(requests(&state, org.id).await, 2);
}
