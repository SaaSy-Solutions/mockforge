//! Health check worker for deployed mock services.
//!
//! The platform's own probe is not customer traffic (#1941). This worker used
//! to request a locally hosted mock through its public `/mocks/{org}/{slug}`
//! route, which admits every request against the owner's allowance and records
//! it as a customer request. An idle Free mock therefore spent its whole
//! monthly allowance on health checks within days. Once the allowance was gone
//! the refused probe (HTTP 429) was read as a liveness failure: the deployment
//! turned unhealthy, then failed 15 minutes later, and the reason never
//! reached its deployment log.
//!
//! Now:
//! - a deployment served by this process is probed in-process, so no quota,
//!   usage counter, rate bucket or request capture sees the probe;
//! - a probe is never sent to a public hosted-mock route;
//! - a 429 from a spent allowance is recorded as `quota_exhausted`, which is
//!   never escalated to `unhealthy` or `failed`;
//! - every state the checker writes is explained in the deployment's own log.

use anyhow::{Context, Result};
use axum::{http::StatusCode, response::Response};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{interval, Duration};
use tracing::{error, info, warn};
use uuid::Uuid;

use super::router::{is_public_hosted_route, resolve_proxy_limits};
use crate::models::{DeploymentLog, DeploymentStatus, HealthStatus, HostedMock};

/// Path every hosted mock answers when it is running.
const LIVENESS_PATH: &str = "/health/live";
/// How long a probe may take before the mock counts as not answering.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// An unhealthy run is reported as prolonged once it is older than this.
const PROLONGED_AFTER_MINUTES: i64 = 5;
/// An unhealthy run fails the deployment once it is older than this.
const FATAL_AFTER_MINUTES: i64 = 15;

/// What one probe established about a deployment.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The deployment answered its liveness route successfully.
    Healthy,
    /// The deployment did not answer its liveness route successfully.
    /// `reason` completes the sentence "the mock ...".
    Unhealthy { reason: String },
    /// A request allowance refused the probe before it reached the deployment.
    /// `reason` is the whole message for the owner.
    QuotaExhausted { reason: String },
    /// No verdict was reached, so nothing about the deployment changes.
    Inconclusive,
    /// The only address on file is a route that meters requests. It is never
    /// requested, so the deployment keeps the state it already has.
    Unprobeable,
}

/// A 429 body that is the platform refusing a request for a spent allowance,
/// rather than a response from the deployment. The registry's own refusal
/// carries the counts; the Cloudflare edge's carries none.
#[derive(Debug, PartialEq, Eq)]
struct QuotaRefusal {
    current: Option<i64>,
    max: Option<i64>,
}

fn quota_refusal(body: &str) -> Option<QuotaRefusal> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let number = |field: &str| value.get(field).and_then(|found| found.as_i64());
    let error = value.get("error").and_then(|found| found.as_str());
    let code = value.get("error_code").and_then(|found| found.as_str());
    (error == Some("usage_limit_exceeded") || code == Some("USAGE_LIMIT_EXCEEDED")).then(|| {
        QuotaRefusal {
            current: number("current"),
            max: number("max"),
        }
    })
}

/// The deployment log entry for a probe that a spent allowance refused.
fn quota_exhausted_message(refusal: &QuotaRefusal) -> String {
    let counts = match (refusal.current, refusal.max) {
        (Some(current), Some(max)) => format!(" ({current} of {max} requests used)"),
        _ => String::new(),
    };
    format!(
        "Requests to this mock are refused with HTTP 429 because the organization's \
         request allowance for this period is used up{counts}. This is an allowance limit, \
         not a health failure: the mock is not marked unhealthy or failed. It answers \
         again once the allowance resets or the plan is upgraded."
    )
}

/// How far an unhealthy run has escalated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rung {
    /// Underway, and its reason has been written to the deployment log.
    Noticed,
    /// Older than [`PROLONGED_AFTER_MINUTES`], and that has been reported.
    Prolonged,
    /// Older than [`FATAL_AFTER_MINUTES`], and the deployment has been failed.
    Failed,
}

