//! Platform-wide bounds on Fly machine creation (#1985).
//!
//! Every paid hosted mock that is not served by the shared runtime or by
//! Cloudflare becomes its own Fly machine, which Fly bills by the hour. Two
//! bounds hold regardless of how many organizations create mocks:
//!
//! * a ceiling on live Fly machines (`MOCKFORGE_FLY_MAX_LIVE_MACHINES`,
//!   default 25), checked in the same transaction as the per-organization
//!   capacity check under one platform-wide lock;
//! * a spend stop: a database flag set by the spend worker when the
//!   month-to-date Fly compute estimate crosses `MOCKFORGE_FLY_SPEND_STOP_USD`.
//!   While it is set no new Fly machine is created; existing ones keep running
//!   until an operator clears it.
//!
//! Both refusals surface as HTTP 503 and raise an ops alert.
//!
//! The decision itself lives in the `fly_machine_admission` SQL function
//! (migration `20261223000002`), which runs as the owner so it can count
//! machines across tenants while returning only a verdict.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    email::{EmailMessage, EmailService},
    error::ApiError,
    models::{HostedMock, Plan, Protocol},
};

/// Env var holding the live Fly machine ceiling.
pub const MAX_LIVE_MACHINES_ENV: &str = "MOCKFORGE_FLY_MAX_LIVE_MACHINES";
/// Ceiling applied when the env var is unset or invalid.
pub const DEFAULT_MAX_LIVE_MACHINES: i32 = 25;
/// Metadata marker on a row admitted for Fly before the deployer has placed
/// it. The admission count includes it so pending rows hold their slot.
pub const ADMITTED_KEY: &str = "fly_admitted";

/// Why a new Fly machine was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlyRefusal {
    /// The platform already runs `live` Fly machines, at or above `ceiling`.
    Ceiling { live: i64, ceiling: i32 },
    /// The spend stop is set.
    SpendStop,
}

/// The live machine ceiling from the environment. Invalid values fall back to
/// the default rather than lifting the bound.
pub fn max_live_machines() -> i32 {
    parse_max_live_machines(std::env::var(MAX_LIVE_MACHINES_ENV).ok().as_deref())
}

fn parse_max_live_machines(raw: Option<&str>) -> i32 {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return DEFAULT_MAX_LIVE_MACHINES;
    };
    match raw.parse::<i32>() {
        Ok(value) if value >= 0 => value,
        _ => {
            tracing::error!(
                value = raw,
                default = DEFAULT_MAX_LIVE_MACHINES,
                "{MAX_LIVE_MACHINES_ENV} is not a non-negative integer; using the default"
            );
            DEFAULT_MAX_LIVE_MACHINES
        }
    }
}

fn env_nonempty(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| !value.trim().is_empty())
}

/// Whether a new deployment with these protocols will be provisioned on Fly.
/// Mirrors the deployer's choice: Free never reaches a provider; Cloudflare
/// takes HTTP-only mocks when configured; otherwise Fly when configured.
/// Plugins are attached after creation, so a new mock has none.
pub fn will_run_on_fly(plan: Plan, protocols: &[Protocol]) -> bool {
    placed_on_fly(
        plan,
        protocols,
        super::orchestrator::fly_usable(),
        env_nonempty("MOCKFORGE_CF_MOCKS_URL") && env_nonempty("MOCKFORGE_CF_MOCKS_EDGE_TOKEN"),
    )
}

fn placed_on_fly(plan: Plan, protocols: &[Protocol], fly: bool, cloudflare: bool) -> bool {
    // Cloudflare takes a mock unless one of its protocols needs Fly.
    let needs_fly = protocols.iter().any(|protocol| protocol.is_fly_only());
    plan != Plan::Free && fly && (needs_fly || !cloudflare)
}

/// Whether an existing deployment runs on Fly (or will on restart).
pub fn runs_on_fly(deployment: &HostedMock) -> bool {
    !super::local_runtime::is_local(deployment) && !super::cloudflare::is_cloudflare(deployment)
}

/// Run the platform admission decision on `connection`, inside the caller's
/// transaction. The lock it takes is held until that transaction ends, so the
/// caller must record the admitted machine before committing.
pub async fn admit(
    connection: &mut PgConnection,
    existing: Option<Uuid>,
    ceiling: i32,
) -> sqlx::Result<Result<(), FlyRefusal>> {
    let (verdict, live): (String, Option<i64>) =
        sqlx::query_as("SELECT verdict, live FROM fly_machine_admission($1, $2)")
            .bind(existing)
            .bind(ceiling)
            .fetch_one(connection)
            .await?;
    Ok(match verdict.as_str() {
        "admitted" => Ok(()),
        "spend_stop" => Err(FlyRefusal::SpendStop),
        _ => Err(FlyRefusal::Ceiling {
            live: live.unwrap_or(i64::MAX),
            ceiling,
        }),
    })
}

