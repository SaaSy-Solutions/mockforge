//! The request log of every request the Free quota counts, served or refused.

use super::hosted_overrides::{provision, tiers_document};
use super::*;
use mockforge_registry_server::hosted_capture;
use mockforge_registry_server::redis::RedisPool;

/// Wait until the request log holds `count` requests of the deployment.
async fn wait_for_log(state: &AppState, deployment: Uuid, count: i64) {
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
async fn state_with_request_log() -> AppState {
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

#[tokio::test]
#[ignore = "requires isolated Postgres, MOCKFORGE_MOCKS_DOMAIN, and local HTTP listeners"]
async fn a_cors_preflight_is_answered_without_being_counted_or_logged() {
    let state = state_with_request_log().await;
    let org = organization(&state, Plan::Free).await;
    set_limit(&state, &org, 1).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    let proxy = serve(
        MultitenantRouter::create_router()
            .fallback(custom_domain_fallback)
            .with_state(state.clone()),
    )
    .await;
    let domain = std::env::var("MOCKFORGE_MOCKS_DOMAIN").expect("fixture mocks domain required");
    let client = reqwest::Client::new();
    let path_route = format!("{}/mocks/{}/{}", proxy.url, org.id, deployment.slug);
    // The mock's address by path, and by its own custom domain.
    let addresses = [
        (format!("{path_route}/users/1"), None),
        (
            format!("{}/users/1", proxy.url),
            Some(format!("{}.{}", deployment.slug, domain)),
        ),
    ];
    let preflight = |url: String, host: Option<String>| {
        let client = client.clone();
        async move {
            let mut request = client
                .request(reqwest::Method::OPTIONS, url)
                .header("Origin", "https://app.example")
                .header("Access-Control-Request-Method", "GET");
            if let Some(host) = host {
                request = request.header("Host", host);
            }
            request.send().await.unwrap().status()
        }
    };

    // A preflight is answered at either address, and costs nothing.
    for (url, host) in &addresses {
        assert_eq!(preflight(url.clone(), host.clone()).await, StatusCode::OK);
        assert_eq!(requests(&state, org.id).await, 0);
    }

    // The request it announced is the one that counts.
    let served = client.get(format!("{path_route}/users/1")).send().await.unwrap();
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(requests(&state, org.id).await, 1);

    // Out of allowance, a preflight is still answered: it asks for nothing.
    for (url, host) in &addresses {
        assert_eq!(preflight(url.clone(), host.clone()).await, StatusCode::OK);
    }
    let refused = client.get(format!("{path_route}/users/1")).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(requests(&state, org.id).await, 1);

    // Only the counted request is in the log.
    wait_for_log(&state, deployment.id, 1).await;
    assert_eq!(
        request_log(&state, deployment.id).await,
        vec![("GET".to_string(), "/users/1".to_string(), 200, None)]
    );
}

/// A machine records each request it serves and ships the record to the
/// registry (`ingest_runtime_captures`), and reports counters the registry
/// stores as they are. A record the registry made as well would be a second
/// entry for the same request, and the two would disagree with those
/// counters. So of a machine's requests the registry records only the ones
/// it refused: the Free quota counted them, and the machine never saw them
/// (#1972).
#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn a_machine_backed_mock_is_recorded_by_the_registry_only_when_the_registry_refuses_it() {
    let state = state_with_request_log().await;
    let org = organization(&state, Plan::Free).await;
    set_limit(&state, &org, 100).await;
    let answering: Router = Router::new().fallback(get(|| async { "from the machine" }));
    let machine = serve(answering).await;
    let answering_slug = deployment(&state, &org, &machine.url).await;
    // An address nothing listens on: the registry fails to reach this machine.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    let unreachable_slug =
        deployment(&state, &org, &format!("http://127.0.0.1:{closed_port}")).await;
    let id_of = |slug: String| {
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM hosted_mocks WHERE slug = $1")
            .bind(slug)
            .fetch_one(state.db.pool())
    };
    let answering_id = id_of(answering_slug.clone()).await.unwrap();
    let unreachable_id = id_of(unreachable_slug.clone()).await.unwrap();
    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let client = reqwest::Client::new();
    let base_of = |slug: &str| format!("{}/mocks/{}/{}", proxy.url, org.id, slug);

    // The machine answers, so the machine records it.
    let served = client
        .get(format!("{}/users/1", base_of(&answering_slug)))
        .send()
        .await
        .unwrap();
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(served.text().await.unwrap(), "from the machine");

    // The registry refuses before the machine is asked: the body is over
    // the plan's cap.
    let oversized = client
        .post(format!("{}/users/1", base_of(&answering_slug)))
        .header("content-type", "application/json")
        .body(vec![b'x'; 1024 * 1024 + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // The registry refuses at the machine: it cannot be reached.
    let unreachable = client
        .get(format!("{}/users/1", base_of(&unreachable_slug)))
        .send()
        .await
        .unwrap();
    assert_eq!(unreachable.status(), StatusCode::BAD_GATEWAY);

    // A record of the request the machine answered would have been queued
    // before the refusal that follows it, so once that refusal is stored
    // the log holds everything the registry queued for the mock.
    wait_for_log(&state, answering_id, 1).await;
    wait_for_log(&state, unreachable_id, 1).await;
    assert_eq!(
        request_log(&state, answering_id).await,
        vec![(
            "POST".to_string(),
            "/users/1".to_string(),
            413,
            Some("payload_too_large".to_string())
        )],
        "the request the machine answered is not recorded a second time"
    );
    assert_eq!(
        request_log(&state, unreachable_id).await,
        vec![("GET".to_string(), "/users/1".to_string(), 502, Some("bad_gateway".to_string()))]
    );

    // The counters follow the log: one request of the three, the refusal.
    let counted: (i64, i64) = sqlx::query_as(
        "SELECT requests, requests_4xx FROM deployment_metrics WHERE hosted_mock_id = $1",
    )
    .bind(answering_id)
    .fetch_one(state.db.pool())
    .await
    .unwrap();
    assert_eq!(counted, (1, 1));
    assert_eq!(requests(&state, org.id).await, 3);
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
