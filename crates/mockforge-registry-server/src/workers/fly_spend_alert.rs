//! Background worker that flags orgs whose **estimated** Fly.io compute spend
//! on hosted-mock deployments exceeds 2× their plan price for the current
//! billing period (#450 acceptance criterion 3).
//!
//! ## Why estimated, not invoiced
//!
//! Fly.io does not currently expose a live billing endpoint we can poll, and
//! they don't emit webhooks per-customer. The closest signal we have is the
//! `hosted_mocks` table — `created_at`, `instance_type`, and `status` are
//! enough to compute machine-hours-per-period and multiply by published
//! shared-cpu hourly rates. We deliberately ignore egress, volume storage,
//! and IPv4 allocations: the spend ceiling this PR is gating against is the
//! "left a Pro customer's 3 mocks running 24/7 → \$333 Fly bill on a \$29
//! plan" scenario from the issue body, which is overwhelmingly compute.
//!
//! What this worker is NOT:
//!   - It is not the source of truth for billing reconciliation.
//!   - It is not a hard cap (those are in `router.rs` via [[#450 cost ceiling]]).
//!   - It does not stop deployments. The platform spend stop below refuses
//!     new Fly machines; it never stops running ones.
//!
//! What it IS:
//!   - A daily idempotent email to the org owner the *first* time we see the
//!     compute-cost projection cross 2× plan price for a given calendar month.
//!   - A signal for ops to investigate before the actual Fly invoice arrives.
//!
//! Idempotency is via `usage_alerts(org_id, metric, period_start, threshold_pct)`
//! UNIQUE — `try_insert` returns `None` for the second-and-later run of the
//! same calendar month, so re-running the worker on any cadence is safe.
//!
//! ## Platform spend stop (#1985)
//!
//! Separately, every [`SPEND_STOP_INTERVAL`] the worker estimates the
//! platform's month-to-date Fly compute across every org, counting only rows
//! that run on Fly, including machines deleted earlier this month. When the
//! estimate reaches `MOCKFORGE_FLY_SPEND_STOP_USD` it sets the persistent
//! spend stop (see [`crate::deployment::fly_capacity`]): no new Fly machine is
//! created until a site admin clears it, and existing mocks keep running.

use std::time::Duration;

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::{
    deployment::fly_capacity,
    email::EmailService,
    models::{DeploymentStatus, HostedMock, Organization, Plan, UsageAlert, User},
    AppState,
};

const DEFAULT_INTERVAL_SECS: u64 = 24 * 60 * 60; // daily
const THRESHOLD_PCT: i16 = 200; // 2× plan price → alert at $58 (Pro) / $198 (Team)
const METRIC: &str = "fly_compute_spend";

/// Start the Fly spend alert worker. Interval can be overridden by the
/// `FLY_SPEND_ALERT_INTERVAL_SECS` env var; falls back to 24h.
pub fn start_fly_spend_alert_worker(state: AppState) {
    let interval_secs = std::env::var("FLY_SPEND_ALERT_INTERVAL_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n >= 60)
        .unwrap_or(DEFAULT_INTERVAL_SECS);

    let stop_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        // Skip the immediate first tick so we don't bombard a fresh boot.
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(e) = run_once(&state).await {
                error!("fly_spend_alert: scan failed: {e:?}");
            }
        }
    });

    let ceiling = spend_stop_ceiling_cents();
    tokio::spawn(async move {
        let Some(ceiling_cents) = ceiling else {
            warn!("{SPEND_STOP_ENV} is off: no platform Fly spend stop");
            return;
        };
        // Runs on boot too: a replica that starts after a spike should stop it.
        let mut interval = tokio::time::interval(SPEND_STOP_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failures = 0;
        loop {
            interval.tick().await;
            let result = check_spend_stop(stop_state.db.pool(), ceiling_cents, Utc::now()).await;
            if let Err(e) = &result {
                error!("fly_spend_alert: spend stop check failed: {e:?}");
            }
            if record_check(&mut failures, result.is_ok()) {
                spend_stop_unchecked_alert(failures);
            }
        }
    });

    info!("Fly spend alert worker started (every {interval_secs}s)");
}

