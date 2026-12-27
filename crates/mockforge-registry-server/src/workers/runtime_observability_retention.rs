//! Background worker that prunes `runtime_captures` and `runtime_traces`.
//!
//! Captures are what the Logs page lists. Each organization's captures are
//! kept for its effective `log_retention_days` limit: the plan default (Free
//! 1 day, Pro 7, Team 30) with any admin quota override applied, the same
//! value `GET /api/v1/billing/subscription` returns and the Logs page states.
//! `MOCKFORGE_CAPTURE_RETENTION_DAYS_<TIER>` is only a fallback, for an
//! organization whose limits carry no positive `log_retention_days`.
//!
//! Traces have no per-organization limit and keep the plan-tier windows:
//! `MOCKFORGE_TRACE_RETENTION_DAYS_<TIER>` overrides Free 1 / Pro 7 / Team 30.

use sqlx::PgPool;
use std::time::Duration;
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::{handlers::usage::effective_limits, models::Organization, AppState};

const RETENTION_TICK: Duration = Duration::from_secs(6 * 60 * 60);

/// Plan-tier capture windows, used only when an organization's limits do not
/// give a `log_retention_days`.
const CAPTURE_DEFAULT_DAYS: [(&str, i32); 3] = [("free", 1), ("pro", 7), ("team", 30)];

/// Start the combined retention worker. Returns immediately; the loop
/// runs in a tokio task for the lifetime of the process.
pub fn start_runtime_observability_retention_worker(state: AppState) {
    let trace_free = retention_for("TRACE", "free", 1);
    let trace_pro = retention_for("TRACE", "pro", 7);
    let trace_team = retention_for("TRACE", "team", 30);

    info!(
        trace_free = trace_free,
        trace_pro = trace_pro,
        trace_team = trace_team,
        "Runtime observability retention worker started (runs every 6 hours; \
         captures follow each org's log_retention_days)"
    );

    tokio::spawn(async move {
        let mut interval = tokio::time::interval(RETENTION_TICK);
        interval.tick().await; // First tick fires immediately

        loop {
            if let Err(e) = run_captures_pass(&state).await {
                error!("Runtime captures retention pass failed: {:?}", e);
            }
            if let Err(e) =
                run_traces_pass(state.db.pool(), trace_free, trace_pro, trace_team).await
            {
                error!("Runtime traces retention pass failed: {:?}", e);
            }
            interval.tick().await;
        }
    });
}

fn retention_for(table: &str, tier: &str, default_days: i32) -> i32 {
    let key = format!("MOCKFORGE_{}_RETENTION_DAYS_{}", table, tier.to_uppercase());
    std::env::var(&key).ok().and_then(|s| s.parse().ok()).unwrap_or(default_days)
}

/// The capture window an organization's limits give, if they give one.
fn log_retention_days(limits: &serde_json::Value) -> Option<i32> {
    limits
        .get("log_retention_days")
        .and_then(serde_json::Value::as_i64)
        .filter(|days| *days > 0)
        .and_then(|days| i32::try_from(days).ok())
}

/// The plan-tier fallback window for an organization's stored plan.
fn tier_capture_days(org: &Organization) -> i32 {
    let tier = org.plan().to_string();
    let default_days = CAPTURE_DEFAULT_DAYS
        .iter()
        .find(|(name, _)| *name == tier)
        .map(|(_, days)| *days)
        .unwrap_or(1);
    retention_for("CAPTURE", &tier, default_days)
}

/// How many days of captures `org` keeps: its effective `log_retention_days`
/// limit, or the tier fallback when its limits do not name one.
pub(crate) async fn capture_retention_days(
    state: &AppState,
    org: &Organization,
) -> crate::error::ApiResult<i32> {
    let limits = effective_limits(state, org).await?;
    Ok(log_retention_days(&limits).unwrap_or_else(|| tier_capture_days(org)))
}

/// One retention pass over `runtime_captures`, organization by organization.
/// An organization whose window cannot be resolved is skipped, never pruned
/// on a guess. Public for test/admin use.
pub async fn run_captures_pass(state: &AppState) -> Result<u64, sqlx::Error> {
    let pool = state.db.pool();
    let org_ids: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT hm.org_id
        FROM hosted_mocks hm
        WHERE EXISTS (SELECT 1 FROM runtime_captures r WHERE r.deployment_id = hm.id)
        "#,
    )
    .fetch_all(pool)
    .await?;

    let mut total = 0u64;
    for org_id in org_ids {
        total += prune_captures_for_org(state, org_id).await?;
    }
    Ok(total)
}

