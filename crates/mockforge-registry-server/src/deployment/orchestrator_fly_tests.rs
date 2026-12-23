//! Postgres tests for the deployer's Fly machine bounds (#1985), against a
//! local fake of the Fly Machines API. Same database requirements as
//! `fly_capacity::fly_limit_tests`, and the same lock.
//!
//! The fake answers app creation with an error, so no test reaches
//! `allocate_ips`, which talks to the real Fly GraphQL API.

use super::*;
use crate::deployment::fly_capacity::{
    self,
    fly_limit_tests::{ceiling_at, create, database, live, organization, SERIAL},
};
use crate::models::Plan;
use axum::{
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
    Json, Router,
};
use serde_json::json;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};

/// What the fake Fly API holds and how it answers.
#[derive(Default)]
struct FakeFly {
    app_exists: AtomicBool,
    /// IDs of the app's live machines.
    machines: Mutex<Vec<String>>,
    /// Machine creation answers 500.
    fail_create: AtomicBool,
    /// A failed creation still leaves a machine behind (a timeout after Fly
    /// accepted the request).
    failed_create_leaves_machine: AtomicBool,
    calls: AtomicUsize,
    creates: AtomicUsize,
    updates: AtomicUsize,
    deletes: AtomicUsize,
}

fn machine(id: &str) -> serde_json::Value {
    json!({
        "id": id, "name": "fixture", "state": "started", "instance_id": null,
        "region": "iad", "image_ref": null,
        "config": {"image": "fixture", "env": {}, "services": []}
    })
}