/// Env var holding the platform month-to-date Fly compute ceiling, in USD.
pub const SPEND_STOP_ENV: &str = "MOCKFORGE_FLY_SPEND_STOP_USD";
/// Ceiling used when the env var is unset or invalid: $250. At the default
/// 25-machine ceiling the estimate grows about $4 an hour, so this trips in
/// under three days of a full fleet, long before a month's bill can surprise.
pub const DEFAULT_SPEND_STOP_CENTS: i64 = 25_000;
const SPEND_STOP_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Consecutive failed spend checks (an hour at the 15-minute interval) after
/// which ops is told the stop is no longer being evaluated.
const SPEND_STOP_FAILURE_ALERT_AFTER: u32 = 4;

/// Count consecutive failed checks. Returns true on every
/// [`SPEND_STOP_FAILURE_ALERT_AFTER`]th failure in a row.
fn record_check(failures: &mut u32, ok: bool) -> bool {
    if ok {
        *failures = 0;
        return false;
    }
    *failures = failures.saturating_add(1);
    failures.is_multiple_of(SPEND_STOP_FAILURE_ALERT_AFTER)
}

fn spend_stop_unchecked_alert(failures: u32) {
    error!(
        alert = "fly_spend_stop_check_failing",
        failures,
        "OPS ALERT: Fly spend stop check keeps failing: the spend ceiling is not being enforced"
    );
    fly_capacity::notify_ops(
        "fly_spend_stop_check_failing",
        "Fly spend stop check keeps failing",
        format!(
            "The platform Fly spend check failed {failures} times in a row, so {SPEND_STOP_ENV} is not being enforced. The live machine ceiling still applies. Check the registry logs for 'spend stop check failed'."
        ),
    );
}

/// The spend stop ceiling in cents, `None` when explicitly turned off.
fn spend_stop_ceiling_cents() -> Option<i64> {
    parse_spend_stop_cents(std::env::var(SPEND_STOP_ENV).ok().as_deref())
}

fn parse_spend_stop_cents(raw: Option<&str>) -> Option<i64> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Some(DEFAULT_SPEND_STOP_CENTS);
    };
    if raw.eq_ignore_ascii_case("off") {
        return None;
    }
    match raw.parse::<f64>() {
        Ok(usd) if usd.is_finite() && usd > 0.0 && usd < 1e12 => Some((usd * 100.0).ceil() as i64),
        _ => {
            error!(
                value = raw,
                "{SPEND_STOP_ENV} is not a positive dollar amount or \"off\"; using the $250 default"
            );
            Some(DEFAULT_SPEND_STOP_CENTS)
        }
    }
}

/// Estimate the platform's month-to-date Fly compute and set the spend stop
/// when it reaches `ceiling_cents`. Returns true when this call set it.
pub async fn check_spend_stop(
    pool: &sqlx::PgPool,
    ceiling_cents: i64,
    now: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let Some(period_start) = period_start_of(now) else {
        return Ok(false);
    };
    let deployments = platform_spend_rows(pool, period_start).await?;
    let estimate_cents = estimate_platform_spend_cents(&deployments, period_start, now);
    if estimate_cents < ceiling_cents {
        return Ok(false);
    }
    let tripped = fly_capacity::trip_spend_stop(pool, estimate_cents, ceiling_cents).await?;
    if tripped {
        let estimate = format_dollars(estimate_cents);
        let ceiling = format_dollars(ceiling_cents);
        error!(
            alert = "fly_spend_stop_tripped",
            estimate_cents,
            ceiling_cents,
            "OPS ALERT: Fly spend stop set: month-to-date Fly compute estimate reached the ceiling; new Fly machines are refused"
        );
        fly_capacity::notify_ops(
            "fly_spend_stop_tripped",
            "Fly spend stop set: new hosted mocks on Fly are refused",
            format!(
                "The month-to-date Fly compute estimate is {estimate}, at or above {SPEND_STOP_ENV} ({ceiling}). New Fly machines are refused with HTTP 503; existing mocks keep running. Raise the ceiling or wait for the new month, then clear the stop with DELETE /api/v1/admin/fly/spend-stop. Clearing while the estimate is still above the ceiling sets it again at the next check."
            ),
        );
    }
    Ok(tripped)
}

