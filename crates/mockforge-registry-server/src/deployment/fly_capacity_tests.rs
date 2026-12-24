//! Postgres tests for hosted-mock limits (#1985): the platform Fly machine
//! ceiling, the spend stop, and the Team plan cap.
//!
//! Run against an isolated database. Set `APP_DATABASE_URL` to a
//! `NOBYPASSRLS` role so admission runs the way request handlers run it:
//!
//! ```text
//! TEST_DATABASE_URL=postgres://owner@.../db APP_DATABASE_URL=postgres://app@.../db \
//!   cargo test -p mockforge-registry-server --lib fly_limit_tests -- --ignored --test-threads=1
//! ```
//!
//! The Fly ceiling and the spend stop are platform-wide, so each test sets
//! its ceiling relative to the live count it reads first, and the tests in
//! this module take one lock so they never move each other's baseline.

use crate::{
    database::Database,
    deployment::fly_capacity::{self, FlyRefusal},
    error::ApiError,
    handlers::hosted_capacity::{admit_and_insert, Admission, LifecycleGuard},
    models::{HostedMock, Plan},
    store::{PgRegistryStore, RegistryStore},
};
use chrono::Datelike;
use mockforge_registry_core::models::hosted_mock::HostedMockCreation;
use uuid::Uuid;

/// Held by every test that moves the platform count or the spend stop,
/// including the deployer tests in `orchestrator`.
pub(crate) static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn database() -> Database {
    let url = std::env::var("TEST_DATABASE_URL").expect("isolated Postgres required");
    let db = Database::connect(&url).await.unwrap();
    db.migrate().await.unwrap();
    sqlx::query("UPDATE fly_spend_stop SET active = FALSE")
        .execute(db.pool())
        .await
        .unwrap();
    db
}

pub(crate) async fn organization(db: &Database, plan: Plan) -> Uuid {
    let store = PgRegistryStore::new(db.pool().clone());
    let tag = Uuid::new_v4().simple().to_string();
    let user = store
        .create_user(&tag, &format!("{tag}@example.invalid"), "disabled-test-account")
        .await
        .unwrap();
    sqlx::query("UPDATE users SET is_verified = TRUE WHERE id = $1")
        .bind(user.id)
        .execute(db.pool())
        .await
        .unwrap();
    store
        .create_organization("Fly limit fixture", &tag, user.id, plan)
        .await
        .unwrap()
        .id
}

/// Insert `count` reserved rows for `org` directly, as the owner.
pub(crate) async fn seed(db: &Database, org: Uuid, count: usize, metadata: serde_json::Value) {
    for _ in 0..count {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO hosted_mocks (id, org_id, name, slug, config_json, status, deployment_url, metadata_json, capacity_reserved) VALUES ($1, $2, 'Fly limit fixture', $3, '{}'::jsonb, 'active', 'https://fixture.example.invalid', $4, TRUE)")
            .bind(id)
            .bind(org)
            .bind(id.simple().to_string())
            .bind(&metadata)
            .execute(db.pool())
            .await
            .unwrap();
    }
}

pub(crate) fn on_fly() -> serde_json::Value {
    serde_json::json!({"hosting_backend": "flyio", "flyio_machine_id": "fixture"})
}

/// Live Fly machines across the platform, counted as the owner.
pub(crate) async fn live(db: &Database) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM hosted_mocks WHERE capacity_reserved AND fly_machine_counted(metadata_json)",
    )
    .fetch_one(db.pool())
    .await
    .unwrap()
}