/// Admit an existing row for Fly provisioning on the owner pool and record
/// the Fly backend in the same transaction. Used by the deployer just before
/// it creates a machine, so a row placed on Fly by a path that did not pass
/// creation-time admission (or after the spend stop was set) is still bounded.
pub async fn admit_provision(pool: &PgPool, deployment: &HostedMock) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT set_config('app.current_org_id', $1, true)")
        .bind(deployment.org_id.to_string())
        .execute(&mut *tx)
        .await?;
    match admit(&mut tx, Some(deployment.id), max_live_machines()).await? {
        Ok(()) => {
            sqlx::query("UPDATE hosted_mocks SET metadata_json = COALESCE(metadata_json, '{}'::jsonb) || jsonb_build_object($3::text, TRUE) WHERE id = $1 AND org_id = $2")
                .bind(deployment.id)
                .bind(deployment.org_id)
                .bind(ADMITTED_KEY)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        }
        Err(refusal) => {
            // A refused row must not keep holding a platform slot.
            sqlx::query("UPDATE hosted_mocks SET metadata_json = metadata_json - $3::text WHERE id = $1 AND org_id = $2")
                .bind(deployment.id)
                .bind(deployment.org_id)
                .bind(ADMITTED_KEY)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            alert(refusal, deployment.org_id, "provision");
            anyhow::bail!("{}", REFUSAL_MESSAGE)
        }
    }
}

const REFUSAL_MESSAGE: &str = "Hosted capacity is full: new hosted mocks cannot be started right now. Existing mocks keep running. Try again later.";

/// The client-facing error for either refusal: 503, because the platform is
/// out of capacity, not because the caller did anything wrong.
pub fn refusal_error() -> ApiError {
    ApiError::ServiceUnavailable(REFUSAL_MESSAGE.into())
}

/// Minimum time between two ops alerts of the same kind from one process.
const ALERT_INTERVAL: Duration = Duration::from_secs(15 * 60);
static LAST_ALERT: LazyLock<Mutex<HashMap<&'static str, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Raise the ops alert for a refusal: always a `tracing::error!` with a stable
/// message, plus a throttled email to the ops inbox.
pub fn alert(refusal: FlyRefusal, org_id: Uuid, operation: &'static str) {
    match refusal {
        FlyRefusal::Ceiling { live, ceiling } => {
            tracing::error!(
                alert = "fly_capacity_full",
                %org_id,
                operation,
                live,
                ceiling,
                "OPS ALERT: hosted capacity full: live Fly machine ceiling reached"
            );
            notify_ops(
                "fly_capacity_full",
                "Hosted capacity full: Fly machine ceiling reached",
                format!(
                    "A new Fly machine was refused ({operation}) because the platform runs {live} live Fly machines and {MAX_LIVE_MACHINES_ENV} is {ceiling}. Customers get HTTP 503 until machines are removed or the ceiling is raised."
                ),
            );
        }
        FlyRefusal::SpendStop => {
            tracing::error!(
                alert = "fly_spend_stop_refusal",
                %org_id,
                operation,
                "OPS ALERT: hosted capacity full: Fly spend stop is active"
            );
            notify_ops(
                "fly_spend_stop_refusal",
                "Hosted capacity full: Fly spend stop is active",
                format!(
                    "A new Fly machine was refused ({operation}) because the Fly spend stop is set. Clear it with DELETE /api/v1/admin/fly/spend-stop once the spend is understood."
                ),
            );
        }
    }
}

