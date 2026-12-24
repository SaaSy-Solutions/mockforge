//! `MOCKFORGE_FLY_DEPLOYS=disabled` (#1995): new Fly machines are refused,
//! while stop, start, delete and cleanup of existing ones keep working with
//! the token present. The handlers run against Postgres and a local fake of
//! the Fly Machines API.
//!
//! Same database requirements and lock as `fly_capacity::fly_limit_tests`:
//!
//! ```text
//! TEST_DATABASE_URL=postgres://owner@.../db \
//!   cargo test -p mockforge-registry-server --lib fly_limit_tests -- --ignored --test-threads=1
//! ```

use super::*;
use crate::{
    circuit_breaker::CircuitBreakerRegistry,
    config::Config,
    database::Database,
    deployment::{
        cleanup::DeploymentCleanup,
        fly_capacity::{
            self,
            fly_limit_tests::{ceiling_at, database, live, organization, SERIAL},
            DEPLOYS_ENV,
        },
        flyio::TEST_ENDPOINT,
    },
    models::Plan,
    storage::PluginStorage,
    store::PgRegistryStore,
};
use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
    Router,
};
use mockforge_registry_core::store::{CURRENT_ORG, CURRENT_USER};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// A fake Fly Machines API holding one app per name and its machines.
#[derive(Default)]
struct FakeFly {
    /// Every request as `METHOD path`.
    calls: Mutex<Vec<String>>,
    /// Apps deleted through `DELETE /v1/apps/{app}`.
    deleted_apps: Mutex<Vec<String>>,
    /// Machine id to state, `started` unless stopped here.
    stopped: Mutex<Vec<String>>,
}

