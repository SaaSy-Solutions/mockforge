//! Response override rules on a mock this registry serves itself.

use super::*;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use mockforge_openapi::openapi_routes::OVERRIDE_ERROR_HEADER;
use mockforge_registry_server::{
    deployment::orchestrator::DeploymentOrchestrator,
    error::ApiError,
    handlers::{
        hosted_mock_overrides::{put_overrides, OverrideRulesBody},
        hosted_mocks::{create_deployment, CreateDeploymentRequest},
        management_token::get_management_token,
    },
    hosted_capture,
    middleware::AuthUser,
    models::HostedMock,
};

/// One public operation whose example says `standard`, and one that needs
/// the spec's credential.
pub(super) fn tiers_document() -> Value {
    json!({
        "openapi":"3.0.0", "info":{"title":"Tiers","version":"1"},
        "components":{"securitySchemes":{"bearer":{"type":"http","scheme":"bearer"}}},
        "paths":{
            "/users/{id}":{"get":{"operationId":"getUser","responses":{"200":{"description":"ok","content":{
                "application/json":{"example":{"id":"1","tier":"standard"}}}}}}},
            "/account":{"get":{"security":[{"bearer":[]}],"responses":{"200":{"description":"ok","content":{
                "application/json":{"example":{"balance":42}}}}}}}
        }
    })
}