/// Rows the platform spend estimate charges. Owner pool: a platform total
/// spans every org. Every row that is or was marked as a Fly deployment, has
/// a machine ID, or is admitted for Fly counts, whatever its status and
/// whatever the deployer concluded about its machine, so the estimate errs
/// high. Deleted rows count for the part of this month they ran.
pub(crate) async fn platform_spend_rows(
    pool: &sqlx::PgPool,
    period_start: DateTime<Utc>,
) -> Result<Vec<HostedMock>, sqlx::Error> {
    sqlx::query_as::<_, HostedMock>(
        "SELECT * FROM hosted_mocks WHERE (metadata_json->>'hosting_backend' = 'flyio' OR metadata_json->>'backend' = 'flyio' OR metadata_json ? 'flyio_machine_id' OR fly_machine_counted(metadata_json)) AND (deleted_at IS NULL OR deleted_at >= $1)",
    )
    .bind(period_start)
    .fetch_all(pool)
    .await
}

/// Month-to-date compute estimate across Fly deployments. Unlike
/// [`estimate_org_spend_cents`] it counts every machine, stopped and failed
/// ones included, from creation (or the start of the month) until deletion,
/// and rounds each machine's partial hour up. Stopped machines bill less than
/// this assumes, so the estimate errs high.
fn estimate_platform_spend_cents(
    deployments: &[HostedMock],
    period_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> i64 {
    let mut total: i64 = 0;
    for d in deployments {
        let end = d.deleted_at.map_or(now, |deleted| deleted.min(now));
        let start = d.created_at.max(period_start);
        if start >= end {
            continue;
        }
        let seconds = (end - start).num_seconds();
        let hours = seconds / 3600 + i64::from(seconds % 3600 != 0);
        total = total.saturating_add(hours.saturating_mul(hourly_rate_cents(&d.instance_type)));
    }
    total
}

fn period_start_of(now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let date = NaiveDate::from_ymd_opt(now.year(), now.month(), 1)?;
    Some(DateTime::<Utc>::from_naive_utc_and_offset(date.and_hms_opt(0, 0, 0)?, Utc))
}

/// One pass over every org that has at least one hosted-mock row. Inserts
/// `usage_alerts` rows for newly-crossed thresholds and emails the org owner.
/// Returns the count of newly-emitted alerts for log/test introspection.
pub async fn run_once(state: &AppState) -> Result<usize, sqlx::Error> {
    let pool = state.db.pool();
    let period_start_date = current_period_start();
    let period_start = match period_start_date.and_hms_opt(0, 0, 0) {
        Some(naive) => DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc),
        None => {
            warn!("fly_spend_alert: could not derive period start datetime");
            return Ok(0);
        }
    };
    let now = Utc::now();

    // Only orgs that actually have a deployment — keeps the scan O(active
    // tenants), not O(every org we ever created).
    let org_ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT org_id FROM hosted_mocks WHERE deleted_at IS NULL")
            .fetch_all(pool)
            .await?;
    debug!("fly_spend_alert: scanning {} orgs", org_ids.len());

    let mut emitted = 0usize;
    for org_id in org_ids {
        match check_org(state, org_id, period_start_date, period_start, now).await {
            Ok(true) => emitted += 1,
            Ok(false) => {}
            Err(e) => {
                warn!(org_id = %org_id, "fly_spend_alert: per-org check failed: {e:?}");
            }
        }
    }
    if emitted > 0 {
        info!(
            "fly_spend_alert: emitted {} new alerts for period {}",
            emitted, period_start_date
        );
    }
    Ok(emitted)
}

async fn check_org(
    state: &AppState,
    org_id: Uuid,
    period_start_date: NaiveDate,
    period_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let pool = state.db.pool();
    let Some(org) = Organization::find_by_id(pool, org_id).await? else {
        return Ok(false);
    };

    // Free has no compute headroom — the body cap + RPS gate in router.rs
    // is the only protection that applies. No alerting target here.
    let Some(plan_cents) = plan_price_cents(org.plan()) else {
        return Ok(false);
    };
    let threshold_cents = plan_cents.saturating_mul(2);

    let deployments = state
        .store
        .list_hosted_mocks_by_org(org_id)
        .await
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let spend_cents = estimate_org_spend_cents(&deployments, period_start, now);
    if spend_cents < threshold_cents {
        return Ok(false);
    }

    // try_insert returns None if a row already exists for this period — the
    // worker can re-run daily without re-emailing.
    let inserted =
        UsageAlert::try_insert(pool, org.id, METRIC, period_start_date, THRESHOLD_PCT).await?;
    if inserted.is_none() {
        return Ok(false);
    }

    send_email(state, &org, plan_cents, spend_cents).await;
    info!(
        org_id = %org.id,
        plan = %org.plan().to_string(),
        spend_cents = spend_cents,
        threshold_cents = threshold_cents,
        "fly_spend_alert: new alert"
    );
    Ok(true)
}