impl FakeFly {
    fn handle(&self, method: &Method, path: &str) -> Response {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let Some(rest) = path.strip_prefix("/v1/apps/") else {
            // `POST /v1/apps`: creating apps is not part of these tests.
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let parts: Vec<&str> = rest.split('/').collect();
        let mut machines = self.machines.lock().unwrap();
        match (method.as_str(), parts.as_slice()) {
            ("GET", [app]) if self.app_exists.load(Ordering::SeqCst) => {
                Json(json!({"id": app, "name": app})).into_response()
            }
            ("GET", [_]) => StatusCode::NOT_FOUND.into_response(),
            ("GET", [_, "machines"]) => {
                Json(machines.iter().map(|id| machine(id)).collect::<Vec<_>>()).into_response()
            }
            ("POST", [_, "machines"]) => {
                self.creates.fetch_add(1, Ordering::SeqCst);
                let id = format!("created-{}", machines.len());
                if self.fail_create.load(Ordering::SeqCst) {
                    if self.failed_create_leaves_machine.load(Ordering::SeqCst) {
                        machines.push(id);
                    }
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                machines.push(id.clone());
                Json(machine(&id)).into_response()
            }
            ("DELETE", [_, "machines", id]) => {
                self.deletes.fetch_add(1, Ordering::SeqCst);
                machines.retain(|m| m != id);
                StatusCode::OK.into_response()
            }
            ("POST", [_, "machines", id]) if machines.iter().any(|m| m == id) => {
                self.updates.fetch_add(1, Ordering::SeqCst);
                Json(machine(id)).into_response()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }
}

struct Fixture {
    fake: Arc<FakeFly>,
    orchestrator: DeploymentOrchestrator,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fixture(pool: &PgPool, fake: FakeFly) -> Fixture {
    let fake = Arc::new(fake);
    let handler = fake.clone();
    let router = Router::new().fallback(any(move |request: Request| {
        let handler = handler.clone();
        async move { handler.handle(request.method(), request.uri().path()) }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Fixture {
        fake,
        orchestrator: DeploymentOrchestrator {
            db: Arc::new(pool.clone()),
            flyio_client: Some(FlyioClient::for_test_endpoint(url)),
            flyio_org_slug: Some("fixture-org".into()),
            storage: None,
            cloudflare: None,
        },
        task,
    }
}

/// A Pro deployment that only Fly can serve, created as a request would
/// create it, with the deployer's ceiling set to `ceiling`.
async fn pending_fly_mock(db: &crate::database::Database, ceiling: i32) -> HostedMock {
    std::env::set_var(fly_capacity::MAX_LIVE_MACHINES_ENV, ceiling.to_string());
    let org = organization(db, Plan::Pro).await;
    let row = create(db, org, Some(ceiling)).await.unwrap();
    sqlx::query("UPDATE hosted_mocks SET config_json = '{\"enabled_protocols\": [\"http\", \"grpc\"]}'::jsonb WHERE id = $1")
        .bind(row.id)
        .execute(db.pool())
        .await
        .unwrap();
    HostedMock::find_by_id(db.pool(), row.id).await.unwrap().unwrap()
}

async fn metadata(pool: &PgPool, id: Uuid) -> serde_json::Value {
    sqlx::query_scalar("SELECT metadata_json FROM hosted_mocks WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploy_admits_the_fly_machine_before_calling_fly() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let deployment = pending_fly_mock(&db, ceiling_at(live(&db).await + 100)).await;
    // The platform fills up between creation and provisioning.
    std::env::set_var(fly_capacity::MAX_LIVE_MACHINES_ENV, (live(&db).await - 1).to_string());
    let fake = FakeFly::default();
    fake.app_exists.store(true, Ordering::SeqCst);
    let f = fixture(db.pool(), fake).await;

    let error = f.orchestrator.deploy(&deployment).await.unwrap_err();
    assert!(format!("{error:#}").contains("Hosted capacity is full"), "{error:#}");
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0, "Fly is never called");
    assert!(metadata(db.pool(), deployment.id)
        .await
        .get(fly_capacity::ADMITTED_KEY)
        .is_none());
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploy_retry_adopts_the_machine_a_crashed_attempt_created() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let deployment = pending_fly_mock(&db, ceiling_at(live(&db).await + 100)).await;
    // A previous attempt created this machine, then died before recording it.
    let fake = FakeFly::default();
    fake.app_exists.store(true, Ordering::SeqCst);
    fake.machines.lock().unwrap().push("orphan".into());
    let f = fixture(db.pool(), fake).await;

    f.orchestrator.deploy(&deployment).await.unwrap();
    assert_eq!(f.fake.creates.load(Ordering::SeqCst), 0, "no second billed machine");
    assert_eq!(f.fake.updates.load(Ordering::SeqCst), 1, "the orphan gets this config");
    assert_eq!(*f.fake.machines.lock().unwrap(), ["orphan"]);
    let row = HostedMock::find_by_id(db.pool(), deployment.id).await.unwrap().unwrap();
    assert_eq!(row.metadata_json["flyio_machine_id"], "orphan");
    assert!(row.deployment_url.is_some());
    assert_eq!(row.status, "active");
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn failed_fly_deploy_releases_its_slot_only_when_fly_holds_no_machine() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let before = live(&db).await;
    let ceiling = ceiling_at(before + 100);

    // The app could not be created, so no machine was ever requested, and
    // Fly confirms the app does not exist: the slot is released.
    let no_app = pending_fly_mock(&db, ceiling).await;
    let f = fixture(db.pool(), FakeFly::default()).await;
    assert_eq!(live(&db).await, before + 1);
    f.orchestrator.deploy(&no_app).await.unwrap_err();
    assert_eq!(metadata(db.pool(), no_app.id).await[fly_capacity::ADMITTED_KEY], false);
    assert_eq!(live(&db).await, before, "a failure before any machine request frees the slot");

    // Machine creation failed. Fly may have created it anyway (here it
    // lists none, which may be stale): the slot stays.
    let refused = pending_fly_mock(&db, ceiling).await;
    let fake = FakeFly::default();
    fake.app_exists.store(true, Ordering::SeqCst);
    fake.fail_create.store(true, Ordering::SeqCst);
    let f = fixture(db.pool(), fake).await;
    f.orchestrator.deploy(&refused).await.unwrap_err();
    assert_eq!(f.fake.creates.load(Ordering::SeqCst), 1);
    assert_eq!(metadata(db.pool(), refused.id).await[fly_capacity::ADMITTED_KEY], true);
    assert_eq!(live(&db).await, before + 1, "a failed machine request keeps its slot");

    // The request failed and Fly did make the machine: the slot stays.
    let ambiguous = pending_fly_mock(&db, ceiling).await;
    let fake = FakeFly::default();
    fake.app_exists.store(true, Ordering::SeqCst);
    fake.fail_create.store(true, Ordering::SeqCst);
    fake.failed_create_leaves_machine.store(true, Ordering::SeqCst);
    let f = fixture(db.pool(), fake).await;
    f.orchestrator.deploy(&ambiguous).await.unwrap_err();
    assert_eq!(metadata(db.pool(), ambiguous.id).await[fly_capacity::ADMITTED_KEY], true);
    assert_eq!(live(&db).await, before + 2, "a machine Fly may bill keeps its slot");
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn deploy_retry_keeps_one_machine_and_destroys_the_extras() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let deployment = pending_fly_mock(&db, ceiling_at(live(&db).await + 100)).await;
    let fake = FakeFly::default();
    fake.app_exists.store(true, Ordering::SeqCst);
    fake.machines
        .lock()
        .unwrap()
        .extend(["first".into(), "second".into(), "third".into()]);
    let f = fixture(db.pool(), fake).await;

    f.orchestrator.deploy(&deployment).await.unwrap();
    assert_eq!(*f.fake.machines.lock().unwrap(), ["first"], "one machine per mock");
    assert_eq!(f.fake.deletes.load(Ordering::SeqCst), 2);
    assert_eq!(f.fake.creates.load(Ordering::SeqCst), 0);
    let row = HostedMock::find_by_id(db.pool(), deployment.id).await.unwrap().unwrap();
    assert_eq!(row.metadata_json["flyio_machine_id"], "first");
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn failed_cloudflare_to_fly_move_releases_its_slot() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let before = live(&db).await;
    let deployment = pending_fly_mock(&db, ceiling_at(before + 100)).await;
    // Served from Cloudflare until it gained gRPC; creation-time admission
    // did not apply to it.
    sqlx::query("UPDATE hosted_mocks SET status = 'active', deployment_url = 'https://cf.example.invalid', metadata_json = '{\"backend\": \"cloudflare\", \"hosting_backend\": \"cloudflare\"}'::jsonb WHERE id = $1")
        .bind(deployment.id)
        .execute(db.pool())
        .await
        .unwrap();
    let deployment = HostedMock::find_by_id(db.pool(), deployment.id).await.unwrap().unwrap();
    assert_eq!(live(&db).await, before);

    // The Cloudflare edge refuses to destroy the container.
    let edge = Router::new().fallback(any(|| async { StatusCode::BAD_GATEWAY }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge_url = format!("http://{}", listener.local_addr().unwrap());
    let edge_task = tokio::spawn(async move { axum::serve(listener, edge).await.unwrap() });
    let fake = FakeFly::default();
    fake.app_exists.store(true, Ordering::SeqCst);
    let mut f = fixture(db.pool(), fake).await;
    f.orchestrator.cloudflare = CloudflareMocks::new(&edge_url, "fixture-edge-token");

    let result = f.orchestrator.redeploy_on_backend(&deployment).await;
    edge_task.abort();
    assert!(result.is_err());
    assert_eq!(f.fake.calls.load(Ordering::SeqCst), 0, "no Fly call before the move");
    assert_eq!(metadata(db.pool(), deployment.id).await[fly_capacity::ADMITTED_KEY], false);
    assert_eq!(live(&db).await, before, "the admitted slot is released");
}
