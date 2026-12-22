//! The request log of every request the Free quota counts, served or refused.

use super::hosted_overrides::{provision, tiers_document};
use super::*;
use mockforge_registry_server::hosted_capture;
use mockforge_registry_server::middleware::rate_limit::RateLimiterState;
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

/// A preflight is held to its caller's limit, as a request to any route of
/// the API is (#1972). The limit the registry runs with comes from
/// RATE_LIMIT_PER_MINUTE and RATE_LIMIT_PER_USER.
#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn a_burst_of_preflights_from_one_caller_is_rate_limited() {
    let state = state().await;
    let org = organization(&state, Plan::Free).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    // Three requests a minute for a caller, which is what the burst is to
    // pass. The mock has no limit of its own here: the registry runs with no
    // Redis, so the per-caller limit is the only one asked.
    let registry = serve(mockforge_registry_server::app::create_app(
        state.clone(),
        RateLimiterState::with_limits(1_000_000, 3),
    ))
    .await;
    let url = format!("{}/mocks/{}/{}/users/1", registry.url, org.id, deployment.slug);
    let client = reqwest::Client::new();

    let mut statuses = Vec::new();
    let mut limited = None;
    for _ in 0..10 {
        let response = client
            .request(reqwest::Method::OPTIONS, &url)
            .header("Origin", "https://app.example")
            .header("Access-Control-Request-Method", "GET")
            .send()
            .await
            .unwrap();
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS && limited.is_none() {
            limited = Some((
                response.headers().get("retry-after").cloned(),
                response.json::<Value>().await.unwrap(),
            ));
        }
        statuses.push(status);
    }
    assert_eq!(statuses[2], StatusCode::OK, "{statuses:?}");
    assert!(
        statuses[3..].iter().all(|status| *status == StatusCode::TOO_MANY_REQUESTS),
        "{statuses:?}"
    );
    let (retry_after, body) = limited.expect("the burst was rate limited");
    assert_eq!(retry_after.as_ref().and_then(|value| value.to_str().ok()), Some("60"));
    assert_eq!(body["error"]["code"], "RATE_LIMIT_EXCEEDED");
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