/// Prune one organization's captures older than its own window.
async fn prune_captures_for_org(state: &AppState, org_id: Uuid) -> Result<u64, sqlx::Error> {
    let pool = state.db.pool();
    let Some(org) = Organization::find_by_id(pool, org_id).await? else {
        return Ok(0);
    };
    let days = match capture_retention_days(state, &org).await {
        Ok(days) => days,
        Err(e) => {
            warn!(%org_id, "Skipping capture retention for org: {:?}", e);
            return Ok(0);
        }
    };
    let pruned = prune_org_captures(pool, org_id, days).await?;
    if pruned > 0 {
        info!(%org_id, retention_days = days, pruned, "Pruned runtime_captures");
    }
    Ok(pruned)
}

async fn prune_org_captures(
    pool: &PgPool,
    org_id: Uuid,
    retention_days: i32,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"
        DELETE FROM runtime_captures r
        USING hosted_mocks hm
        WHERE r.deployment_id = hm.id
          AND hm.org_id = $1
          AND r.occurred_at < NOW() - make_interval(days => $2)
        "#,
    )
    .bind(org_id)
    .bind(retention_days)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// One retention pass over `runtime_traces`. Public for test/admin use.
pub async fn run_traces_pass(
    pool: &PgPool,
    free_days: i32,
    pro_days: i32,
    team_days: i32,
) -> Result<u64, sqlx::Error> {
    let f = prune_traces(pool, "free", free_days).await?;
    let p = prune_traces(pool, "pro", pro_days).await?;
    let t = prune_traces(pool, "team", team_days).await?;
    let total = f + p + t;
    if total > 0 {
        info!(free = f, pro = p, team = t, "Pruned runtime_traces");
    }
    Ok(total)
}

async fn prune_traces(pool: &PgPool, tier: &str, retention_days: i32) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"
        DELETE FROM runtime_traces r
        USING hosted_mocks hm, organizations o
        WHERE r.deployment_id = hm.id
          AND hm.org_id = o.id
          AND o.plan = $1
          AND r.occurred_at < NOW() - ($2::int || ' days')::interval
        "#,
    )
    .bind(tier)
    .bind(retention_days)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Plan;
    use serde_json::json;

    #[test]
    fn capture_window_is_the_positive_log_retention_limit() {
        assert_eq!(log_retention_days(&json!({"log_retention_days": 1})), Some(1));
        assert_eq!(log_retention_days(&json!({"log_retention_days": 45})), Some(45));
        // Absent, zero, negative or non-numeric: fall back to the tier window.
        assert_eq!(log_retention_days(&json!({})), None);
        assert_eq!(log_retention_days(&json!({"log_retention_days": 0})), None);
        assert_eq!(log_retention_days(&json!({"log_retention_days": -1})), None);
        assert_eq!(log_retention_days(&json!({"log_retention_days": "7"})), None);
    }

    #[test]
    fn plan_defaults_match_the_tier_fallback_windows() {
        // The fallback must agree with what the plan limits promise.
        for (plan, tier) in [
            (Plan::Free, "free"),
            (Plan::Pro, "pro"),
            (Plan::Team, "team"),
        ] {
            let fallback = CAPTURE_DEFAULT_DAYS.iter().find(|(t, _)| *t == tier).unwrap().1;
            assert_eq!(log_retention_days(&plan.default_limits()), Some(fallback), "{tier}");
        }
    }

    #[test]
    fn capture_env_override_parses() {
        std::env::set_var("MOCKFORGE_CAPTURE_RETENTION_DAYS_TESTTIER", "42");
        assert_eq!(retention_for("CAPTURE", "testtier", 7), 42);
        std::env::remove_var("MOCKFORGE_CAPTURE_RETENTION_DAYS_TESTTIER");
    }

    #[test]
    fn trace_env_override_parses() {
        std::env::set_var("MOCKFORGE_TRACE_RETENTION_DAYS_TESTTIER", "13");
        assert_eq!(retention_for("TRACE", "testtier", 7), 13);
        std::env::remove_var("MOCKFORGE_TRACE_RETENTION_DAYS_TESTTIER");
    }

    #[test]
    fn falls_back_when_unset() {
        std::env::remove_var("MOCKFORGE_CAPTURE_RETENTION_DAYS_NOTSET");
        assert_eq!(retention_for("CAPTURE", "notset", 99), 99);
    }

    #[test]
    fn falls_back_when_invalid() {
        std::env::set_var("MOCKFORGE_TRACE_RETENTION_DAYS_BAD", "not-a-number");
        assert_eq!(retention_for("TRACE", "bad", 5), 5);
        std::env::remove_var("MOCKFORGE_TRACE_RETENTION_DAYS_BAD");
    }
}