/// The rung an unhealthy run of `minutes` belongs to.
fn rung_for(minutes: i64) -> Rung {
    if minutes > FATAL_AFTER_MINUTES {
        Rung::Failed
    } else if minutes > PROLONGED_AFTER_MINUTES {
        Rung::Prolonged
    } else {
        Rung::Noticed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Situation {
    Unhealthy,
    Unprobeable,
}

/// What the worker remembers about one deployment between sweeps. Both the
/// escalation clock and the "already reported" bookkeeping live here, so they
/// last no longer than the process does.
#[derive(Debug, Clone, Copy)]
struct Tracked {
    situation: Situation,
    /// When the current situation began. Drives escalation.
    since: DateTime<Utc>,
    /// The furthest rung already acted on. Only read while unhealthy.
    rung: Rung,
}

/// Health check worker that periodically checks deployed services
pub struct HealthCheckWorker {
    /// Owner pool. The sweep is cross-org: it reads and updates every
    /// tenant's rows.
    db: Arc<PgPool>,
    /// Request-path pool. A deployment served by this process is probed
    /// through it, on the same terms as the requests its customers send.
    runtime: Arc<PgPool>,
    client: reqwest::Client,
    probe_timeout: Duration,
    tracked: Mutex<HashMap<Uuid, Tracked>>,
}

impl HealthCheckWorker {
    pub fn new(db: Arc<PgPool>, runtime: Arc<PgPool>) -> Self {
        Self {
            db,
            runtime,
            client: reqwest::Client::builder()
                .timeout(PROBE_TIMEOUT)
                .build()
                .expect("Failed to create HTTP client"),
            probe_timeout: PROBE_TIMEOUT,
            tracked: Mutex::new(HashMap::new()),
        }
    }

    /// Start the health check worker
    pub fn start(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = interval(Duration::from_secs(30)); // Check every 30 seconds

            loop {
                interval.tick().await;

                if let Err(e) = self.check_all().await {
                    error!("Error checking deployment health: {}", e);
                }
            }
        })
    }

    /// Check every active deployment once.
    pub async fn check_all(&self) -> Result<()> {
        self.check_all_at(Utc::now()).await
    }

    /// [`Self::check_all`] with the clock given, so escalation can be
    /// exercised without waiting for it.
    pub async fn check_all_at(&self, now: DateTime<Utc>) -> Result<()> {
        // Get all active deployments with health check URLs
        let deployments = sqlx::query_as::<_, HostedMock>(
            r#"
            SELECT * FROM hosted_mocks
            WHERE status = 'active'
            AND health_check_url IS NOT NULL
            AND deleted_at IS NULL
            "#,
        )
        .fetch_all(self.db.as_ref())
        .await
        .context("Failed to fetch active deployments")?;

        let mut checked = HashSet::with_capacity(deployments.len());
        for deployment in &deployments {
            checked.insert(deployment.id);
            // One tenant's failing row must not leave every other deployment unchecked.
            if let Err(e) = self.check_deployment(deployment, now).await {
                error!("Health check for deployment {} failed: {:#}", deployment.id, e);
            }
        }
        // A deployment that is no longer checked is no longer tracked.
        self.tracked.lock().await.retain(|id, _| checked.contains(id));
        Ok(())
    }

    /// Check one deployment once. [`Self::check_all`] does this for every
    /// active deployment; a caller that keeps its own list calls this.
    /// Verdicts are compared with what the row records, so pass a row read
    /// just before.
    pub async fn check_deployment(
        &self,
        deployment: &HostedMock,
        now: DateTime<Utc>,
    ) -> Result<()> {
        match self.probe(deployment).await {
            Outcome::Healthy => self.record_healthy(deployment, now).await,
            Outcome::Unhealthy { reason } => self.record_unhealthy(deployment, now, &reason).await,
            Outcome::QuotaExhausted { reason } => {
                self.record_quota_exhausted(deployment, &reason).await
            }
            Outcome::Inconclusive => Ok(()),
            Outcome::Unprobeable => self.record_unprobeable(deployment, now).await,
        }
    }

    /// Probe one deployment without sending a request through a public
    /// hosted-mock route (#1941).
    async fn probe(&self, deployment: &HostedMock) -> Outcome {
        if super::local_runtime::is_local(deployment) {
            return self.probe_in_process(deployment).await;
        }
        // Served by a provider.
        let Some(address) = liveness_address(deployment) else {
            return Outcome::Unprobeable;
        };
        self.probe_over_http(&address).await
    }

    async fn probe_in_process(&self, deployment: &HostedMock) -> Outcome {
        let reserved: Result<Option<bool>, _> = sqlx::query_scalar(
            "SELECT capacity_reserved AND deletion_requested_at IS NULL FROM hosted_mocks WHERE id = $1 AND org_id = $2",
        )
        .bind(deployment.id)
        .bind(deployment.org_id)
        .fetch_optional(self.db.as_ref())
        .await;
        if !matches!(reserved, Ok(Some(true))) {
            return Outcome::Unprobeable;
        }
        if let Some((used, granted)) = free_allowance(self.db.as_ref(), deployment.org_id).await {
            if used >= granted {
                return Outcome::QuotaExhausted {
                    reason: quota_exhausted_message(&QuotaRefusal {
                        current: Some(used),
                        max: Some(granted),
                    }),
                };
            }
        }
        self.probe_local_runtime(deployment).await
    }

    async fn probe_local_runtime(&self, deployment: &HostedMock) -> Outcome {
        // The same body cap as the deployment's customer requests, so the
        // probe reuses the router they compiled instead of evicting it.
        let limits = resolve_proxy_limits(self.db.as_ref(), deployment.org_id).await;
        let probe = super::local_runtime::probe(
            self.runtime.as_ref(),
            deployment,
            LIVENESS_PATH,
            limits.max_body_bytes,
        );
        self.verdict_for_in_process(probe).await
    }

    /// The outcome of an in-process probe, bounded by the probe timeout.
    async fn verdict_for_in_process(
        &self,
        probe: impl Future<Output = Result<Response, StatusCode>> + Send,
    ) -> Outcome {
        match tokio::time::timeout(self.probe_timeout, probe).await {
            Ok(Ok(response)) if response.status().is_success() => Outcome::Healthy,
            Ok(Ok(response)) => Outcome::Unhealthy {
                reason: format!("answered {LIVENESS_PATH} with {}", describe(response.status())),
            },
            // The shared runtime is full, so the probe never reached the
            // deployment. That is a platform condition, not a verdict.
            Ok(Err(StatusCode::TOO_MANY_REQUESTS)) => Outcome::Inconclusive,
            Ok(Err(status)) => Outcome::Unhealthy {
                reason: format!("could not be served ({})", describe(status)),
            },
            Err(_) => Outcome::Unhealthy {
                reason: format!("did not answer {LIVENESS_PATH} {}", within(self.probe_timeout)),
            },
        }
    }

    async fn probe_over_http(&self, url: &str) -> Outcome {
        let response = match self.client.get(url).send().await {
            Ok(response) => response,
            Err(err) => {
                let reason = match (err.is_timeout(), err.is_connect()) {
                    (true, _) => {
                        format!("did not answer {LIVENESS_PATH} {}", within(self.probe_timeout))
                    }
                    (false, true) => "could not be reached (connection failed)".to_string(),
                    (false, false) => {
                        "could not be reached (the health check request failed)".to_string()
                    }
                };
                return Outcome::Unhealthy { reason };
            }
        };
        let status = StatusCode::from_u16(response.status().as_u16())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = response.text().await.unwrap_or_default();
            if let Some(refusal) = quota_refusal(&body) {
                return Outcome::QuotaExhausted {
                    reason: quota_exhausted_message(&refusal),
                };
            }
        }
        if status.is_success() {
            Outcome::Healthy
        } else {
            Outcome::Unhealthy {
                reason: format!("answered {LIVENESS_PATH} with {}", describe(status)),
            }
        }
    }

    /// Record a healthy verdict. Coming back from a bad state is news for the
    /// owner, so it is written to the deployment log.
    async fn record_healthy(&self, deployment: &HostedMock, now: DateTime<Utc>) -> Result<()> {
        let pool = self.db.as_ref();
        let was = deployment.health_status();
        if !record_health(pool, deployment.id, HealthStatus::Healthy).await? {
            return Ok(());
        }
        let tracked = self.tracked.lock().await.remove(&deployment.id);
        match was {
            HealthStatus::Unhealthy => {
                let minutes = tracked
                    .filter(|run| run.situation == Situation::Unhealthy)
                    .map_or(0, |run| (now - run.since).num_minutes());
                let lasted = if minutes > 0 {
                    format!(" It had been unhealthy for {minutes} minutes.")
                } else {
                    String::new()
                };
                DeploymentLog::create(
                    pool,
                    deployment.id,
                    "info",
                    &format!(
                        "Service recovered: the mock is answering {LIVENESS_PATH} again.{lasted}"
                    ),
                    None,
                )
                .await?;
                info!("Deployment {} recovered to healthy status", deployment.id);
            }
            HealthStatus::QuotaExhausted => {
                DeploymentLog::create(
                    pool,
                    deployment.id,
                    "info",
                    "Health checks pass again: the request allowance is no longer exhausted.",
                    None,
                )
                .await?;
            }
            HealthStatus::Healthy | HealthStatus::Unknown => {}
        }
        Ok(())
    }

    /// Record an unhealthy verdict and walk the escalation ladder: the reason
    /// when the run begins, a report once it is prolonged, failure once it is
    /// fatal. Each rung is written once, so the reason is not buried.
    async fn record_unhealthy(
        &self,
        deployment: &HostedMock,
        now: DateTime<Utc>,
        reason: &str,
    ) -> Result<()> {
        let pool = self.db.as_ref();
        let continuing = deployment.health_status() == HealthStatus::Unhealthy;
        // A run already under way keeps its start time. Anything else begins now.
        let (since, reached, began) = {
            let mut tracked = self.tracked.lock().await;
            match tracked
                .get(&deployment.id)
                .filter(|run| continuing && run.situation == Situation::Unhealthy)
            {
                Some(run) => (run.since, run.rung, false),
                None => {
                    tracked.insert(
                        deployment.id,
                        Tracked {
                            situation: Situation::Unhealthy,
                            since: now,
                            rung: Rung::Noticed,
                        },
                    );
                    (now, Rung::Noticed, true)
                }
            }
        };
        if !record_health(pool, deployment.id, HealthStatus::Unhealthy).await? {
            self.tracked.lock().await.remove(&deployment.id);
            return Ok(());
        }
        if began {
            DeploymentLog::create(
                pool,
                deployment.id,
                "warning",
                &format!(
                    "Health check failing: the mock {reason}. The mock stays active for now. \
                     It is marked failed if this continues for more than {FATAL_AFTER_MINUTES} minutes."
                ),
                None,
            )
            .await?;
            return Ok(());
        }

        let minutes = (now - since).num_minutes().max(0);
        if minutes > PROLONGED_AFTER_MINUTES {
            warn!("Deployment {} has been unhealthy for {} minutes", deployment.id, minutes);
        }
        let rung = rung_for(minutes);
        if rung <= reached {
            return Ok(());
        }
        match rung {
            Rung::Failed => {
                self.fail_unhealthy(deployment, reason).await?;
                // Stop tracking: it has been escalated.
                self.tracked.lock().await.remove(&deployment.id);
            }
            Rung::Prolonged => {
                DeploymentLog::create(
                    pool,
                    deployment.id,
                    "warning",
                    &format!(
                        "Service has been unhealthy for {minutes} minutes: the mock {reason}."
                    ),
                    None,
                )
                .await?;
                if let Some(run) = self.tracked.lock().await.get_mut(&deployment.id) {
                    run.rung = Rung::Prolonged;
                }
            }
            Rung::Noticed => {}
        }
        Ok(())
    }

    /// Fail a deployment whose unhealthy run outlived [`FATAL_AFTER_MINUTES`].
    /// The reason is the status message and the final log entry.
    async fn fail_unhealthy(&self, deployment: &HostedMock, reason: &str) -> Result<()> {
        let pool = self.db.as_ref();
        let advice = "Redeploy the mock to try again.";
        // Only a deployment that is still active is failed: one its owner
        // stopped or deleted during the run keeps that state.
        let failed = sqlx::query(
            r#"
            UPDATE hosted_mocks
            SET status = $1, error_message = $2, updated_at = NOW()
            WHERE id = $3 AND status = 'active' AND deleted_at IS NULL
            "#,
        )
        .bind(DeploymentStatus::Failed.to_string())
        .bind(format!(
            "Unhealthy for more than {FATAL_AFTER_MINUTES} minutes: the mock {reason}. {advice}"
        ))
        .bind(deployment.id)
        .execute(pool)
        .await?
        .rows_affected();
        if failed == 0 {
            return Ok(());
        }
        warn!(
            "Deployment {} marked as failed: unhealthy for more than {} minutes",
            deployment.id, FATAL_AFTER_MINUTES
        );
        DeploymentLog::create(
            pool,
            deployment.id,
            "error",
            &format!(
                "Service marked as failed after being unhealthy for more than \
                 {FATAL_AFTER_MINUTES} minutes: the mock {reason}. {advice}"
            ),
            None,
        )
        .await?;
        Ok(())
    }

    /// Record a probe that a spent allowance refused. It is not evidence about
    /// the deployment, so it neither starts nor continues an unhealthy run.
    async fn record_quota_exhausted(&self, deployment: &HostedMock, reason: &str) -> Result<()> {
        let pool = self.db.as_ref();
        let was = deployment.health_status();
        if !record_health(pool, deployment.id, HealthStatus::QuotaExhausted).await? {
            return Ok(());
        }
        self.tracked.lock().await.remove(&deployment.id);
        if was != HealthStatus::QuotaExhausted {
            warn!(
                "Deployment {} probe refused by the request allowance; not a health failure",
                deployment.id
            );
            DeploymentLog::create(pool, deployment.id, "warning", reason, None).await?;
        }
        Ok(())
    }

    /// Remember a deployment that has no address a probe may be sent to, and
    /// say so once rather than on every sweep.
    async fn record_unprobeable(&self, deployment: &HostedMock, now: DateTime<Utc>) -> Result<()> {
        {
            let mut tracked = self.tracked.lock().await;
            if tracked
                .get(&deployment.id)
                .is_some_and(|run| run.situation == Situation::Unprobeable)
            {
                return Ok(());
            }
            tracked.insert(
                deployment.id,
                Tracked {
                    situation: Situation::Unprobeable,
                    since: now,
                    rung: Rung::Noticed,
                },
            );
        }
        warn!(
            "Deployment {} is not health checked: its only address ({}) is a public \
             hosted-mock route, which meters requests",
            deployment.id,
            deployment.health_check_url.as_deref().unwrap_or("none")
        );
        Ok(())
    }
}

