//! The request log of every request the Free quota counts, served or refused.

use super::hosted_overrides::{provision, tiers_document};
use super::*;
use mockforge_registry_server::hosted_capture;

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