async fn send_email(state: &AppState, org: &Organization, plan_cents: i64, spend_cents: i64) {
    let _ = state;
    let pool_owner = match User::find_by_id(state.db.pool(), org.owner_id).await {
        Ok(Some(u)) if u.email_notifications => u,
        Ok(_) => return,
        Err(e) => {
            warn!(org_id = %org.id, "fly_spend_alert: owner lookup failed: {e:?}");
            return;
        }
    };

    let plan = org.plan().to_string();
    let owner_email = pool_owner.email;
    let username = pool_owner.username;
    let used_pretty = format_dollars(spend_cents);
    let limit_pretty = format_dollars(plan_cents.saturating_mul(2));

    tokio::spawn(async move {
        let email_service = match EmailService::from_env() {
            Ok(s) => s,
            Err(e) => {
                debug!("fly_spend_alert email skipped — service init failed: {e:?}");
                return;
            }
        };
        let msg = EmailService::generate_usage_threshold_warning(
            &username,
            &owner_email,
            "Fly compute spend",
            &plan,
            &used_pretty,
            &limit_pretty,
            THRESHOLD_PCT as u16,
        );
        if let Err(e) = email_service.send(msg).await {
            warn!("fly_spend_alert email send failed: {e:?}");
        }
    });
}

/// Sum estimated compute spend in cents across the org's deployments since
/// the start of the current billing period. Pure for unit-testability.
///
/// Hours-since-start uses `created_at.max(period_start)` so a deployment that
/// was created on Jan 5 only contributes Jan-5-onwards spend toward the
/// January threshold, not its full lifetime.
fn estimate_org_spend_cents(
    deployments: &[HostedMock],
    period_start: DateTime<Utc>,
    now: DateTime<Utc>,
) -> i64 {
    let mut total: i64 = 0;
    for d in deployments {
        if d.deleted_at.is_some() {
            continue;
        }
        // Only states that meaningfully burn compute. `Stopped` machines do
        // not accrue compute on Fly's billing model. `Failed` machines also
        // don't run, but we keep counting `Deploying` since a stuck deploy
        // can hold a hot rootfs for hours.
        match d.status() {
            DeploymentStatus::Active | DeploymentStatus::Deploying => {}
            DeploymentStatus::Pending
            | DeploymentStatus::Stopped
            | DeploymentStatus::Failed
            | DeploymentStatus::Deleting => continue,
        }
        let start = d.created_at.max(period_start);
        if start >= now {
            continue;
        }
        let hours = (now - start).num_seconds() / 3600;
        if hours <= 0 {
            continue;
        }
        total = total.saturating_add(hours.saturating_mul(hourly_rate_cents(&d.instance_type)));
    }
    total
}

/// Published Fly.io hourly rates in **cents**, rounded up to the next cent
/// to err on the side of paging. Unknown instance types default to the
/// `shared-cpu-1x` baseline rate so a renamed/new sku doesn't silently
/// suppress alerts. Numbers as of 2026; document expected refresh in
/// `[[reference_fly_pricing]]` if Fly publishes a rate change.
fn hourly_rate_cents(instance_type: &str) -> i64 {
    match instance_type {
        "shared-cpu-1x" => 16,
        "shared-cpu-2x" => 31,
        "shared-cpu-4x" => 61,
        "shared-cpu-8x" => 122,
        "performance-1x" => 366,
        "performance-2x" => 731,
        "performance-4x" => 1462,
        "performance-8x" => 2925,
        _ => 16,
    }
}