async fn free_allowance(pool: &PgPool, org_id: Uuid) -> Option<(i64, i64)> {
    let row = sqlx::query_as::<_, (Uuid, String, i64, Option<i64>, bool, bool)>(
        "SELECT o.owner_id, o.plan, COALESCE(u.requests, 0),
                NULLIF(o.limits_json->>'requests_per_30d', '')::bigint,
                EXISTS (SELECT 1 FROM subscriptions s WHERE s.org_id = o.id),
                EXISTS (SELECT 1 FROM subscriptions s WHERE s.org_id = o.id
                        AND (s.status IN ('active', 'trialing') OR
                             (s.status = 'past_due' AND s.updated_at >= NOW() - INTERVAL '24 hours')))
         FROM organizations o
         LEFT JOIN usage_counters u ON u.org_id = o.id
           AND u.period_start = DATE_TRUNC('month', NOW() AT TIME ZONE 'UTC')::date
         WHERE o.id = $1",
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .ok()??;
    let effective_free = row.1 == "free" || (row.4 && !row.5);
    if !effective_free {
        return None;
    }
    let allowance = sqlx::query_as::<_, (i64, i64)>(
        "SELECT p.requests, p.granted_requests
         FROM free_hosted_request_periods p
         WHERE p.owner_user_id = $1
           AND p.period_start = DATE_TRUNC('month', NOW() AT TIME ZONE 'UTC')::date",
    )
    .bind(row.0)
    .fetch_optional(pool)
    .await
    .ok()?;
    match allowance {
        Some((used, granted)) if granted >= 0 && used >= granted => Some((used, granted)),
        _ if row.3.is_some_and(|limit| limit >= 0 && row.2 >= limit) => {
            let limit = row.3.unwrap_or_default();
            Some((row.2, limit))
        }
        _ => None,
    }
}

/// Where a provider-hosted deployment's liveness route can be requested
/// without metering, or `None` when it cannot (#1941).
fn liveness_address(deployment: &HostedMock) -> Option<String> {
    let stored = deployment.health_check_url.as_deref()?;
    if !is_public_hosted_route(stored) {
        return Some(stored.to_string());
    }
    // The stored address is this registry's own metered route. The provider
    // behind it can be asked directly, which is what that route would do.
    deployment
        .internal_url
        .as_deref()
        .or(deployment.deployment_url.as_deref())
        .filter(|base| !is_public_hosted_route(base))
        .map(|base| format!("{}{LIVENESS_PATH}", base.trim_end_matches('/')))
}

/// Record a probe verdict and the time of the check. Returns whether the
/// deployment was still active: one its owner stopped or deleted since the
/// sweep began is left alone.
async fn record_health(pool: &PgPool, deployment_id: Uuid, status: HealthStatus) -> Result<bool> {
    let updated = sqlx::query(
        r#"
        UPDATE hosted_mocks
        SET
            health_status = $1,
            last_health_check = NOW(),
            updated_at = NOW()
        WHERE id = $2 AND status = 'active' AND deleted_at IS NULL
        "#,
    )
    .bind(status.to_string())
    .bind(deployment_id)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(updated > 0)
}

/// A status code in the form an owner recognizes, such as
/// `HTTP 503 Service Unavailable`.
fn describe(status: StatusCode) -> String {
    // `StatusCode` prints its reason itself: "503 Service Unavailable".
    format!("HTTP {status}")
}

/// "within 5 seconds": the time a probe was given, in words.
fn within(timeout: Duration) -> String {
    let seconds = timeout.as_secs();
    if seconds == 1 {
        "within 1 second".to_string()
    } else {
        format!("within {seconds} seconds")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deployment::cloudflare::tests::deployment;
    use axum::{response::IntoResponse, routing::any, Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A pool that answers no query: any would fail, so a verdict reached with
    /// it never depended on the database.
    fn unreachable_pool() -> Arc<PgPool> {
        Arc::new(PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap())
    }

    fn worker(timeout: Duration) -> HealthCheckWorker {
        HealthCheckWorker {
            db: unreachable_pool(),
            runtime: unreachable_pool(),
            client: reqwest::Client::builder().timeout(timeout).build().unwrap(),
            probe_timeout: timeout,
            tracked: Mutex::new(HashMap::new()),
        }
    }

    fn locally_hosted() -> HostedMock {
        let mut local = deployment(&["http"], json!({ "hosting_backend": "multitenant" }));
        // The public route the probe used to be sent to. Nothing listens there.
        local.deployment_url = Some("https://api.mockforge.dev/mocks/o/s".into());
        local.health_check_url = Some("https://api.mockforge.dev/mocks/o/s/health/live".into());
        local
    }

    fn route(index: i32) -> String {
        format!("/r{index}")
    }

    /// A local server that answers every request, whatever its path, with
    /// `status` and `body`, and counts the requests it receives.
    async fn liveness_stub(
        status: StatusCode,
        body: serde_json::Value,
    ) -> (String, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        let router = Router::new().fallback(any(move || {
            let seen = seen.clone();
            let body = body.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                (status, Json(body)).into_response()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (base, hits)
    }

    #[tokio::test]
    async fn a_locally_hosted_mock_is_probed_in_process_and_never_over_http() {
        // A stub on the public route's shape would be requested by an HTTP probe.
        let (base, hits) = liveness_stub(StatusCode::OK, json!({ "status": "healthy" })).await;
        let mut local = locally_hosted();
        local.health_check_url = Some(format!("{base}/mocks/o/s/health/live"));
        let worker = worker(Duration::from_secs(5));

        assert_eq!(worker.probe_local_runtime(&local).await, Outcome::Healthy);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "the probe went over HTTP");
    }

    #[tokio::test]
    async fn an_in_process_probe_reports_what_the_deployment_answered() {
        let worker = worker(Duration::from_secs(5));

        // A deployment may define its own liveness route. Its answer stands.
        let mut failing = locally_hosted();
        failing.config_json = json!({ "routes": [
            { "path": "/health/live", "method": "GET", "response": { "status": 503, "body": { "detail": "starting" } } }
        ] });
        assert_eq!(
            worker.probe_local_runtime(&failing).await,
            Outcome::Unhealthy {
                reason: "answered /health/live with HTTP 503 Service Unavailable".to_string()
            }
        );

        // A configuration the runtime refuses cannot serve customers either:
        // one route more than the shared runtime accepts.
        let mut unservable = locally_hosted();
        let routes: Vec<serde_json::Value> = (0..257)
            .map(|index| {
                json!({ "path": route(index), "method": "GET", "response": { "status": 200 } })
            })
            .collect();
        unservable.config_json = json!({ "routes": routes });
        assert_eq!(
            worker.probe_local_runtime(&unservable).await,
            Outcome::Unhealthy {
                reason: "could not be served (HTTP 503 Service Unavailable)".to_string()
            }
        );
    }

    #[tokio::test]
    async fn an_in_process_probe_that_never_answers_is_unhealthy_and_a_full_runtime_is_no_verdict()
    {
        let worker = worker(Duration::from_secs(1));
        assert_eq!(
            worker.verdict_for_in_process(std::future::pending()).await,
            Outcome::Unhealthy {
                reason: "did not answer /health/live within 1 second".to_string()
            }
        );
        assert_eq!(
            worker
                .verdict_for_in_process(std::future::ready(Err(StatusCode::TOO_MANY_REQUESTS)))
                .await,
            Outcome::Inconclusive
        );
        assert_eq!(
            worker
                .verdict_for_in_process(std::future::ready(Err(StatusCode::GATEWAY_TIMEOUT)))
                .await,
            Outcome::Unhealthy {
                reason: "could not be served (HTTP 504 Gateway Timeout)".to_string()
            }
        );
    }

    #[tokio::test]
    async fn a_provider_hosted_mock_is_probed_at_its_own_address() {
        let (base, hits) = liveness_stub(StatusCode::OK, json!({ "status": "ok" })).await;
        let mut external = deployment(&["http"], json!({ "hosting_backend": "flyio" }));
        external.health_check_url = Some(format!("{base}/health/live"));
        assert_eq!(worker(Duration::from_secs(5)).probe(&external).await, Outcome::Healthy);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_public_hosted_route_is_never_requested() {
        let (base, hits) = liveness_stub(StatusCode::OK, json!({})).await;
        let worker = worker(Duration::from_secs(5));

        // A row whose recorded address is the registry's metered route, with
        // nothing behind it that can be asked directly.
        let mut metered = deployment(&["http"], json!({ "hosting_backend": "flyio" }));
        metered.health_check_url = Some(format!("{base}/mocks/o/s/health/live"));
        assert_eq!(worker.probe(&metered).await, Outcome::Unprobeable);

        // A provider-hosted row with no address to probe.
        let mut missing = deployment(&["http"], json!({ "hosting_backend": "flyio" }));
        missing.health_check_url = None;
        assert_eq!(worker.probe(&missing).await, Outcome::Unprobeable);
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // The same recorded address, but the provider behind it is on file:
        // the provider is asked, not the route.
        let mut behind = metered.clone();
        behind.internal_url = Some(format!("{base}/machine/"));
        assert_eq!(worker.probe(&behind).await, Outcome::Healthy);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // A public address on file is not an address either.
        behind.internal_url = None;
        behind.deployment_url = Some(format!("{base}/mocks/o/s"));
        assert_eq!(worker.probe(&behind).await, Outcome::Unprobeable);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_unreachable_provider_hosted_mock_is_unhealthy_with_a_reason() {
        let worker = worker(Duration::from_secs(1));
        // Port 1 on loopback refuses connections.
        let mut external = deployment(&["http"], json!({ "hosting_backend": "flyio" }));
        external.health_check_url = Some("http://127.0.0.1:1/health/live".to_string());
        assert_eq!(
            worker.probe(&external).await,
            Outcome::Unhealthy {
                reason: "could not be reached (connection failed)".to_string()
            }
        );

        // A server that accepts each connection and never answers it.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled = format!("http://{}/health/live", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((connection, _)) = listener.accept().await {
                // Kept, and never answered. Dropping it would end the
                // request with a closed connection, not a timeout.
                held.push(connection);
            }
        });
        external.health_check_url = Some(stalled);
        assert_eq!(
            worker.probe(&external).await,
            Outcome::Unhealthy {
                reason: "did not answer /health/live within 1 second".to_string()
            }
        );
    }

    #[tokio::test]
    async fn an_unhealthy_answer_names_the_status() {
        let (base, _) =
            liveness_stub(StatusCode::SERVICE_UNAVAILABLE, json!({ "detail": "no upstream" }))
                .await;
        let mut external = deployment(&["http"], json!({ "hosting_backend": "flyio" }));
        external.health_check_url = Some(format!("{base}/health/live"));
        assert_eq!(
            worker(Duration::from_secs(5)).probe(&external).await,
            Outcome::Unhealthy {
                reason: "answered /health/live with HTTP 503 Service Unavailable".to_string()
            }
        );
    }

    #[tokio::test]
    async fn a_quota_refusal_is_not_read_as_unhealthy() {
        let refusal = crate::error::ApiError::UsageLimitExceeded {
            limit_type: "requests".to_string(),
            current: 10_000,
            max: 10_000,
            period: "2026-12".to_string(),
        }
        .into_response();
        let body = axum::body::to_bytes(refusal.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        // The platform's own 429 is what the worker must recognize, so that
        // is what the provider behind the route answers with.
        let (base, _) = liveness_stub(StatusCode::TOO_MANY_REQUESTS, body).await;
        let mut external = deployment(&["http"], json!({ "hosting_backend": "flyio" }));
        external.health_check_url = Some(format!("{base}/health/live"));
        assert_eq!(
            worker(Duration::from_secs(5)).probe(&external).await,
            Outcome::QuotaExhausted {
                reason: "Requests to this mock are refused with HTTP 429 because the organization's \
                         request allowance for this period is used up (10000 of 10000 requests used). \
                         This is an allowance limit, not a health failure: the mock is not marked \
                         unhealthy or failed. It answers again once the allowance resets or the \
                         plan is upgraded."
                    .to_string()
            }
        );
    }

    #[tokio::test]
    async fn a_plain_429_from_the_deployment_is_still_unhealthy() {
        // A deployment's own 429 (or a provider's rate limit) is an answer,
        // and not a healthy one.
        let (base, _) =
            liveness_stub(StatusCode::TOO_MANY_REQUESTS, json!({ "error": "slow_down" })).await;
        let mut external = deployment(&["http"], json!({ "hosting_backend": "flyio" }));
        external.health_check_url = Some(format!("{base}/health/live"));
        assert_eq!(
            worker(Duration::from_secs(5)).probe(&external).await,
            Outcome::Unhealthy {
                reason: "answered /health/live with HTTP 429 Too Many Requests".to_string()
            }
        );
    }

    #[test]
    fn a_quota_refusal_is_recognized_from_the_platforms_error_code() {
        assert_eq!(
            quota_refusal(
                r#"{"error":"usage_limit_exceeded","error_code":"USAGE_LIMIT_EXCEEDED","current":7,"max":5}"#
            ),
            Some(QuotaRefusal {
                current: Some(7),
                max: Some(5)
            })
        );
        // The Cloudflare edge refuses without counts.
        assert_eq!(
            quota_refusal(r#"{"error":"usage_limit_exceeded"}"#),
            Some(QuotaRefusal {
                current: None,
                max: None
            })
        );
        for other in [
            r#"{"error":"slow_down"}"#,
            r#"{"error_code":"RATE_LIMITED"}"#,
            "too many requests",
            "",
        ] {
            assert_eq!(quota_refusal(other), None, "{other}");
        }
    }

    #[test]
    fn an_unhealthy_run_escalates_on_the_minute_boundaries() {
        assert_eq!(rung_for(0), Rung::Noticed);
        assert_eq!(rung_for(5), Rung::Noticed);
        assert_eq!(rung_for(6), Rung::Prolonged);
        assert_eq!(rung_for(15), Rung::Prolonged);
        assert_eq!(rung_for(16), Rung::Failed);
        // A sweep that was late jumps straight to the rung it belongs to.
        assert_eq!(rung_for(600), Rung::Failed);
    }
}