impl FakeFly {
    fn handle(&self, method: &str, path: &str) -> Response {
        self.calls.lock().unwrap().push(format!("{method} {path}"));
        let Some(rest) = path.strip_prefix("/v1/apps/") else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let parts: Vec<&str> = rest.split('/').collect();
        match (method, parts.as_slice()) {
            ("GET", [app]) if self.deleted_apps.lock().unwrap().iter().any(|a| a == app) => {
                StatusCode::NOT_FOUND.into_response()
            }
            ("GET", [app]) => Json(json!({"id": app, "name": app})).into_response(),
            ("DELETE", [app]) => {
                self.deleted_apps.lock().unwrap().push((*app).to_string());
                StatusCode::ACCEPTED.into_response()
            }
            ("GET", [_, "machines"]) => Json(json!([])).into_response(),
            ("GET", [_, "machines", id]) => {
                let state = if self.stopped.lock().unwrap().iter().any(|m| m == id) {
                    "stopped"
                } else {
                    "started"
                };
                Json(json!({
                    "id": id, "name": "fixture", "state": state, "instance_id": "instance",
                    "region": "iad", "image_ref": null,
                    "config": {"image": "fixture", "env": {}, "services": []}
                }))
                .into_response()
            }
            ("POST", [_, "machines", id, "stop"]) => {
                self.stopped.lock().unwrap().push((*id).to_string());
                Json(json!({"ok": true})).into_response()
            }
            ("POST", [_, "machines", id, "start"]) => {
                self.stopped.lock().unwrap().retain(|m| m != id);
                Json(json!({"ok": true})).into_response()
            }
            ("GET", [_, "machines", _, "wait"]) => Json(json!({"ok": true})).into_response(),
            // Creating a machine or an app: these tests must never get here.
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn creates(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.starts_with("POST ") && call.ends_with("/machines"))
            .count()
            + self.calls().iter().filter(|call| *call == "POST /v1/apps").count()
    }
}

/// Fly configured with deploys disabled, every Fly client pointed at the
/// fake. Restores the environment on drop.
struct DisabledFly {
    fake: Arc<FakeFly>,
    task: tokio::task::JoinHandle<()>,
    saved: Vec<(&'static str, Option<String>)>,
}

impl Drop for DisabledFly {
    fn drop(&mut self) {
        self.task.abort();
        *TEST_ENDPOINT.lock().unwrap() = None;
        for (name, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

async fn disabled_fly(db: &Database) -> DisabledFly {
    let names = [
        "FLYIO_API_TOKEN",
        "FLYIO_ORG_SLUG",
        DEPLOYS_ENV,
        fly_capacity::MAX_LIVE_MACHINES_ENV,
        "MOCKFORGE_CF_MOCKS_URL",
        "MOCKFORGE_CF_MOCKS_EDGE_TOKEN",
    ];
    let saved = names.iter().map(|name| (*name, std::env::var(name).ok())).collect();
    let fake = Arc::new(FakeFly::default());
    let handler = fake.clone();
    let router = Router::new().fallback(any(move |request: Request| {
        let handler = handler.clone();
        async move { handler.handle(request.method().as_str(), request.uri().path()) }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    *TEST_ENDPOINT.lock().unwrap() = Some(url);
    std::env::set_var("FLYIO_API_TOKEN", "fixture-token");
    std::env::set_var("FLYIO_ORG_SLUG", "fixture-org");
    std::env::set_var(DEPLOYS_ENV, "disabled");
    std::env::remove_var("MOCKFORGE_CF_MOCKS_URL");
    std::env::remove_var("MOCKFORGE_CF_MOCKS_EDGE_TOKEN");
    // Keep the ceiling out of the way: only the switch is under test.
    std::env::set_var(
        fly_capacity::MAX_LIVE_MACHINES_ENV,
        ceiling_at(live(db).await + 100).to_string(),
    );
    DisabledFly { fake, task, saved }
}

async fn state(db: Database) -> AppState {
    if std::env::var("DATABASE_URL").is_err() {
        std::env::set_var("DATABASE_URL", std::env::var("TEST_DATABASE_URL").unwrap());
    }
    if std::env::var("JWT_SECRET").is_err() {
        std::env::set_var("JWT_SECRET", Uuid::new_v4().to_string());
    }
    let config = Config::load().unwrap();
    let storage = PluginStorage::new(&config).await.unwrap();
    let store = Arc::new(
        PgRegistryStore::new(db.runtime_pool().clone()).with_owner_pool(db.pool().clone()),
    );
    AppState {
        db,
        config,
        storage,
        store,
        metrics: Arc::new(mockforge_observability::prometheus::MetricsRegistry::new()),
        analytics_db: None,
        redis: None,
        circuit_breakers: CircuitBreakerRegistry::new(),
        platform_signing: None,
        hosted_capture_tx: crate::hosted_capture::channel().0,
    }
}

/// A paid (billing-exempt Team) organization, its owner, and headers that
/// select it.
async fn paid_org(db: &Database) -> (Uuid, Uuid, HeaderMap) {
    let org = organization(db, Plan::Team).await;
    let owner: Uuid = sqlx::query_scalar(
        "UPDATE organizations SET billing_exempt = TRUE WHERE id = $1 RETURNING owner_id",
    )
    .bind(org)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("X-Organization-Id", HeaderValue::from_str(&org.to_string()).unwrap());
    (org, owner, headers)
}

/// A hosted mock running on Fly with machine `machine`, last updated
/// `idle_hours` ago (the row trigger resets `updated_at` on any update).
async fn fly_mock_idle(db: &Database, org: Uuid, status: &str, idle_hours: i32) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO hosted_mocks (id, org_id, name, slug, config_json, status, deployment_url, metadata_json, capacity_reserved, updated_at) VALUES ($1, $2, 'Fly fixture', $3, '{}'::jsonb, $4, 'https://fixture.example.invalid', $5, TRUE, NOW() - make_interval(hours => $6))")
        .bind(id)
        .bind(org)
        .bind(id.simple().to_string())
        .bind(status)
        .bind(json!({"hosting_backend": "flyio", "backend": "flyio", "flyio_machine_id": "machine"}))
        .bind(idle_hours)
        .execute(db.pool())
        .await
        .unwrap();
    id
}

async fn fly_mock(db: &Database, org: Uuid, status: &str) -> Uuid {
    fly_mock_idle(db, org, status, 0).await
}

/// Run a handler as the request path does: inside the org and user scope that
/// `middleware::rls_org_scope` binds, so store reads and writes bind the org's
/// GUC and see its rows when the runtime role cannot bypass RLS.
async fn as_request<F: std::future::Future>(org: Uuid, user: Uuid, handler: F) -> F::Output {
    CURRENT_USER.scope(user, CURRENT_ORG.scope(org, handler)).await
}

async fn row(db: &Database, id: Uuid) -> HostedMock {
    sqlx::query_as("SELECT * FROM hosted_mocks WHERE id = $1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

fn create_request(protocols: Vec<crate::models::Protocol>) -> CreateDeploymentRequest {
    CreateDeploymentRequest {
        name: "Fly deploys fixture".into(),
        slug: None,
        description: None,
        project_id: None,
        workspace_id: None,
        service_id: None,
        enforce_auth: None,
        config_json: json!({}),
        openapi_spec_url: None,
        region: None,
        enabled_protocols: Some(protocols),
        upstream_url: None,
        stateful: None,
    }
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploys_disabled_refuses_a_new_fly_mock_with_503_before_calling_fly() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let fly = disabled_fly(&db).await;
    let state = state(db.clone()).await;
    let (org, owner, headers) = paid_org(&db).await;

    let refused = as_request(
        org,
        owner,
        create_deployment(
            State(state.clone()),
            AuthUser(owner),
            headers.clone(),
            Json(create_request(vec![crate::models::Protocol::Grpc])),
        ),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&refused, ApiError::ServiceUnavailable(message) if message.starts_with("Hosted capacity is paused")),
        "{refused:?}"
    );
    assert_eq!(refused.into_response().status(), StatusCode::SERVICE_UNAVAILABLE);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM hosted_mocks WHERE org_id = $1")
        .bind(org)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(rows, 0, "a refused create writes nothing");

    // An HTTP-only mock is still created, for the shared runtime: it takes no
    // Fly admission, exactly as without a token.
    let created = as_request(
        org,
        owner,
        create_deployment(
            State(state.clone()),
            AuthUser(owner),
            headers.clone(),
            Json(create_request(vec![crate::models::Protocol::Http])),
        ),
    )
    .await
    .expect("HTTP-only mocks fall back to the shared runtime");
    let created = row(&db, created.0.id).await;
    assert!(created.metadata_json.get(fly_capacity::ADMITTED_KEY).is_none());

    // A row admitted for Fly before the switch was flipped is refused at
    // provisioning, and gives up its slot.
    sqlx::query("UPDATE hosted_mocks SET metadata_json = metadata_json || '{\"fly_admitted\": true}'::jsonb WHERE id = $1")
        .bind(created.id)
        .execute(db.pool())
        .await
        .unwrap();
    let pending = row(&db, created.id).await;
    let error = fly_capacity::admit_provision(db.pool(), &pending).await.unwrap_err();
    assert!(error.to_string().starts_with("Hosted capacity is paused"), "{error}");
    assert!(row(&db, created.id)
        .await
        .metadata_json
        .get(fly_capacity::ADMITTED_KEY)
        .is_none());

    assert_eq!(fly.fake.calls(), Vec::<String>::new(), "Fly is never called");
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploys_disabled_still_stops_a_fly_mock() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let fly = disabled_fly(&db).await;
    let state = state(db.clone()).await;
    let (org, owner, headers) = paid_org(&db).await;
    let id = fly_mock(&db, org, "active").await;

    let _response =
        as_request(org, owner, stop_deployment(State(state), AuthUser(owner), headers, Path(id)))
            .await
            .expect("stop works with deploys disabled");
    assert!(fly.fake.calls().iter().any(|call| call.ends_with("/machines/machine/stop")));
    assert_eq!(row(&db, id).await.status, "stopped");
    assert_eq!(fly.fake.creates(), 0);
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploys_disabled_still_starts_a_stopped_fly_mock() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let fly = disabled_fly(&db).await;
    let state = state(db.clone()).await;
    let (org, owner, headers) = paid_org(&db).await;
    let id = fly_mock(&db, org, "stopped").await;

    let _response =
        as_request(org, owner, start_deployment(State(state), AuthUser(owner), headers, Path(id)))
            .await
            .expect("start of an existing machine works with deploys disabled");
    assert!(fly.fake.calls().iter().any(|call| call.ends_with("/machines/machine/start")));
    assert_eq!(row(&db, id).await.status, "active");
    assert_eq!(fly.fake.creates(), 0, "starting creates no machine");
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploys_disabled_still_deletes_a_fly_mock() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let fly = disabled_fly(&db).await;
    let state = state(db.clone()).await;
    let (org, owner, headers) = paid_org(&db).await;
    let id = fly_mock(&db, org, "active").await;
    let mock = row(&db, id).await;

    let _response =
        as_request(org, owner, delete_deployment(State(state), AuthUser(owner), headers, Path(id)))
            .await
            .expect("delete works with deploys disabled");
    assert_eq!(*fly.fake.deleted_apps.lock().unwrap(), [deployment_app_name(&mock)]);
    let deleted = row(&db, id).await;
    assert!(deleted.deleted_at.is_some());
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploys_disabled_keeps_the_cleanup_worker_deleting_fly_apps() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let fly = disabled_fly(&db).await;
    let (org, _, _) = paid_org(&db).await;
    // Stuck in deletion for two hours: the worker retries it.
    let id = fly_mock_idle(&db, org, "deleting", 2).await;
    let mock = row(&db, id).await;

    // The worker main.rs starts, with the client main.rs gives it.
    let worker = DeploymentCleanup::new(Arc::new(db.pool().clone()), FlyioClient::from_env());
    worker.run_cleanup().await.unwrap();
    assert!(fly.fake.deleted_apps.lock().unwrap().contains(&deployment_app_name(&mock)));
    assert!(row(&db, id).await.deleted_at.is_some());
}

#[test]
fn capabilities_endpoint_reports_fly_only_protocols_unavailable_when_disabled() {
    use crate::deployment::orchestrator::hosted_mock_capability_tests::{EnvGuard, ENV_LOCK};
    let _lock = ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _guard = EnvGuard::new(&["FLYIO_API_TOKEN", "FLYIO_ORG_SLUG", DEPLOYS_ENV]);
    std::env::set_var("FLYIO_API_TOKEN", "token");
    std::env::set_var("FLYIO_ORG_SLUG", "org");
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let capabilities = || runtime.block_on(get_capabilities(AuthUser(Uuid::nil())));

    std::env::set_var(DEPLOYS_ENV, "enabled");
    let enabled = capabilities();
    assert!(enabled.protocols_beyond_http);

    std::env::set_var(DEPLOYS_ENV, "disabled");
    let disabled = capabilities();
    assert!(!disabled.protocols_beyond_http);
    assert!(disabled.paid, "HTTP mocks stay available on the shared runtime");
    // The token is still there for managing existing machines.
    assert!(FlyioClient::from_env().is_some());
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn boot_check_reports_fly_mocks_left_without_a_token_and_changes_nothing() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let _fly = disabled_fly(&db).await;
    let (org, _, _) = paid_org(&db).await;
    let id = fly_mock(&db, org, "active").await;
    let before = row(&db, id).await;

    assert_eq!(
        fly_capacity::warn_if_fly_unmanageable(db.pool()).await.unwrap(),
        None,
        "with the token and org slug set, every machine is manageable"
    );
    std::env::remove_var("FLYIO_API_TOKEN");
    let live = fly_capacity::warn_if_fly_unmanageable(db.pool()).await.unwrap();
    assert!(live.is_some_and(|live| live >= 1), "{live:?}");
    std::env::set_var("FLYIO_API_TOKEN", "fixture-token");
    std::env::remove_var("FLYIO_ORG_SLUG");
    assert!(fly_capacity::warn_if_fly_unmanageable(db.pool()).await.unwrap().is_some());

    // A row admitted for Fly but never placed holds no machine and is not counted.
    let unplaced = organization(&db, Plan::Team).await;
    let counted = fly_capacity::live_fly_mocks(db.pool()).await.unwrap();
    fly_capacity::fly_limit_tests::seed(&db, unplaced, 1, json!({"fly_admitted": true})).await;
    assert_eq!(fly_capacity::live_fly_mocks(db.pool()).await.unwrap(), counted);

    let after = row(&db, id).await;
    assert_eq!(
        (after.status, after.metadata_json, after.updated_at, after.deleted_at),
        (before.status, before.metadata_json, before.updated_at, before.deleted_at),
        "the check is read-only"
    );
}
