//! The operator repair for the request usage the platform's own probes spent
//! (#1941). The shipped SQL files run here unchanged, against fixture rows of
//! every kind the operator will meet.

use super::*;
use chrono::NaiveDate;
use sqlx::PgPool;
use std::collections::HashSet;

const REPORT: &str = include_str!("../../../ops/2026-12-probe-inflated-usage/report.sql");
const RESET: &str = include_str!("../../../ops/2026-12-probe-inflated-usage/reset.sql");

/// What the old health checker wrote when it failed a deployment.
const PROBE_FAILURE: &str = "Service unhealthy for more than 15 minutes";

/// One row of `report.sql`: the organization, its plan, and what is released.
type Release = (Uuid, String, i64, i64, Option<i64>, i64);

/// Both files must name the same organizations. The rule is written once,
/// between two markers, so the test can hold them to it.
fn affected_block(sql: &'static str) -> &'static str {
    sql.split("-- affected-orgs: begin\n")
        .nth(1)
        .and_then(|rest| rest.split("-- affected-orgs: end").next())
        .expect("the affected-organizations block is marked")
}

#[test]
fn report_and_reset_agree_on_which_organizations_are_affected() {
    assert_eq!(affected_block(REPORT), affected_block(RESET));
    // The repair is for December 2026 only, and says so outside that block.
    for sql in [REPORT, RESET] {
        assert!(sql.contains("DATE '2026-12-01'"), "{sql}");
        assert!(!sql.contains("CURRENT_DATE"), "the period must not follow the clock");
    }
}

struct Org {
    id: Uuid,
    owner: Uuid,
}

/// The tables the repair reads and writes, copied empty into a schema of this
/// test's own, and a pool that finds them first.
struct Scratch {
    pool: PgPool,
    admin: PgPool,
    schema: String,
}

/// The repair names no schema. Run on a connection that looks in a schema of
/// this test's own first, it sees only the rows created here, whatever else
/// shares the database, and it changes nothing another test made.
async fn scratch_tables() -> Scratch {
    // Applies the migrations, so the tables below exist to copy.
    let state = state().await;
    let schema = format!("repair_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(state.db.pool())
        .await
        .unwrap();
    for table in [
        "organizations",
        "subscriptions",
        "hosted_mocks",
        "usage_counters",
        "free_hosted_request_periods",
        "deployment_logs",
    ] {
        sqlx::query(&format!("CREATE TABLE {schema}.{table} (LIKE public.{table} INCLUDING ALL)"))
            .execute(state.db.pool())
            .await
            .unwrap();
    }
    let search_path = format!("SET search_path TO {schema}, public");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(move |connection, _| {
            // Each connection gets its own copy, so the callback can be
            // called again for the next one.
            let search_path = search_path.clone();
            Box::pin(async move {
                sqlx::query(&search_path).execute(connection).await?;
                Ok(())
            })
        })
        .connect(&std::env::var("TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    Scratch {
        pool,
        admin: state.db.pool().clone(),
        schema,
    }
}

/// Remove the schema this test created, and nothing else.
async fn drop_scratch(scratch: Scratch) {
    let Scratch {
        pool,
        admin,
        schema,
    } = scratch;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
}

async fn org(pool: &PgPool, plan: &str) -> Org {
    let org = Org {
        id: Uuid::new_v4(),
        owner: Uuid::new_v4(),
    };
    sqlx::query(
        "INSERT INTO organizations (id, name, slug, owner_id, plan)
         VALUES ($1, 'Repair fixture', $2, $3, $4)",
    )
    .bind(org.id)
    .bind(format!("repair-{}", org.id.simple()))
    .bind(org.owner)
    .bind(plan)
    .execute(pool)
    .await
    .unwrap();
    org
}

/// A mock the registry served itself, so one the old probes requested through
/// the metered public route.
async fn probed_mock(pool: &PgPool, org_id: Uuid, status: &str, failed_by_probes: bool) -> Uuid {
    let id = Uuid::new_v4();
    let slug = format!("probed-{}", id.simple());
    sqlx::query(
        "INSERT INTO hosted_mocks (id, org_id, name, slug, status, config_json, deployment_url, health_check_url, metadata_json, error_message)
         VALUES ($1, $2, 'Probed fixture', $3, $4, '{}'::jsonb, $5, $6, '{\"hosting_backend\":\"multitenant\"}'::jsonb, $7)",
    )
    .bind(id)
    .bind(org_id)
    .bind(&slug)
    .bind(status)
    .bind(format!("https://api.mockforge.dev/mocks/{org_id}/{slug}"))
    .bind(format!(
        "https://api.mockforge.dev/mocks/{org_id}/{slug}/health/live"
    ))
    .bind(failed_by_probes.then(|| PROBE_FAILURE.to_string()))
    .execute(pool)
    .await
    .unwrap();
    id
}

/// Counted requests for one period: the organization's own counter, and the
/// allowance its owner's organizations share.
async fn counted(pool: &PgPool, org: &Org, period: NaiveDate, requests: i64) {
    sqlx::query(
        "INSERT INTO usage_counters (org_id, period_start, requests, egress_bytes)
         VALUES ($1, $2, $3, 999)",
    )
    .bind(org.id)
    .bind(period)
    .bind(requests)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO free_hosted_request_periods (owner_user_id, period_start, granted_requests, requests)
         VALUES ($1, $2, 10000, $3)",
    )
    .bind(org.owner)
    .bind(period)
    .bind(requests)
    .execute(pool)
    .await
    .unwrap();
}

/// An organization's counted requests and egress for a period.
async fn org_counter(pool: &PgPool, org: Uuid, period: NaiveDate) -> (i64, i64) {
    sqlx::query_as::<_, (i64, i64)>(
        "SELECT requests, egress_bytes FROM usage_counters WHERE org_id = $1 AND period_start = $2",
    )
    .bind(org)
    .bind(period)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// An owner's shared allowance for a period: used, then granted.
async fn owner_allowance(pool: &PgPool, owner: Uuid, period: NaiveDate) -> (i64, i64) {
    sqlx::query_as::<_, (i64, i64)>(
        "SELECT requests, granted_requests FROM free_hosted_request_periods
         WHERE owner_user_id = $1 AND period_start = $2",
    )
    .bind(owner)
    .bind(period)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A mock's lifecycle status, status message and recorded health.
async fn mock(pool: &PgPool, id: Uuid) -> (String, Option<String>, String) {
    sqlx::query_as::<_, (String, Option<String>, String)>(
        "SELECT status, error_message, health_status FROM hosted_mocks WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn report(pool: &PgPool) -> Vec<Release> {
    sqlx::query_as::<_, Release>(REPORT).fetch_all(pool).await.unwrap()
}

/// The `report.sql` row an organization is expected to have.
fn release(
    org_id: Uuid,
    plan: &str,
    org_requests: i64,
    owner_requests: i64,
    owner_granted: Option<i64>,
    failed_by_probes: i64,
) -> Release {
    (
        org_id,
        String::from(plan),
        org_requests,
        owner_requests,
        owner_granted,
        failed_by_probes,
    )
}

/// A mock's lifecycle status, status message and recorded health.
fn shape(status: &str, error: Option<&str>, health: &str) -> (String, Option<String>, String) {
    (String::from(status), error.map(String::from), String::from(health))
}

#[tokio::test]
#[ignore = "requires isolated Postgres"]
async fn probe_inflated_usage_is_released_only_where_the_probes_spent_it() {
    let Scratch {
        pool,
        admin,
        schema,
    } = scratch_tables().await;
    let december = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let november = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();

    // An idle Free mock. Its allowance is spent, November's was too, and the
    // old checker has failed the mock.
    let blocked = org(&pool, "free").await;
    let stuck = probed_mock(&pool, blocked.id, "failed", true).await;
    counted(&pool, &blocked, december, 10_001).await;
    sqlx::query("INSERT INTO deployment_logs (hosted_mock_id, level, message, created_at) VALUES ($1, 'error', 'Service marked as failed due to prolonged unhealthy status', NOW())")
        .bind(stuck).execute(&pool).await.unwrap();
    // Failed by the new checker after the fix: a real failure, so it stays failed.
    let real_failure = probed_mock(&pool, blocked.id, "failed", true).await;
    sqlx::query("INSERT INTO deployment_logs (hosted_mock_id, level, message, created_at) VALUES ($1, 'error', 'Service marked as failed after being unhealthy for more than 15 minutes: the mock did not answer', NOW())")
        .bind(real_failure).execute(&pool).await.unwrap();
    counted(&pool, &blocked, november, 4_096).await;

    // A Free mock its owner stopped. Usage to release, nothing to reactivate.
    let drained = org(&pool, "free").await;
    let stopped = probed_mock(&pool, drained.id, "stopped", false).await;
    counted(&pool, &drained, december, 6_000).await;

    // A manual Pro organization without a subscription stays paid.
    let lapsed = org(&pool, "pro").await;
    probed_mock(&pool, lapsed.id, "active", false).await;
    counted(&pool, &lapsed, december, 7_000).await;

    // A paying organization. Its locally hosted mock was probed too, but the
    // plan is soft: real usage must not be erased from a paid account.
    let paying = org(&pool, "pro").await;
    let tag = Uuid::new_v4().simple().to_string();
    sqlx::query(
        "INSERT INTO subscriptions (org_id, stripe_subscription_id, stripe_customer_id, price_id, plan, status, current_period_start, current_period_end)
         VALUES ($1, $2, $3, 'price_test', 'pro', 'active', NOW(), NOW() + INTERVAL '30 days')",
    )
    .bind(paying.id)
    .bind(format!("sub_repair_{tag}"))
    .bind(format!("cus_repair_{tag}"))
    .execute(&pool)
    .await
    .unwrap();
    let paid_stuck = probed_mock(&pool, paying.id, "failed", true).await;
    counted(&pool, &paying, december, 5_000).await;

    let manual_paid = org(&pool, "pro").await;
    probed_mock(&pool, manual_paid.id, "active", false).await;
    counted(&pool, &manual_paid, december, 2_000).await;
    let grace_paid = org(&pool, "team").await;
    let grace_tag = Uuid::new_v4().simple().to_string();
    sqlx::query(
        "INSERT INTO subscriptions (org_id, stripe_subscription_id, stripe_customer_id, price_id, plan, status, current_period_start, current_period_end, updated_at)
         VALUES ($1, $2, $3, 'price_test', 'team', 'past_due', NOW(), NOW() + INTERVAL '30 days', NOW())",
    )
    .bind(grace_paid.id)
    .bind(format!("sub_repair_{grace_tag}"))
    .bind(format!("cus_repair_{grace_tag}"))
    .execute(&pool).await.unwrap();
    probed_mock(&pool, grace_paid.id, "active", false).await;
    counted(&pool, &grace_paid, december, 2_100).await;

    let october_failed = org(&pool, "free").await;
    let october_mock = probed_mock(&pool, october_failed.id, "failed", true).await;
    sqlx::query("INSERT INTO deployment_logs (hosted_mock_id, level, message, created_at) VALUES ($1, 'error', 'Service marked as failed due to prolonged unhealthy status', TIMESTAMPTZ '2026-10-15 00:00:00+00')")
        .bind(october_mock).execute(&pool).await.unwrap();
    counted(&pool, &october_failed, december, 100).await;

    // Free with counted requests, but no mock the platform probed.
    let unprobed = org(&pool, "free").await;
    counted(&pool, &unprobed, december, 3_000).await;

    // Probed, with nothing left to release.
    let fresh = org(&pool, "free").await;
    probed_mock(&pool, fresh.id, "active", false).await;

    // Billing-exempt organizations are never held to the cap.
    let exempt = org(&pool, "team").await;
    sqlx::query("UPDATE organizations SET billing_exempt = TRUE WHERE id = $1")
        .bind(exempt.id)
        .execute(&pool)
        .await
        .unwrap();
    let exempt_stuck = probed_mock(&pool, exempt.id, "failed", true).await;
    counted(&pool, &exempt, december, 8_000).await;

    // Read first: exactly the three organizations that need something released.
    let before = report(&pool).await;
    let listed: HashSet<Uuid> = before.iter().map(|row| row.0).collect();
    assert_eq!(listed, HashSet::from([blocked.id, drained.id, october_failed.id]));
    assert!(!listed.contains(&lapsed.id));
    assert!(!listed.contains(&manual_paid.id));
    assert!(!listed.contains(&grace_paid.id));
    let row = |org: Uuid| before.iter().find(|row| row.0 == org).cloned();
    assert_eq!(
        row(blocked.id),
        Some(release(blocked.id, "free", 10_001, 10_001, Some(10_000), 1))
    );
    assert_eq!(
        row(drained.id),
        Some(release(drained.id, "free", 6_000, 6_000, Some(10_000), 0))
    );
    assert_eq!(row(october_failed.id).map(|r| r.5), Some(0));

    sqlx::raw_sql(RESET).execute(&pool).await.unwrap();

    // Released: the period's requests, for the organization and its owner.
    for released in [&blocked, &drained] {
        assert_eq!(org_counter(&pool, released.id, december).await, (0, 999));
        assert_eq!(owner_allowance(&pool, released.owner, december).await, (0, 10_000));
    }

    // Untouched: another period, egress, and the allowance itself.
    assert_eq!(org_counter(&pool, blocked.id, november).await, (4_096, 999));
    assert_eq!(owner_allowance(&pool, blocked.owner, november).await, (4_096, 10_000));

    // Untouched: anyone outside the report.
    for kept in [
        (&paying, 5_000),
        (&lapsed, 7_000),
        (&unprobed, 3_000),
        (&exempt, 8_000),
    ] {
        assert_eq!(org_counter(&pool, kept.0.id, december).await, (kept.1, 999));
        assert_eq!(owner_allowance(&pool, kept.0.owner, december).await, (kept.1, 10_000));
    }

    // The mock the probes failed is active again, with no status message.
    assert_eq!(mock(&pool, stuck).await, shape("active", None, "unknown"));
    // Failed by the new checker, not by a refused probe: it stays failed.
    assert_eq!(mock(&pool, real_failure).await, shape("failed", Some(PROBE_FAILURE), "unknown"));
    // A mock that was not failed stays as it was.
    assert_eq!(mock(&pool, stopped).await, shape("stopped", None, "unknown"));
    assert_eq!(mock(&pool, october_mock).await, shape("failed", Some(PROBE_FAILURE), "unknown"));
    // A paying or exempt organization's failed mock is its owner's to retry.
    for kept in [paid_stuck, exempt_stuck] {
        assert_eq!(mock(&pool, kept).await, shape("failed", Some(PROBE_FAILURE), "unknown"));
    }

    // The report shows current usage; reset's audit prevents releasing it again.
    sqlx::query("UPDATE usage_counters SET requests = 125 WHERE org_id = $1 AND period_start = $2")
        .bind(blocked.id)
        .bind(december)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE free_hosted_request_periods SET requests = 125 WHERE owner_user_id = $1 AND period_start = $2")
        .bind(blocked.owner).bind(december).execute(&pool).await.unwrap();
    let later = Org {
        id: Uuid::new_v4(),
        owner: blocked.owner,
    };
    sqlx::query("INSERT INTO organizations (id, name, slug, owner_id, plan) VALUES ($1, 'Later repair fixture', $2, $3, 'free')")
        .bind(later.id).bind(format!("repair-{}", later.id.simple())).bind(later.owner).execute(&pool).await.unwrap();
    probed_mock(&pool, later.id, "active", false).await;
    sqlx::query("INSERT INTO usage_counters (org_id, period_start, requests, egress_bytes) VALUES ($1, $2, 50, 999)")
        .bind(later.id).bind(december).execute(&pool).await.unwrap();
    sqlx::raw_sql(RESET).execute(&pool).await.unwrap();
    assert_eq!(org_counter(&pool, blocked.id, november).await, (4_096, 999));
    assert_eq!(mock(&pool, stuck).await, shape("active", None, "unknown"));
    assert_eq!(org_counter(&pool, blocked.id, december).await, (125, 999));
    assert_eq!(owner_allowance(&pool, blocked.owner, december).await, (125, 10_000));
    // The repair runs once per period: an organization affected only after
    // the first run keeps its usage, which is real by then.
    assert_eq!(org_counter(&pool, later.id, december).await, (50, 999));

    drop_scratch(Scratch {
        pool,
        admin,
        schema,
    })
    .await;
}
