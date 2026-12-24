//! Deployment orchestrator service
//!
//! Listens for deployment requests and manages the lifecycle of hosted mock services

use anyhow::{Context, Result};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::time::{interval, Duration};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::deployment::cloudflare::{self, CloudflareMocks};
use crate::deployment::fly_services::fly_services;
use crate::deployment::flyio::{
    FlyioCheck, FlyioClient, FlyioMachine, FlyioMachineConfig, FlyioRegistryAuth,
};
use crate::deployment::machine_config::hosted_mock_runtime_env;
use crate::models::{DeploymentLog, DeploymentStatus, HostedMock, HostedMockPlugin};

/// Default OCI image for plugin-disabled hosted-mocks. Same as the
/// existing main mockforge image — preserves prior behavior.
const DEFAULT_BASE_IMAGE: &str = "ghcr.io/saasy-solutions/mockforge:latest";

/// Runtime capabilities exposed by the registry deployment configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostedMockCapabilities {
    pub paid: bool,
    pub plugins: bool,
    pub protocols_beyond_http: bool,
    /// Fly is configured but `MOCKFORGE_FLY_DEPLOYS=disabled` (#1995): Fly-only
    /// protocols are unavailable because new machines are turned off.
    pub fly_deploys_disabled: bool,
}

impl HostedMockCapabilities {
    pub fn from_env() -> Self {
        let fly_usable = fly_usable();
        let fly_deploys = super::fly_capacity::deploys_enabled();
        let plugins = env_nonempty("MOCKFORGE_CLOUD_PLUGINS_IMAGE");
        Self {
            // Paid HTTP mocks always have the multitenant router as a backend.
            paid: true,
            plugins,
            protocols_beyond_http: fly_usable && fly_deploys,
            fly_deploys_disabled: fly_usable && !fly_deploys,
        }
    }
}

#[cfg(test)]
pub(crate) mod hosted_mock_capability_tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    /// Held by every unit test that changes the Fly or Cloudflare env vars.
    pub(crate) static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    pub(crate) struct EnvGuard(Vec<(&'static str, Option<String>)>);
    impl EnvGuard {
        pub(crate) fn new(names: &[&'static str]) -> Self {
            Self(names.iter().map(|name| (*name, std::env::var(name).ok())).collect())
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (name, value) in &self.0 {
                if let Some(value) = value {
                    std::env::set_var(name, value);
                } else {
                    std::env::remove_var(name);
                }
            }
        }
    }

    #[test]
    fn capabilities_require_complete_nonempty_backend_configuration() {
        let _lock = ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::new(&[
            "FLYIO_API_TOKEN",
            "FLYIO_ORG_SLUG",
            "MOCKFORGE_CF_MOCKS_URL",
            "MOCKFORGE_CF_MOCKS_EDGE_TOKEN",
            "MOCKFORGE_CLOUD_PLUGINS_IMAGE",
            super::super::fly_capacity::DEPLOYS_ENV,
        ]);
        for name in [
            "FLYIO_API_TOKEN",
            "FLYIO_ORG_SLUG",
            "MOCKFORGE_CF_MOCKS_URL",
            "MOCKFORGE_CF_MOCKS_EDGE_TOKEN",
            "MOCKFORGE_CLOUD_PLUGINS_IMAGE",
            super::super::fly_capacity::DEPLOYS_ENV,
        ] {
            std::env::remove_var(name);
        }
        assert_eq!(
            HostedMockCapabilities::from_env(),
            HostedMockCapabilities {
                paid: true,
                plugins: false,
                protocols_beyond_http: false,
                fly_deploys_disabled: false,
            }
        );
        std::env::set_var("FLYIO_API_TOKEN", "token");
        assert!(HostedMockCapabilities::from_env().paid);
        std::env::set_var("FLYIO_ORG_SLUG", "org");
        let capabilities = HostedMockCapabilities::from_env();
        assert!(capabilities.paid && capabilities.protocols_beyond_http);
        std::env::set_var("MOCKFORGE_CLOUD_PLUGINS_IMAGE", "   ");
        assert!(!HostedMockCapabilities::from_env().plugins);
        std::env::set_var("MOCKFORGE_CLOUD_PLUGINS_IMAGE", "image@sha256:abc");
        assert!(HostedMockCapabilities::from_env().plugins);
    }

    #[test]
    fn fly_deploys_disabled_reports_fly_only_protocols_unavailable() {
        use crate::deployment::fly_capacity::{will_run_on_fly, DEPLOYS_ENV};
        use crate::models::{Plan, Protocol};
        let _lock = ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::new(&[
            "FLYIO_API_TOKEN",
            "FLYIO_ORG_SLUG",
            "MOCKFORGE_CF_MOCKS_URL",
            "MOCKFORGE_CF_MOCKS_EDGE_TOKEN",
            DEPLOYS_ENV,
        ]);
        std::env::remove_var("MOCKFORGE_CF_MOCKS_URL");
        std::env::remove_var("MOCKFORGE_CF_MOCKS_EDGE_TOKEN");
        std::env::set_var("FLYIO_API_TOKEN", "token");
        std::env::set_var("FLYIO_ORG_SLUG", "org");
        let grpc = [Protocol::Http, Protocol::Grpc];
        let http = [Protocol::Http];

        for enabled in ["enabled", " Enabled "] {
            std::env::set_var(DEPLOYS_ENV, enabled);
            let capabilities = HostedMockCapabilities::from_env();
            assert!(capabilities.protocols_beyond_http);
            assert!(!capabilities.fly_deploys_disabled);
            assert!(will_run_on_fly(Plan::Pro, &grpc));
        }
        std::env::remove_var(DEPLOYS_ENV);
        assert!(HostedMockCapabilities::from_env().protocols_beyond_http, "default is enabled");

        // Unknown values fail closed.
        for disabled in ["disabled", "DISABLED", "off", "false", "0", "enable"] {
            std::env::set_var(DEPLOYS_ENV, disabled);
            let capabilities = HostedMockCapabilities::from_env();
            assert!(!capabilities.protocols_beyond_http, "{disabled}");
            assert!(capabilities.fly_deploys_disabled, "{disabled}");
            // No new mock is placed on Fly; HTTP-only goes to the shared
            // runtime exactly as it does without a token.
            assert!(!will_run_on_fly(Plan::Pro, &grpc), "{disabled}");
            assert!(!will_run_on_fly(Plan::Pro, &http), "{disabled}");
        }

        // The deployer and its cleanup loop keep their Fly client.
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _runtime = runtime.enter();
        let pool = sqlx::PgPool::connect_lazy("postgres://nobody@127.0.0.1:1/none").unwrap();
        assert!(DeploymentOrchestrator::from_env(Arc::new(pool)).flyio_client.is_some());

        // Without a token the switch is moot: Fly is simply absent.
        std::env::remove_var("FLYIO_API_TOKEN");
        std::env::set_var(DEPLOYS_ENV, "disabled");
        let capabilities = HostedMockCapabilities::from_env();
        assert!(!capabilities.protocols_beyond_http);
        assert!(!capabilities.fly_deploys_disabled);
    }

    #[test]
    fn multitenant_url_base_defaults_and_trims_override() {
        let _lock = ENV_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _guard = EnvGuard::new(&["MOCKFORGE_MULTITENANT_BASE_URL"]);
        std::env::remove_var("MOCKFORGE_MULTITENANT_BASE_URL");
        assert_eq!(multitenant_base_url(), "https://api.mockforge.dev");
        std::env::set_var("MOCKFORGE_MULTITENANT_BASE_URL", "https://registry.example///");
        assert_eq!(multitenant_base_url(), "https://registry.example");
    }
}

fn env_nonempty(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| !value.trim().is_empty())
}

pub(crate) fn fly_usable() -> bool {
    env_nonempty("FLYIO_API_TOKEN") && env_nonempty("FLYIO_ORG_SLUG")
}

fn multitenant_base_url() -> String {
    std::env::var("MOCKFORGE_MULTITENANT_BASE_URL")
        .unwrap_or_else(|_| "https://api.mockforge.dev".to_string())
        .trim_end_matches('/')
        .to_string()
}

/// Pick the right OCI image for a deployment based on whether
/// any plugins are attached. Reads:
///
/// - `MOCKFORGE_CLOUD_PLUGINS_IMAGE` — required plugin-enabled image
/// - `MOCKFORGE_DOCKER_IMAGE` — overrides the default base image
///
/// Pairs with [`crate::deployment::flyio::FlyioGuest::for_hosted_mock`]
/// so the orchestrator picks both the right image AND the right
/// machine size for the deployment's tier.
async fn resolve_image_for_deployment(pool: &PgPool, deployment_id: Uuid) -> String {
    let plugins_attached = match HostedMockPlugin::count_active_by_deployment(pool, deployment_id)
        .await
    {
        Ok(count) => count > 0,
        Err(err) => {
            // A query failure shouldn't block deploy. Fall back to
            // the base image — the deploy proceeds without plugin
            // support, and the next attach call surfaces the
            // failure on the control-plane API.
            warn!(
                error = %err,
                deployment_id = %deployment_id,
                "could not count attached plugins for image selection; falling back to base image"
            );
            false
        }
    };

    if plugins_attached {
        std::env::var("MOCKFORGE_CLOUD_PLUGINS_IMAGE")
            .ok()
            .filter(|image| !image.trim().is_empty())
            .unwrap_or_default()
    } else {
        std::env::var("MOCKFORGE_DOCKER_IMAGE").unwrap_or_else(|_| DEFAULT_BASE_IMAGE.to_string())
    }
}

/// Deployment orchestrator that manages hosted mock deployments
pub struct DeploymentOrchestrator {
    db: Arc<PgPool>,
    flyio_client: Option<FlyioClient>,
    flyio_org_slug: Option<String>,
    storage: Option<crate::storage::PluginStorage>,
    cloudflare: Option<CloudflareMocks>,
}

fn has_external_backend_intent(deployment: &HostedMock) -> bool {
    !super::local_runtime::is_local(deployment)
        && (["hosting_backend", "backend"].iter().any(|key| {
            matches!(
                deployment.metadata_json.get(*key).and_then(|value| value.as_str()),
                Some("flyio" | "cloudflare")
            )
        }) || deployment
            .metadata_json
            .get("flyio_machine_id")
            .and_then(|value| value.as_str())
            .is_some())
}

/// Whether a shared-runtime deploy loads the spec from its source again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpecRefresh {
    /// Load the spec from its URL or upload and replace the snapshot.
    Fetch,
    /// Serve the snapshot already deployed when it matches the configured
    /// source. A change that leaves the spec alone (such as `enforce_auth`)
    /// must not fail on an unreachable URL or pick up an edited document.
    KeepCurrentSnapshot,
}

