//! Pillars: [Cloud]
//!
//! MockForge Plugin Registry Server — binary entry point.
//!
//! All modules now live in the library crate (`src/lib.rs`) so they can be
//! reused by the OSS admin server. This file is the thin bootstrap for the
//! multi-tenant SaaS binary.

use anyhow::Result;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::signal;

use mockforge_registry_server::circuit_breaker::{self, CircuitBreaker, CircuitBreakerRegistry};
use mockforge_registry_server::config::Config;
use mockforge_registry_server::database::Database;
use mockforge_registry_server::middleware::rate_limit::RateLimiterState;
use mockforge_registry_server::redis::RedisPool;
use mockforge_registry_server::storage::PluginStorage;
use mockforge_registry_server::store::PgRegistryStore;
use mockforge_registry_server::{
    deployment, hosted_capture, otlp_grpc, pillar_tracking_init, workers, AppState,
};

use mockforge_observability::get_global_registry;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize Sentry first so panics and errors during the rest of startup
    // are captured. No-op at runtime when SENTRY_DSN is unset. The returned
    // guard's Drop flushes queued events on shutdown — bind it to a
    // main-scoped local so it lives for the whole program. Uses the shared
    // helper in mockforge-observability (PR #643) so registry-server and
    // mockforge-cli agree on env var names + defaults.
    #[cfg(feature = "sentry")]
    let _sentry_guard = mockforge_observability::init_sentry();

    // Initialize tracing via the shared init_logging — which automatically
    // includes the sentry-tracing layer when the `sentry` feature is on, so
    // `tracing::error!` flows to Sentry without an extra wire-up here.
    if let Err(e) =
        mockforge_observability::init_logging(mockforge_observability::LoggingConfig::default())
    {
        eprintln!("Failed to initialize logging: {}", e);
        std::process::exit(1);
    }

    // Load configuration
    let config = Config::load()?;
    tracing::info!("Configuration loaded");

    // Connect to database
    let db = Database::connect(&config.database_url).await?;
    tracing::info!("Database connected");

    // Run migrations (unless SKIP_MIGRATIONS=true, for K8s Job-based migrations)
    if config.skip_migrations {
        tracing::info!("Skipping database migrations (SKIP_MIGRATIONS=true)");
    } else {
        db.migrate().await?;
        tracing::info!("Database migrations complete");
    }

    // Truthful report of which roles back the owner and request-path pools,
    // and ERROR logs if they cannot support the RLS backstop (#1087).
    db.check_rls_roles().await;

    // Seed site admins and billing-exempt orgs from the deployment env
    // (MOCKFORGE_SITE_ADMIN_EMAILS, MOCKFORGE_BILLING_EXEMPT_TENANT_SLUGS).
    // Only ever sets flags, logs what it changed, and never fails startup.
    mockforge_registry_server::billing_exempt_bootstrap::run_at_startup(db.pool()).await;

    // Initialize storage
    let storage = PluginStorage::new(&config).await?;
    tracing::info!("Storage initialized");

    // Initialize metrics registry
    let metrics = Arc::new(get_global_registry().clone());

    // Initialize analytics database (optional)
    let analytics_db = if let Some(analytics_db_path) = &config.analytics_db_path {
        match mockforge_analytics::AnalyticsDatabase::new(std::path::Path::new(analytics_db_path))
            .await
        {
            Ok(analytics_db) => {
                if let Err(e) = analytics_db.run_migrations().await {
                    tracing::warn!("Failed to run analytics database migrations: {}", e);
                    None
                } else {
                    tracing::info!("Analytics database initialized at: {}", analytics_db_path);
                    Some(analytics_db)
                }
            }
            Err(e) => {
                tracing::warn!("Failed to initialize analytics database: {}", e);
                None
            }
        }
    } else {
        // Try default path
        let default_path = std::path::Path::new("mockforge-analytics.db");
        match mockforge_analytics::AnalyticsDatabase::new(default_path).await {
            Ok(analytics_db) => {
                if let Err(e) = analytics_db.run_migrations().await {
                    tracing::warn!("Failed to run analytics database migrations: {}", e);
                    None
                } else {
                    tracing::info!(
                        "Analytics database initialized at default path: mockforge-analytics.db"
                    );
                    Some(analytics_db)
                }
            }
            Err(e) => {
                tracing::debug!("Analytics database not available (optional): {}", e);
                None
            }
        }
    };

    // Initialize pillar tracking with analytics database
    if let Some(ref analytics_db) = analytics_db {
        let db_arc = Arc::new(analytics_db.clone());
        pillar_tracking_init::init_pillar_tracking(Some(db_arc)).await;
    }

    // Initialize Redis (optional)
    let redis = if let Some(redis_url) = &config.redis_url {
        match RedisPool::connect(redis_url).await {
            Ok(pool) => {
                tracing::info!("Redis connected");
                Some(pool)
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to connect to Redis (2FA setup will require alternative flow): {}",
                    e
                );
                None
            }
        }
    } else {
        tracing::info!("Redis not configured (REDIS_URL not set)");
        None
    };

    // Initialize rate limiter
    let rate_limiter = RateLimiterState::new(config.rate_limit_per_minute);
    tracing::info!("Rate limiter initialized: {} requests/minute", config.rate_limit_per_minute);

    // Initialize circuit breakers for external services
    let circuit_breakers = CircuitBreakerRegistry::new();
    circuit_breakers
        .register("redis", CircuitBreaker::new(circuit_breaker::presets::redis()))
        .await;
    circuit_breakers
        .register("s3", CircuitBreaker::new(circuit_breaker::presets::s3()))
        .await;
    circuit_breakers
        .register("email", CircuitBreaker::new(circuit_breaker::presets::email()))
        .await;
    circuit_breakers
        .register("database", CircuitBreaker::new(circuit_breaker::presets::database()))
        .await;
    tracing::info!("Circuit breakers initialized for external services");

    // Create the unified registry store (Phase 1 extraction). For the SaaS
    // binary this is always a Postgres-backed adapter over the runtime pool.
    // #832: the store handles request-path queries, so it uses the runtime
    // pool — the NOBYPASSRLS role when APP_DATABASE_URL is set (RLS-enforced),
    // otherwise the owner pool (unchanged). Migrations and cross-org workers
    // below keep using db.pool() (the owner role).
    let store: Arc<dyn mockforge_registry_server::store::RegistryStore> = Arc::new(
        PgRegistryStore::new(db.runtime_pool().clone())
            // Cross-org admin queries (analytics snapshot) run on the owner
            // pool; org-scoped queries stay on the RLS-enforced runtime pool.
            .with_owner_pool(db.pool().clone()),
    );

    // HSM-backed platform-signing controller (Issue #568). Off by default;
    // boots only when MOCKFORGE_PLATFORM_SIGNING_KMS_KEY_ID is set on a
    // build that has the `platform-signing-aws-kms` feature enabled.
    // When absent, the rotation HTTP endpoints respond 503.
    #[cfg(feature = "platform-signing-aws-kms")]
    let platform_signing =
        match mockforge_registry_server::platform_signing::aws_kms_controller_from_env(
            db.pool().clone(),
        )
        .await
        {
            Ok(opt) => opt,
            Err(err) => {
                // Refuse to boot — the runbook treats a misconfigured signing
                // root as a critical security control failure.
                return Err(anyhow::anyhow!(
                    "failed to initialize platform-signing controller: {err}"
                ));
            }
        };
    #[cfg(not(feature = "platform-signing-aws-kms"))]
    let platform_signing = None;

    let (hosted_capture_tx, hosted_capture_rx) = hosted_capture::channel();

    // Create app state
    let state = AppState {
        db: db.clone(),
        storage,
        config: config.clone(),
        metrics: metrics.clone(),
        analytics_db,
        redis,
        circuit_breakers,
        store,
        platform_signing,
        hosted_capture_tx,
    };

    // Start background workers
    hosted_capture::start_writer(db.runtime_pool().clone(), hosted_capture_rx);
    workers::saml_cleanup::start_saml_cleanup_worker(db.pool().clone());
    workers::audit_log_retention::start_audit_log_retention_worker(db.pool().clone());
    workers::plugin_scanner::start_plugin_scanner_worker(state.clone());
    workers::osv_sync::start_osv_sync_worker(state.clone());
    workers::runtime_logs_retention::start_runtime_logs_retention_worker(db.pool().clone());
    workers::runtime_observability_retention::start_runtime_observability_retention_worker(
        db.pool().clone(),
    );
    workers::usage_threshold_checker::start_usage_threshold_checker(state.clone());
    workers::fly_spend_alert::start_fly_spend_alert_worker(state.clone());
    workers::token_rotation_reminders::start_token_rotation_reminders_worker(db.pool().clone());
    workers::test_schedule_runner::start_test_schedule_worker(
        db.pool().clone(),
        state.redis.clone(),
    );
    // Contract-verification probe (#671). Periodically enqueues a
    // contract_diff for every enabled, probeable MonitoredService —
    // the runner-side ContractExecutor already knows how to fetch +
    // parse the spec; this scheduler owns the "fire on a cadence,
    // not only when the user clicks the button" piece.
    workers::contract_probe::start_contract_probe_worker(
        db.pool().clone(),
        state.redis.clone(),
        state.storage.clone(),
    );
    // Cloud Test Generator (#469 Phase 3) — drains queued LLM jobs against
    // the org's BYOK provider. Disabled via TEST_GENERATION_WORKER_DISABLED=1.
    workers::test_generation_worker::start_test_generation_worker(state.clone());
    workers::incident_dispatcher::start_incident_dispatcher_worker(db.pool().clone());
    workers::observability_alerts::start_observability_alert_worker(db.pool().clone());
    workers::snapshot_retention::start_snapshot_retention_worker(
        db.pool().clone(),
        state.storage.clone(),
    );

    // Fly machines the registry cannot manage keep billing (#1995).
    if let Err(error) = deployment::fly_capacity::warn_if_fly_unmanageable(db.pool()).await {
        tracing::warn!(%error, "could not check for Fly machines left without a token");
    }
    if deployment::fly_capacity::deploys_paused() {
        tracing::warn!(
            "{} is disabled: no new Fly machines; existing ones can still be stopped, started and deleted",
            deployment::fly_capacity::DEPLOYS_ENV
        );
    }

    // Start deployment orchestrator for hosted mocks
    let orchestrator = Arc::new(
        deployment::orchestrator::DeploymentOrchestrator::from_env(Arc::new(db.pool().clone()))
            .with_storage(state.storage.clone()),
    );
    let _orchestrator_handle = orchestrator.start();
    tracing::info!("Deployment orchestrator started");

    // Start health check worker for deployed mocks. Locally hosted mocks are
    // probed through the request-path pool, in-process (#1941).
    let health_checker = Arc::new(deployment::health_check::HealthCheckWorker::new(
        Arc::new(db.pool().clone()),
        Arc::new(db.runtime_pool().clone()),
    ));
    let _health_check_handle = health_checker.start();
    tracing::info!("Health check worker started");

    // Start metrics collector for deployed mocks
    let metrics_collector =
        Arc::new(deployment::metrics::MetricsCollector::new(Arc::new(db.pool().clone())));
    let _metrics_collector_handle = metrics_collector.start();
    tracing::info!("Metrics collector started");

    // Start deployment cleanup worker
    // Management only needs the token, whatever MOCKFORGE_FLY_DEPLOYS says.
    let cleanup_flyio_client = deployment::flyio::FlyioClient::from_env();
    let cleanup_worker = Arc::new(deployment::cleanup::DeploymentCleanup::new(
        Arc::new(db.pool().clone()),
        cleanup_flyio_client,
    ));
    let _cleanup_handle = cleanup_worker.start();
    tracing::info!("Deployment cleanup worker started");

    // Start the OTLP gRPC trace receiver (#548) on a separate listener.
    // Defaults to 4317 (canonical OTLP gRPC port); customers can pin a
    // different port via MOCKFORGE_OTLP_GRPC_PORT. Set to 0 to disable.
    let otlp_grpc_port: u16 = std::env::var("MOCKFORGE_OTLP_GRPC_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4317);
    let _otlp_grpc_handle = if otlp_grpc_port == 0 {
        tracing::info!("OTLP gRPC receiver disabled (MOCKFORGE_OTLP_GRPC_PORT=0)");
        None
    } else {
        let otlp_addr = SocketAddr::from(([0, 0, 0, 0], otlp_grpc_port));
        Some(otlp_grpc::spawn_otlp_grpc_server(state.clone(), otlp_addr))
    };

    // Build router
    let app = mockforge_registry_server::app::create_app(state, rate_limiter);

    // Start server with graceful shutdown
    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    let shutdown_timeout = Duration::from_secs(config.shutdown_timeout_secs);
    tracing::info!("Starting server on {}", addr);
    tracing::info!("Graceful shutdown timeout: {} seconds", config.shutdown_timeout_secs);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(shutdown_timeout))
        .await?;

    tracing::info!("Server shutdown complete");
    Ok(())
}

/// Create a future that completes when a shutdown signal is received.
/// Handles both SIGTERM and SIGINT (Ctrl+C) on Unix systems.
async fn shutdown_signal(timeout: Duration) {
    let ctrl_c = async {
        match signal::ctrl_c().await {
            Ok(()) => {}
            Err(e) => {
                tracing::error!("Failed to install Ctrl+C handler: {}", e);
                // If we can't install the handler, wait forever (other signals may still work)
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match signal::unix::signal(signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(e) => {
                tracing::error!("Failed to install SIGTERM handler: {}", e);
                // If we can't install the handler, wait forever (Ctrl+C may still work)
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {
            tracing::info!("Received Ctrl+C, initiating graceful shutdown");
        }
        _ = terminate => {
            tracing::info!("Received SIGTERM, initiating graceful shutdown");
        }
    }

    tracing::info!(
        "Stopping new connections, waiting up to {} seconds for active requests to complete",
        timeout.as_secs()
    );
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn test_health_check() {
        // Test implementation
    }
}