async fn rows(db: &Database, org: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM hosted_mocks WHERE org_id = $1")
        .bind(org)
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// Create through the same transaction the create handler uses, on the
/// request (runtime) pool.
pub(crate) async fn create(
    db: &Database,
    org: Uuid,
    fly_ceiling: Option<i32>,
) -> Result<HostedMock, Admission> {
    let slug = Uuid::new_v4().simple().to_string();
    admit_and_insert(
        db.runtime_pool(),
        org,
        fly_ceiling,
        HostedMockCreation {
            org_id: org,
            project_id: None,
            workspace_id: None,
            service_id: None,
            service_revision: None,
            name: "Fly limit fixture",
            slug: &slug,
            description: None,
            config_json: serde_json::json!({}),
            openapi_spec_url: None,
            region: None,
            enforce_auth: true,
            stateful: false,
        },
    )
    .await
    .unwrap()
}

pub(crate) fn ceiling_at(count: i64) -> i32 {
    i32::try_from(count).unwrap()
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn fly_ceiling_admits_at_n_minus_one_and_refuses_at_n() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let seeded = organization(&db, Plan::Team).await;
    seed(&db, seeded, 1, on_fly()).await;
    // The platform now runs N-1 machines.
    let n = ceiling_at(live(&db).await + 1);

    let first = organization(&db, Plan::Pro).await;
    let admitted = create(&db, first, Some(n)).await.expect("N-1 live machines admit one more");
    assert_eq!(admitted.metadata_json[fly_capacity::ADMITTED_KEY], true);
    assert_eq!(live(&db).await, i64::from(n), "the admitted row holds its slot at once");

    let second = organization(&db, Plan::Team).await;
    assert_eq!(
        create(&db, second, Some(n)).await.unwrap_err(),
        Admission::Fly(FlyRefusal::Ceiling {
            live: i64::from(n),
            ceiling: n
        })
    );
    assert_eq!(rows(&db, second).await, 0, "a refused create writes nothing");
    assert_eq!(live(&db).await, i64::from(n));

    // The ceiling bounds Fly only: a mock for another backend is still admitted.
    let local = create(&db, second, None).await.expect("non-Fly creation is not bounded");
    assert!(local.metadata_json.get(fly_capacity::ADMITTED_KEY).is_none());

    // The capacity-full alert names the organizations holding the machines.
    let by_org = fly_capacity::live_by_org(db.pool(), i64::MAX).await.unwrap();
    assert!(by_org.contains(&(seeded, 1)), "{by_org:?}");
    assert!(by_org.contains(&(first, 1)), "{by_org:?}");
    assert!(!by_org.iter().any(|(org, _)| *org == second));
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn fly_admission_refuses_to_run_outside_read_committed() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let roomy = ceiling_at(live(&db).await + 100);
    for isolation in ["REPEATABLE READ", "SERIALIZABLE"] {
        let mut tx = db.runtime_pool().begin().await.unwrap();
        sqlx::query(&format!("SET TRANSACTION ISOLATION LEVEL {isolation}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        let verdict = fly_capacity::admit(&mut tx, None, roomy).await;
        assert!(verdict.is_err(), "{isolation} must not admit: {verdict:?}");
    }
    let mut tx = db.runtime_pool().begin().await.unwrap();
    assert_eq!(fly_capacity::admit(&mut tx, None, roomy).await.unwrap(), Ok(()));
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn released_rows_stop_counting_but_recorded_machines_never_do() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let org = organization(&db, Plan::Team).await;
    let before = live(&db).await;
    let admitted = create(&db, org, Some(ceiling_at(before + 100))).await.unwrap();
    seed(&db, org, 1, serde_json::json!({"hosting_backend": "flyio"})).await;
    let legacy: HostedMock = sqlx::query_as(
        "SELECT * FROM hosted_mocks WHERE org_id = $1 AND NOT metadata_json ? 'fly_admitted'",
    )
    .bind(org)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(live(&db).await, before + 2);

    fly_capacity::release_slot(db.pool(), &admitted).await.unwrap();
    fly_capacity::release_slot(db.pool(), &legacy).await.unwrap();
    assert_eq!(live(&db).await, before, "a confirmed machineless row frees its slot");

    // A machine ID always counts, whatever the admission marker says.
    sqlx::query("UPDATE hosted_mocks SET metadata_json = metadata_json || '{\"flyio_machine_id\": \"m\"}'::jsonb WHERE id = $1")
        .bind(legacy.id)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(live(&db).await, before + 1);
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn concurrent_fly_creates_at_n_minus_one_admit_exactly_one() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let n = ceiling_at(live(&db).await + 1);
    const CREATORS: usize = 8;
    let mut orgs = Vec::new();
    for _ in 0..CREATORS {
        orgs.push(organization(&db, Plan::Team).await);
    }
    let start = std::sync::Arc::new(tokio::sync::Barrier::new(CREATORS));
    let mut tasks = tokio::task::JoinSet::new();
    for org in orgs {
        let db = db.clone();
        let start = start.clone();
        tasks.spawn(async move {
            start.wait().await;
            create(&db, org, Some(n)).await
        });
    }
    let (mut admitted, mut refused) = (0, 0);
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(_) => admitted += 1,
            Err(Admission::Fly(FlyRefusal::Ceiling { ceiling, .. })) if ceiling == n => {
                refused += 1
            }
            Err(other) => panic!("unexpected refusal {other:?}"),
        }
    }
    assert_eq!(admitted, 1, "exactly one creator takes the last slot");
    assert_eq!(refused, CREATORS - 1);
    assert_eq!(live(&db).await, i64::from(n), "the platform never exceeds N");
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn spend_stop_refuses_fly_creation_until_cleared() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let org = organization(&db, Plan::Team).await;
    let roomy = ceiling_at(live(&db).await + 100);

    assert!(fly_capacity::trip_spend_stop(db.pool(), 30_000, 25_000).await.unwrap());
    assert!(
        !fly_capacity::trip_spend_stop(db.pool(), 31_000, 25_000).await.unwrap(),
        "a second trip is not a new alert"
    );
    let stop = fly_capacity::spend_stop(db.pool()).await.unwrap().unwrap();
    assert!(stop.active);
    assert_eq!(stop.estimate_cents, Some(30_000));

    // The request role sees the stop through the admission function even
    // though it cannot read the table itself.
    assert_eq!(
        create(&db, org, Some(roomy)).await.unwrap_err(),
        Admission::Fly(FlyRefusal::SpendStop)
    );
    assert_eq!(rows(&db, org).await, 0);
    if std::env::var("APP_DATABASE_URL").is_ok_and(|url| !url.trim().is_empty()) {
        let direct: Result<i64, _> = sqlx::query_scalar("SELECT COUNT(*) FROM fly_spend_stop")
            .fetch_one(db.runtime_pool())
            .await;
        assert!(!matches!(direct, Ok(1)), "the request role must not read the stop row");
    }
    // Existing machines and other backends are unaffected.
    create(&db, org, None).await.expect("non-Fly creation continues under the stop");

    let admin = Uuid::new_v4();
    assert!(fly_capacity::clear_spend_stop(db.pool(), admin).await.unwrap());
    assert!(!fly_capacity::clear_spend_stop(db.pool(), admin).await.unwrap());
    let stop = fly_capacity::spend_stop(db.pool()).await.unwrap().unwrap();
    assert!(!stop.active);
    assert_eq!(stop.cleared_by, Some(admin));

    // One history row per trip and per clear, never rewritten.
    let history = fly_capacity::spend_stop_history(db.pool(), 2).await.unwrap();
    let summary: Vec<_> = history
        .iter()
        .map(|event| (event.event.as_str(), event.estimate_cents, event.actor_user_id))
        .collect();
    assert_eq!(
        summary,
        [
            ("cleared", Some(30_000), Some(admin)),
            ("tripped", Some(30_000), None)
        ]
    );
    let rewrite = sqlx::query("UPDATE fly_spend_stop_events SET actor_user_id = NULL")
        .execute(db.pool())
        .await;
    assert!(rewrite.is_err(), "the history is append-only");
    let truncate = sqlx::query("TRUNCATE fly_spend_stop_events").execute(db.pool()).await;
    assert!(truncate.is_err(), "the history cannot be truncated");
    assert_eq!(fly_capacity::spend_stop_history(db.pool(), 2).await.unwrap().len(), 2);
    create(&db, org, Some(roomy))
        .await
        .expect("clearing the stop restores Fly creation");
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn spend_worker_sets_the_stop_when_the_estimate_reaches_the_ceiling() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let org = organization(&db, Plan::Team).await;
    seed(&db, org, 1, on_fly()).await;
    let now = chrono::Utc::now();
    // Two hours of one machine this month, even on the 1st.
    let created = now - chrono::Duration::hours(2);
    let created = if created.month() == now.month() {
        created
    } else {
        now
    };
    sqlx::query("UPDATE hosted_mocks SET created_at = $2 WHERE org_id = $1")
        .bind(org)
        .bind(created)
        .execute(db.pool())
        .await
        .unwrap();

    let check = crate::workers::fly_spend_alert::check_spend_stop;
    assert!(!check(db.pool(), i64::MAX, now).await.unwrap(), "below the ceiling");
    assert!(!fly_capacity::spend_stop(db.pool()).await.unwrap().unwrap().active);

    assert!(
        check(db.pool(), 1, now).await.unwrap(),
        "at the ceiling the worker sets the stop"
    );
    assert!(
        !check(db.pool(), 1, now).await.unwrap(),
        "only the first check reports the trip"
    );
    assert!(fly_capacity::spend_stop(db.pool()).await.unwrap().unwrap().active);
    let roomy = ceiling_at(live(&db).await + 100);
    assert_eq!(
        create(&db, org, Some(roomy)).await.unwrap_err(),
        Admission::Fly(FlyRefusal::SpendStop)
    );
    assert!(fly_capacity::clear_spend_stop(db.pool(), Uuid::new_v4()).await.unwrap());
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn spend_stop_refuses_fly_provisioning_and_restarts() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let org = organization(&db, Plan::Team).await;
    let roomy = ceiling_at(live(&db).await + 100);
    // The deployer reads the ceiling from the environment; keep it out of the
    // way so this test exercises the stop alone.
    std::env::set_var(fly_capacity::MAX_LIVE_MACHINES_ENV, roomy.to_string());
    let pending = create(&db, org, Some(roomy)).await.unwrap();
    seed(&db, org, 1, on_fly()).await;
    let stopped: Uuid = sqlx::query_scalar(
        "UPDATE hosted_mocks SET status = 'stopped' WHERE org_id = $1 AND metadata_json ? 'flyio_machine_id' RETURNING id",
    )
    .bind(org)
    .fetch_one(db.pool())
    .await
    .unwrap();

    assert!(fly_capacity::trip_spend_stop(db.pool(), 2, 1).await.unwrap());
    // The deployer re-checks before it creates the machine.
    assert!(fly_capacity::admit_provision(db.pool(), &pending).await.is_err());
    let marker: Option<bool> = sqlx::query_scalar(
        "SELECT (metadata_json->>'fly_admitted')::boolean FROM hosted_mocks WHERE id = $1",
    )
    .bind(pending.id)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(marker, None, "a refused row drops its admission");
    // A stopped Fly machine cannot be started under the stop; another backend can.
    let mut guard = LifecycleGuard::acquire(db.runtime_pool(), org, stopped).await.unwrap();
    assert!(matches!(
        guard.reserve_restart(Some(db.pool())).await,
        Err(ApiError::ServiceUnavailable(_))
    ));
    drop(guard);

    assert!(fly_capacity::clear_spend_stop(db.pool(), Uuid::new_v4()).await.unwrap());
    fly_capacity::admit_provision(db.pool(), &pending).await.unwrap();
    let mut guard = LifecycleGuard::acquire(db.runtime_pool(), org, stopped).await.unwrap();
    guard.reserve_restart(Some(db.pool())).await.unwrap();
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn team_plan_caps_hosted_mocks_at_ten() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let team = organization(&db, Plan::Team).await;
    for created in 0..10 {
        create(&db, team, None)
            .await
            .unwrap_or_else(|refusal| panic!("mock {} refused: {refusal:?}", created + 1));
    }
    assert_eq!(create(&db, team, None).await.unwrap_err(), Admission::OrgLimit);
    assert_eq!(rows(&db, team).await, 10);

    // An org already above the cap keeps its mocks but cannot add one.
    let over = organization(&db, Plan::Team).await;
    seed(&db, over, 12, serde_json::json!({"hosting_backend": "multitenant"})).await;
    assert_eq!(create(&db, over, None).await.unwrap_err(), Admission::OrgLimit);
    assert_eq!(rows(&db, over).await, 12);
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn team_cap_migration_rewrites_only_stored_unlimited_values() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let stale = organization(&db, Plan::Team).await;
    let custom = organization(&db, Plan::Team).await;
    let pro = organization(&db, Plan::Pro).await;
    for (org, value) in [(stale, -1), (custom, 25), (pro, -1)] {
        sqlx::query("UPDATE organizations SET limits_json = jsonb_set(limits_json, '{max_hosted_mocks}', to_jsonb($2::int)) WHERE id = $1")
            .bind(org)
            .bind(value)
            .execute(db.pool())
            .await
            .unwrap();
    }
    sqlx::raw_sql(include_str!("../../migrations/20261223000001_team_hosted_mock_cap.sql"))
        .execute(db.pool())
        .await
        .unwrap();
    let stored = |org: Uuid| {
        let pool = db.pool().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT (limits_json->>'max_hosted_mocks')::bigint FROM organizations WHERE id = $1",
            )
            .bind(org)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(stored(stale).await, 10);
    assert_eq!(stored(custom).await, 25, "a deliberate value is kept");
    assert_eq!(stored(pro).await, -1, "only Team rows change");

    seed(&db, stale, 10, serde_json::json!({"hosting_backend": "multitenant"})).await;
    assert_eq!(create(&db, stale, None).await.unwrap_err(), Admission::OrgLimit);
}

#[tokio::test]
#[ignore = "requires isolated Postgres via TEST_DATABASE_URL"]
async fn refused_provisioning_keeps_counting_a_row_already_on_fly() {
    let _serial = SERIAL.lock().await;
    let db = database().await;
    let org = organization(&db, Plan::Team).await;
    let roomy = ceiling_at(live(&db).await + 100);
    std::env::set_var(fly_capacity::MAX_LIVE_MACHINES_ENV, roomy.to_string());
    // An attempt marked the row as Fly, may have created its machine, and
    // died before recording the machine ID.
    let row = create(&db, org, Some(roomy)).await.unwrap();
    sqlx::query("UPDATE hosted_mocks SET status = 'deploying', deployment_url = NULL, metadata_json = metadata_json || '{\"hosting_backend\": \"flyio\", \"backend\": \"flyio\"}'::jsonb WHERE id = $1")
        .bind(row.id)
        .execute(db.pool())
        .await
        .unwrap();
    let row = HostedMock::find_by_id(db.pool(), row.id).await.unwrap().unwrap();
    let before = live(&db).await;

    assert!(fly_capacity::trip_spend_stop(db.pool(), 2, 1).await.unwrap());
    let refused = fly_capacity::admit_provision(db.pool(), &row).await;
    assert!(fly_capacity::clear_spend_stop(db.pool(), Uuid::new_v4()).await.unwrap());
    assert!(refused.is_err());
    assert_eq!(live(&db).await, before, "a possible orphan machine stays counted");

    // The spend estimate charges it too, and keeps charging it even after
    // the deployer released its slot.
    let period = chrono::Utc::now() - chrono::Duration::days(40);
    fly_capacity::release_slot(db.pool(), &row).await.unwrap();
    let charged = crate::workers::fly_spend_alert::platform_spend_rows(db.pool(), period)
        .await
        .unwrap();
    assert!(charged.iter().any(|charged| charged.id == row.id));
}