impl SpecRefresh {
    pub(crate) fn fetches(self, deployment: &HostedMock) -> bool {
        deployment.openapi_spec_url.is_some()
            && !(self == Self::KeepCurrentSnapshot
                && super::spec_source::snapshot_is_current(deployment))
    }
}

impl DeploymentOrchestrator {
    pub fn new(
        db: Arc<PgPool>,
        flyio_token: Option<String>,
        flyio_org_slug: Option<String>,
    ) -> Self {
        let fly_usable = flyio_token.as_deref().is_some_and(|value| !value.trim().is_empty())
            && flyio_org_slug.as_deref().is_some_and(|value| !value.trim().is_empty());
        let (flyio_client, flyio_org_slug) = if fly_usable {
            (flyio_token.map(FlyioClient::new), flyio_org_slug)
        } else {
            (None, None)
        };

        Self {
            db,
            flyio_client,
            flyio_org_slug,
            storage: None,
            cloudflare: CloudflareMocks::from_env(),
        }
    }

    /// Orchestrator configured from the environment: Fly from
    /// `FLYIO_API_TOKEN`/`FLYIO_ORG_SLUG`, Cloudflare Containers from
    /// `MOCKFORGE_CF_MOCKS_URL`/`MOCKFORGE_CF_MOCKS_EDGE_TOKEN`.
    pub fn from_env(db: Arc<PgPool>) -> Self {
        if let Ok(image) = std::env::var("MOCKFORGE_CLOUD_PLUGINS_IMAGE") {
            if !image.trim().is_empty() && !image.contains("@sha256:") {
                warn!("MOCKFORGE_CLOUD_PLUGINS_IMAGE is not pinned by digest; deployments may not be reproducible");
            }
        }
        Self::new(db, std::env::var("FLYIO_API_TOKEN").ok(), std::env::var("FLYIO_ORG_SLUG").ok())
    }

    /// The Cloudflare backend, when configured and the deployment qualifies.
    async fn cloudflare_for(&self, deployment: &HostedMock) -> Option<&CloudflareMocks> {
        cloudflare::require_paid_plan(self.db.as_ref(), deployment.org_id).await.ok()?;
        let cf = self.cloudflare.as_ref()?;
        let plugins = HostedMockPlugin::count_active_by_deployment(self.db.as_ref(), deployment.id)
            .await
            .map(|n| n > 0)
            // Plugins need the cloud-plugins image; if we cannot tell, use Fly.
            .unwrap_or(true);
        cloudflare::runs_on_cloudflare(deployment, plugins).then_some(cf)
    }