/// Email the ops inbox (`SUPPORT_EMAIL`, the address support requests go to)
/// at most once per [`ALERT_INTERVAL`] per alert kind. Delivery is best
/// effort; the `tracing::error!` the caller emits is the durable record.
pub(crate) fn notify_ops(kind: &'static str, subject: &str, body: String) {
    {
        let Ok(mut last) = LAST_ALERT.lock() else {
            return;
        };
        let now = Instant::now();
        if last.get(kind).is_some_and(|sent| now.duration_since(*sent) < ALERT_INTERVAL) {
            return;
        }
        last.insert(kind, now);
    }
    let to = std::env::var("SUPPORT_EMAIL").unwrap_or_else(|_| "support@mockforge.dev".into());
    let message = EmailMessage {
        to: vec![to],
        subject: format!("[MockForge ops] {subject}"),
        html_body: format!("<p>{}</p>", html_escape(&body)),
        text_body: body,
        ..Default::default()
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        match EmailService::from_env() {
            Ok(service) => {
                if let Err(error) = service.send(message).await {
                    tracing::warn!(%error, kind, "ops alert email failed");
                }
            }
            Err(error) => tracing::warn!(%error, kind, "ops alert email not configured"),
        }
    });
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Current state of the spend stop.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct SpendStop {
    pub active: bool,
    pub tripped_at: Option<chrono::DateTime<chrono::Utc>>,
    pub estimate_cents: Option<i64>,
    pub ceiling_cents: Option<i64>,
    pub cleared_at: Option<chrono::DateTime<chrono::Utc>>,
    pub cleared_by: Option<Uuid>,
}

/// Read the spend stop. Owner pool only: request roles cannot read the table.
pub async fn spend_stop(pool: &PgPool) -> sqlx::Result<Option<SpendStop>> {
    sqlx::query_as(
        "SELECT active, tripped_at, estimate_cents, ceiling_cents, cleared_at, cleared_by FROM fly_spend_stop WHERE singleton",
    )
    .fetch_optional(pool)
    .await
}

/// Set the spend stop. Returns true only for the call that set it, so the
/// alert goes out once per trip even with several replicas running the check.
pub async fn trip_spend_stop(
    pool: &PgPool,
    estimate_cents: i64,
    ceiling_cents: i64,
) -> sqlx::Result<bool> {
    let changed = sqlx::query(
        "UPDATE fly_spend_stop SET active = TRUE, tripped_at = NOW(), estimate_cents = $1, ceiling_cents = $2 WHERE singleton AND NOT active",
    )
    .bind(estimate_cents)
    .bind(ceiling_cents)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

/// Clear the spend stop. Returns true when it was set.
pub async fn clear_spend_stop(pool: &PgPool, cleared_by: Uuid) -> sqlx::Result<bool> {
    let changed = sqlx::query(
        "UPDATE fly_spend_stop SET active = FALSE, cleared_at = NOW(), cleared_by = $1 WHERE singleton AND active",
    )
    .bind(cleared_by)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() == 1)
}

#[cfg(test)]
#[path = "fly_capacity_tests.rs"]
mod fly_limit_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceiling_defaults_to_25_and_rejects_invalid_values() {
        assert_eq!(parse_max_live_machines(None), 25);
        assert_eq!(parse_max_live_machines(Some("  ")), 25);
        assert_eq!(parse_max_live_machines(Some("40")), 40);
        assert_eq!(parse_max_live_machines(Some("0")), 0);
        // A typo must not lift the bound.
        assert_eq!(parse_max_live_machines(Some("-1")), 25);
        assert_eq!(parse_max_live_machines(Some("lots")), 25);
    }

    #[test]
    fn new_mocks_are_placed_on_fly_only_when_the_deployer_would_choose_it() {
        let http = [Protocol::Http];
        let grpc = [Protocol::Http, Protocol::Grpc];
        assert!(placed_on_fly(Plan::Pro, &http, true, false));
        assert!(placed_on_fly(Plan::Team, &grpc, true, true));
        // Cloudflare takes HTTP-only mocks when it is configured.
        assert!(!placed_on_fly(Plan::Pro, &http, true, true));
        // Free never reaches a provider; no Fly means the shared runtime.
        assert!(!placed_on_fly(Plan::Free, &grpc, true, false));
        assert!(!placed_on_fly(Plan::Team, &grpc, false, false));
    }

    #[test]
    fn refusal_is_a_503() {
        use axum::response::IntoResponse;
        let response = refusal_error().into_response();
        assert_eq!(response.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn existing_backends_classify_as_fly_only_off_the_shared_runtime_and_cloudflare() {
        use crate::deployment::cloudflare::tests::deployment;
        use serde_json::json;
        assert!(runs_on_fly(&deployment(&["http"], json!({"hosting_backend": "flyio"}))));
        assert!(runs_on_fly(&deployment(&["http"], json!({}))));
        assert!(!runs_on_fly(&deployment(&["http"], json!({"hosting_backend": "multitenant"}))));
        assert!(!runs_on_fly(&deployment(&["http"], json!({"backend": "cloudflare"}))));
    }
}