/// Lets one test provision at a time
static PROVISIONING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A Free mock provisioned the way a customer's is: created through the API
/// with an uploaded OpenAPI document, then deployed by the orchestrator to
/// this registry's own runtime.
///
/// One at a time: each provisioning starts an orchestrator, which deploys
/// whatever is pending and not only this mock. One stopped while it deploys
/// another test's mock leaves that mock `deploying` until some orchestrator
/// polls again, ten seconds later, which is past the wait below.
pub(super) async fn provision(
    state: &AppState,
    org: &Organization,
    document: Value,
    enforce_auth: bool,
) -> HostedMock {
    let _one_at_a_time = PROVISIONING.lock().await;
    let source = state
        .storage
        .upload_spec(&org.id.to_string(), "runtime", serde_json::to_vec(&document).unwrap())
        .await
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("X-Organization-Id", org.id.to_string().parse().unwrap());
    let input: CreateDeploymentRequest = serde_json::from_value(json!({
        "name":"Overrides fixture", "openapi_spec_url":source, "config_json":{}, "enforce_auth":enforce_auth
    }))
    .unwrap();
    let created = CURRENT_ORG
        .scope(
            org.id,
            create_deployment(State(state.clone()), AuthUser(org.owner_id), headers, Json(input)),
        )
        .await
        .unwrap()
        .0;
    let worker = Arc::new(
        DeploymentOrchestrator::new(Arc::new(state.db.pool().clone()), None, None)
            .with_storage(state.storage.clone()),
    )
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

/// The value a response gives the header about override rules that could
/// not be applied, empty when every rule could.
async fn override_error_of(response: reqwest::Response) -> String {
    response
        .headers()
        .get(&OVERRIDE_ERROR_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

/// Save a rule set through the overrides handler, as the API does for the
/// mock's owner, and return what the owner is told.
async fn save_rules(state: &AppState, org: &Organization, deployment: Uuid, rules: Value) -> Value {
    try_save_rules(state, org, deployment, rules)
        .await
        .unwrap_or_else(|error| panic!("saving rules failed: {error:?}"))
}

/// [`save_rules`] for a set the API may refuse
async fn try_save_rules(
    state: &AppState,
    org: &Organization,
    deployment: Uuid,
    rules: Value,
) -> Result<Value, ApiError> {
    let mut headers = HeaderMap::new();
    headers.insert("X-Organization-Id", org.id.to_string().parse().unwrap());
    let body: OverrideRulesBody = serde_json::from_value(json!({ "rules": rules })).unwrap();
    let saved = put_overrides(
        State(state.clone()),
        AuthUser(org.owner_id),
        Path(deployment),
        headers,
        Json(body),
    )
    .await?;
    Ok(serde_json::to_value(saved.0).unwrap())
}

fn gold_tier() -> Value {
    json!({
        "name": "gold tier",
        "targets": ["operation:getUser"],
        "patch": [{"op": "replace", "path": "/tier", "value": "gold"}]
    })
}

#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn saved_override_rules_are_served_by_a_local_mock_without_a_redeploy() {
    let mut state = state().await;
    // What each request puts in the request log, read before it is stored.
    let (capture, mut captured) = hosted_capture::channel();
    state.hosted_capture_tx = capture;
    let org = organization(&state, Plan::Free).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    assert_eq!(deployment.metadata_json["hosting_backend"], "multitenant");
    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let url = format!("{}/mocks/{}/{}", proxy.url, org.id, deployment.slug);
    let client = reqwest::Client::new();
    let tier = || async {
        let response = client.get(format!("{url}/users/1")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()["tier"].clone()
    };
    assert_eq!(tier().await, "standard");

    // An enabled rule is served by the request after the save.
    let saved = save_rules(&state, &org, deployment.id, json!([gold_tier()])).await;
    assert_eq!(saved["runtime"], "applied", "{saved}");
    assert_eq!(tier().await, "gold");

    // Disabling the rule is another save, served the same way.
    let mut disabled = gold_tier();
    disabled["enabled"] = json!(false);
    let saved = save_rules(&state, &org, deployment.id, json!([disabled])).await;
    assert_eq!(saved["runtime"], "applied", "{saved}");
    assert_eq!(saved["rules"][0]["enabled"], false);
    assert_eq!(tier().await, "standard");

    // So is turning it back on, and removing every rule.
    save_rules(&state, &org, deployment.id, json!([gold_tier()])).await;
    assert_eq!(tier().await, "gold");
    let saved = save_rules(&state, &org, deployment.id, json!([])).await;
    assert_eq!(saved["runtime"], "applied", "{saved}");
    assert_eq!(tier().await, "standard");

    // A rule that cannot be applied to the response is neither passed
    // over in silence nor failed: the mock answers with the spec's own
    // body. The response tells its caller only that a rule was skipped,
    // since a rule's name is the owner's. The request log names the rule,
    // where only the owner reads (#1972).
    let broken = json!({
        "name": "no such field",
        "targets": ["operation:getUser"],
        "patch": [{"op": "replace", "path": "/absent", "value": 1}]
    });
    let saved = save_rules(&state, &org, deployment.id, json!([broken])).await;
    assert_eq!(saved["runtime"], "applied", "{saved}");
    let response = client.get(format!("{url}/users/1")).send().await.unwrap();
    let status = response.status();
    let told_to_caller = response
        .headers()
        .get(&OVERRIDE_ERROR_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tier"], "standard");
    assert_eq!(told_to_caller, "override-rule-skipped");
    // This request's entry is the last one the route put in the log.
    let mut entries = Vec::new();
    while let Ok(entry) = captured.try_recv() {
        entries.push(entry);
    }
    let entry = entries.pop().expect("the request was recorded");
    assert_eq!(entry.status, 200);
    let response_headers: Value = serde_json::from_str(&entry.response_headers).unwrap();
    assert_eq!(
        response_headers["x-mockforge-override-error"],
        "override rule 0 (\"no such field\"): replace \"/absent\" does not apply to this response"
    );

    // A mock on a machine has no machine here to take its rules.
    let machine = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hosted_mocks (id, org_id, name, slug, config_json, status, metadata_json)
         VALUES ($1, $2, 'Machine fixture', $3, '{}'::jsonb, 'active', $4)",
    )
    .bind(machine)
    .bind(org.id)
    .bind(format!("ovr-{}", machine.simple()))
    .bind(json!({ "flyio_machine_id": "m-fixture" }))
    .execute(state.db.pool())
    .await
    .unwrap();
    let saved = save_rules(&state, &org, machine, json!([gold_tier()])).await;
    assert_eq!(saved["runtime"], "unreachable", "{saved}");
}

/// The rules run on every response of the mock, in this registry's own
/// process for a mock it serves, so the save API holds every rule set to the
/// limits. A set past one is refused with the rule and the limit named, and
/// the mock keeps the rules it had (#1972).
#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn rules_past_the_limits_are_refused_and_the_stored_rules_stay() {
    let state = state().await;
    let org = organization(&state, Plan::Free).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    save_rules(&state, &org, deployment.id, json!([gold_tier()])).await;
    let refused = |result: Result<Value, ApiError>, what: &str| match result {
        Err(ApiError::ValidationFailed(message)) => message,
        Err(other) => panic!("{what} was refused for another reason: {other:?}"),
        Ok(saved) => panic!("{what} was not refused: {saved}"),
    };
    let save = |rules: Value| try_save_rules(&state, &org, deployment.id, rules);

    // More rules than a mock has.
    let message = refused(save(json!(vec![gold_tier(); 51])).await, "51 rules");
    assert_eq!(message, "rule 50: a hosted mock has at most 50 rules");

    // A patch value larger than a rule.
    let mut large = gold_tier();
    large["patch"] = json!([{"op": "replace", "path": "/tier", "value": "x".repeat(64 * 1024)}]);
    let message = refused(save(json!([large])).await, "a rule of 64 KiB");
    assert!(
        message.starts_with("rule 0: the rule is 65")
            && message.ends_with(" bytes; a hosted mock's rules have at most 65536"),
        "{message}"
    );

    // A patch path deeper than a mock's, both one merely past the limit and
    // one that would build an object too deep to serialize.
    for segments in [33, 50_000] {
        let deep = json!({
            "mode": "merge",
            "targets": ["operation:getUser"],
            "patch": [{"op": "add", "path": "/a".repeat(segments), "value": 1}]
        });
        let message = refused(save(json!([deep])).await, "a deep path");
        assert_eq!(
            message,
            format!(
                "rule 0: patch 0 has a path of {segments} segments; a hosted mock's paths have \
                 at most 32"
            )
        );
    }

    // A patch value nested deeper than a mock's.
    let mut value = json!(1);
    for _ in 0..100 {
        value = json!({ "n": value });
    }
    let nested = json!({"targets": ["operation:getUser"], "patch": [
        {"op": "add", "path": "/deep", "value": value}
    ]});
    let message = refused(save(json!([nested])).await, "a value nested 100 deep");
    assert_eq!(
        message,
        "rule 0: patch 0 has a value nested 100 deep; a hosted mock's patch values nest at \
         most 32 deep"
    );

    // A condition longer than a mock's.
    let mut conditional = gold_tier();
    conditional["when"] = json!(format!("AND({})", vec!["operation=getUser"; 29].join(",")));
    let message = refused(save(json!([conditional])).await, "a condition of 526 bytes");
    assert_eq!(
        message,
        "rule 0: the condition is 526 bytes; a hosted mock's conditions have at most 512"
    );

    // A mock on a machine is held to the same limits: the same rules mean
    // the same thing wherever the mock runs.
    let machine = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO hosted_mocks (id, org_id, name, slug, config_json, status, metadata_json)
         VALUES ($1, $2, 'Machine fixture', $3, '{}'::jsonb, 'active', $4)",
    )
    .bind(machine)
    .bind(org.id)
    .bind(format!("lim-{}", machine.simple()))
    .bind(json!({ "flyio_machine_id": "m-fixture" }))
    .execute(state.db.pool())
    .await
    .unwrap();
    let message = refused(
        try_save_rules(&state, &org, machine, json!(vec![gold_tier(); 51])).await,
        "51 rules",
    );
    assert_eq!(message, "rule 50: a hosted mock has at most 50 rules");

    // None of the refused sets was stored: the mock has the rule it had.
    let stored: Value = sqlx::query_scalar(
        "SELECT metadata_json->'override_rules' FROM hosted_mocks WHERE id = $1",
    )
    .bind(deployment.id)
    .fetch_one(state.db.pool())
    .await
    .unwrap();
    assert_eq!(stored.as_array().map(Vec::len), Some(1), "{stored}");
    assert_eq!(stored[0]["name"], "gold tier");
    assert_eq!(stored[0]["patch"], gold_tier()["patch"]);
    let stored: Option<Value> = sqlx::query_scalar(
        "SELECT metadata_json->'override_rules' FROM hosted_mocks WHERE id = $1",
    )
    .bind(machine)
    .fetch_one(state.db.pool())
    .await
    .unwrap();
    assert_eq!(stored, None);
}

/// A rule's name and the paths its patches aim at are the owner's. A caller
/// of the mock is told only that a rule was skipped. The owner, calling the
/// mock with its management token as they do to debug it, is told which
/// rule, as the request log tells them of every call (#1972). The token is
/// the owner's alone to read (#1085).
#[tokio::test]
#[ignore = "requires isolated Postgres and local HTTP listeners"]
async fn the_owner_is_told_which_rule_was_skipped_on_a_call_with_the_management_token() {
    let state = state().await;
    let org = organization(&state, Plan::Free).await;
    let deployment = provision(&state, &org, tiers_document(), false).await;
    let broken = json!({
        "name": "acme partner secret",
        "targets": ["operation:getUser"],
        "patch": [{"op": "replace", "path": "/internal/v2/admin/flags", "value": 1}]
    });
    save_rules(&state, &org, deployment.id, json!([broken])).await;
    let proxy = serve(MultitenantRouter::create_router().with_state(state.clone())).await;
    let url = format!("{}/mocks/{}/{}/users/1", proxy.url, org.id, deployment.slug);
    let client = reqwest::Client::new();

    // A caller of the mock.
    let named = override_error_of(client.get(&url).send().await.unwrap()).await;
    assert_eq!(named, "override-rule-skipped");

    // A caller with a token that is not the mock's.
    let named = override_error_of(
        client
            .get(&url)
            .header("X-MockForge-Management-Token", "not-the-mocks-token")
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(named, "override-rule-skipped");

    // The owner, with the mock's own token.
    let token = get_management_token(
        State(state.clone()),
        AuthUser(org.owner_id),
        Path(deployment.id),
        HeaderMap::new(),
    )
    .await
    .unwrap()
    .0
    .token;
    let named = override_error_of(
        client
            .get(&url)
            .header("X-MockForge-Management-Token", token)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        named,
        "override rule 0 (\"acme partner secret\"): replace \"/internal/v2/admin/flags\" does not apply to this response"
    );
}