    /// Use tenant-scoped upload storage for local OpenAPI mocks.
    pub fn with_storage(mut self, storage: crate::storage::PluginStorage) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Start the orchestrator background task
    pub fn start(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            // Slow provider cleanup must not block new deployment polling.
            // Both loops belong to this task, so aborting it cancels both
            // futures instead of leaving an orphan cleanup task running.
            let cleanup = async {
                let mut interval = interval(Duration::from_secs(10));
                loop {
                    interval.tick().await;
                    if let Err(e) = self.reconcile_downgraded_backends().await {
                        error!("Error reconciling downgraded hosting: {}", e);
                    }
                    if let Err(e) = self.process_requested_deletions().await {
                        error!("Error reconciling requested deletions: {}", e);
                    }
                }
            };
            let provisioning = async {
                let mut interval = interval(Duration::from_secs(10));
                loop {
                    interval.tick().await;
                    if let Err(e) = self.process_pending_deployments().await {
                        error!("Error processing pending deployments: {}", e);
                    }
                }
            };
            tokio::join!(cleanup, provisioning);
        })
    }

    /// Stop externally reachable paid backends after a subscription downgrade.
    /// Failed confirmations retain status/capacity and are retried next poll.
    async fn reconcile_downgraded_backends(&self) -> Result<()> {
        let deployments = sqlx::query_as::<_, HostedMock>("SELECT * FROM hosted_mocks WHERE deleted_at IS NULL AND deletion_requested_at IS NULL AND capacity_reserved AND (metadata_json->>'hosting_backend' IN ('flyio','cloudflare') OR metadata_json->>'backend' IN ('flyio','cloudflare') OR metadata_json ? 'flyio_machine_id') ORDER BY updated_at ASC")
            .fetch_all(self.db.as_ref()).await?;
        for deployment in deployments {
            if let Err(error) = self.stop_downgraded_backend(&deployment).await {
                warn!(deployment_id = %deployment.id, %error, "Downgraded backend stop remains unconfirmed");
            }
        }
        Ok(())
    }

    async fn stop_downgraded_backend(&self, deployment: &HostedMock) -> Result<()> {
        if !has_external_backend_intent(deployment) {
            return Ok(());
        }
        let pool = self.db.as_ref();
        let mut lifecycle = crate::handlers::hosted_capacity::LifecycleGuard::acquire(
            pool,
            deployment.org_id,
            deployment.id,
        )
        .await?;
        let Some(current) = lifecycle.find().await? else {
            return Ok(());
        };
        lifecycle.ensure_not_deleting().await?;
        let reserved: bool = sqlx::query_scalar(
            "SELECT capacity_reserved FROM hosted_mocks WHERE id=$1 AND org_id=$2",
        )
        .bind(current.id)
        .bind(current.org_id)
        .fetch_one(pool)
        .await?;
        // Display status is owner-editable and cannot prove provider shutdown.
        if !reserved || !has_external_backend_intent(&current) {
            return Ok(());
        }
        let org = crate::models::Organization::find_by_id(pool, current.org_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Organization not found"))?;
        let subscription = crate::models::Subscription::find_by_org(pool, current.org_id).await?;
        if crate::handlers::entitlements::resolve_org_plan(
            &org,
            subscription.as_ref(),
            chrono::Utc::now(),
        ) != crate::models::Plan::Free
        {
            return Ok(());
        }
        if cloudflare::is_cloudflare(&current) {
            self.cloudflare
                .as_ref()
                .ok_or_else(|| {
                    anyhow::anyhow!("Cloudflare is not configured; cannot confirm stop")
                })?
                .destroy(&current)
                .await?;
        } else {
            let fly = self
                .flyio_client
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Fly is not configured; cannot confirm stop"))?;
            let app = current.fly_app_name();
            if let Some(machine) =
                current.metadata_json.get("flyio_machine_id").and_then(|v| v.as_str())
            {
                fly.stop_machine_confirmed(&app, machine).await?;
            } else {
                // A timed-out create may have produced machines without returning IDs.
                for machine in fly.list_machines(&app).await? {
                    fly.stop_machine_confirmed(&app, &machine.id).await?;
                }
            }
        }
        HostedMock::update_status(pool, current.id, DeploymentStatus::Stopped, Some("Paid hosting paused after subscription downgrade; create a local Free mock or restore your subscription")).await?;
        Ok(())
    }

    /// Retry only durable, authorized deletion intents, including legacy
    /// soft-deleted rows whose resources were never confirmed absent.
    async fn process_requested_deletions(&self) -> Result<()> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM hosted_mocks WHERE (capacity_reserved OR deleted_at IS NULL) AND deletion_requested_at IS NOT NULL ORDER BY updated_at ASC LIMIT 10",
        )
        .fetch_all(self.db.as_ref())
        .await?;
        for id in ids {
            if let Err(error) = self.cleanup_deployment(id, false).await {
                warn!("Cleanup remains unconfirmed for {}: {}", id, error);
            }
        }
        Ok(())
    }

    /// Process pending deployments
    async fn process_pending_deployments(&self) -> Result<()> {
        let pool = self.db.as_ref();

        // Find new deployments (pending/deploying that haven't been deployed yet).
        // Exclude deployments that already have a deployment_url — those are
        // redeployments handled directly by the redeploy handler.
        let deployments = sqlx::query_as::<_, HostedMock>(
            r#"
            SELECT * FROM hosted_mocks
            WHERE status IN ('pending', 'deploying')
            AND deployment_url IS NULL
            AND deleted_at IS NULL
            AND deletion_requested_at IS NULL
            ORDER BY created_at ASC
            LIMIT 10
            "#,
        )
        .fetch_all(pool)
        .await
        .context("Failed to fetch pending deployments")?;

        for deployment in deployments {
            if let Err(e) = self.deploy(&deployment).await {
                // Log the full error chain for debugging
                let error_msg = format!("{:#}", e);
                error!("Failed to deploy {}: {}", deployment.id, error_msg);

                // Update status to failed
                let _ = HostedMock::update_status(
                    pool,
                    deployment.id,
                    DeploymentStatus::Failed,
                    Some(&format!("Deployment failed: {}", error_msg)),
                )
                .await;

                // Log error
                let _ = DeploymentLog::create(
                    pool,
                    deployment.id,
                    "error",
                    &format!("Deployment failed: {}", error_msg),
                    None,
                )
                .await;
            }
        }

        Ok(())
    }

    /// Deploy a mock service
    async fn deploy(&self, deployment: &HostedMock) -> Result<()> {
        info!("Deploying mock service: {} ({})", deployment.name, deployment.id);

        let pool = self.db.as_ref();

        let mut lifecycle = match crate::handlers::hosted_capacity::LifecycleGuard::acquire(
            pool,
            deployment.org_id,
            deployment.id,
        )
        .await
        {
            Ok(guard) => guard,
            Err(crate::error::ApiError::Conflict(_)) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let Some(current) = lifecycle.find().await? else {
            return Ok(());
        };
        if lifecycle.deletion_requested().await? {
            return Ok(());
        }
        if !matches!(current.status(), DeploymentStatus::Pending | DeploymentStatus::Deploying)
            || current.deployment_url.is_some()
        {
            return Ok(());
        }
        let deployment = &current;

        // Update status to deploying
        HostedMock::update_status(pool, deployment.id, DeploymentStatus::Deploying, None)
            .await
            .context("Failed to update deployment status")?;

        DeploymentLog::create(pool, deployment.id, "info", "Starting deployment", None)
            .await
            .context("Failed to create deployment log")?;

        // Record the selected backend before the first provider request. A
        // missing machine ID after a timeout must not imply a local deployment.
        let org = crate::models::Organization::find_by_id(pool, deployment.org_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Organization not found"))?;
        let subscription =
            crate::models::Subscription::find_by_org(pool, deployment.org_id).await?;
        let plan = crate::handlers::entitlements::resolve_org_plan(
            &org,
            subscription.as_ref(),
            chrono::Utc::now(),
        );
        // Free mocks have no externally reachable backend that bypasses the
        // registry's hard request cap. Paid isolated hosting is unchanged.
        // Free deployments never reach a configured provider.
        let cf = if plan == crate::models::Plan::Free {
            None
        } else {
            self.cloudflare_for(deployment).await
        };
        // With Fly deploys disabled (#1995) a new mock is placed as if Fly were
        // not configured; the client stays for managing existing machines.
        let fly = self.flyio_client.as_ref().filter(|_| {
            plan != crate::models::Plan::Free && super::fly_capacity::deploys_enabled()
        });
        let backend = if cf.is_some() {
            "cloudflare"
        } else {
            fly.map_or("multitenant", |_| "flyio")
        };
        // A Fly machine passes the platform bounds (#1985) under the same lock
        // creation uses, even when creation predicted another backend or the
        // spend stop was set since. Other backends release any Fly admission.
        if fly.is_some() && cf.is_none() {
            super::fly_capacity::admit_provision(pool, deployment).await?;
        }
        sqlx::query("UPDATE hosted_mocks SET metadata_json = (CASE WHEN $2::text = 'flyio' THEN COALESCE(metadata_json, '{}'::jsonb) ELSE COALESCE(metadata_json, '{}'::jsonb) - $4::text END) || jsonb_build_object('hosting_backend', $2::text, 'backend', $2::text) WHERE id = $1 AND org_id = $3")
            .bind(deployment.id).bind(backend).bind(deployment.org_id).bind(super::fly_capacity::ADMITTED_KEY).execute(pool).await?;
        if let Some(cf) = cf {
            self.deploy_to_cloudflare(cf, deployment).await?;
        } else if let Some(fly) = fly {
            let mut machine_requested = false;
            if let Err(error) = self.deploy_to_flyio(fly, deployment, &mut machine_requested).await
            {
                if !machine_requested {
                    self.release_fly_slot_unless_machine(fly, deployment).await;
                }
                return Err(error);
            }
        } else {
            // Fallback: use multitenant router (single process routing)
            self.deploy_to_multitenant_router(deployment).await?;
        }

        // Update status to active
        HostedMock::update_status(pool, deployment.id, DeploymentStatus::Active, None)
            .await
            .context("Failed to update deployment status")?;

        DeploymentLog::create(
            pool,
            deployment.id,
            "info",
            "Deployment completed successfully",
            None,
        )
        .await
        .context("Failed to create deployment log")?;

        info!("Successfully deployed mock service: {}", deployment.id);

        Ok(())
    }

    /// Redeploy on the backend the deployment already uses. Fly deployments
    /// stay on Fly; a Cloudflare deployment that gained a raw-TCP protocol
    /// moves to Fly and its container is stopped.
    pub(crate) async fn redeploy_on_backend(&self, deployment: &HostedMock) -> Result<()> {
        self.redeploy_on_backend_with(deployment, SpecRefresh::Fetch).await
    }

    /// [`Self::redeploy_on_backend`], choosing whether the shared runtime
    /// fetches the spec again. Isolated backends load the spec themselves.
    pub(crate) async fn redeploy_on_backend_with(
        &self,
        deployment: &HostedMock,
        spec: SpecRefresh,
    ) -> Result<()> {
        if super::local_runtime::is_local(deployment) {
            return self.deploy_to_multitenant_router_with(deployment, spec).await;
        }
        if !super::local_runtime::is_local(deployment) {
            cloudflare::require_paid_plan(self.db.as_ref(), deployment.org_id).await?;
        }
        if !cloudflare::is_cloudflare(deployment) {
            return match self.flyio_client {
                Some(ref flyio_client) => self.redeploy_to_flyio(flyio_client, deployment).await,
                None => self.deploy_to_multitenant_router_with(deployment, spec).await,
            };
        }
        if let Some(cf) = self.cloudflare_for(deployment).await {
            return self.deploy_to_cloudflare(cf, deployment).await;
        }
        let flyio_client = self.flyio_client.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "deployment needs a protocol Cloudflare cannot serve and Fly is not configured"
            )
        })?;
        let cf = self.cloudflare.as_ref().ok_or_else(|| {
            anyhow::anyhow!("Cloudflare is not configured; cannot confirm migration cleanup")
        })?;
        // Moving to Fly creates a new machine: admit it before the Cloudflare
        // container is destroyed, so a refusal leaves the mock serving.
        super::fly_capacity::admit_provision(self.db.as_ref(), deployment).await?;
        let moved = async {
            cf.destroy(deployment).await?;
            // Persist the new provider before provisioning: a timeout must leave
            // cleanup targeting Fly, without an orphaned Cloudflare container.
            sqlx::query("UPDATE hosted_mocks SET metadata_json = COALESCE(metadata_json, '{}'::jsonb) || '{\"backend\":\"flyio\",\"hosting_backend\":\"flyio\"}'::jsonb WHERE id=$1 AND org_id=$2")
                .bind(deployment.id).bind(deployment.org_id).execute(self.db.as_ref()).await?;
            anyhow::Ok(())
        }
        .await;
        if let Err(error) = moved {
            // No Fly call was made: the admitted slot holds no machine.
            if let Err(release) =
                super::fly_capacity::release_slot(self.db.as_ref(), deployment).await
            {
                warn!(deployment_id = %deployment.id, error = %release, "could not release the Fly slot of a failed move");
            }
            return Err(error);
        }
        let mut machine_requested = false;
        if let Err(error) =
            self.deploy_to_flyio(flyio_client, deployment, &mut machine_requested).await
        {
            if !machine_requested {
                self.release_fly_slot_unless_machine(flyio_client, deployment).await;
            }
            return Err(error);
        }
        Ok(())
    }

    /// After a Fly deploy failed before it asked Fly for a machine, release
    /// the row's platform Fly slot when Fly confirms it holds no machine: no
    /// machine ID was recorded, and the app does not exist or lists no live
    /// machine (an earlier attempt may have left one). A failure at or after
    /// the machine request keeps the slot, since Fly may have created the
    /// machine after all; anything less certain keeps it too, so the ceiling
    /// overcounts rather than undercounts.
    async fn release_fly_slot_unless_machine(&self, client: &FlyioClient, deployment: &HostedMock) {
        let pool = self.db.as_ref();
        let recorded: Result<Option<bool>, sqlx::Error> = sqlx::query_scalar(
            "SELECT COALESCE(metadata_json ? 'flyio_machine_id', FALSE) FROM hosted_mocks WHERE id = $1 AND org_id = $2",
        )
        .bind(deployment.id)
        .bind(deployment.org_id)
        .fetch_optional(pool)
        .await;
        if !matches!(recorded, Ok(Some(false))) {
            return;
        }
        let app_name = deployment.fly_app_name();
        let absent = match client.find_app(&app_name).await {
            Ok(None) => true,
            Ok(Some(_)) => client
                .list_machines(&app_name)
                .await
                .is_ok_and(|machines| !machines.iter().any(FlyioMachine::is_live)),
            Err(_) => false,
        };
        if !absent {
            warn!(deployment_id = %deployment.id, "failed Fly deploy keeps its Fly slot: Fly did not confirm the app holds no machine");
            return;
        }
        if let Err(error) = super::fly_capacity::release_slot(pool, deployment).await {
            warn!(deployment_id = %deployment.id, %error, "could not release the Fly slot of a failed deploy");
        }
    }

    /// Serve a deployment from Cloudflare Containers. Nothing is provisioned up
    /// front: the Worker starts the container on the first request with the
    /// environment from [`hosted_mock_runtime_env`]. Restarting here makes a
    /// redeploy take effect on the next request.
    async fn deploy_to_cloudflare(
        &self,
        cf: &CloudflareMocks,
        deployment: &HostedMock,
    ) -> Result<()> {
        let pool = self.db.as_ref();
        cf.restart(deployment).await.context("Failed to reset Cloudflare container")?;

        let deployment_url = cf.public_url(deployment);
        sqlx::query(
            r#"
            UPDATE hosted_mocks
            SET deployment_url = $1,
                internal_url = NULL,
                health_check_url = NULL,
                metadata_json = COALESCE(metadata_json, '{}'::jsonb) || jsonb_build_object($2::text, $3::text),
                updated_at = NOW()
            WHERE id = $4
            "#,
        )
        .bind(&deployment_url)
        .bind(cloudflare::BACKEND_KEY)
        .bind(cloudflare::BACKEND_CLOUDFLARE)
        .bind(deployment.id)
        .execute(pool)
        .await
        .context("Failed to record Cloudflare deployment")?;

        DeploymentLog::create(
            pool,
            deployment.id,
            "info",
            &format!("Serving from Cloudflare Containers at {}", deployment_url),
            None,
        )
        .await?;
        Ok(())
    }

    /// Deploy to Fly.io
    /// `machine_requested` becomes true just before Fly is asked to create or
    /// update a machine, so a caller can tell a failure that cannot have left
    /// a machine behind from one that may have.
    async fn deploy_to_flyio(
        &self,
        client: &FlyioClient,
        deployment: &HostedMock,
        machine_requested: &mut bool,
    ) -> Result<()> {
        let pool = self.db.as_ref();
        let org_slug = self
            .flyio_org_slug
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("FLYIO_ORG_SLUG not configured"))?;

        // Generate app name (must be unique globally on Fly.io). Delegated to
        // `HostedMock::fly_app_name()` so other subsystems (fly_metrics) stay
        // in sync with whatever the orchestrator actually names the app.
        let app_name = deployment.fly_app_name();

        DeploymentLog::create(
            pool,
            deployment.id,
            "info",
            &format!("Creating Fly.io app: {}", app_name),
            None,
        )
        .await?;

        // Create or get app
        let is_new_app;
        let _app = match client.get_app(&app_name).await {
            Ok(app) => {
                DeploymentLog::create(
                    pool,
                    deployment.id,
                    "info",
                    "Using existing Fly.io app",
                    None,
                )
                .await?;
                is_new_app = false;
                app
            }
            Err(_) => {
                let app = client
                    .create_app(&app_name, org_slug)
                    .await
                    .context("Failed to create Fly.io app")?;
                is_new_app = true;
                app
            }
        };

        // Allocate public IPs for new apps so they're accessible via DNS
        if is_new_app {
            client.allocate_ips(&app_name).await.context("Failed to allocate public IPs")?;

            DeploymentLog::create(pool, deployment.id, "info", "Allocated public IPs", None)
                .await?;
        }

        // Kafka clients follow the broker's advertised listener, so it must be
        // the public name of this app rather than its internal Fly address.
        let kafka_host = match std::env::var("MOCKFORGE_MOCKS_DOMAIN") {
            Ok(domain) => format!("{}.{}", deployment.slug, domain),
            Err(_) => format!("{}.fly.dev", app_name),
        };
        let env = hosted_mock_runtime_env(deployment, Some(kafka_host))?;

        // Use MockForge Docker image
        let image = resolve_image_for_deployment(pool, deployment.id).await;

        let services = fly_services(deployment);

        let mut checks = HashMap::new();
        checks.insert(
            "alive".to_string(),
            FlyioCheck {
                check_type: "http".to_string(),
                port: 3000,
                grace_period: "10s".to_string(),
                interval: "15s".to_string(),
                method: "GET".to_string(),
                timeout: "2s".to_string(),
                tls_skip_verify: false,
                path: Some("/health/live".to_string()),
            },
        );

        let machine_config = FlyioMachineConfig {
            image,
            env,
            services,
            checks: Some(checks),
            // None = accept Fly's API default (shared-cpu-1x:256MB)
            // for legacy hosted-mocks. Cloud-plugin-enabled deploys
            // will set this via FlyioGuest::for_hosted_mock when the
            // plugin runtime ships in Phase 2.
            guest: None,
        };

        DeploymentLog::create(pool, deployment.id, "info", "Creating Fly.io machine", None).await?;

        // Build registry auth if configured (for private Docker images)
        let registry_auth = if let (Ok(server), Ok(username), Ok(password)) = (
            std::env::var("DOCKER_REGISTRY_SERVER"),
            std::env::var("DOCKER_REGISTRY_USERNAME"),
            std::env::var("DOCKER_REGISTRY_PASSWORD"),
        ) {
            Some(FlyioRegistryAuth {
                server,
                username,
                password,
            })
        } else if machine_config.image.starts_with("registry.fly.io/") {
            // Auto-detect Fly.io registry images and use the Fly.io API token
            Some(FlyioRegistryAuth {
                server: "registry.fly.io".to_string(),
                username: "x".to_string(),
                password: client.api_token().to_string(),
            })
        } else if machine_config.image.starts_with("ghcr.io/") {
            // Auto-detect GitHub Container Registry images
            if let Ok(token) = std::env::var("GHCR_TOKEN") {
                Some(FlyioRegistryAuth {
                    server: "ghcr.io".to_string(),
                    username: std::env::var("GHCR_USERNAME")
                        .unwrap_or_else(|_| "mockforge".to_string()),
                    password: token,
                })
            } else {
                tracing::warn!(
                    "GHCR image '{}' requires GHCR_TOKEN env var for authentication",
                    machine_config.image
                );
                None
            }
        } else {
            None
        };

        // A previous attempt may have created the machine and then failed
        // before recording it (the deployer retries rows without a URL).
        // Adopt it instead of creating a second billed machine.
        let existing = if is_new_app {
            None
        } else {
            let mut live: Vec<FlyioMachine> = client
                .list_machines(&app_name)
                .await
                .context("Failed to list Fly.io machines before creating one")?
                .into_iter()
                .filter(FlyioMachine::is_live)
                .collect();
            let kept = (!live.is_empty()).then(|| live.remove(0));
            if !live.is_empty() {
                self.destroy_extra_machines(client, deployment, &app_name, &live).await;
            }
            kept
        };
        *machine_requested = true;
        let machine = match existing {
            Some(existing) => {
                DeploymentLog::create(
                    pool,
                    deployment.id,
                    "info",
                    &format!("Adopting existing Fly.io machine {}", existing.id),
                    None,
                )
                .await?;
                client
                    .update_machine(&app_name, &existing.id, machine_config, registry_auth)
                    .await
                    .context("Failed to update adopted Fly.io machine")?
            }
            None => client
                .create_machine(&app_name, machine_config, &deployment.region, registry_auth)
                .await
                .context("Failed to create Fly.io machine")?,
        };

        // If MOCKFORGE_MOCKS_DOMAIN is set, use <slug>.<domain> as the public URL.
        // A wildcard TLS cert on the registry app covers all subdomains, so no
        // per-deployment certificate management is needed.
        let deployment_url = if let Ok(domain) = std::env::var("MOCKFORGE_MOCKS_DOMAIN") {
            format!("https://{}.{}", deployment.slug, domain)
        } else {
            format!("https://{}.fly.dev", app_name)
        };
        // Use the public fly.dev URL for proxying — .internal DNS doesn't
        // reliably resolve cross-app in all Fly.io configurations.
        let internal_url = format!("https://{}.fly.dev", app_name);
        let health_check_url = format!("https://{}.fly.dev/health/live", app_name);

        sqlx::query(
            r#"
            UPDATE hosted_mocks
            SET
                deployment_url = $1,
                internal_url = $2,
                health_check_url = $3,
                metadata_json = jsonb_set(
                    COALESCE(metadata_json, '{}'::jsonb),
                    '{flyio_machine_id}',
                    to_jsonb($4::text)
                ),
                updated_at = NOW()
            WHERE id = $5
            "#,
        )
        .bind(&deployment_url)
        .bind(&internal_url)
        .bind(&health_check_url)
        .bind(&machine.id)
        .bind(deployment.id)
        .execute(pool)
        .await
        .context("Failed to update deployment URLs")?;

        DeploymentLog::create(
            pool,
            deployment.id,
            "info",
            &format!("Deployment URL: {}", deployment_url),
            None,
        )
        .await?;

        Ok(())
    }

    /// A hosted mock runs one machine. Destroy any others the app holds (left
    /// by earlier attempts), and tell ops, since each was billed.
    async fn destroy_extra_machines(
        &self,
        client: &FlyioClient,
        deployment: &HostedMock,
        app_name: &str,
        extras: &[FlyioMachine],
    ) {
        let mut failed = Vec::new();
        for machine in extras {
            if let Err(error) = client.delete_machine(app_name, &machine.id).await {
                warn!(deployment_id = %deployment.id, machine_id = %machine.id, %error, "could not destroy an extra Fly machine");
                failed.push(machine.id.as_str());
            }
        }
        let ids: Vec<&str> = extras.iter().map(|machine| machine.id.as_str()).collect();
        error!(
            alert = "fly_extra_machines",
            deployment_id = %deployment.id,
            app = app_name,
            extra = ?ids,
            not_destroyed = ?failed,
            "OPS ALERT: Fly app held more than one machine for one hosted mock; extras destroyed"
        );
        super::fly_capacity::notify_ops(
            "fly_extra_machines",
            "Fly app held extra machines",
            format!(
                "Fly app {app_name} (hosted mock {}) held {} machines beyond the one it runs: {}. They were destroyed; these could not be and need manual removal: {}.",
                deployment.id,
                ids.len(),
                ids.join(", "),
                if failed.is_empty() { "none".to_string() } else { failed.join(", ") },
            ),
        );
    }

    /// Get a reference to the database pool
    pub fn db(&self) -> &PgPool {
        &self.db
    }

    /// Redeploy an existing deployment with updated image/config
    pub async fn redeploy(&self, deployment: &HostedMock) -> Result<()> {
        info!("Redeploying mock service: {} ({})", deployment.name, deployment.id);

        let pool = self.db.as_ref();

        let mut lifecycle = crate::handlers::hosted_capacity::LifecycleGuard::acquire(
            pool,
            deployment.org_id,
            deployment.id,
        )
        .await?;
        let current =
            lifecycle.find().await?.ok_or_else(|| anyhow::anyhow!("Deployment not found"))?;
        lifecycle.ensure_not_deleting().await?;
        let deployment = &current;

        HostedMock::update_status(pool, deployment.id, DeploymentStatus::Deploying, None)
            .await
            .context("Failed to update deployment status")?;

        DeploymentLog::create(pool, deployment.id, "info", "Starting redeployment", None)
            .await
            .context("Failed to create deployment log")?;

        self.redeploy_on_backend(deployment).await?;

        HostedMock::update_status(pool, deployment.id, DeploymentStatus::Active, None)
            .await
            .context("Failed to update deployment status")?;

        DeploymentLog::create(
            pool,
            deployment.id,
            "info",
            "Redeployment completed successfully",
            None,
        )
        .await
        .context("Failed to create deployment log")?;

        info!("Successfully redeployed mock service: {}", deployment.id);

        Ok(())
    }

    /// Redeploy to Fly.io by updating the machine config
    async fn redeploy_to_flyio(&self, client: &FlyioClient, deployment: &HostedMock) -> Result<()> {
        let pool = self.db.as_ref();

        // Extract machine ID from metadata
        let machine_id = deployment
            .metadata_json
            .get("flyio_machine_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("No Fly.io machine ID found in deployment metadata"))?;

        let app_name = deployment.fly_app_name();

        DeploymentLog::create(
            pool,
            deployment.id,
            "info",
            &format!("Updating Fly.io machine {} in app {}", machine_id, app_name),
            None,
        )
        .await?;

        // Same environment as the first deploy. This used to be a shorter copy
        // that dropped protocol, ingest, tracing and upstream settings.
        let kafka_host = match std::env::var("MOCKFORGE_MOCKS_DOMAIN") {
            Ok(domain) => format!("{}.{}", deployment.slug, domain),
            Err(_) => format!("{}.fly.dev", app_name),
        };
        let env = hosted_mock_runtime_env(deployment, Some(kafka_host))?;

        let image = resolve_image_for_deployment(pool, deployment.id).await;

        let services = fly_services(deployment);

        let mut checks = HashMap::new();
        checks.insert(
            "alive".to_string(),
            FlyioCheck {
                check_type: "http".to_string(),
                port: 3000,
                grace_period: "10s".to_string(),
                interval: "15s".to_string(),
                method: "GET".to_string(),
                timeout: "2s".to_string(),
                tls_skip_verify: false,
                path: Some("/health/live".to_string()),
            },
        );

        let machine_config = FlyioMachineConfig {
            image,
            env,
            services,
            checks: Some(checks),
            // None = accept Fly's API default (shared-cpu-1x:256MB)
            // for legacy hosted-mocks. Cloud-plugin-enabled deploys
            // will set this via FlyioGuest::for_hosted_mock when the
            // plugin runtime ships in Phase 2.
            guest: None,
        };

        // Build registry auth
        let registry_auth = if let (Ok(server), Ok(username), Ok(password)) = (
            std::env::var("DOCKER_REGISTRY_SERVER"),
            std::env::var("DOCKER_REGISTRY_USERNAME"),
            std::env::var("DOCKER_REGISTRY_PASSWORD"),
        ) {
            Some(FlyioRegistryAuth {
                server,
                username,
                password,
            })
        } else if machine_config.image.starts_with("registry.fly.io/") {
            Some(FlyioRegistryAuth {
                server: "registry.fly.io".to_string(),
                username: "x".to_string(),
                password: client.api_token().to_string(),
            })
        } else if machine_config.image.starts_with("ghcr.io/") {
            if let Ok(token) = std::env::var("GHCR_TOKEN") {
                Some(FlyioRegistryAuth {
                    server: "ghcr.io".to_string(),
                    username: std::env::var("GHCR_USERNAME")
                        .unwrap_or_else(|_| "mockforge".to_string()),
                    password: token,
                })
            } else {
                tracing::warn!(
                    "GHCR image '{}' requires GHCR_TOKEN env var for authentication",
                    machine_config.image
                );
                None
            }
        } else {
            None
        };

        client
            .update_machine(&app_name, machine_id, machine_config, registry_auth)
            .await
            .context("Failed to update Fly.io machine")?;

        DeploymentLog::create(pool, deployment.id, "info", "Machine updated and restarting", None)
            .await?;

        Ok(())
    }

    /// Deploy to multitenant router (single process routing)
    async fn deploy_to_multitenant_router(&self, deployment: &HostedMock) -> Result<()> {
        self.deploy_to_multitenant_router_with(deployment, SpecRefresh::Fetch).await
    }

    async fn deploy_to_multitenant_router_with(
        &self,
        deployment: &HostedMock,
        spec: SpecRefresh,
    ) -> Result<()> {
        let pool = self.db.as_ref();

        let refreshed = if spec.fetches(deployment) {
            let storage = self
                .storage
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Uploaded specification storage is unavailable"))?;
            super::spec_source::refresh(pool, storage, deployment).await?
        } else {
            deployment.clone()
        };
        let deployment = &refreshed;

        // Invalid configuration cannot be reported as an active deployment.
        super::local_runtime::validate(deployment).map_err(anyhow::Error::msg)?;

        // For multitenant router, we just need to set the deployment URL
        // The router will handle routing based on org/project/env
        let base_url = multitenant_base_url();

        let deployment_url =
            format!("{}/mocks/{}/{}", base_url, deployment.org_id, deployment.slug);
        let health_check_url = format!("{}/health/live", deployment_url);

        sqlx::query(
            r#"
            UPDATE hosted_mocks
            SET
                deployment_url = $1,
                health_check_url = $2,
                updated_at = NOW()
            WHERE id = $3
            "#,
        )
        .bind(&deployment_url)
        .bind(&health_check_url)
        .bind(deployment.id)
        .execute(pool)
        .await
        .context("Failed to update deployment URLs")?;

        DeploymentLog::create(
            pool,
            deployment.id,
            "info",
            &format!("Deployed to multitenant router: {}", deployment_url),
            None,
        )
        .await?;

        Ok(())
    }

    /// Delete a deployment
    pub async fn delete_deployment(&self, deployment_id: Uuid) -> Result<()> {
        self.cleanup_deployment(deployment_id, true).await
    }

    async fn cleanup_deployment(&self, deployment_id: Uuid, request_new: bool) -> Result<()> {
        let pool = self.db.as_ref();

        let deployment =
            sqlx::query_as::<_, HostedMock>("SELECT * FROM hosted_mocks WHERE id = $1")
                .bind(deployment_id)
                .fetch_optional(pool)
                .await
                .context("Failed to find deployment")?
                .ok_or_else(|| anyhow::anyhow!("Deployment not found"))?;

        let mut lifecycle = crate::handlers::hosted_capacity::LifecycleGuard::acquire(
            pool,
            deployment.org_id,
            deployment.id,
        )
        .await?;
        let deployment = lifecycle
            .find_for_cleanup()
            .await?
            .ok_or_else(|| anyhow::anyhow!("Deployment not found"))?;

        if !request_new && !lifecycle.deletion_requested().await? {
            return Ok(());
        }
        if deployment.deleted_at.is_some() {
            let reserved: bool = sqlx::query_scalar(
                "SELECT capacity_reserved FROM hosted_mocks WHERE id = $1 AND org_id = $2",
            )
            .bind(deployment_id)
            .bind(deployment.org_id)
            .fetch_one(pool)
            .await?;
            if !reserved {
                return Ok(());
            }
        }
        // This also rotates unsuccessful attempts behind other queued intents.
        lifecycle.request_deletion().await?;

        DeploymentLog::create(pool, deployment_id, "info", "Starting deletion", None).await?;

        let local =
            deployment.metadata_json.get("hosting_backend").and_then(|value| value.as_str())
                == Some("multitenant");
        if cloudflare::is_cloudflare(&deployment) {
            let cf = self.cloudflare.as_ref().ok_or_else(|| {
                anyhow::anyhow!("Cloudflare is not configured; cannot confirm cleanup")
            })?;
            cf.destroy(&deployment).await?;
        } else if !local {
            let flyio_client = self.flyio_client.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "Hosted deployment provider is not configured; cannot confirm cleanup"
                )
            })?;
            let app_name = format!(
                "mockforge-{}-{}",
                &deployment.org_id.simple().to_string()[..8],
                deployment.slug
            );
            flyio_client.delete_app_confirmed(&app_name).await?;
        }

        lifecycle.complete_deletion().await?;

        DeploymentLog::create(pool, deployment_id, "info", "Deletion completed", None).await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deployment::cloudflare::tests::deployment;
    use crate::deployment::machine_config::{apply_sentry_env, hosted_mock_cors_env};

    #[test]
    fn every_fly_service_stops_when_idle_and_starts_on_demand() {
        let services = fly_services(&deployment(&["http", "grpc", "kafka"], serde_json::json!({})));
        assert_eq!(services.len(), 3, "HTTP plus one service per TCP protocol");
        for service in &services {
            assert_eq!(service.autostop.as_deref(), Some("stop"));
            assert_eq!(service.autostart, Some(true));
            assert_eq!(service.min_machines_running, Some(0));
        }
        let json = serde_json::to_value(&services[0]).unwrap();
        assert_eq!(json["autostop"], "stop");
        assert_eq!(json["autostart"], true);
    }

    #[test]
    fn runtime_env_carries_protocols_and_kafka_host_for_every_deploy_path() {
        let d = deployment(&["http", "kafka"], serde_json::json!({}));
        let env = hosted_mock_runtime_env(&d, Some("shop.example".into())).unwrap();
        assert_eq!(env["MOCKFORGE_DEPLOYMENT_ID"], d.id.to_string());
        assert_eq!(env["PORT"], "3000");
        assert_eq!(env["MOCKFORGE_KAFKA_ADVERTISED_HOST"], "shop.example");
        for protocol in d.enabled_protocols() {
            if let Some((key, value)) = protocol.enable_env() {
                assert_eq!(env.get(key), Some(&value), "{key}");
            }
        }
        let without_host = hosted_mock_runtime_env(&d, None).unwrap();
        assert!(!without_host.contains_key("MOCKFORGE_KAFKA_ADVERTISED_HOST"));
    }

    fn snapshotted(source: &str, snapshot_source: &str) -> HostedMock {
        let mut d = deployment(
            &["http"],
            serde_json::json!({
                "hosting_backend": "multitenant",
                "runtime_openapi": {"openapi": "3.0.0", "info": {"title": "t", "version": "1"}, "paths": {}},
                "runtime_openapi_source_sha256": super::super::spec_source::fingerprint(snapshot_source),
            }),
        );
        d.openapi_spec_url = Some(source.into());
        d
    }

    #[test]
    fn auth_only_redeploy_keeps_the_current_snapshot_without_fetching() {
        let d = snapshotted("https://specs.example/a.json", "https://specs.example/a.json");
        assert!(!SpecRefresh::KeepCurrentSnapshot.fetches(&d));
        // An ordinary redeploy still picks up the document at the URL.
        assert!(SpecRefresh::Fetch.fetches(&d));
    }

    #[test]
    fn keeping_the_snapshot_still_fetches_when_it_is_stale_or_missing() {
        let stale = snapshotted("https://specs.example/b.json", "https://specs.example/a.json");
        assert!(SpecRefresh::KeepCurrentSnapshot.fetches(&stale));
        let mut missing = stale.clone();
        missing.metadata_json = serde_json::json!({"hosting_backend": "multitenant"});
        assert!(SpecRefresh::KeepCurrentSnapshot.fetches(&missing));
        let mut no_spec = stale;
        no_spec.openapi_spec_url = None;
        assert!(!SpecRefresh::KeepCurrentSnapshot.fetches(&no_spec));
        assert!(!SpecRefresh::Fetch.fetches(&no_spec));
    }

    #[test]
    fn hosted_mocks_configure_cors_origins_explicitly() {
        let env: HashMap<_, _> = hosted_mock_cors_env().into_iter().collect();
        assert_eq!(env.get("MOCKFORGE_CORS_ALLOWED_ORIGINS").map(String::as_str), Some("*"));
    }

    #[test]
    fn sentry_env_forwarding_follows_dsn() {
        // One test owns the process-global SENTRY_* vars end to end; cargo
        // runs test threads in parallel, so a second test here would race.
        std::env::set_var("SENTRY_DSN", "https://k@example.ingest.sentry.io/1");
        let mut env = HashMap::new();
        apply_sentry_env(&mut env);
        assert_eq!(
            env.get("SENTRY_DSN").map(String::as_str),
            Some("https://k@example.ingest.sentry.io/1")
        );

        std::env::remove_var("SENTRY_DSN");
        let mut env = HashMap::new();
        apply_sentry_env(&mut env);
        assert!(!env.contains_key("SENTRY_DSN"));
    }
}

#[cfg(test)]
#[path = "orchestrator_cleanup_tests.rs"]
mod cleanup_reconciliation_tests;

#[cfg(test)]
#[path = "orchestrator_free_boundary_tests.rs"]
mod free_provider_boundary_tests;

#[cfg(test)]
#[path = "downgrade_tests.rs"]
mod downgrade_tests;

#[cfg(test)]
#[path = "orchestrator_fly_tests.rs"]
mod fly_limit_tests;