/// Per-month plan-price ceiling in cents. `None` for Free — that plan has
/// `max_hosted_mocks: 0`, so there's no compute headroom to alert on.
fn plan_price_cents(plan: Plan) -> Option<i64> {
    match plan {
        Plan::Free => None,
        Plan::Pro => Some(2900),  // $29/mo
        Plan::Team => Some(9900), // $99/mo
    }
}

fn current_period_start() -> NaiveDate {
    let today = Utc::now().date_naive();
    NaiveDate::from_ymd_opt(today.year(), today.month(), 1).unwrap_or(today)
}

fn format_dollars(cents: i64) -> String {
    let dollars = cents / 100;
    let frac = (cents % 100).abs();
    format!("${}.{:02}", dollars, frac)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn mk_deployment(
        instance_type: &str,
        created_at: DateTime<Utc>,
        status: &str,
        deleted_at: Option<DateTime<Utc>>,
    ) -> HostedMock {
        HostedMock {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            project_id: None,
            workspace_id: None,
            service_id: None,
            service_revision: None,
            name: "t".to_string(),
            slug: "t".to_string(),
            description: None,
            config_json: serde_json::Value::Null,
            stateful: false,
            openapi_spec_url: None,
            enforce_auth: true,
            status: status.to_string(),
            deployment_url: None,
            internal_url: None,
            region: "iad".to_string(),
            instance_type: instance_type.to_string(),
            health_check_url: None,
            last_health_check: None,
            health_status: "unknown".to_string(),
            error_message: None,
            metadata_json: serde_json::Value::Null,
            created_at,
            updated_at: created_at,
            deleted_at,
        }
    }

    #[test]
    fn plan_price_pro_team_only() {
        assert_eq!(plan_price_cents(Plan::Free), None);
        assert_eq!(plan_price_cents(Plan::Pro), Some(2900));
        assert_eq!(plan_price_cents(Plan::Team), Some(9900));
    }

    #[test]
    fn hourly_rate_defaults_to_shared_cpu_1x_for_unknown_types() {
        assert_eq!(hourly_rate_cents("shared-cpu-1x"), 16);
        // A future Fly sku we haven't mapped yet still gets the baseline rate,
        // so spend isn't silently zeroed-out.
        assert_eq!(hourly_rate_cents("future-fly-sku-99x"), 16);
    }

    #[test]
    fn hourly_rate_climbs_with_class() {
        assert!(hourly_rate_cents("shared-cpu-2x") > hourly_rate_cents("shared-cpu-1x"));
        assert!(hourly_rate_cents("performance-1x") > hourly_rate_cents("shared-cpu-8x"));
    }

    #[test]
    fn estimate_skips_stopped_and_deleted_deployments() {
        let period = Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap();
        let now = period + chrono::Duration::hours(100);
        let active = mk_deployment("shared-cpu-1x", period, "active", None);
        let stopped = mk_deployment("shared-cpu-1x", period, "stopped", None);
        let deleted = mk_deployment("shared-cpu-1x", period, "active", Some(now));
        let failed = mk_deployment("shared-cpu-1x", period, "failed", None);

        let spend = estimate_org_spend_cents(&[active, stopped, deleted, failed], period, now);
        // Only the one active deployment counted: 100 hours × $0.16/hr = $16.
        assert_eq!(spend, 100 * 16);
    }

    #[test]
    fn estimate_clamps_created_at_to_period_start() {
        // Deployment was created last month but is still running — we should
        // only attribute spend *this period*, not its full lifetime.
        let period = Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap();
        let last_month = Utc.with_ymd_and_hms(2026, 4, 15, 0, 0, 0).unwrap();
        let now = period + chrono::Duration::hours(48);

        let d = mk_deployment("shared-cpu-1x", last_month, "active", None);
        let spend = estimate_org_spend_cents(&[d], period, now);
        assert_eq!(spend, 48 * 16); // 48h × $0.16/hr, NOT (48h + April uptime)
    }

    #[test]
    fn estimate_returns_zero_when_deployment_starts_after_now() {
        // Should never happen in practice — defensive.
        let period = Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap();
        let future = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        let now = period + chrono::Duration::hours(48);
        let d = mk_deployment("shared-cpu-1x", future, "active", None);
        assert_eq!(estimate_org_spend_cents(&[d], period, now), 0);
    }

    #[test]
    fn estimate_pro_running_3_mocks_24_7_crosses_2x_after_a_week() {
        // The exact scenario in #450's cost-math table: 3 shared-cpu-1x mocks
        // running 24/7. Pro 2× threshold is $58. At $0.48/hr (3 mocks × $0.16),
        // that's 121 hours ≈ 5 days. Verify the worker would actually fire.
        let period = Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap();
        let now = period + chrono::Duration::hours(168); // 1 week
        let mocks: Vec<HostedMock> =
            (0..3).map(|_| mk_deployment("shared-cpu-1x", period, "active", None)).collect();
        let spend = estimate_org_spend_cents(&mocks, period, now);
        // 168 × 3 × 16 = 8064 cents = $80.64; well over the $58 Pro 2× threshold.
        assert!(spend >= plan_price_cents(Plan::Pro).unwrap() * 2);
        assert_eq!(spend, 168 * 3 * 16);
    }

    #[test]
    fn format_dollars_pads_cents() {
        assert_eq!(format_dollars(0), "$0.00");
        assert_eq!(format_dollars(5), "$0.05");
        assert_eq!(format_dollars(2900), "$29.00");
        assert_eq!(format_dollars(8064), "$80.64");
    }

    #[test]
    fn spend_stop_defaults_to_250_dollars_and_only_off_disables_it() {
        assert_eq!(parse_spend_stop_cents(None), Some(25_000));
        assert_eq!(parse_spend_stop_cents(Some("")), Some(25_000));
        assert_eq!(parse_spend_stop_cents(Some("400")), Some(40_000));
        assert_eq!(parse_spend_stop_cents(Some("12.5")), Some(1_250));
        assert_eq!(parse_spend_stop_cents(Some("OFF")), None);
        // Typos and non-positive values keep the default instead of lifting it.
        assert_eq!(parse_spend_stop_cents(Some("0")), Some(25_000));
        assert_eq!(parse_spend_stop_cents(Some("-5")), Some(25_000));
        assert_eq!(parse_spend_stop_cents(Some("nan")), Some(25_000));
        assert_eq!(parse_spend_stop_cents(Some("lots")), Some(25_000));
    }

    #[test]
    fn platform_estimate_counts_deleted_machines_for_their_hours_this_month() {
        let period = Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap();
        let now = period + chrono::Duration::hours(100);
        let running = mk_deployment("shared-cpu-1x", period, "active", None);
        // Deleted after 10 hours: those hours were billed.
        let deleted = mk_deployment(
            "shared-cpu-1x",
            period,
            "deleting",
            Some(period + chrono::Duration::hours(10)),
        );
        // Stopped and failed machines still exist and count in full.
        let stopped = mk_deployment("shared-cpu-1x", period, "stopped", None);
        let failed =
            mk_deployment("shared-cpu-1x", period + chrono::Duration::hours(40), "failed", None);
        // Created last month: only this month's hours count.
        let older =
            mk_deployment("shared-cpu-1x", period - chrono::Duration::days(3), "active", None);
        // A partial hour rounds up.
        let fresh =
            mk_deployment("shared-cpu-1x", now - chrono::Duration::minutes(5), "active", None);
        let spend = estimate_platform_spend_cents(
            &[running, deleted, stopped, failed, older, fresh],
            period,
            now,
        );
        assert_eq!(spend, (100 + 10 + 100 + 60 + 100 + 1) * 16);
    }

    #[test]
    fn spend_check_alerts_after_four_consecutive_failures() {
        let mut failures = 0;
        let alerts: Vec<bool> = [
            false, false, false, false, false, true, false, false, false, false,
        ]
        .into_iter()
        .map(|ok| record_check(&mut failures, ok))
        .collect();
        assert_eq!(alerts, [false, false, false, true, false, false, false, false, false, true]);
    }

    #[test]
    fn period_start_is_midnight_utc_on_day_one() {
        let now = Utc.with_ymd_and_hms(2026, 12, 23, 15, 4, 5).unwrap();
        assert_eq!(period_start_of(now), Some(Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()));
    }

    #[test]
    fn current_period_start_is_day_one_of_month() {
        let p = current_period_start();
        assert_eq!(p.day(), 1);
    }
}