/// The purge against Postgres. Needs an owned, migrated database:
///
/// ```text
/// TEST_DATABASE_URL=postgres://owner@.../db \
///   cargo test -p mockforge-registry-server --lib runtime_observability_retention -- --ignored
/// ```
#[cfg(test)]
mod db_tests {
    use super::*;
    use crate::{
        circuit_breaker::CircuitBreakerRegistry,
        config::Config,
        database::Database,
        models::{CloudWorkspace, Plan},
        storage::PluginStorage,
        store::{PgRegistryStore, RegistryStore},
    };
    use serde_json::json;
    use std::sync::Arc;

    async fn state() -> AppState {
        let url = std::env::var("TEST_DATABASE_URL").expect("owned DB required");
        if std::env::var("DATABASE_URL").is_err() {
            std::env::set_var("DATABASE_URL", &url);
        }
        if std::env::var("JWT_SECRET").is_err() {
            std::env::set_var("JWT_SECRET", Uuid::new_v4().to_string());
        }
        let db = Database::connect(&url).await.unwrap();
        db.migrate().await.unwrap();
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

    /// A Free org with one hosted mock, and captures 12 hours, 5 days and 15
    /// days old.
    async fn free_org_with_captures(state: &AppState) -> Uuid {
        let pool = state.db.pool();
        let store = PgRegistryStore::new(pool.clone());
        let tag = Uuid::new_v4().simple().to_string();
        let user = store
            .create_user(&tag, &format!("{tag}@example.invalid"), "disabled-login")
            .await
            .unwrap();
        let org = store
            .create_organization("Retention fixture", &tag, user.id, Plan::Free)
            .await
            .unwrap();
        let workspace = CloudWorkspace::create(pool, org.id, user.id, "Retention fixture", "")
            .await
            .unwrap();
        let deployment: Uuid = sqlx::query_scalar(
            "INSERT INTO hosted_mocks(org_id,workspace_id,name,slug,config_json,status) \
             VALUES($1,$2,'Retention fixture',$3,'{}','active') RETURNING id",
        )
        .bind(org.id)
        .bind(workspace.id)
        .bind(&tag)
        .fetch_one(pool)
        .await
        .unwrap();
        for (path, age_hours) in [("/12h", 12), ("/5d", 5 * 24), ("/15d", 15 * 24)] {
            sqlx::query(
                "INSERT INTO runtime_captures(deployment_id,capture_id,protocol,occurred_at,method,path,\
                 request_headers,request_body_encoding,status_code,workspace_id) \
                 VALUES($1,$2,'http',NOW() - make_interval(hours => $3),'GET',$4,'{}','utf8',200,$5)",
            )
            .bind(deployment)
            .bind(Uuid::new_v4().to_string())
            .bind(age_hours)
            .bind(path)
            .bind(workspace.id)
            .execute(pool)
            .await
            .unwrap();
        }
        org.id
    }

    async fn remaining_paths(state: &AppState, org_id: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT r.path FROM runtime_captures r JOIN hosted_mocks hm ON hm.id = r.deployment_id \
             WHERE hm.org_id = $1 ORDER BY r.occurred_at DESC",
        )
        .bind(org_id)
        .fetch_all(state.db.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires an owned PostgreSQL database (TEST_DATABASE_URL)"]
    async fn each_org_is_purged_at_its_own_effective_log_retention() {
        std::env::remove_var("MOCKFORGE_CAPTURE_RETENTION_DAYS_FREE");
        let state = state().await;
        let overridden = free_org_with_captures(&state).await;
        let plain = free_org_with_captures(&state).await;
        // An admin quota override raises one Free org's window to 10 days.
        state
            .store
            .set_org_setting(overridden, "quota", json!({"log_retention_days": 10}))
            .await
            .unwrap();

        // The window the purge uses is the one the subscription endpoint
        // reports through the same `effective_limits`.
        for (org_id, days) in [(overridden, 10), (plain, 1)] {
            let org = Organization::find_by_id(state.db.pool(), org_id).await.unwrap().unwrap();
            let limits = effective_limits(&state, &org).await.unwrap();
            assert_eq!(limits["log_retention_days"], json!(days));
            assert_eq!(capture_retention_days(&state, &org).await.unwrap(), days);
        }

        assert_eq!(prune_captures_for_org(&state, overridden).await.unwrap(), 1);
        assert_eq!(prune_captures_for_org(&state, plain).await.unwrap(), 2);

        assert_eq!(remaining_paths(&state, overridden).await, ["/12h", "/5d"]);
        assert_eq!(remaining_paths(&state, plain).await, ["/12h"]);
    }
}
