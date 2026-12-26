//! Request handlers for the admin UI
//!
//! This module has been refactored into sub-modules for better organization:
//! - assets: Static asset serving
//! - admin: Admin dashboard and server management
//! - workspace: Workspace management operations
//! - plugin: Plugin management operations
//! - sync: Synchronization operations
//! - import: Data import operations
//! - fixtures: Fixture management operations

// The import flow here uses mockforge_core::import types that are deprecated
// in favour of mockforge-import. A full migration is blocked on also moving
// mockforge_core::workspace_import's create_workspace_from_* signatures, so
// scope the allow to just this file until that happens.
#![allow(deprecated)]

use axum::{
    extract::{Path, Query, State},
    http::{self, StatusCode},
    response::{
        sse::{Event, Sse},
        Html, IntoResponse, Json,
    },
};
use chrono::Utc;
use futures_util::stream::{self, Stream};
use mockforge_core::{Error, Result};
use mockforge_plugin_loader::PluginRegistry;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::convert::Infallible;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use sysinfo::System;
use tokio::sync::RwLock;

// Import all types from models
use crate::models::{
    ApiResponse, ConfigUpdate, DashboardData, DashboardSystemInfo, FaultConfig, HealthCheck,
    LatencyProfile, LogFilter, MetricsData, ProxyConfig, RequestLog, RouteInfo, ServerInfo,
    ServerStatus, SimpleMetricsData, SystemInfo, TrafficShapingConfig, ValidationSettings,
    ValidationUpdate,
};

// Import import types from core
use mockforge_core::workspace_import::{ImportResponse, ImportRoute};
use mockforge_plugin_loader::{
    GitPluginConfig, GitPluginLoader, PluginLoader, PluginLoaderConfig, PluginSource,
    RemotePluginConfig, RemotePluginLoader,
};

// Handler sub-modules
pub mod admin;
pub mod ai_studio;
pub mod analytics;
pub mod analytics_stream;
pub mod analytics_v2;
pub mod assets;
pub mod behavioral_cloning;
pub mod chains;
pub mod chaos_api;
pub mod community;
pub mod contract_diff;
pub mod coverage_metrics;
pub mod failure_analysis;
pub mod federation_api;
pub mod fidelity;
pub mod graph;
pub mod health;
mod import_spec;
pub mod migration;
pub mod pillar_analytics;
pub mod playground;
pub mod plugin;
mod plugin_install_security;
pub mod protocol_contracts;
pub mod recorder_api;
pub mod redteam;
pub mod vbr_api;
pub mod verification;
pub mod voice;
pub mod workspaces;
pub mod world_state_proxy;

// Re-export commonly used types
pub use assets::*;
pub use chains::*;
pub use graph::*;
pub use migration::*;
pub use plugin::*;

// Import workspace persistence
use mockforge_core::workspace_import::WorkspaceImportConfig;
use mockforge_core::workspace_persistence::WorkspacePersistence;

/// Request metrics for tracking
#[derive(Debug, Clone, Default)]
pub struct RequestMetrics {
    /// Total requests served
    pub total_requests: u64,
    /// Active connections
    pub active_connections: u64,
    /// Requests by endpoint
    pub requests_by_endpoint: HashMap<String, u64>,
    /// Response times (last N measurements)
    pub response_times: Vec<u64>,
    /// Response times by endpoint (last N measurements per endpoint)
    pub response_times_by_endpoint: HashMap<String, Vec<u64>>,
    /// Error count by endpoint
    pub errors_by_endpoint: HashMap<String, u64>,
    /// Last request timestamp by endpoint
    pub last_request_by_endpoint: HashMap<String, chrono::DateTime<Utc>>,
}

/// System metrics
#[derive(Debug, Clone)]
pub struct SystemMetrics {
    /// Memory usage in MB
    pub memory_usage_mb: u64,
    /// CPU usage percentage
    pub cpu_usage_percent: f64,
    /// Active threads
    pub active_threads: u32,
    /// Peak memory usage in MB observed since metrics collection started
    pub peak_memory_usage_mb: u64,
    /// Peak CPU usage percentage observed since metrics collection started
    pub peak_cpu_usage_percent: f64,
    /// Peak error rate (5xx + 4xx / total) observed since collection started
    pub peak_error_rate: f64,
    /// Timestamp peaks were last reset / metrics started — gives a window for long runs
    pub peaks_since: chrono::DateTime<Utc>,
    /// Successful (status 200..=399) responses per second over the last
    /// monitoring tick (~10s). "API transactions/sec" in load-testing terms.
    pub tps: f64,
    /// Peak `tps` observed since `peaks_since`.
    pub peak_tps: f64,
    /// HTTP `200 OK` responses per second over the last monitoring tick.
    pub rps_200: f64,
    /// Peak `rps_200` observed since `peaks_since`.
    pub peak_rps_200: f64,
    /// Accepted TCP connections per second over the last monitoring tick
    /// (plain HTTP path only — the TLS path uses `axum-server`'s own accept
    /// loop and is not yet instrumented).
    pub cps: f64,
    /// Peak `cps` observed since `peaks_since`.
    pub peak_cps: f64,
    /// Currently-open HTTP connections (live gauge, sampled once per tick).
    /// Issue #79 round 6 — Srikanth's "how many connections are opened at
    /// a time" ask. Tracked via [`mockforge_foundation::rate_counters::
    /// HTTP_CONNECTIONS_OPEN`].
    pub connections_open: u64,
    /// Lifetime accepted HTTP connections (cumulative, not a rate).
    pub connections_total_opened: u64,
    /// Lifetime closed HTTP connections (cumulative).
    pub connections_total_closed: u64,
    /// Peak `connections_open` observed since `peaks_since` — useful for
    /// confirming whether the server actually held many connections open
    /// concurrently (multiplexing) or churned through one-shots (a sign
    /// the proxy isn't keeping the upstream pool warm).
    pub peak_connections_open: u64,
}

/// Time series data point
#[derive(Debug, Clone)]
pub struct TimeSeriesPoint {
    /// Timestamp
    pub timestamp: chrono::DateTime<Utc>,
    /// Value
    pub value: f64,
}

/// Time series data for tracking metrics over time
#[derive(Debug, Clone, Default)]
pub struct TimeSeriesData {
    /// Memory usage over time
    pub memory_usage: Vec<TimeSeriesPoint>,
    /// CPU usage over time
    pub cpu_usage: Vec<TimeSeriesPoint>,
    /// Request count over time
    pub request_count: Vec<TimeSeriesPoint>,
    /// Response time over time
    pub response_time: Vec<TimeSeriesPoint>,
}

/// Restart status tracking
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartStatus {
    /// Whether a restart is currently in progress
    pub in_progress: bool,
    /// Timestamp when restart was initiated
    pub initiated_at: Option<chrono::DateTime<Utc>>,
    /// Restart reason/message
    pub reason: Option<String>,
    /// Whether restart was successful
    pub success: Option<bool>,
}

/// Fixture metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureInfo {
    /// Unique identifier for the fixture
    pub id: String,
    /// Protocol type (http, websocket, grpc)
    pub protocol: String,
    /// HTTP method or operation type
    pub method: String,
    /// Request path
    pub path: String,
    /// When the fixture was saved
    pub saved_at: chrono::DateTime<Utc>,
    /// File size in bytes
    pub file_size: u64,
    /// File path relative to fixtures directory
    pub file_path: String,
    /// Request fingerprint hash
    pub fingerprint: String,
    /// Additional metadata from the fixture file
    pub metadata: serde_json::Value,
}

/// Smoke test result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmokeTestResult {
    /// Test ID
    pub id: String,
    /// Test name
    pub name: String,
    /// HTTP method
    pub method: String,
    /// Request path
    pub path: String,
    /// Test description
    pub description: String,
    /// When the test was last run
    pub last_run: Option<chrono::DateTime<Utc>>,
    /// Test status (passed, failed, running, pending)
    pub status: String,
    /// Response time in milliseconds
    pub response_time_ms: Option<u64>,
    /// Error message if test failed
    pub error_message: Option<String>,
    /// HTTP status code received
    pub status_code: Option<u16>,
    /// Test duration in seconds
    pub duration_seconds: Option<f64>,
}

/// Smoke test execution context
#[derive(Debug, Clone)]
pub struct SmokeTestContext {
    /// Base URL for the service being tested
    pub base_url: String,
    /// Timeout for individual tests
    pub timeout_seconds: u64,
    /// Whether to run tests in parallel
    pub parallel: bool,
}

/// Configuration state
#[derive(Debug, Clone, Serialize)]
pub struct ConfigurationState {
    /// Latency profile
    pub latency_profile: LatencyProfile,
    /// Fault configuration
    pub fault_config: FaultConfig,
    /// Proxy configuration
    pub proxy_config: ProxyConfig,
    /// Validation settings
    pub validation_settings: ValidationSettings,
    /// Traffic shaping settings
    pub traffic_shaping: TrafficShapingConfig,
    /// Protocol enable/disable state
    pub protocols: crate::models::ProtocolsState,
    /// Default AI mode for workspaces that don't override it.
    /// Accepted values: "live" | "generate_once_freeze".
    pub ai_mode: Option<String>,
}

/// Import history entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportHistoryEntry {
    /// Unique ID for the import
    pub id: String,
    /// Import format (postman, insomnia, curl, openapi)
    pub format: String,
    /// Timestamp of the import
    pub timestamp: chrono::DateTime<Utc>,
    /// Number of routes imported
    pub routes_count: usize,
    /// Number of variables imported
    pub variables_count: usize,
    /// Number of warnings
    pub warnings_count: usize,
    /// Whether the import was successful
    pub success: bool,
    /// Filename of the imported file
    pub filename: Option<String>,
    /// Environment used
    pub environment: Option<String>,
    /// Base URL used
    pub base_url: Option<String>,
    /// Error message if failed
    pub error_message: Option<String>,
}

/// Shared state for the admin UI
#[derive(Clone)]
pub struct AdminState {
    /// HTTP server address
    pub http_server_addr: Option<std::net::SocketAddr>,
    /// WebSocket server address
    pub ws_server_addr: Option<std::net::SocketAddr>,
    /// gRPC server address
    pub grpc_server_addr: Option<std::net::SocketAddr>,
    /// GraphQL server address
    pub graphql_server_addr: Option<std::net::SocketAddr>,
    /// Whether API endpoints are enabled
    pub api_enabled: bool,
    /// Admin server port
    pub admin_port: u16,
    /// Start time
    pub start_time: chrono::DateTime<Utc>,
    /// Request metrics (protected by RwLock)
    pub metrics: Arc<RwLock<RequestMetrics>>,
    /// System metrics (protected by RwLock)
    pub system_metrics: Arc<RwLock<SystemMetrics>>,
    /// Configuration (protected by RwLock)
    pub config: Arc<RwLock<ConfigurationState>>,
    /// Request logs (protected by RwLock)
    pub logs: Arc<RwLock<Vec<RequestLog>>>,
    /// Time series data (protected by RwLock)
    pub time_series: Arc<RwLock<TimeSeriesData>>,
    /// Restart status (protected by RwLock)
    pub restart_status: Arc<RwLock<RestartStatus>>,
    /// Smoke test results (protected by RwLock)
    pub smoke_test_results: Arc<RwLock<Vec<SmokeTestResult>>>,
    /// Import history (protected by RwLock)
    pub import_history: Arc<RwLock<Vec<ImportHistoryEntry>>>,
    /// The same live workspace registry mounted by the admin workspace API.
    pub workspace_registry: Option<Arc<RwLock<mockforge_core::MultiTenantWorkspaceRegistry>>>,
    /// AI conversation storage, shared by chat requests.
    pub ai_conversations: Arc<mockforge_core::ai_studio::ConversationStore>,
    /// Workspace persistence
    pub workspace_persistence: Arc<WorkspacePersistence>,
    /// Plugin registry (protected by RwLock)
    pub plugin_registry: Arc<RwLock<PluginRegistry>>,
    /// Reality engine for managing realism levels
    pub reality_engine: Arc<RwLock<mockforge_core::RealityEngine>>,
    /// Reality Continuum engine for blending mock and real data sources
    pub continuum_engine: Arc<RwLock<mockforge_core::RealityContinuumEngine>>,
    /// Chaos API state for hot-reload support (optional)
    /// Contains config that can be updated at runtime
    pub chaos_api_state: Option<Arc<mockforge_chaos::api::ChaosApiState>>,
    /// Latency injector for HTTP middleware (optional)
    /// Allows updating latency profile at runtime
    pub latency_injector: Option<Arc<RwLock<mockforge_foundation::latency::LatencyInjector>>>,
    /// MockAI instance (optional)
    /// Allows updating MockAI configuration at runtime
    pub mockai: Option<Arc<RwLock<mockforge_core::intelligent_behavior::MockAI>>>,
    /// Traffic recorder (optional)
    pub recorder: Option<Arc<mockforge_recorder::Recorder>>,
    /// Federation instance (optional)
    pub federation: Option<Arc<mockforge_federation::Federation>>,
    /// VBR engine (optional)
    pub vbr_engine: Option<Arc<mockforge_vbr::VbrEngine>>,
}

impl AdminState {
    /// Start system monitoring background task.
    ///
    /// If `MOCKFORGE_METRICS_LOG_FILE` is set, appends a CSV row on each
    /// tick — `timestamp,cpu_pct,mem_mb,total_reqs,err_rate,tps,rps_200,cps`
    /// — giving a multi-day, restart-surviving record that can be charted
    /// in any spreadsheet, Grafana, or dashboarding tool.
    ///
    /// `tps`, `rps_200`, and `cps` columns were added in 0.3.126; downstream
    /// consumers that key off the header row will pick them up automatically,
    /// positional parsers will still see the original five columns first.
    pub async fn start_system_monitoring(&self) {
        use mockforge_foundation::rate_counters;
        use std::io::Write as _;
        use std::time::Instant;

        let state_clone = self.clone();
        let metrics_log_path = std::env::var("MOCKFORGE_METRICS_LOG_FILE").ok();
        tokio::spawn(async move {
            let mut sys = System::new_all();
            let mut refresh_count = 0u64;

            // Open the metrics-log file in append mode if configured. Write a
            // header row when the file is new/empty.
            let mut metrics_log: Option<std::fs::File> = match metrics_log_path.as_deref() {
                Some(p) if !p.is_empty() => {
                    match std::fs::OpenOptions::new().create(true).append(true).open(p) {
                        Ok(mut f) => {
                            let needs_header =
                                std::fs::metadata(p).map(|m| m.len() == 0).unwrap_or(true);
                            if needs_header {
                                let _ = writeln!(
                                    f,
                                    "timestamp,cpu_pct,mem_mb,total_reqs,err_rate,tps,rps_200,cps"
                                );
                            }
                            tracing::info!("system metrics CSV → {}", p);
                            Some(f)
                        }
                        Err(e) => {
                            tracing::warn!(
                            "MOCKFORGE_METRICS_LOG_FILE={p}: open failed ({e}); running without metrics log"
                        );
                            None
                        }
                    }
                }
                _ => None,
            };

            tracing::info!("Starting system monitoring background task");

            // Baseline for rate computation — first tick produces 0/sec
            // because we have no `prev` yet, which is the desired behavior.
            let mut prev_snapshot = rate_counters::snapshot();
            let mut prev_sample_at = Instant::now();

            loop {
                // Refresh system information
                sys.refresh_all();

                // Get CPU usage
                let cpu_usage = sys.global_cpu_usage();

                // Get memory usage
                let _total_memory = sys.total_memory() as f64;
                let used_memory = sys.used_memory() as f64;
                let memory_usage_mb = used_memory / 1024.0 / 1024.0;

                // Get thread count (use available CPU cores as approximate measure)
                let active_threads = sys.cpus().len() as u32;

                // Update system metrics
                let memory_mb_u64 = memory_usage_mb as u64;

                // Compute per-second rates from rate-counter deltas. First
                // tick after start: dt is small but counters haven't moved
                // either, so rates are 0 — fine.
                let now = Instant::now();
                let cur_snapshot = rate_counters::snapshot();
                let dt_secs = now.saturating_duration_since(prev_sample_at).as_secs_f64().max(0.01);
                let tps = cur_snapshot.successful.saturating_sub(prev_snapshot.successful) as f64
                    / dt_secs;
                let rps_200 = cur_snapshot.ok.saturating_sub(prev_snapshot.ok) as f64 / dt_secs;
                let cps =
                    cur_snapshot.accepts.saturating_sub(prev_snapshot.accepts) as f64 / dt_secs;
                // Connection lifecycle gauges (#79 round 6). `connections_open`
                // is a live gauge — read straight from the counter snapshot
                // rather than a delta — and `total_opened` / `total_closed`
                // are cumulative.
                let conn_open = cur_snapshot.connections_open;
                let conn_opened = cur_snapshot.accepts;
                let conn_closed = cur_snapshot.connections_closed;
                prev_snapshot = cur_snapshot;
                prev_sample_at = now;

                // Only log every 10 refreshes to avoid spam
                if refresh_count.is_multiple_of(10) {
                    tracing::debug!(
                        "System metrics updated: CPU={:.1}%, Mem={}MB, Threads={}, TPS={:.1}, RPS200={:.1}, CPS={:.1}",
                        cpu_usage,
                        memory_mb_u64,
                        active_threads,
                        tps,
                        rps_200,
                        cps,
                    );
                }

                state_clone
                    .update_system_metrics(memory_mb_u64, cpu_usage as f64, active_threads)
                    .await;
                state_clone.update_rate_metrics(tps, rps_200, cps).await;
                state_clone.update_connection_metrics(conn_open, conn_opened, conn_closed).await;

                if let Some(file) = metrics_log.as_mut() {
                    let m = state_clone.metrics.read().await;
                    let total_reqs = m.total_requests;
                    let err_rate = if total_reqs == 0 {
                        0.0
                    } else {
                        let err: u64 = m.errors_by_endpoint.values().sum();
                        err as f64 / total_reqs as f64
                    };
                    drop(m);
                    let _ = writeln!(
                        file,
                        "{},{:.2},{},{},{:.6},{:.2},{:.2},{:.2}",
                        Utc::now().to_rfc3339(),
                        cpu_usage,
                        memory_mb_u64,
                        total_reqs,
                        err_rate,
                        tps,
                        rps_200,
                        cps,
                    );
                    let _ = file.flush();
                }

                refresh_count += 1;

                // Sleep for 10 seconds between updates
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
    }

    /// Create new admin state
    ///
    /// # Arguments
    /// * `http_server_addr` - HTTP server address
    /// * `ws_server_addr` - WebSocket server address
    /// * `grpc_server_addr` - gRPC server address
    /// * `graphql_server_addr` - GraphQL server address
    /// * `api_enabled` - Whether API endpoints are enabled
    /// * `admin_port` - Admin server port
    /// * `chaos_api_state` - Optional chaos API state for hot-reload support
    /// * `latency_injector` - Optional latency injector for hot-reload support
    /// * `mockai` - Optional MockAI instance for hot-reload support
    /// * `continuum_config` - Optional Reality Continuum configuration
    /// * `virtual_clock` - Optional virtual clock for time-based progression
    /// * `recorder` - Optional traffic recorder
    /// * `federation` - Optional federation instance
    /// * `vbr_engine` - Optional VBR engine
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        http_server_addr: Option<std::net::SocketAddr>,
        ws_server_addr: Option<std::net::SocketAddr>,
        grpc_server_addr: Option<std::net::SocketAddr>,
        graphql_server_addr: Option<std::net::SocketAddr>,
        api_enabled: bool,
        admin_port: u16,
        chaos_api_state: Option<Arc<mockforge_chaos::api::ChaosApiState>>,
        latency_injector: Option<Arc<RwLock<mockforge_foundation::latency::LatencyInjector>>>,
        mockai: Option<Arc<RwLock<mockforge_core::intelligent_behavior::MockAI>>>,
        continuum_config: Option<mockforge_core::ContinuumConfig>,
        virtual_clock: Option<Arc<mockforge_core::VirtualClock>>,
        recorder: Option<Arc<mockforge_recorder::Recorder>>,
        federation: Option<Arc<mockforge_federation::Federation>>,
        vbr_engine: Option<Arc<mockforge_vbr::VbrEngine>>,
    ) -> Self {
        let start_time = Utc::now();

        Self {
            http_server_addr,
            ws_server_addr,
            grpc_server_addr,
            graphql_server_addr,
            api_enabled,
            admin_port,
            start_time,
            metrics: Arc::new(RwLock::new(RequestMetrics::default())),
            system_metrics: Arc::new(RwLock::new(SystemMetrics {
                memory_usage_mb: 0,
                cpu_usage_percent: 0.0,
                active_threads: 0,
                peak_memory_usage_mb: 0,
                peak_cpu_usage_percent: 0.0,
                peak_error_rate: 0.0,
                peaks_since: Utc::now(),
                tps: 0.0,
                peak_tps: 0.0,
                rps_200: 0.0,
                peak_rps_200: 0.0,
                cps: 0.0,
                peak_cps: 0.0,
                connections_open: 0,
                connections_total_opened: 0,
                connections_total_closed: 0,
                peak_connections_open: 0,
            })),
            config: Arc::new(RwLock::new(ConfigurationState {
                latency_profile: LatencyProfile {
                    name: "default".to_string(),
                    base_ms: 50,
                    jitter_ms: 20,
                    tag_overrides: HashMap::new(),
                },
                fault_config: FaultConfig {
                    enabled: false,
                    failure_rate: 0.0,
                    status_codes: vec![500, 502, 503],
                    active_failures: 0,
                },
                proxy_config: ProxyConfig {
                    enabled: false,
                    upstream_url: None,
                    timeout_seconds: 30,
                    requests_proxied: 0,
                },
                validation_settings: ValidationSettings {
                    mode: "enforce".to_string(),
                    aggregate_errors: true,
                    validate_responses: false,
                    overrides: HashMap::new(),
                },
                traffic_shaping: TrafficShapingConfig {
                    enabled: false,
                    bandwidth: crate::models::BandwidthConfig {
                        enabled: false,
                        max_bytes_per_sec: 1_048_576,
                        burst_capacity_bytes: 10_485_760,
                        tag_overrides: HashMap::new(),
                    },
                    burst_loss: crate::models::BurstLossConfig {
                        enabled: false,
                        burst_probability: 0.1,
                        burst_duration_ms: 5000,
                        loss_rate_during_burst: 0.5,
                        recovery_time_ms: 30000,
                        tag_overrides: HashMap::new(),
                    },
                },
                protocols: crate::models::ProtocolsState {
                    http: true,
                    graphql: true,
                    grpc: true,
                    websocket: true,
                    smtp: false,
                    mqtt: false,
                    ftp: false,
                    kafka: false,
                    rabbitmq: false,
                    amqp: false,
                    tcp: false,
                },
                ai_mode: None,
            })),
            logs: Arc::new(RwLock::new(Vec::new())),
            time_series: Arc::new(RwLock::new(TimeSeriesData::default())),
            restart_status: Arc::new(RwLock::new(RestartStatus {
                in_progress: false,
                initiated_at: None,
                reason: None,
                success: None,
            })),
            smoke_test_results: Arc::new(RwLock::new(Vec::new())),
            import_history: Arc::new(RwLock::new(Vec::new())),
            workspace_registry: None,
            ai_conversations: mockforge_core::ai_studio::get_conversation_store(),
            workspace_persistence: Arc::new(WorkspacePersistence::new("./workspaces")),
            plugin_registry: Arc::new(RwLock::new(PluginRegistry::new())),
            reality_engine: Arc::new(RwLock::new(mockforge_core::RealityEngine::new())),
            continuum_engine: Arc::new(RwLock::new({
                let config = continuum_config.unwrap_or_default();
                if let Some(clock) = virtual_clock {
                    mockforge_core::RealityContinuumEngine::with_virtual_clock(config, clock)
                } else {
                    mockforge_core::RealityContinuumEngine::new(config)
                }
            })),
            chaos_api_state,
            latency_injector,
            mockai,
            recorder,
            federation,
            vbr_engine,
        }
    }

    /// Record a request
    pub async fn record_request(
        &self,
        method: &str,
        path: &str,
        status_code: u16,
        response_time_ms: u64,
        error: Option<String>,
    ) {
        let mut metrics = self.metrics.write().await;

        metrics.total_requests += 1;
        let endpoint = format!("{} {}", method, path);
        *metrics.requests_by_endpoint.entry(endpoint.clone()).or_insert(0) += 1;

        if status_code >= 400 {
            *metrics.errors_by_endpoint.entry(endpoint.clone()).or_insert(0) += 1;
        }

        // Keep only last 100 response times globally
        metrics.response_times.push(response_time_ms);
        if metrics.response_times.len() > 100 {
            metrics.response_times.remove(0);
        }

        // Keep only last 50 response times per endpoint
        let endpoint_times = metrics
            .response_times_by_endpoint
            .entry(endpoint.clone())
            .or_insert_with(Vec::new);
        endpoint_times.push(response_time_ms);
        if endpoint_times.len() > 50 {
            endpoint_times.remove(0);
        }

        // Update last request timestamp for this endpoint
        metrics.last_request_by_endpoint.insert(endpoint, Utc::now());

        // Capture total_requests before releasing the lock
        let total_requests = metrics.total_requests;

        // Release metrics lock before acquiring other locks
        drop(metrics);

        // Update time series data for request count and response time
        self.update_time_series_on_request(response_time_ms, total_requests).await;

        // Record the log
        let mut logs = self.logs.write().await;
        let log_entry = RequestLog {
            id: format!("req_{}", total_requests),
            timestamp: Utc::now(),
            method: method.to_string(),
            path: path.to_string(),
            status_code,
            response_time_ms,
            client_ip: None,
            user_agent: None,
            headers: HashMap::new(),
            response_size_bytes: 0,
            error_message: error,
            server_type: None,
            proxied: false,
            passthrough_target: None,
        };

        logs.push(log_entry);

        // Keep only last 1000 logs
        if logs.len() > 1000 {
            logs.remove(0);
        }
    }

    /// Get current metrics
    pub async fn get_metrics(&self) -> RequestMetrics {
        self.metrics.read().await.clone()
    }

    /// Update system metrics, also tracking lifetime peaks of memory, CPU,
    /// and error rate so long-running test runs can see worst-case resource use.
    pub async fn update_system_metrics(&self, memory_mb: u64, cpu_percent: f64, threads: u32) {
        // Compute current error rate from request metrics first (read lock).
        // RequestMetrics tracks errors per-endpoint (status >= 400 — see logs aggregation),
        // so total errors is the sum of those buckets.
        let cur_err_rate = {
            let m = self.metrics.read().await;
            if m.total_requests == 0 {
                0.0
            } else {
                let errors: u64 = m.errors_by_endpoint.values().sum();
                errors as f64 / m.total_requests as f64
            }
        };

        let mut system_metrics = self.system_metrics.write().await;
        system_metrics.memory_usage_mb = memory_mb;
        system_metrics.cpu_usage_percent = cpu_percent;
        system_metrics.active_threads = threads;
        if memory_mb > system_metrics.peak_memory_usage_mb {
            system_metrics.peak_memory_usage_mb = memory_mb;
        }
        if cpu_percent > system_metrics.peak_cpu_usage_percent {
            system_metrics.peak_cpu_usage_percent = cpu_percent;
        }
        if cur_err_rate > system_metrics.peak_error_rate {
            system_metrics.peak_error_rate = cur_err_rate;
        }
        drop(system_metrics);

        // Update time series data
        self.update_time_series_data(memory_mb as f64, cpu_percent).await;
    }

    /// Reset peak counters to current values. Useful at the start of a new test run.
    pub async fn reset_metric_peaks(&self) {
        let mut sm = self.system_metrics.write().await;
        sm.peak_memory_usage_mb = sm.memory_usage_mb;
        sm.peak_cpu_usage_percent = sm.cpu_usage_percent;
        sm.peak_error_rate = 0.0;
        sm.peak_tps = sm.tps;
        sm.peak_rps_200 = sm.rps_200;
        sm.peak_cps = sm.cps;
        sm.peak_connections_open = sm.connections_open;
        sm.peaks_since = Utc::now();
    }

    /// Update per-second rate metrics (TPS / RPS / CPS) and their peaks.
    /// Called from the system-monitoring background task once per tick.
    pub async fn update_rate_metrics(&self, tps: f64, rps_200: f64, cps: f64) {
        let mut sm = self.system_metrics.write().await;
        sm.tps = tps;
        sm.rps_200 = rps_200;
        sm.cps = cps;
        if tps > sm.peak_tps {
            sm.peak_tps = tps;
        }
        if rps_200 > sm.peak_rps_200 {
            sm.peak_rps_200 = rps_200;
        }
        if cps > sm.peak_cps {
            sm.peak_cps = cps;
        }
    }

    /// Update connection-lifecycle metrics. `open` is the live gauge,
    /// `total_opened` and `total_closed` are cumulative counters.
    /// Issue #79 round 6 — Srikanth's "show open/closed/total" ask.
    pub async fn update_connection_metrics(&self, open: u64, total_opened: u64, total_closed: u64) {
        let mut sm = self.system_metrics.write().await;
        sm.connections_open = open;
        sm.connections_total_opened = total_opened;
        sm.connections_total_closed = total_closed;
        if open > sm.peak_connections_open {
            sm.peak_connections_open = open;
        }
    }

    /// Update time series data with new metrics
    async fn update_time_series_data(&self, memory_mb: f64, cpu_percent: f64) {
        let now = Utc::now();
        let mut time_series = self.time_series.write().await;

        // Add memory usage data point
        time_series.memory_usage.push(TimeSeriesPoint {
            timestamp: now,
            value: memory_mb,
        });

        // Add CPU usage data point
        time_series.cpu_usage.push(TimeSeriesPoint {
            timestamp: now,
            value: cpu_percent,
        });

        // Add request count data point (from current metrics)
        let metrics = self.metrics.read().await;
        time_series.request_count.push(TimeSeriesPoint {
            timestamp: now,
            value: metrics.total_requests as f64,
        });

        // Add average response time data point
        let avg_response_time = if !metrics.response_times.is_empty() {
            metrics.response_times.iter().sum::<u64>() as f64 / metrics.response_times.len() as f64
        } else {
            0.0
        };
        time_series.response_time.push(TimeSeriesPoint {
            timestamp: now,
            value: avg_response_time,
        });

        // Keep only last 100 data points for each metric to prevent memory bloat
        const MAX_POINTS: usize = 100;
        if time_series.memory_usage.len() > MAX_POINTS {
            time_series.memory_usage.remove(0);
        }
        if time_series.cpu_usage.len() > MAX_POINTS {
            time_series.cpu_usage.remove(0);
        }
        if time_series.request_count.len() > MAX_POINTS {
            time_series.request_count.remove(0);
        }
        if time_series.response_time.len() > MAX_POINTS {
            time_series.response_time.remove(0);
        }
    }

    /// Get system metrics
    pub async fn get_system_metrics(&self) -> SystemMetrics {
        self.system_metrics.read().await.clone()
    }

    /// Get time series data
    pub async fn get_time_series_data(&self) -> TimeSeriesData {
        self.time_series.read().await.clone()
    }

    /// Get restart status
    pub async fn get_restart_status(&self) -> RestartStatus {
        self.restart_status.read().await.clone()
    }

    /// Initiate server restart
    pub async fn initiate_restart(&self, reason: String) -> Result<()> {
        let mut status = self.restart_status.write().await;

        if status.in_progress {
            return Err(Error::internal("Restart already in progress".to_string()));
        }

        status.in_progress = true;
        status.initiated_at = Some(Utc::now());
        status.reason = Some(reason);
        status.success = None;

        Ok(())
    }

    /// Complete restart (success or failure)
    pub async fn complete_restart(&self, success: bool) {
        let mut status = self.restart_status.write().await;
        status.in_progress = false;
        status.success = Some(success);
    }

    /// Get smoke test results
    pub async fn get_smoke_test_results(&self) -> Vec<SmokeTestResult> {
        self.smoke_test_results.read().await.clone()
    }

    /// Update smoke test result
    pub async fn update_smoke_test_result(&self, result: SmokeTestResult) {
        let mut results = self.smoke_test_results.write().await;

        // Find existing result by ID and update, or add new one
        if let Some(existing) = results.iter_mut().find(|r| r.id == result.id) {
            *existing = result;
        } else {
            results.push(result);
        }

        // Keep only last 100 test results
        if results.len() > 100 {
            results.remove(0);
        }
    }

    /// Clear all smoke test results
    pub async fn clear_smoke_test_results(&self) {
        let mut results = self.smoke_test_results.write().await;
        results.clear();
    }

    /// Update time series data when a request is recorded
    async fn update_time_series_on_request(&self, response_time_ms: u64, total_requests: u64) {
        let now = Utc::now();
        let mut time_series = self.time_series.write().await;

        // Add request count data point
        time_series.request_count.push(TimeSeriesPoint {
            timestamp: now,
            value: total_requests as f64,
        });

        // Add response time data point
        time_series.response_time.push(TimeSeriesPoint {
            timestamp: now,
            value: response_time_ms as f64,
        });

        // Keep only last 100 data points for each metric to prevent memory bloat
        const MAX_POINTS: usize = 100;
        if time_series.request_count.len() > MAX_POINTS {
            time_series.request_count.remove(0);
        }
        if time_series.response_time.len() > MAX_POINTS {
            time_series.response_time.remove(0);
        }
    }

    /// Get current configuration
    pub async fn get_config(&self) -> ConfigurationState {
        self.config.read().await.clone()
    }

    /// Update latency configuration
    pub async fn update_latency_config(
        &self,
        base_ms: u64,
        jitter_ms: u64,
        tag_overrides: HashMap<String, u64>,
    ) {
        let mut config = self.config.write().await;
        config.latency_profile.base_ms = base_ms;
        config.latency_profile.jitter_ms = jitter_ms;
        config.latency_profile.tag_overrides = tag_overrides;
    }

    /// Update fault configuration
    pub async fn update_fault_config(
        &self,
        enabled: bool,
        failure_rate: f64,
        status_codes: Vec<u16>,
    ) {
        let mut config = self.config.write().await;
        config.fault_config.enabled = enabled;
        config.fault_config.failure_rate = failure_rate;
        config.fault_config.status_codes = status_codes;
    }

    /// Update proxy configuration
    pub async fn update_proxy_config(
        &self,
        enabled: bool,
        upstream_url: Option<String>,
        timeout_seconds: u64,
    ) {
        let mut config = self.config.write().await;
        config.proxy_config.enabled = enabled;
        config.proxy_config.upstream_url = upstream_url;
        config.proxy_config.timeout_seconds = timeout_seconds;
    }

    /// Update protocol enable/disable state
    pub async fn update_protocols_config(&self, protocols: crate::models::ProtocolsState) {
        let mut config = self.config.write().await;
        config.protocols = protocols;
    }

    /// Update validation settings
    pub async fn update_validation_config(
        &self,
        mode: String,
        aggregate_errors: bool,
        validate_responses: bool,
        overrides: HashMap<String, String>,
    ) {
        let mut config = self.config.write().await;
        config.validation_settings.mode = mode;
        config.validation_settings.aggregate_errors = aggregate_errors;
        config.validation_settings.validate_responses = validate_responses;
        config.validation_settings.overrides = overrides;
    }

    /// Update the server-wide default AI mode.
    /// `mode` must be `"live"` or `"generate_once_freeze"`; other values are rejected.
    pub async fn update_ai_mode_config(
        &self,
        mode: Option<String>,
    ) -> std::result::Result<(), String> {
        if let Some(ref m) = mode {
            if m != "live" && m != "generate_once_freeze" {
                return Err(format!("invalid ai_mode: {}", m));
            }
        }
        let mut config = self.config.write().await;
        config.ai_mode = mode;
        Ok(())
    }

    /// Resolve the server-wide default `AiMode`, parsing the stored string.
    /// Returns `None` for unset, the parsed enum otherwise. Invalid stored values map to `None`.
    pub async fn ai_mode_default(&self) -> Option<mockforge_core::ai_studio::config::AiMode> {
        let config = self.config.read().await;
        match config.ai_mode.as_deref() {
            Some("live") => Some(mockforge_core::ai_studio::config::AiMode::Live),
            Some("generate_once_freeze") => {
                Some(mockforge_core::ai_studio::config::AiMode::GenerateOnceFreeze)
            }
            _ => None,
        }
    }

    /// Get filtered logs
    pub async fn get_logs_filtered(&self, filter: &LogFilter) -> Vec<RequestLog> {
        let logs = self.logs.read().await;

        logs.iter()
            .rev() // Most recent first
            .filter(|log| {
                if let Some(ref method) = filter.method {
                    if log.method != *method {
                        return false;
                    }
                }
                if let Some(ref path_pattern) = filter.path_pattern {
                    if !log.path.contains(path_pattern) {
                        return false;
                    }
                }
                if let Some(status) = filter.status_code {
                    if log.status_code != status {
                        return false;
                    }
                }
                true
            })
            .take(filter.limit.unwrap_or(100))
            .cloned()
            .collect()
    }

    /// Clear all logs
    pub async fn clear_logs(&self) {
        let mut logs = self.logs.write().await;
        logs.clear();
    }
}

/// Serve the main admin interface
pub async fn serve_admin_html() -> Html<&'static str> {
    Html(crate::get_admin_html())
}

/// Serve admin CSS
pub async fn serve_admin_css() -> ([(http::HeaderName, &'static str); 1], &'static str) {
    ([(http::header::CONTENT_TYPE, "text/css")], crate::get_admin_css())
}

/// Serve admin JavaScript
pub async fn serve_admin_js() -> ([(http::HeaderName, &'static str); 1], &'static str) {
    ([(http::header::CONTENT_TYPE, "application/javascript")], crate::get_admin_js())
}

/// Get dashboard data
pub async fn get_dashboard(State(state): State<AdminState>) -> Json<ApiResponse<DashboardData>> {
    let uptime = Utc::now().signed_duration_since(state.start_time).num_seconds() as u64;

    // Get system metrics from state
    let system_metrics = state.get_system_metrics().await;
    let _config = state.get_config().await;

    // Get recent logs and calculate metrics from centralized logger
    let (recent_logs, calculated_metrics): (Vec<RequestLog>, RequestMetrics) =
        if let Some(global_logger) = mockforge_core::get_global_logger() {
            // Get all logs to calculate metrics
            let all_logs = global_logger.get_recent_logs(None).await;
            let recent_logs_subset = global_logger.get_recent_logs(Some(20)).await;

            // Calculate metrics from logs
            let total_requests = all_logs.len() as u64;
            let mut requests_by_endpoint = HashMap::new();
            let mut errors_by_endpoint = HashMap::new();
            let mut response_times = Vec::new();
            let mut last_request_by_endpoint = HashMap::new();

            for log in &all_logs {
                let endpoint_key = format!("{} {}", log.method, log.path);
                *requests_by_endpoint.entry(endpoint_key.clone()).or_insert(0) += 1;

                if request_failed(log) {
                    *errors_by_endpoint.entry(endpoint_key.clone()).or_insert(0) += 1;
                }

                response_times.push(log.response_time_ms);
                last_request_by_endpoint.insert(endpoint_key, log.timestamp);
            }

            let calculated_metrics = RequestMetrics {
                total_requests,
                active_connections: 0, // We don't track this from logs
                requests_by_endpoint,
                response_times,
                response_times_by_endpoint: HashMap::new(), // Simplified for now
                errors_by_endpoint,
                last_request_by_endpoint,
            };

            // Convert to RequestLog format for admin UI
            let recent_logs = recent_logs_subset.into_iter().map(logged_request).collect();

            (recent_logs, calculated_metrics)
        } else {
            // Fallback to local logs if centralized logger not available
            let logs = state.logs.read().await;
            let recent_logs = logs.iter().rev().take(10).cloned().collect();
            let metrics = state.get_metrics().await;
            (recent_logs, metrics)
        };

    let metrics = calculated_metrics;

    let system_info = SystemInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        uptime_seconds: uptime,
        memory_usage_mb: system_metrics.memory_usage_mb,
        cpu_usage_percent: system_metrics.cpu_usage_percent,
        active_threads: system_metrics.active_threads as usize,
        total_routes: metrics.requests_by_endpoint.len(),
        total_fixtures: count_fixtures().unwrap_or(0),
        peak_memory_usage_mb: system_metrics.peak_memory_usage_mb,
        peak_cpu_usage_percent: system_metrics.peak_cpu_usage_percent,
        peak_error_rate: system_metrics.peak_error_rate,
        peaks_since: system_metrics.peaks_since,
        tps: system_metrics.tps,
        peak_tps: system_metrics.peak_tps,
        rps_200: system_metrics.rps_200,
        peak_rps_200: system_metrics.peak_rps_200,
        cps: system_metrics.cps,
        peak_cps: system_metrics.peak_cps,
        connections_open: system_metrics.connections_open,
        connections_total_opened: system_metrics.connections_total_opened,
        connections_total_closed: system_metrics.connections_total_closed,
        peak_connections_open: system_metrics.peak_connections_open,
    };

    let servers = vec![
        ServerStatus {
            server_type: "HTTP".to_string(),
            address: state.http_server_addr.map(|addr| addr.to_string()),
            running: state.http_server_addr.is_some(),
            start_time: Some(state.start_time),
            uptime_seconds: Some(uptime),
            active_connections: metrics.active_connections,
            total_requests: count_requests_by_server_type(&metrics, "HTTP"),
        },
        ServerStatus {
            server_type: "WebSocket".to_string(),
            address: state.ws_server_addr.map(|addr| addr.to_string()),
            running: state.ws_server_addr.is_some(),
            start_time: Some(state.start_time),
            uptime_seconds: Some(uptime),
            active_connections: metrics.active_connections / 2, // Estimate
            total_requests: count_requests_by_server_type(&metrics, "WebSocket"),
        },
        ServerStatus {
            server_type: "gRPC".to_string(),
            address: state.grpc_server_addr.map(|addr| addr.to_string()),
            running: state.grpc_server_addr.is_some(),
            start_time: Some(state.start_time),
            uptime_seconds: Some(uptime),
            active_connections: metrics.active_connections / 3, // Estimate
            total_requests: count_requests_by_server_type(&metrics, "gRPC"),
        },
    ];

    // Build routes info from actual request metrics
    let mut routes = Vec::new();
    for (endpoint, count) in &metrics.requests_by_endpoint {
        let parts: Vec<&str> = endpoint.splitn(2, ' ').collect();
        if parts.len() == 2 {
            let method = parts[0].to_string();
            let path = parts[1].to_string();
            let error_count = *metrics.errors_by_endpoint.get(endpoint).unwrap_or(&0);

            routes.push(RouteInfo {
                method: Some(method.clone()),
                path: path.clone(),
                priority: 0,
                has_fixtures: route_has_fixtures(&method, &path),
                latency_ms: calculate_endpoint_latency(&metrics, endpoint),
                request_count: *count,
                last_request: get_endpoint_last_request(&metrics, endpoint),
                error_count,
            });
        }
    }

    let dashboard = DashboardData {
        server_info: ServerInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            build_time: option_env!("VERGEN_BUILD_TIMESTAMP").unwrap_or("unknown").to_string(),
            git_sha: option_env!("VERGEN_GIT_SHA").unwrap_or("unknown").to_string(),
            http_server: state.http_server_addr.map(|addr| addr.to_string()),
            ws_server: state.ws_server_addr.map(|addr| addr.to_string()),
            grpc_server: state.grpc_server_addr.map(|addr| addr.to_string()),
            graphql_server: state.graphql_server_addr.map(|addr| addr.to_string()),
            api_enabled: state.api_enabled,
            admin_port: state.admin_port,
        },
        system_info: DashboardSystemInfo {
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            uptime,
            memory_usage: system_metrics.memory_usage_mb * 1024 * 1024, // Convert MB to bytes
        },
        metrics: SimpleMetricsData {
            total_requests: metrics.requests_by_endpoint.values().sum(),
            active_requests: metrics.active_connections,
            average_response_time: if metrics.response_times.is_empty() {
                0.0
            } else {
                metrics.response_times.iter().sum::<u64>() as f64
                    / metrics.response_times.len() as f64
            },
            error_rate: {
                let total_requests = metrics.requests_by_endpoint.values().sum::<u64>();
                let total_errors = metrics.errors_by_endpoint.values().sum::<u64>();
                if total_requests == 0 {
                    0.0
                } else {
                    total_errors as f64 / total_requests as f64
                }
            },
        },
        servers,
        recent_logs,
        system: system_info,
    };

    Json(ApiResponse::success(dashboard))
}

/// Get routes from the global route store (populated by the HTTP server at startup)
pub async fn get_routes() -> impl IntoResponse {
    let routes = mockforge_core::request_logger::get_global_routes();
    let json = serde_json::json!({
        "routes": routes,
        "total": routes.len()
    });
    (
        StatusCode::OK,
        [("content-type", "application/json")],
        serde_json::to_string(&json).unwrap_or_else(|_| r#"{"routes":[]}"#.to_string()),
    )
}

/// Get server info (HTTP server address for API calls)
pub async fn get_server_info(State(state): State<AdminState>) -> Json<serde_json::Value> {
    Json(json!({
        "http_server": state.http_server_addr.map(|addr| addr.to_string()),
        "ws_server": state.ws_server_addr.map(|addr| addr.to_string()),
        "grpc_server": state.grpc_server_addr.map(|addr| addr.to_string()),
        "admin_port": state.admin_port
    }))
}

/// Server-side conformance violations — see #79 round 12.
///
/// Mirrors what `mockforge-http`'s `/__mockforge/api/conformance/violations`
/// exposes, but on the admin server too so the TUI (which talks to the
/// admin port) can render the new `Conformance` tab. Without this,
/// v0.3.145 surfaced the endpoint only on the HTTP-mock port and the
/// TUI got the SPA HTML fallback when it tried to poll.
pub async fn get_conformance_violations(
    Query(q): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let snap = mockforge_foundation::conformance_violations::snapshot();
    let total = snap.len();
    let total_seen = mockforge_foundation::conformance_violations::total_seen();
    let total_ok = mockforge_foundation::conformance_violations::total_ok();
    let limit: Option<usize> = q.get("limit").and_then(|s| s.parse().ok());
    let limited: Vec<_> = match limit {
        Some(n) => snap.into_iter().take(n).collect(),
        None => snap,
    };
    // `total` = entries currently in the 256-cap ring buffer;
    // `total_seen` = lifetime count of violations (Issue #79 r15);
    // `total_ok` = lifetime count of conformant requests (round 17.1).
    Json(json!({
        "violations": limited,
        "total": total,
        "total_seen": total_seen,
        "total_ok": total_ok,
    }))
}

/// Clear the server-side conformance violation ring buffer.
pub async fn clear_conformance_violations() -> impl IntoResponse {
    let n = mockforge_foundation::conformance_violations::len();
    mockforge_foundation::conformance_violations::clear();
    Json(json!({"cleared": n}))
}

/// Issue #79 round 13 — feed of requests for paths the loaded OpenAPI
/// spec doesn't know about. Surfaces server/client spec drift (Srikanth's
/// (a) ask). Backed by `mockforge_foundation::unknown_paths`.
pub async fn get_unknown_paths(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let snap = mockforge_foundation::unknown_paths::snapshot();
    let total = snap.len();
    let total_seen = mockforge_foundation::unknown_paths::total_seen();
    let limit: Option<usize> = q.get("limit").and_then(|s| s.parse().ok());
    let limited: Vec<_> = match limit {
        Some(n) => snap.into_iter().take(n).collect(),
        None => snap,
    };
    Json(json!({"requests": limited, "total": total, "total_seen": total_seen}))
}

/// Clear the unknown-paths ring buffer.
pub async fn clear_unknown_paths() -> impl IntoResponse {
    let n = mockforge_foundation::unknown_paths::len();
    mockforge_foundation::unknown_paths::clear();
    Json(json!({"cleared": n}))
}

/// Get health check status
pub async fn get_health() -> Json<HealthCheck> {
    Json(
        HealthCheck::healthy()
            .with_service("http".to_string(), "healthy".to_string())
            .with_service("websocket".to_string(), "healthy".to_string())
            .with_service("grpc".to_string(), "healthy".to_string()),
    )
}

/// Header names whose values never leave the admin API, even for an
/// authenticated caller (#1019). The request logger already drops most of
/// them; this is the last line in case a capture path does not.
const SENSITIVE_HEADER_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-mockforge-management-token",
];

/// Replace the values of credential-bearing headers with `[REDACTED]`
pub(crate) fn redact_sensitive_headers(
    headers: HashMap<String, String>,
) -> HashMap<String, String> {
    headers
        .into_iter()
        .map(|(name, value)| {
            let lower = name.to_ascii_lowercase();
            if SENSITIVE_HEADER_NAMES.contains(&lower.as_str())
                || lower.contains("token")
                || lower.contains("secret")
                || lower.contains("password")
            {
                (name, "[REDACTED]".to_string())
            } else {
                (name, value)
            }
        })
        .collect()
}

/// A logged request as the admin API shows it: its headers redacted, the
/// server that took it, and the real service it was forwarded to, if any.
fn logged_request(log: mockforge_core::request_logger::RequestLogEntry) -> RequestLog {
    let passthrough_target = log.metadata.get("passthrough_target").cloned();
    RequestLog {
        id: log.id,
        timestamp: log.timestamp,
        method: log.method,
        path: log.path,
        status_code: log.status_code,
        response_time_ms: log.response_time_ms,
        client_ip: log.client_ip,
        user_agent: log.user_agent,
        headers: redact_sensitive_headers(log.headers),
        response_size_bytes: log.response_size_bytes,
        error_message: log.error_message,
        server_type: Some(log.server_type),
        proxied: passthrough_target.is_some(),
        passthrough_target,
    }
}

/// Whether a logged request failed. A gRPC status is not an HTTP one: `OK` is
/// 0 and every other code is a failure.
fn request_failed(log: &mockforge_core::request_logger::RequestLogEntry) -> bool {
    if log.server_type == "gRPC" {
        log.status_code != 0
    } else {
        log.status_code >= 400
    }
}

/// Mask the `user:password@` part of a URL
pub(crate) fn redact_url_userinfo(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let authority_start = scheme_end + 3;
    let rest = &url[authority_start..];
    let authority_len = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..authority_len].rfind('@') {
        Some(at) => format!("{}***{}", &url[..authority_start], &rest[at..]),
        None => url.to_string(),
    }
}

/// Get request logs with optional filtering
pub async fn get_logs(
    State(state): State<AdminState>,
    Query(params): Query<HashMap<String, String>>,
) -> Json<ApiResponse<Vec<RequestLog>>> {
    let mut filter = LogFilter::default();

    if let Some(method) = params.get("method") {
        filter.method = Some(method.clone());
    }
    if let Some(path) = params.get("path") {
        filter.path_pattern = Some(path.clone());
    }
    if let Some(status) = params.get("status").and_then(|s| s.parse().ok()) {
        filter.status_code = Some(status);
    }
    if let Some(limit) = params.get("limit").and_then(|s| s.parse().ok()) {
        filter.limit = Some(limit);
    }

    // Get logs from centralized logger (same as dashboard)
    let logs = if let Some(global_logger) = mockforge_core::get_global_logger() {
        // Get logs from centralized logger
        let centralized_logs = global_logger.get_recent_logs(filter.limit).await;

        // Convert to RequestLog format and apply filters
        centralized_logs
            .into_iter()
            .filter(|log| {
                if let Some(ref method) = filter.method {
                    if log.method != *method {
                        return false;
                    }
                }
                if let Some(ref path_pattern) = filter.path_pattern {
                    if !log.path.contains(path_pattern) {
                        return false;
                    }
                }
                if let Some(status) = filter.status_code {
                    if log.status_code != status {
                        return false;
                    }
                }
                true
            })
            .map(logged_request)
            .collect()
    } else {
        // Fallback to local logs if centralized logger not available
        state.get_logs_filtered(&filter).await
    };

    Json(ApiResponse::success(logs))
}

/// Get reality trace metadata for a specific request
///
/// GET /__mockforge/api/reality/trace/:request_id
pub async fn get_reality_trace(
    Path(request_id): Path<String>,
) -> Json<ApiResponse<Option<mockforge_core::request_logger::RealityTraceMetadata>>> {
    if let Some(global_logger) = mockforge_core::get_global_logger() {
        let logs = global_logger.get_recent_logs(None).await;
        if let Some(log_entry) = logs.into_iter().find(|log| log.id == request_id) {
            Json(ApiResponse::success(log_entry.reality_metadata))
        } else {
            Json(ApiResponse::error(format!("Request {} not found", request_id)))
        }
    } else {
        Json(ApiResponse::error("Request logger not initialized".to_string()))
    }
}

/// Get response generation trace for a specific request
///
/// GET /__mockforge/api/reality/response-trace/:request_id
pub async fn get_response_trace(
    Path(request_id): Path<String>,
) -> Json<ApiResponse<Option<serde_json::Value>>> {
    if let Some(global_logger) = mockforge_core::get_global_logger() {
        let logs = global_logger.get_recent_logs(None).await;
        if let Some(log_entry) = logs.into_iter().find(|log| log.id == request_id) {
            // Response generation trace would be stored in metadata
            // For now, return the metadata as JSON
            let trace = log_entry
                .metadata
                .get("response_generation_trace")
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
            Json(ApiResponse::success(trace))
        } else {
            Json(ApiResponse::error(format!("Request {} not found", request_id)))
        }
    } else {
        Json(ApiResponse::error("Request logger not initialized".to_string()))
    }
}

// Configuration for recent logs display
const RECENT_LOGS_LIMIT: usize = 20;
const RECENT_LOGS_TTL_MINUTES: i64 = 5;

/// SSE endpoint for real-time log streaming
pub async fn logs_sse(
    State(_state): State<AdminState>,
) -> Sse<impl Stream<Item = std::result::Result<Event, Infallible>>> {
    tracing::info!("SSE endpoint /logs/sse accessed - starting real-time log streaming for recent requests only");

    let stream = stream::unfold(std::collections::HashSet::new(), |mut seen_ids| async move {
        tokio::time::sleep(Duration::from_millis(500)).await;

        // Get recent logs from centralized logger (limit to recent entries for dashboard)
        if let Some(global_logger) = mockforge_core::get_global_logger() {
            let centralized_logs = global_logger.get_recent_logs(Some(RECENT_LOGS_LIMIT)).await;

            tracing::debug!(
                "SSE: Checking logs - total logs: {}, seen logs: {}",
                centralized_logs.len(),
                seen_ids.len()
            );

            // Filter for recent logs within TTL
            let now = Utc::now();
            let ttl_cutoff = now - chrono::Duration::minutes(RECENT_LOGS_TTL_MINUTES);

            // Find new logs that haven't been seen before
            let new_logs: Vec<RequestLog> = centralized_logs
                .into_iter()
                .filter(|log| {
                    // Only include logs from the last X minutes and not yet seen
                    log.timestamp > ttl_cutoff && !seen_ids.contains(&log.id)
                })
                .map(logged_request)
                .collect();

            // Add new log IDs to the seen set
            for log in &new_logs {
                seen_ids.insert(log.id.clone());
            }

            // Send new logs if any
            if !new_logs.is_empty() {
                tracing::info!("SSE: Sending {} new logs to client", new_logs.len());

                let event_data = serde_json::to_string(&new_logs).unwrap_or_default();
                let event = Ok(Event::default().event("new_logs").data(event_data));

                return Some((event, seen_ids));
            }
        }

        // Send keep-alive
        let event = Ok(Event::default().event("keep_alive").data(""));
        Some((event, seen_ids))
    });

    Sse::new(stream).keep_alive(
        axum::response::sse::KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive-text"),
    )
}

/// Get metrics data
pub async fn get_metrics(State(state): State<AdminState>) -> Json<ApiResponse<MetricsData>> {
    // Get metrics from global logger (same as get_dashboard)
    let metrics = if let Some(global_logger) = mockforge_core::get_global_logger() {
        let all_logs = global_logger.get_recent_logs(None).await;

        let total_requests = all_logs.len() as u64;
        let mut requests_by_endpoint = HashMap::new();
        let mut errors_by_endpoint = HashMap::new();
        let mut response_times = Vec::new();
        let mut last_request_by_endpoint = HashMap::new();

        for log in &all_logs {
            let endpoint_key = format!("{} {}", log.method, log.path);
            *requests_by_endpoint.entry(endpoint_key.clone()).or_insert(0) += 1;

            if log.status_code >= 400 {
                *errors_by_endpoint.entry(endpoint_key.clone()).or_insert(0) += 1;
            }

            response_times.push(log.response_time_ms);
            last_request_by_endpoint.insert(endpoint_key, log.timestamp);
        }

        RequestMetrics {
            total_requests,
            active_connections: 0,
            requests_by_endpoint,
            response_times,
            response_times_by_endpoint: HashMap::new(),
            errors_by_endpoint,
            last_request_by_endpoint,
        }
    } else {
        state.get_metrics().await
    };

    let system_metrics = state.get_system_metrics().await;
    let time_series = state.get_time_series_data().await;

    // Helper function to calculate percentile from sorted array
    fn calculate_percentile(sorted_data: &[u64], percentile: f64) -> u64 {
        if sorted_data.is_empty() {
            return 0;
        }
        let idx = ((sorted_data.len() as f64) * percentile).ceil() as usize;
        let idx = idx.min(sorted_data.len().saturating_sub(1));
        sorted_data[idx]
    }

    // Calculate percentiles from response times (p50, p75, p90, p95, p99, p99.9)
    let mut response_times = metrics.response_times.clone();
    response_times.sort();

    let p50 = calculate_percentile(&response_times, 0.50);
    let p75 = calculate_percentile(&response_times, 0.75);
    let p90 = calculate_percentile(&response_times, 0.90);
    let p95 = calculate_percentile(&response_times, 0.95);
    let p99 = calculate_percentile(&response_times, 0.99);
    let p999 = calculate_percentile(&response_times, 0.999);

    // Calculate per-endpoint percentiles for detailed analysis
    let mut response_times_by_endpoint: HashMap<String, Vec<u64>> = HashMap::new();
    if let Some(global_logger) = mockforge_core::get_global_logger() {
        let all_logs = global_logger.get_recent_logs(None).await;
        for log in &all_logs {
            let endpoint_key = format!("{} {}", log.method, log.path);
            response_times_by_endpoint
                .entry(endpoint_key)
                .or_default()
                .push(log.response_time_ms);
        }
    }

    // Calculate percentiles for each endpoint
    let mut endpoint_percentiles: HashMap<String, HashMap<String, u64>> = HashMap::new();
    for (endpoint, times) in &mut response_times_by_endpoint {
        times.sort();
        if !times.is_empty() {
            endpoint_percentiles.insert(
                endpoint.clone(),
                HashMap::from([
                    ("p50".to_string(), calculate_percentile(times, 0.50)),
                    ("p75".to_string(), calculate_percentile(times, 0.75)),
                    ("p90".to_string(), calculate_percentile(times, 0.90)),
                    ("p95".to_string(), calculate_percentile(times, 0.95)),
                    ("p99".to_string(), calculate_percentile(times, 0.99)),
                    ("p999".to_string(), calculate_percentile(times, 0.999)),
                ]),
            );
        }
    }

    // Calculate error rates
    let mut error_rate_by_endpoint = HashMap::new();
    for (endpoint, total_count) in &metrics.requests_by_endpoint {
        let error_count = *metrics.errors_by_endpoint.get(endpoint).unwrap_or(&0);
        let error_rate = if *total_count > 0 {
            error_count as f64 / *total_count as f64
        } else {
            0.0
        };
        error_rate_by_endpoint.insert(endpoint.clone(), error_rate);
    }

    // Convert time series data to the format expected by the frontend
    // If no time series data exists yet, use current system metrics as a fallback
    let memory_usage_over_time = if time_series.memory_usage.is_empty() {
        vec![(Utc::now(), system_metrics.memory_usage_mb)]
    } else {
        time_series
            .memory_usage
            .iter()
            .map(|point| (point.timestamp, point.value as u64))
            .collect()
    };

    let cpu_usage_over_time = if time_series.cpu_usage.is_empty() {
        vec![(Utc::now(), system_metrics.cpu_usage_percent)]
    } else {
        time_series
            .cpu_usage
            .iter()
            .map(|point| (point.timestamp, point.value))
            .collect()
    };

    // Build time-series latency data (last 100 data points)
    let latency_over_time: Vec<(chrono::DateTime<Utc>, u64)> =
        if let Some(global_logger) = mockforge_core::get_global_logger() {
            let all_logs = global_logger.get_recent_logs(Some(100)).await;
            all_logs.iter().map(|log| (log.timestamp, log.response_time_ms)).collect()
        } else {
            Vec::new()
        };

    let metrics_data = MetricsData {
        requests_by_endpoint: metrics.requests_by_endpoint,
        response_time_percentiles: HashMap::from([
            ("p50".to_string(), p50),
            ("p75".to_string(), p75),
            ("p90".to_string(), p90),
            ("p95".to_string(), p95),
            ("p99".to_string(), p99),
            ("p999".to_string(), p999),
        ]),
        endpoint_percentiles: Some(endpoint_percentiles),
        latency_over_time: Some(latency_over_time),
        error_rate_by_endpoint,
        memory_usage_over_time,
        cpu_usage_over_time,
    };

    Json(ApiResponse::success(metrics_data))
}

/// Update latency profile
pub async fn update_latency(
    State(state): State<AdminState>,
    headers: http::HeaderMap,
    Json(update): Json<ConfigUpdate>,
) -> Json<ApiResponse<String>> {
    use crate::audit::{create_audit_log, get_global_audit_store, AdminActionType};
    use crate::rbac::{extract_user_context, get_default_user_context};

    if update.config_type != "latency" {
        return Json(ApiResponse::error("Invalid config type".to_string()));
    }

    // Extract latency configuration from the update data
    let base_ms = update.data.get("base_ms").and_then(|v| v.as_u64()).unwrap_or(50);
    let jitter_ms = update.data.get("jitter_ms").and_then(|v| v.as_u64()).unwrap_or(20);

    let tag_overrides: HashMap<String, u64> = update
        .data
        .get("tag_overrides")
        .and_then(|v| v.as_object())
        .map(|obj| obj.iter().filter_map(|(k, v)| v.as_u64().map(|val| (k.clone(), val))).collect())
        .unwrap_or_default();

    // Update the actual configuration
    state.update_latency_config(base_ms, jitter_ms, tag_overrides.clone()).await;

    // Record audit log with user context
    if let Some(audit_store) = get_global_audit_store() {
        let metadata = serde_json::json!({
            "base_ms": base_ms,
            "jitter_ms": jitter_ms,
            "tag_overrides": tag_overrides,
        });
        let mut audit_log = create_audit_log(
            AdminActionType::ConfigLatencyUpdated,
            format!("Latency profile updated: base_ms={}, jitter_ms={}", base_ms, jitter_ms),
            None,
            true,
            None,
            Some(metadata),
        );

        // Extract user context from headers
        if let Some(user_ctx) = extract_user_context(&headers).or_else(get_default_user_context) {
            audit_log.user_id = Some(user_ctx.user_id);
            audit_log.username = Some(user_ctx.username);
        }

        // Extract IP address from headers
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .or_else(|| headers.get("x-real-ip"))
            .and_then(|h| h.to_str().ok())
        {
            audit_log.ip_address = Some(ip.to_string());
        }

        // Extract user agent
        if let Some(ua) = headers.get("user-agent").and_then(|h| h.to_str().ok()) {
            audit_log.user_agent = Some(ua.to_string());
        }

        audit_store.record(audit_log).await;
    }

    tracing::info!("Updated latency profile: base_ms={}, jitter_ms={}", base_ms, jitter_ms);

    Json(ApiResponse::success("Latency profile updated".to_string()))
}

/// Update fault injection configuration
pub async fn update_faults(
    State(state): State<AdminState>,
    Json(update): Json<ConfigUpdate>,
) -> Json<ApiResponse<String>> {
    if update.config_type != "faults" {
        return Json(ApiResponse::error("Invalid config type".to_string()));
    }

    // Extract fault configuration from the update data
    let enabled = update.data.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);

    let failure_rate = update.data.get("failure_rate").and_then(|v| v.as_f64()).unwrap_or(0.0);

    let status_codes = update
        .data
        .get("status_codes")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_u64().map(|n| n as u16)).collect())
        .unwrap_or_else(|| vec![500, 502, 503]);

    // Update the actual configuration
    state.update_fault_config(enabled, failure_rate, status_codes).await;

    tracing::info!(
        "Updated fault configuration: enabled={}, failure_rate={}",
        enabled,
        failure_rate
    );

    Json(ApiResponse::success("Fault configuration updated".to_string()))
}

/// Update proxy configuration
pub async fn update_proxy(
    State(state): State<AdminState>,
    Json(update): Json<ConfigUpdate>,
) -> Json<ApiResponse<String>> {
    if update.config_type != "proxy" {
        return Json(ApiResponse::error("Invalid config type".to_string()));
    }

    // Extract proxy configuration from the update data
    let enabled = update.data.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);

    let upstream_url =
        update.data.get("upstream_url").and_then(|v| v.as_str()).map(|s| s.to_string());

    let timeout_seconds = update.data.get("timeout_seconds").and_then(|v| v.as_u64()).unwrap_or(30);

    // Update the actual configuration
    state.update_proxy_config(enabled, upstream_url.clone(), timeout_seconds).await;

    tracing::info!(
        "Updated proxy configuration: enabled={}, upstream_url={:?}",
        enabled,
        upstream_url
    );

    Json(ApiResponse::success("Proxy configuration updated".to_string()))
}

/// Update protocol enable/disable configuration
pub async fn update_protocols(
    State(state): State<AdminState>,
    Json(update): Json<ConfigUpdate>,
) -> Json<ApiResponse<String>> {
    if update.config_type != "protocols" {
        return Json(ApiResponse::error("Invalid config type".to_string()));
    }

    let protocols = crate::models::ProtocolsState {
        http: update.data.get("http").and_then(|v| v.as_bool()).unwrap_or(true),
        graphql: update.data.get("graphql").and_then(|v| v.as_bool()).unwrap_or(false),
        grpc: update.data.get("grpc").and_then(|v| v.as_bool()).unwrap_or(false),
        websocket: update.data.get("websocket").and_then(|v| v.as_bool()).unwrap_or(false),
        smtp: update.data.get("smtp").and_then(|v| v.as_bool()).unwrap_or(false),
        mqtt: update.data.get("mqtt").and_then(|v| v.as_bool()).unwrap_or(false),
        ftp: update.data.get("ftp").and_then(|v| v.as_bool()).unwrap_or(false),
        kafka: update.data.get("kafka").and_then(|v| v.as_bool()).unwrap_or(false),
        rabbitmq: update.data.get("rabbitmq").and_then(|v| v.as_bool()).unwrap_or(false),
        amqp: update.data.get("amqp").and_then(|v| v.as_bool()).unwrap_or(false),
        tcp: update.data.get("tcp").and_then(|v| v.as_bool()).unwrap_or(false),
    };

    state.update_protocols_config(protocols).await;

    tracing::info!("Updated protocol configuration");

    Json(ApiResponse::success("Protocol configuration updated".to_string()))
}

/// Clear request logs
pub async fn clear_logs(State(state): State<AdminState>) -> Json<ApiResponse<String>> {
    // Clear the actual logs from state
    state.clear_logs().await;
    tracing::info!("Cleared all request logs");

    Json(ApiResponse::success("Logs cleared".to_string()))
}

/// Restart servers
pub async fn restart_servers(State(state): State<AdminState>) -> Json<ApiResponse<String>> {
    use crate::audit::{create_audit_log, get_global_audit_store, AdminActionType};
    // Check if restart is already in progress
    let current_status = state.get_restart_status().await;
    if current_status.in_progress {
        return Json(ApiResponse::error("Server restart already in progress".to_string()));
    }

    // Initiate restart status
    let restart_result = state
        .initiate_restart("Manual restart requested via admin UI".to_string())
        .await;

    let success = restart_result.is_ok();
    let error_msg = restart_result.as_ref().err().map(|e| format!("{}", e));

    // Record audit log
    if let Some(audit_store) = get_global_audit_store() {
        let audit_log = create_audit_log(
            AdminActionType::ServerRestarted,
            "Server restart initiated via admin UI".to_string(),
            None,
            success,
            error_msg.clone(),
            None,
        );
        audit_store.record(audit_log).await;
    }

    if let Err(e) = restart_result {
        return Json(ApiResponse::error(format!("Failed to initiate restart: {}", e)));
    }

    // Spawn restart task to avoid blocking the response
    let state_clone = state.clone();
    tokio::spawn(async move {
        if let Err(e) = perform_server_restart(&state_clone).await {
            tracing::error!("Server restart failed: {}", e);
            state_clone.complete_restart(false).await;
        } else {
            tracing::info!("Server restart completed successfully");
            state_clone.complete_restart(true).await;
        }
    });

    tracing::info!("Server restart initiated via admin UI");
    Json(ApiResponse::success(
        "Server restart initiated. Please wait for completion.".to_string(),
    ))
}

/// Perform the actual server restart
async fn perform_server_restart(_state: &AdminState) -> Result<()> {
    // Get the current process ID
    let current_pid = std::process::id();
    tracing::info!("Initiating restart for process PID: {}", current_pid);

    // Try to find the parent process (MockForge CLI)
    let parent_pid = get_parent_process_id(current_pid).await?;
    tracing::info!("Found parent process PID: {}", parent_pid);

    // Method 1: Try to restart via parent process signal
    if let Ok(()) = restart_via_parent_signal(parent_pid).await {
        tracing::info!("Restart initiated via parent process signal");
        return Ok(());
    }

    // Method 2: Fallback to process replacement
    if let Ok(()) = restart_via_process_replacement().await {
        tracing::info!("Restart initiated via process replacement");
        return Ok(());
    }

    // Method 3: Last resort - graceful shutdown with restart script
    restart_via_script().await
}

/// Get parent process ID
// `pid` is only read by the Linux /proc block below; on other targets the
// fallback ignores it.
#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
async fn get_parent_process_id(pid: u32) -> Result<u32> {
    // Try to read from /proc/pid/stat on Linux
    #[cfg(target_os = "linux")]
    {
        // Read /proc filesystem using spawn_blocking
        let stat_path = format!("/proc/{}/stat", pid);
        if let Ok(ppid) = tokio::task::spawn_blocking(move || -> Result<u32> {
            let content = std::fs::read_to_string(&stat_path)
                .map_err(|e| Error::internal(format!("Failed to read {}: {}", stat_path, e)))?;

            let fields: Vec<&str> = content.split_whitespace().collect();
            if fields.len() > 3 {
                fields[3]
                    .parse::<u32>()
                    .map_err(|e| Error::internal(format!("Failed to parse PPID: {}", e)))
            } else {
                Err(Error::internal("Insufficient fields in /proc/pid/stat".to_string()))
            }
        })
        .await
        {
            return ppid;
        }
    }

    // Fallback: assume we're running under a shell/process manager
    Ok(1) // PID 1 as fallback
}

/// Restart via parent process signal
async fn restart_via_parent_signal(parent_pid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::process::Command;

        // Send SIGTERM to parent process to trigger restart
        let output = Command::new("kill")
            .args(["-TERM", &parent_pid.to_string()])
            .output()
            .map_err(|e| Error::internal(format!("Failed to send signal: {}", e)))?;

        if !output.status.success() {
            return Err(Error::internal(
                "Failed to send restart signal to parent process".to_string(),
            ));
        }

        // Wait a moment for the signal to be processed
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        Err(Error::internal(
            "Signal-based restart not supported on this platform".to_string(),
        ))
    }
}

/// Restart via process replacement
async fn restart_via_process_replacement() -> Result<()> {
    // Get the current executable path
    let current_exe = std::env::current_exe()
        .map_err(|e| Error::internal(format!("Failed to get current executable: {}", e)))?;

    // Get current command line arguments
    let args: Vec<String> = std::env::args().collect();

    tracing::info!("Restarting with command: {:?}", args);

    // Start new process
    let mut child = Command::new(&current_exe)
        .args(&args[1..]) // Skip the program name
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| Error::internal(format!("Failed to start new process: {}", e)))?;

    // Give the new process a moment to start
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Check if the new process is still running
    match child.try_wait() {
        Ok(Some(status)) => {
            if status.success() {
                tracing::info!("New process started successfully");
                Ok(())
            } else {
                Err(Error::internal("New process exited with error".to_string()))
            }
        }
        Ok(None) => {
            tracing::info!("New process is running, exiting current process");
            // Exit current process
            std::process::exit(0);
        }
        Err(e) => Err(Error::internal(format!("Failed to check new process status: {}", e))),
    }
}

/// Restart via external script
async fn restart_via_script() -> Result<()> {
    // Look for restart script in common locations
    let script_paths = ["./scripts/restart.sh", "./restart.sh", "restart.sh"];

    for script_path in &script_paths {
        if std::path::Path::new(script_path).exists() {
            tracing::info!("Using restart script: {}", script_path);

            let output = Command::new("bash")
                .arg(script_path)
                .output()
                .map_err(|e| Error::internal(format!("Failed to execute restart script: {}", e)))?;

            if output.status.success() {
                return Ok(());
            } else {
                tracing::warn!(
                    "Restart script failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    }

    // If no script found, try to use the clear-ports script as a fallback
    let clear_script = "./scripts/clear-ports.sh";
    if std::path::Path::new(clear_script).exists() {
        tracing::info!("Using clear-ports script as fallback");

        let _ = Command::new("bash").arg(clear_script).output();
    }

    Err(Error::internal(
        "No restart mechanism available. Please restart manually.".to_string(),
    ))
}

/// Get restart status
pub async fn get_restart_status(
    State(state): State<AdminState>,
) -> Json<ApiResponse<RestartStatus>> {
    let status = state.get_restart_status().await;
    Json(ApiResponse::success(status))
}

/// Get audit logs
pub async fn get_audit_logs(
    Query(params): Query<HashMap<String, String>>,
) -> Json<ApiResponse<Vec<crate::audit::AdminAuditLog>>> {
    use crate::audit::{get_global_audit_store, AdminActionType};

    let action_type_str = params.get("action_type");
    let user_id = params.get("user_id").map(|s| s.as_str());
    let limit = params.get("limit").and_then(|s| s.parse::<usize>().ok());
    let offset = params.get("offset").and_then(|s| s.parse::<usize>().ok());

    // Parse action type if provided
    let action_type = action_type_str.and_then(|s| {
        // Simple string matching - could be enhanced with proper parsing
        match s.as_str() {
            "config_latency_updated" => Some(AdminActionType::ConfigLatencyUpdated),
            "config_faults_updated" => Some(AdminActionType::ConfigFaultsUpdated),
            "server_restarted" => Some(AdminActionType::ServerRestarted),
            "logs_cleared" => Some(AdminActionType::LogsCleared),
            _ => None,
        }
    });

    if let Some(audit_store) = get_global_audit_store() {
        let logs = audit_store.get_logs(action_type, user_id, limit, offset).await;
        Json(ApiResponse::success(logs))
    } else {
        Json(ApiResponse::error("Audit logging not initialized".to_string()))
    }
}

/// Get audit log statistics
pub async fn get_audit_stats() -> Json<ApiResponse<crate::audit::AuditLogStats>> {
    use crate::audit::get_global_audit_store;

    if let Some(audit_store) = get_global_audit_store() {
        let stats = audit_store.get_stats().await;
        Json(ApiResponse::success(stats))
    } else {
        Json(ApiResponse::error("Audit logging not initialized".to_string()))
    }
}

/// Get server configuration
pub async fn get_config(State(state): State<AdminState>) -> Json<ApiResponse<serde_json::Value>> {
    let config_state = state.get_config().await;

    let config = json!({
        "latency": {
            "enabled": true,
            "base_ms": config_state.latency_profile.base_ms,
            "jitter_ms": config_state.latency_profile.jitter_ms,
            "tag_overrides": config_state.latency_profile.tag_overrides
        },
        "faults": {
            "enabled": config_state.fault_config.enabled,
            "failure_rate": config_state.fault_config.failure_rate,
            "status_codes": config_state.fault_config.status_codes
        },
        "proxy": {
            "enabled": config_state.proxy_config.enabled,
            "upstream_url": config_state
                .proxy_config
                .upstream_url
                .as_deref()
                .map(redact_url_userinfo),
            "timeout_seconds": config_state.proxy_config.timeout_seconds
        },
        "traffic_shaping": {
            "enabled": config_state.traffic_shaping.enabled,
            "bandwidth": config_state.traffic_shaping.bandwidth,
            "burst_loss": config_state.traffic_shaping.burst_loss
        },
        "validation": {
            "mode": config_state.validation_settings.mode,
            "aggregate_errors": config_state.validation_settings.aggregate_errors,
            "validate_responses": config_state.validation_settings.validate_responses,
            "overrides": config_state.validation_settings.overrides
        },
        "protocols": {
            "http": config_state.protocols.http,
            "graphql": config_state.protocols.graphql,
            "grpc": config_state.protocols.grpc,
            "websocket": config_state.protocols.websocket,
            "smtp": config_state.protocols.smtp,
            "mqtt": config_state.protocols.mqtt,
            "ftp": config_state.protocols.ftp,
            "kafka": config_state.protocols.kafka,
            "rabbitmq": config_state.protocols.rabbitmq,
            "amqp": config_state.protocols.amqp,
            "tcp": config_state.protocols.tcp
        },
        "ai_mode": config_state.ai_mode
    });

    Json(ApiResponse::success(config))
}

/// Update the server-wide default AI mode.
///
/// Body: `{ "config_type": "ai_mode", "data": { "ai_mode": "live" | "generate_once_freeze" | null } }`.
pub async fn update_ai_mode(
    State(state): State<AdminState>,
    Json(update): Json<ConfigUpdate>,
) -> Json<ApiResponse<String>> {
    if update.config_type != "ai_mode" {
        return Json(ApiResponse::error("Invalid config type".to_string()));
    }

    let mode = update
        .data
        .get("ai_mode")
        .and_then(|v| {
            if v.is_null() {
                Some(None)
            } else {
                v.as_str().map(|s| Some(s.to_string()))
            }
        })
        .unwrap_or(None);

    match state.update_ai_mode_config(mode.clone()).await {
        Ok(()) => {
            tracing::info!("Updated default AI mode: {:?}", mode);
            Json(ApiResponse::success("AI mode updated".to_string()))
        }
        Err(e) => Json(ApiResponse::error(e)),
    }
}

/// Count total fixtures in the fixtures directory
pub fn count_fixtures() -> Result<usize> {
    // Get the fixtures directory from environment or use default
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);

    if !fixtures_path.exists() {
        return Ok(0);
    }

    let mut total_count = 0;

    // Count HTTP fixtures
    let http_fixtures_path = fixtures_path.join("http");
    if http_fixtures_path.exists() {
        total_count += count_fixtures_in_directory(&http_fixtures_path)?;
    }

    // Count WebSocket fixtures
    let ws_fixtures_path = fixtures_path.join("websocket");
    if ws_fixtures_path.exists() {
        total_count += count_fixtures_in_directory(&ws_fixtures_path)?;
    }

    // Count gRPC fixtures
    let grpc_fixtures_path = fixtures_path.join("grpc");
    if grpc_fixtures_path.exists() {
        total_count += count_fixtures_in_directory(&grpc_fixtures_path)?;
    }

    Ok(total_count)
}

/// Helper function to count JSON files in a directory recursively (blocking version)
fn count_fixtures_in_directory(dir_path: &std::path::Path) -> Result<usize> {
    let mut count = 0;

    if let Ok(entries) = std::fs::read_dir(dir_path) {
        for entry in entries {
            let entry = entry
                .map_err(|e| Error::internal(format!("Failed to read directory entry: {}", e)))?;
            let path = entry.path();

            if path.is_dir() {
                // Recursively count fixtures in subdirectories
                count += count_fixtures_in_directory(&path)?;
            } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
                // Count JSON files as fixtures
                count += 1;
            }
        }
    }

    Ok(count)
}

/// Check if a specific route has fixtures
pub fn route_has_fixtures(method: &str, path: &str) -> bool {
    // Get the fixtures directory from environment or use default
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);

    if !fixtures_path.exists() {
        return false;
    }

    // Check HTTP fixtures
    let method_lower = method.to_lowercase();
    let path_hash = path.replace(['/', ':'], "_");
    let http_fixtures_path = fixtures_path.join("http").join(&method_lower).join(&path_hash);

    if http_fixtures_path.exists() {
        // Check if there are any JSON files in this directory
        if let Ok(entries) = std::fs::read_dir(&http_fixtures_path) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|s| s.to_str()) == Some("json") {
                    return true;
                }
            }
        }
    }

    // Check WebSocket fixtures for WS method
    if method.to_uppercase() == "WS" {
        let ws_fixtures_path = fixtures_path.join("websocket").join(&path_hash);

        if ws_fixtures_path.exists() {
            if let Ok(entries) = std::fs::read_dir(&ws_fixtures_path) {
                for entry in entries.flatten() {
                    if entry.path().extension().and_then(|s| s.to_str()) == Some("json") {
                        return true;
                    }
                }
            }
        }
    }

    false
}

/// Calculate average latency for a specific endpoint
fn calculate_endpoint_latency(metrics: &RequestMetrics, endpoint: &str) -> Option<u64> {
    metrics.response_times_by_endpoint.get(endpoint).and_then(|times| {
        if times.is_empty() {
            None
        } else {
            let sum: u64 = times.iter().sum();
            Some(sum / times.len() as u64)
        }
    })
}

/// Get the last request timestamp for a specific endpoint
fn get_endpoint_last_request(
    metrics: &RequestMetrics,
    endpoint: &str,
) -> Option<chrono::DateTime<Utc>> {
    metrics.last_request_by_endpoint.get(endpoint).copied()
}

/// Count total requests for a specific server type
fn count_requests_by_server_type(metrics: &RequestMetrics, server_type: &str) -> u64 {
    match server_type {
        "HTTP" => {
            // Count all HTTP requests (GET, POST, PUT, DELETE, etc.)
            metrics
                .requests_by_endpoint
                .iter()
                .filter(|(endpoint, _)| {
                    let method = endpoint.split(' ').next().unwrap_or("");
                    matches!(
                        method,
                        "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS"
                    )
                })
                .map(|(_, count)| count)
                .sum()
        }
        "WebSocket" => {
            // Count WebSocket requests (WS method)
            metrics
                .requests_by_endpoint
                .iter()
                .filter(|(endpoint, _)| {
                    let method = endpoint.split(' ').next().unwrap_or("");
                    method == "WS"
                })
                .map(|(_, count)| count)
                .sum()
        }
        "gRPC" => {
            // Count gRPC requests (gRPC method)
            metrics
                .requests_by_endpoint
                .iter()
                .filter(|(endpoint, _)| {
                    let method = endpoint.split(' ').next().unwrap_or("");
                    method == "gRPC"
                })
                .map(|(_, count)| count)
                .sum()
        }
        _ => 0,
    }
}

/// Get fixtures/replay data
pub async fn get_fixtures() -> Json<ApiResponse<Vec<FixtureInfo>>> {
    match scan_fixtures_directory() {
        Ok(fixtures) => Json(ApiResponse::success(fixtures)),
        Err(e) => {
            tracing::error!("Failed to scan fixtures directory: {}", e);
            Json(ApiResponse::error(format!("Failed to load fixtures: {}", e)))
        }
    }
}

/// Scan the fixtures directory and return all fixture information
fn scan_fixtures_directory() -> Result<Vec<FixtureInfo>> {
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);

    if !fixtures_path.exists() {
        tracing::warn!("Fixtures directory does not exist: {}", fixtures_dir);
        return Ok(Vec::new());
    }

    let mut all_fixtures = Vec::new();

    // Scan HTTP fixtures
    let http_fixtures = scan_protocol_fixtures(fixtures_path, "http")?;
    all_fixtures.extend(http_fixtures);

    // Scan WebSocket fixtures
    let ws_fixtures = scan_protocol_fixtures(fixtures_path, "websocket")?;
    all_fixtures.extend(ws_fixtures);

    // Scan gRPC fixtures
    let grpc_fixtures = scan_protocol_fixtures(fixtures_path, "grpc")?;
    all_fixtures.extend(grpc_fixtures);

    // Sort by saved_at timestamp (newest first)
    all_fixtures.sort_by_key(|b| std::cmp::Reverse(b.saved_at));

    tracing::info!("Found {} fixtures in directory: {}", all_fixtures.len(), fixtures_dir);
    Ok(all_fixtures)
}

/// Scan fixtures for a specific protocol
fn scan_protocol_fixtures(
    fixtures_path: &std::path::Path,
    protocol: &str,
) -> Result<Vec<FixtureInfo>> {
    let protocol_path = fixtures_path.join(protocol);
    let mut fixtures = Vec::new();

    if !protocol_path.exists() {
        return Ok(fixtures);
    }

    // Walk through the protocol directory recursively
    if let Ok(entries) = std::fs::read_dir(&protocol_path) {
        for entry in entries {
            let entry = entry
                .map_err(|e| Error::internal(format!("Failed to read directory entry: {}", e)))?;
            let path = entry.path();

            if path.is_dir() {
                // Recursively scan subdirectories
                let sub_fixtures = scan_directory_recursive(&path, protocol)?;
                fixtures.extend(sub_fixtures);
            } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
                // Process individual JSON fixture file
                if let Ok(fixture) = parse_fixture_file_sync(&path, protocol) {
                    fixtures.push(fixture);
                }
            }
        }
    }

    Ok(fixtures)
}

/// Recursively scan a directory for fixture files
fn scan_directory_recursive(
    dir_path: &std::path::Path,
    protocol: &str,
) -> Result<Vec<FixtureInfo>> {
    let mut fixtures = Vec::new();

    if let Ok(entries) = std::fs::read_dir(dir_path) {
        for entry in entries {
            let entry = entry
                .map_err(|e| Error::internal(format!("Failed to read directory entry: {}", e)))?;
            let path = entry.path();

            if path.is_dir() {
                // Recursively scan subdirectories
                let sub_fixtures = scan_directory_recursive(&path, protocol)?;
                fixtures.extend(sub_fixtures);
            } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
                // Process individual JSON fixture file
                if let Ok(fixture) = parse_fixture_file_sync(&path, protocol) {
                    fixtures.push(fixture);
                }
            }
        }
    }

    Ok(fixtures)
}

/// Parse a single fixture file and extract metadata (synchronous version)
fn parse_fixture_file_sync(file_path: &std::path::Path, protocol: &str) -> Result<FixtureInfo> {
    // Get file metadata
    let metadata = std::fs::metadata(file_path)
        .map_err(|e| Error::internal(format!("Failed to read file metadata: {}", e)))?;

    let file_size = metadata.len();
    let modified_time = metadata
        .modified()
        .map_err(|e| Error::internal(format!("Failed to get file modification time: {}", e)))?;

    let saved_at = chrono::DateTime::from(modified_time);

    // Read and parse the fixture file (blocking - called from spawn_blocking context)
    let content = std::fs::read_to_string(file_path)
        .map_err(|e| Error::internal(format!("Failed to read fixture file: {}", e)))?;

    let fixture_data: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| Error::internal(format!("Failed to parse fixture JSON: {}", e)))?;

    // Extract method and path from the fixture data
    let (method, path) = extract_method_and_path(&fixture_data, protocol)?;

    // Generate a unique ID based on file path and content
    let id = generate_fixture_id(file_path, &content);

    // Extract fingerprint from file path or fixture data
    let fingerprint = extract_fingerprint(file_path, &fixture_data)?;

    // Get relative file path
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);
    let file_path_str = file_path
        .strip_prefix(fixtures_path)
        .unwrap_or(file_path)
        .to_string_lossy()
        .to_string();

    Ok(FixtureInfo {
        id,
        protocol: protocol.to_string(),
        method,
        path,
        saved_at,
        file_size,
        file_path: file_path_str,
        fingerprint,
        metadata: fixture_data,
    })
}

/// Extract method and path from fixture data
fn extract_method_and_path(
    fixture_data: &serde_json::Value,
    protocol: &str,
) -> Result<(String, String)> {
    match protocol {
        "http" => {
            // For HTTP fixtures, look for request.method and request.path
            let method = fixture_data
                .get("request")
                .and_then(|req| req.get("method"))
                .and_then(|m| m.as_str())
                .unwrap_or("UNKNOWN")
                .to_uppercase();

            let path = fixture_data
                .get("request")
                .and_then(|req| req.get("path"))
                .and_then(|p| p.as_str())
                .unwrap_or("/unknown")
                .to_string();

            Ok((method, path))
        }
        "websocket" => {
            // For WebSocket fixtures, use WS method and extract path from metadata
            let path = fixture_data
                .get("path")
                .and_then(|p| p.as_str())
                .or_else(|| {
                    fixture_data
                        .get("request")
                        .and_then(|req| req.get("path"))
                        .and_then(|p| p.as_str())
                })
                .unwrap_or("/ws")
                .to_string();

            Ok(("WS".to_string(), path))
        }
        "grpc" => {
            // For gRPC fixtures, extract service and method
            let service =
                fixture_data.get("service").and_then(|s| s.as_str()).unwrap_or("UnknownService");

            let method =
                fixture_data.get("method").and_then(|m| m.as_str()).unwrap_or("UnknownMethod");

            let path = format!("/{}/{}", service, method);
            Ok(("gRPC".to_string(), path))
        }
        _ => {
            let path = fixture_data
                .get("path")
                .and_then(|p| p.as_str())
                .unwrap_or("/unknown")
                .to_string();
            Ok((protocol.to_uppercase(), path))
        }
    }
}

/// Generate a unique fixture ID
fn generate_fixture_id(file_path: &std::path::Path, content: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    file_path.hash(&mut hasher);
    content.hash(&mut hasher);
    format!("fixture_{:x}", hasher.finish())
}

/// Extract fingerprint from file path or fixture data
fn extract_fingerprint(
    file_path: &std::path::Path,
    fixture_data: &serde_json::Value,
) -> Result<String> {
    // Try to extract from fixture data first
    if let Some(fingerprint) = fixture_data.get("fingerprint").and_then(|f| f.as_str()) {
        return Ok(fingerprint.to_string());
    }

    // Try to extract from file path (common pattern: method_path_hash.json)
    if let Some(file_name) = file_path.file_stem().and_then(|s| s.to_str()) {
        // Look for hash pattern at the end of filename
        if let Some(hash) = file_name.split('_').next_back() {
            if hash.len() >= 8 && hash.chars().all(|c| c.is_alphanumeric()) {
                return Ok(hash.to_string());
            }
        }
    }

    // Fallback: generate from file path
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    file_path.hash(&mut hasher);
    Ok(format!("{:x}", hasher.finish()))
}

/// JSON payload accepted by `POST /__mockforge/fixtures` on the local admin
/// server. Mirrors the fields the cloud `/api/v1/fixtures` POST accepts so
/// the UI can use the same dialog in either mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureCreateRequest {
    pub name: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub content: Option<serde_json::Value>,
}

/// Create a new fixture file on disk under
/// `$MOCKFORGE_FIXTURES_DIR/{protocol}/{safe_name}.json`. The on-disk shape
/// matches what `scan_fixtures_directory` reads back, so the new fixture
/// shows up on the next list refresh.
pub async fn create_fixture(
    Json(payload): Json<FixtureCreateRequest>,
) -> Json<ApiResponse<FixtureInfo>> {
    match write_fixture_to_disk(payload).await {
        Ok(info) => {
            tracing::info!("Created fixture: {} ({})", info.id, info.file_path);
            Json(ApiResponse::success(info))
        }
        Err(e) => {
            tracing::error!("Failed to create fixture: {}", e);
            Json(ApiResponse::error(format!("Failed to create fixture: {}", e)))
        }
    }
}

/// Defence-in-depth filename sanitiser: refuse anything outside
/// `[a-zA-Z0-9._-]`, forbid leading dots, cap at 200 chars. Mirrors the rule
/// used by `mockforge_http::fixtures_api::safe_id` so the two stores stay
/// compatible.
fn sanitize_fixture_filename(name: &str) -> Result<String> {
    if name.is_empty() || name.len() > 200 {
        return Err(Error::internal("Fixture name must be 1..=200 characters"));
    }
    if name == "." || name == ".." || name.starts_with('.') {
        return Err(Error::internal("Fixture name must not start with '.'"));
    }
    if name
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
    {
        return Err(Error::internal("Fixture name must match [a-zA-Z0-9._-]"));
    }
    Ok(name.to_string())
}

async fn write_fixture_to_disk(req: FixtureCreateRequest) -> Result<FixtureInfo> {
    let trimmed = req.name.trim();
    let safe_name = sanitize_fixture_filename(trimmed)?;
    let protocol = req.protocol.as_deref().unwrap_or("http").to_lowercase();
    let method = req.method.as_deref().unwrap_or("GET").to_uppercase();
    let path_str = req.path.clone().unwrap_or_default();

    // Build a self-describing JSON document that the scanner can read back.
    // For HTTP we mimic the existing on-disk shape (request.method/path).
    let mut document = serde_json::Map::new();
    document.insert("name".to_string(), serde_json::Value::String(trimmed.to_string()));
    if let Some(desc) = req.description.as_deref() {
        document.insert("description".to_string(), serde_json::Value::String(desc.to_string()));
    }
    if !req.tags.is_empty() {
        document.insert(
            "tags".to_string(),
            serde_json::Value::Array(
                req.tags.iter().map(|t| serde_json::Value::String(t.clone())).collect(),
            ),
        );
    }
    document.insert("protocol".to_string(), serde_json::Value::String(protocol.clone()));
    document
        .insert("request".to_string(), serde_json::json!({ "method": method, "path": path_str }));
    document.insert("response".to_string(), req.content.unwrap_or(serde_json::Value::Null));

    let body = serde_json::to_string_pretty(&serde_json::Value::Object(document))
        .map_err(|e| Error::internal(format!("Failed to serialise fixture JSON: {}", e)))?;

    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let target_dir = std::path::Path::new(&fixtures_dir).join(&protocol);
    tokio::fs::create_dir_all(&target_dir)
        .await
        .map_err(|e| Error::internal(format!("Failed to create fixtures directory: {}", e)))?;

    let target_path = target_dir.join(format!("{}.json", safe_name));
    if tokio::fs::try_exists(&target_path).await.unwrap_or(false) {
        return Err(Error::internal(format!(
            "Fixture '{}' already exists at {}",
            safe_name,
            target_path.display()
        )));
    }
    tokio::fs::write(&target_path, body)
        .await
        .map_err(|e| Error::internal(format!("Failed to write fixture file: {}", e)))?;

    // Re-read via the same parser the list endpoint uses, so the response we
    // hand back to the UI is identical to what the next refresh will show.
    let path_for_parse = target_path.clone();
    let protocol_for_parse = protocol.clone();
    let info = tokio::task::spawn_blocking(move || {
        parse_fixture_file_sync(&path_for_parse, &protocol_for_parse)
    })
    .await
    .map_err(|e| Error::internal(format!("Task join error: {}", e)))??;
    Ok(info)
}

/// Delete a fixture
pub async fn delete_fixture(
    Json(payload): Json<FixtureDeleteRequest>,
) -> Json<ApiResponse<String>> {
    match delete_fixture_by_id(&payload.fixture_id).await {
        Ok(_) => {
            tracing::info!("Successfully deleted fixture: {}", payload.fixture_id);
            Json(ApiResponse::success("Fixture deleted successfully".to_string()))
        }
        Err(e) => {
            tracing::error!("Failed to delete fixture {}: {}", payload.fixture_id, e);
            Json(ApiResponse::error(format!("Failed to delete fixture: {}", e)))
        }
    }
}

/// Delete multiple fixtures
pub async fn delete_fixtures_bulk(
    Json(payload): Json<FixtureBulkDeleteRequest>,
) -> Json<ApiResponse<FixtureBulkDeleteResult>> {
    let mut deleted_count = 0;
    let mut errors = Vec::new();

    for fixture_id in &payload.fixture_ids {
        match delete_fixture_by_id(fixture_id).await {
            Ok(_) => {
                deleted_count += 1;
                tracing::info!("Successfully deleted fixture: {}", fixture_id);
            }
            Err(e) => {
                errors.push(format!("Failed to delete {}: {}", fixture_id, e));
                tracing::error!("Failed to delete fixture {}: {}", fixture_id, e);
            }
        }
    }

    let result = FixtureBulkDeleteResult {
        deleted_count,
        total_requested: payload.fixture_ids.len(),
        errors: errors.clone(),
    };

    if errors.is_empty() {
        Json(ApiResponse::success(result))
    } else {
        Json(ApiResponse::error(format!(
            "Partial success: {} deleted, {} errors",
            deleted_count,
            errors.len()
        )))
    }
}

/// Delete a single fixture by ID
async fn delete_fixture_by_id(fixture_id: &str) -> Result<()> {
    // First, try to find the fixture by scanning the fixtures directory
    // This is more robust than trying to parse the ID format
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);

    if !fixtures_path.exists() {
        return Err(Error::internal(format!(
            "Fixtures directory does not exist: {}",
            fixtures_dir
        )));
    }

    // Search for the fixture file by ID across all protocols
    let file_path = find_fixture_file_by_id(fixtures_path, fixture_id)?;

    // Delete the file using spawn_blocking
    let file_path_clone = file_path.clone();
    tokio::task::spawn_blocking(move || {
        if file_path_clone.exists() {
            std::fs::remove_file(&file_path_clone).map_err(|e| {
                Error::internal(format!(
                    "Failed to delete fixture file {}: {}",
                    file_path_clone.display(),
                    e
                ))
            })
        } else {
            Err(Error::internal(format!(
                "Fixture file not found: {}",
                file_path_clone.display()
            )))
        }
    })
    .await
    .map_err(|e| Error::internal(format!("Task join error: {}", e)))??;

    tracing::info!("Deleted fixture file: {}", file_path.display());

    // Also try to remove empty parent directories
    cleanup_empty_directories(&file_path).await;

    Ok(())
}

/// Find a fixture file by its ID across all protocols
fn find_fixture_file_by_id(
    fixtures_path: &std::path::Path,
    fixture_id: &str,
) -> Result<std::path::PathBuf> {
    // Search in all protocol directories
    let protocols = ["http", "websocket", "grpc"];

    for protocol in &protocols {
        let protocol_path = fixtures_path.join(protocol);
        if let Ok(found_path) = search_fixture_in_directory(&protocol_path, fixture_id) {
            return Ok(found_path);
        }
    }

    Err(Error::internal(format!(
        "Fixture with ID '{}' not found in any protocol directory",
        fixture_id
    )))
}

/// Recursively search for a fixture file by ID in a directory
fn search_fixture_in_directory(
    dir_path: &std::path::Path,
    fixture_id: &str,
) -> Result<std::path::PathBuf> {
    if !dir_path.exists() {
        return Err(Error::internal(format!("Directory does not exist: {}", dir_path.display())));
    }

    if let Ok(entries) = std::fs::read_dir(dir_path) {
        for entry in entries {
            let entry = entry
                .map_err(|e| Error::internal(format!("Failed to read directory entry: {}", e)))?;
            let path = entry.path();

            if path.is_dir() {
                // Recursively search subdirectories
                if let Ok(found_path) = search_fixture_in_directory(&path, fixture_id) {
                    return Ok(found_path);
                }
            } else if path.extension().and_then(|s| s.to_str()) == Some("json") {
                // Check if this file matches the fixture ID
                if let Ok(fixture_info) = parse_fixture_file_sync(&path, "unknown") {
                    if fixture_info.id == fixture_id {
                        return Ok(path);
                    }
                }
            }
        }
    }

    Err(Error::internal(format!(
        "Fixture not found in directory: {}",
        dir_path.display()
    )))
}

/// Clean up empty directories after file deletion
async fn cleanup_empty_directories(file_path: &std::path::Path) {
    let file_path = file_path.to_path_buf();

    // Use spawn_blocking for directory operations
    let _ = tokio::task::spawn_blocking(move || {
        if let Some(parent) = file_path.parent() {
            // Try to remove empty directories up to the protocol level
            let mut current = parent;
            let fixtures_dir =
                std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
            let fixtures_path = std::path::Path::new(&fixtures_dir);

            while current != fixtures_path && current.parent().is_some() {
                if let Ok(entries) = std::fs::read_dir(current) {
                    if entries.count() == 0 {
                        if let Err(e) = std::fs::remove_dir(current) {
                            tracing::debug!(
                                "Failed to remove empty directory {}: {}",
                                current.display(),
                                e
                            );
                            break;
                        } else {
                            tracing::debug!("Removed empty directory: {}", current.display());
                        }
                    } else {
                        break;
                    }
                } else {
                    break;
                }

                if let Some(next_parent) = current.parent() {
                    current = next_parent;
                } else {
                    break;
                }
            }
        }
    })
    .await;
}

/// Download a fixture file
pub async fn download_fixture(Path(fixture_id): Path<String>) -> impl IntoResponse {
    // Find and read the fixture file
    match download_fixture_by_id(&fixture_id).await {
        Ok((content, file_name)) => (
            StatusCode::OK,
            [
                (http::header::CONTENT_TYPE, "application/json".to_string()),
                (
                    http::header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}\"", file_name),
                ),
            ],
            content,
        )
            .into_response(),
        Err(e) => {
            tracing::error!("Failed to download fixture {}: {}", fixture_id, e);
            let error_response = format!(r#"{{"error": "Failed to download fixture: {}"}}"#, e);
            (
                StatusCode::NOT_FOUND,
                [(http::header::CONTENT_TYPE, "application/json".to_string())],
                error_response,
            )
                .into_response()
        }
    }
}

/// Download a fixture file by ID
async fn download_fixture_by_id(fixture_id: &str) -> Result<(String, String)> {
    // Find the fixture file by ID
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);

    if !fixtures_path.exists() {
        return Err(Error::internal(format!(
            "Fixtures directory does not exist: {}",
            fixtures_dir
        )));
    }

    let file_path = find_fixture_file_by_id(fixtures_path, fixture_id)?;

    // Read the file content using spawn_blocking
    let file_path_clone = file_path.clone();
    let (content, file_name) = tokio::task::spawn_blocking(move || {
        let content = std::fs::read_to_string(&file_path_clone)
            .map_err(|e| Error::internal(format!("Failed to read fixture file: {}", e)))?;

        let file_name = file_path_clone
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("fixture.json")
            .to_string();

        Ok::<_, Error>((content, file_name))
    })
    .await
    .map_err(|e| Error::internal(format!("Task join error: {}", e)))??;

    tracing::info!("Downloaded fixture file: {} ({} bytes)", file_path.display(), content.len());
    Ok((content, file_name))
}

/// Rename a fixture
pub async fn rename_fixture(
    Path(fixture_id): Path<String>,
    Json(payload): Json<FixtureRenameRequest>,
) -> Json<ApiResponse<String>> {
    match rename_fixture_by_id(&fixture_id, &payload.new_name).await {
        Ok(new_path) => {
            tracing::info!("Successfully renamed fixture: {} -> {}", fixture_id, payload.new_name);
            Json(ApiResponse::success(format!("Fixture renamed successfully to: {}", new_path)))
        }
        Err(e) => {
            tracing::error!("Failed to rename fixture {}: {}", fixture_id, e);
            Json(ApiResponse::error(format!("Failed to rename fixture: {}", e)))
        }
    }
}

/// Rename a fixture by ID
async fn rename_fixture_by_id(fixture_id: &str, new_name: &str) -> Result<String> {
    // Validate new name
    if new_name.is_empty() {
        return Err(Error::internal("New name cannot be empty".to_string()));
    }

    // Ensure new name ends with .json
    let new_name = if new_name.ends_with(".json") {
        new_name.to_string()
    } else {
        format!("{}.json", new_name)
    };

    // Find the fixture file
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);

    if !fixtures_path.exists() {
        return Err(Error::internal(format!(
            "Fixtures directory does not exist: {}",
            fixtures_dir
        )));
    }

    let old_path = find_fixture_file_by_id(fixtures_path, fixture_id)?;

    // Get the parent directory and construct new path
    let parent = old_path
        .parent()
        .ok_or_else(|| Error::internal("Could not determine parent directory".to_string()))?;

    let new_path = parent.join(&new_name);

    // Check if target already exists
    if new_path.exists() {
        return Err(Error::internal(format!(
            "A fixture with name '{}' already exists in the same directory",
            new_name
        )));
    }

    // Rename the file using spawn_blocking
    let old_path_clone = old_path.clone();
    let new_path_clone = new_path.clone();
    tokio::task::spawn_blocking(move || {
        std::fs::rename(&old_path_clone, &new_path_clone)
            .map_err(|e| Error::internal(format!("Failed to rename fixture file: {}", e)))
    })
    .await
    .map_err(|e| Error::internal(format!("Task join error: {}", e)))??;

    tracing::info!("Renamed fixture file: {} -> {}", old_path.display(), new_path.display());

    // Return relative path for display
    Ok(new_path
        .strip_prefix(fixtures_path)
        .unwrap_or(&new_path)
        .to_string_lossy()
        .to_string())
}

/// Move a fixture to a new path
pub async fn move_fixture(
    Path(fixture_id): Path<String>,
    Json(payload): Json<FixtureMoveRequest>,
) -> Json<ApiResponse<String>> {
    match move_fixture_by_id(&fixture_id, &payload.new_path).await {
        Ok(new_location) => {
            tracing::info!("Successfully moved fixture: {} -> {}", fixture_id, payload.new_path);
            Json(ApiResponse::success(format!("Fixture moved successfully to: {}", new_location)))
        }
        Err(e) => {
            tracing::error!("Failed to move fixture {}: {}", fixture_id, e);
            Json(ApiResponse::error(format!("Failed to move fixture: {}", e)))
        }
    }
}

/// Move a fixture by ID to a new path
async fn move_fixture_by_id(fixture_id: &str, new_path: &str) -> Result<String> {
    // Validate new path
    if new_path.is_empty() {
        return Err(Error::internal("New path cannot be empty".to_string()));
    }

    // Find the fixture file
    let fixtures_dir =
        std::env::var("MOCKFORGE_FIXTURES_DIR").unwrap_or_else(|_| "fixtures".to_string());
    let fixtures_path = std::path::Path::new(&fixtures_dir);

    if !fixtures_path.exists() {
        return Err(Error::internal(format!(
            "Fixtures directory does not exist: {}",
            fixtures_dir
        )));
    }

    let old_path = find_fixture_file_by_id(fixtures_path, fixture_id)?;

    // Construct the new path - can be either relative to fixtures_dir or absolute within it
    let new_full_path = if new_path.starts_with('/') {
        // Absolute path within fixtures directory
        fixtures_path.join(new_path.trim_start_matches('/'))
    } else {
        // Relative path from fixtures directory
        fixtures_path.join(new_path)
    };

    // Ensure target ends with .json if it doesn't already
    let new_full_path = if new_full_path.extension().and_then(|s| s.to_str()) == Some("json") {
        new_full_path
    } else {
        // If the path is a directory or doesn't have .json extension, append the original filename
        if new_full_path.is_dir() || !new_path.contains('.') {
            let file_name = old_path.file_name().ok_or_else(|| {
                Error::internal("Could not determine original file name".to_string())
            })?;
            new_full_path.join(file_name)
        } else {
            new_full_path.with_extension("json")
        }
    };

    // Check if target already exists
    if new_full_path.exists() {
        return Err(Error::internal(format!(
            "A fixture already exists at path: {}",
            new_full_path.display()
        )));
    }

    // Create parent directories and move file using spawn_blocking
    let old_path_clone = old_path.clone();
    let new_full_path_clone = new_full_path.clone();
    tokio::task::spawn_blocking(move || {
        // Create parent directories if they don't exist
        if let Some(parent) = new_full_path_clone.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::internal(format!("Failed to create target directory: {}", e))
            })?;
        }

        // Move the file
        std::fs::rename(&old_path_clone, &new_full_path_clone)
            .map_err(|e| Error::internal(format!("Failed to move fixture file: {}", e)))
    })
    .await
    .map_err(|e| Error::internal(format!("Task join error: {}", e)))??;

    tracing::info!("Moved fixture file: {} -> {}", old_path.display(), new_full_path.display());

    // Clean up empty directories from the old location
    cleanup_empty_directories(&old_path).await;

    // Return relative path for display
    Ok(new_full_path
        .strip_prefix(fixtures_path)
        .unwrap_or(&new_full_path)
        .to_string_lossy()
        .to_string())
}

/// Get current validation settings
pub async fn get_validation(
    State(state): State<AdminState>,
) -> Json<ApiResponse<ValidationSettings>> {
    // Get real validation settings from configuration
    let config_state = state.get_config().await;

    Json(ApiResponse::success(config_state.validation_settings))
}

/// Update validation settings
pub async fn update_validation(
    State(state): State<AdminState>,
    Json(update): Json<ValidationUpdate>,
) -> Json<ApiResponse<String>> {
    // Validate the mode
    match update.mode.as_str() {
        "enforce" | "warn" | "off" => {}
        _ => {
            return Json(ApiResponse::error(
                "Invalid validation mode. Must be 'enforce', 'warn', or 'off'".to_string(),
            ))
        }
    }

    // Update the actual validation configuration
    let mode = update.mode.clone();
    state
        .update_validation_config(
            update.mode,
            update.aggregate_errors,
            update.validate_responses,
            update.overrides.unwrap_or_default(),
        )
        .await;

    tracing::info!(
        "Updated validation settings: mode={}, aggregate_errors={}",
        mode,
        update.aggregate_errors
    );

    Json(ApiResponse::success("Validation settings updated".to_string()))
}

/// Get environment variables
pub async fn get_env_vars() -> Json<ApiResponse<HashMap<String, String>>> {
    // Get actual environment variables that are relevant to MockForge
    let mut env_vars = HashMap::new();

    let relevant_vars = [
        // Core functionality
        "MOCKFORGE_LATENCY_ENABLED",
        "MOCKFORGE_FAILURES_ENABLED",
        "MOCKFORGE_PROXY_ENABLED",
        "MOCKFORGE_RECORD_ENABLED",
        "MOCKFORGE_REPLAY_ENABLED",
        "MOCKFORGE_LOG_LEVEL",
        "MOCKFORGE_CONFIG_FILE",
        "RUST_LOG",
        // HTTP server configuration
        "MOCKFORGE_HTTP_PORT",
        "MOCKFORGE_HTTP_HOST",
        "MOCKFORGE_HTTP_OPENAPI_SPEC",
        "MOCKFORGE_CORS_ENABLED",
        "MOCKFORGE_REQUEST_TIMEOUT_SECS",
        // WebSocket server configuration
        "MOCKFORGE_WS_PORT",
        "MOCKFORGE_WS_HOST",
        "MOCKFORGE_WS_REPLAY_FILE",
        "MOCKFORGE_WS_CONNECTION_TIMEOUT_SECS",
        // gRPC server configuration
        "MOCKFORGE_GRPC_PORT",
        "MOCKFORGE_GRPC_HOST",
        // Admin UI configuration
        "MOCKFORGE_ADMIN_ENABLED",
        "MOCKFORGE_ADMIN_PORT",
        "MOCKFORGE_ADMIN_HOST",
        "MOCKFORGE_ADMIN_MOUNT_PATH",
        "MOCKFORGE_ADMIN_API_ENABLED",
        // Template and validation
        "MOCKFORGE_RESPONSE_TEMPLATE_EXPAND",
        "MOCKFORGE_REQUEST_VALIDATION",
        "MOCKFORGE_AGGREGATE_ERRORS",
        "MOCKFORGE_RESPONSE_VALIDATION",
        "MOCKFORGE_VALIDATION_STATUS",
        // Data generation
        "MOCKFORGE_RAG_ENABLED",
        "MOCKFORGE_FAKE_TOKENS",
        // Other settings
        "MOCKFORGE_FIXTURES_DIR",
    ];

    for var_name in &relevant_vars {
        if let Ok(value) = std::env::var(var_name) {
            env_vars.insert(var_name.to_string(), value);
        }
    }

    Json(ApiResponse::success(env_vars))
}

/// Update environment variable
pub async fn update_env_var(Json(update): Json<EnvVarUpdate>) -> Json<ApiResponse<String>> {
    // Set the environment variable (runtime only - not persisted)
    std::env::set_var(&update.key, &update.value);

    tracing::info!("Updated environment variable: {}={}", update.key, update.value);

    // Note: Environment variables set at runtime are not persisted
    // In a production system, you might want to write to a .env file or config file
    Json(ApiResponse::success(format!(
        "Environment variable {} updated to '{}'. Note: This change is not persisted and will be lost on restart.",
        update.key, update.value
    )))
}

/// Get file content
pub async fn get_file_content(
    Json(request): Json<FileContentRequest>,
) -> Json<ApiResponse<String>> {
    // Validate the file path for security
    if let Err(e) = validate_file_path(&request.file_path) {
        return Json(ApiResponse::error(format!("Invalid file path: {}", e)));
    }

    // Read the actual file content
    match tokio::fs::read_to_string(&request.file_path).await {
        Ok(content) => {
            // Validate the file content for security
            if let Err(e) = validate_file_content(&content) {
                return Json(ApiResponse::error(format!("Invalid file content: {}", e)));
            }
            Json(ApiResponse::success(content))
        }
        Err(e) => Json(ApiResponse::error(format!("Failed to read file: {}", e))),
    }
}

/// Save file content
pub async fn save_file_content(Json(request): Json<FileSaveRequest>) -> Json<ApiResponse<String>> {
    match save_file_to_filesystem(&request.file_path, &request.content).await {
        Ok(_) => {
            tracing::info!("Successfully saved file: {}", request.file_path);
            Json(ApiResponse::success("File saved successfully".to_string()))
        }
        Err(e) => {
            tracing::error!("Failed to save file {}: {}", request.file_path, e);
            Json(ApiResponse::error(format!("Failed to save file: {}", e)))
        }
    }
}

/// Save content to a file on the filesystem
async fn save_file_to_filesystem(file_path: &str, content: &str) -> Result<()> {
    // Validate the file path for security
    validate_file_path(file_path)?;

    // Validate the file content for security
    validate_file_content(content)?;

    // Convert to PathBuf and clone data for spawn_blocking
    let path = std::path::PathBuf::from(file_path);
    let content = content.to_string();

    // Perform file operations using spawn_blocking
    let path_clone = path.clone();
    let content_clone = content.clone();
    tokio::task::spawn_blocking(move || {
        // Create parent directories if they don't exist
        if let Some(parent) = path_clone.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::internal(format!("Failed to create directory {}: {}", parent.display(), e))
            })?;
        }

        // Write the content to the file
        std::fs::write(&path_clone, &content_clone).map_err(|e| {
            Error::internal(format!("Failed to write file {}: {}", path_clone.display(), e))
        })?;

        // Verify the file was written correctly
        let written_content = std::fs::read_to_string(&path_clone).map_err(|e| {
            Error::internal(format!(
                "Failed to verify written file {}: {}",
                path_clone.display(),
                e
            ))
        })?;

        if written_content != content_clone {
            return Err(Error::internal(format!(
                "File content verification failed for {}",
                path_clone.display()
            )));
        }

        Ok::<_, Error>(())
    })
    .await
    .map_err(|e| Error::internal(format!("Task join error: {}", e)))??;

    tracing::info!("File saved successfully: {} ({} bytes)", path.display(), content.len());
    Ok(())
}

/// Validate file path for security
fn validate_file_path(file_path: &str) -> Result<()> {
    // Check for path traversal attacks
    if file_path.contains("..") {
        return Err(Error::internal("Path traversal detected in file path".to_string()));
    }

    // Check for absolute paths that might be outside allowed directories
    let path = std::path::Path::new(file_path);
    if path.is_absolute() {
        // For absolute paths, ensure they're within allowed directories
        let allowed_dirs = [
            std::env::current_dir().unwrap_or_default(),
            std::path::PathBuf::from("."),
            std::path::PathBuf::from("fixtures"),
            std::path::PathBuf::from("config"),
        ];

        let mut is_allowed = false;
        for allowed_dir in &allowed_dirs {
            if path.starts_with(allowed_dir) {
                is_allowed = true;
                break;
            }
        }

        if !is_allowed {
            return Err(Error::internal("File path is outside allowed directories".to_string()));
        }
    }

    // Check for dangerous file extensions or names
    let dangerous_extensions = ["exe", "bat", "cmd", "sh", "ps1", "scr", "com"];
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        if dangerous_extensions.contains(&extension.to_lowercase().as_str()) {
            return Err(Error::internal(format!(
                "Dangerous file extension not allowed: {}",
                extension
            )));
        }
    }

    Ok(())
}

/// Validate file content for security
fn validate_file_content(content: &str) -> Result<()> {
    // Check for reasonable file size (prevent DoS)
    if content.len() > 10 * 1024 * 1024 {
        // 10MB limit
        return Err(Error::internal("File content too large (max 10MB)".to_string()));
    }

    // Check for null bytes (potential security issue)
    if content.contains('\0') {
        return Err(Error::internal("File content contains null bytes".to_string()));
    }

    Ok(())
}

/// Fixture delete request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureDeleteRequest {
    pub fixture_id: String,
}

/// Environment variable update
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvVarUpdate {
    pub key: String,
    pub value: String,
}

/// Fixture bulk delete request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureBulkDeleteRequest {
    pub fixture_ids: Vec<String>,
}

/// Fixture bulk delete result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureBulkDeleteResult {
    pub deleted_count: usize,
    pub total_requested: usize,
    pub errors: Vec<String>,
}

/// Fixture rename request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureRenameRequest {
    pub new_name: String,
}

/// Fixture move request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureMoveRequest {
    pub new_path: String,
}

/// File content request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileContentRequest {
    pub file_path: String,
    pub file_type: String,
}

/// File save request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSaveRequest {
    pub file_path: String,
    pub content: String,
}

/// Get smoke tests
pub async fn get_smoke_tests(
    State(state): State<AdminState>,
) -> Json<ApiResponse<Vec<SmokeTestResult>>> {
    let results = state.get_smoke_test_results().await;
    Json(ApiResponse::success(results))
}

/// Run smoke tests endpoint
pub async fn run_smoke_tests_endpoint(
    State(state): State<AdminState>,
) -> Json<ApiResponse<String>> {
    tracing::info!("Starting smoke test execution");

    // Spawn smoke test execution in background to avoid blocking
    let state_clone = state.clone();
    tokio::spawn(async move {
        if let Err(e) = execute_smoke_tests(&state_clone).await {
            tracing::error!("Smoke test execution failed: {}", e);
        } else {
            tracing::info!("Smoke test execution completed successfully");
        }
    });

    Json(ApiResponse::success(
        "Smoke tests started. Check results in the smoke tests section.".to_string(),
    ))
}

/// Execute smoke tests against fixtures
async fn execute_smoke_tests(state: &AdminState) -> Result<()> {
    // Get base URL from environment or use default
    let base_url =
        std::env::var("MOCKFORGE_BASE_URL").unwrap_or_else(|_| "http://localhost:3000".to_string());

    let context = SmokeTestContext {
        base_url,
        timeout_seconds: 30,
        parallel: true,
    };

    // Get all fixtures to create smoke tests from
    let fixtures = scan_fixtures_directory()?;

    // Filter for HTTP fixtures only (smoke tests are typically HTTP)
    let http_fixtures: Vec<&FixtureInfo> =
        fixtures.iter().filter(|f| f.protocol == "http").collect();

    if http_fixtures.is_empty() {
        tracing::warn!("No HTTP fixtures found for smoke testing");
        return Ok(());
    }

    tracing::info!("Running smoke tests for {} HTTP fixtures", http_fixtures.len());

    // Create smoke test results from fixtures
    let mut test_results = Vec::new();

    for fixture in http_fixtures {
        let test_result = create_smoke_test_from_fixture(fixture);
        test_results.push(test_result);
    }

    // Execute tests
    let mut executed_results = Vec::new();
    for mut test_result in test_results {
        // Update status to running
        test_result.status = "running".to_string();
        state.update_smoke_test_result(test_result.clone()).await;

        // Execute the test
        let start_time = std::time::Instant::now();
        match execute_single_smoke_test(&test_result, &context).await {
            Ok((status_code, response_time_ms)) => {
                test_result.status = "passed".to_string();
                test_result.status_code = Some(status_code);
                test_result.response_time_ms = Some(response_time_ms);
                test_result.error_message = None;
            }
            Err(e) => {
                test_result.status = "failed".to_string();
                test_result.error_message = Some(e.to_string());
                test_result.status_code = None;
                test_result.response_time_ms = None;
            }
        }

        let duration = start_time.elapsed();
        test_result.duration_seconds = Some(duration.as_secs_f64());
        test_result.last_run = Some(Utc::now());

        executed_results.push(test_result.clone());
        state.update_smoke_test_result(test_result).await;
    }

    tracing::info!("Smoke test execution completed: {} tests run", executed_results.len());
    Ok(())
}

/// Create a smoke test result from a fixture
fn create_smoke_test_from_fixture(fixture: &FixtureInfo) -> SmokeTestResult {
    let test_name = format!("{} {}", fixture.method, fixture.path);
    let description = format!("Smoke test for {} endpoint", fixture.path);

    SmokeTestResult {
        id: format!("smoke_{}", fixture.id),
        name: test_name,
        method: fixture.method.clone(),
        path: fixture.path.clone(),
        description,
        last_run: None,
        status: "pending".to_string(),
        response_time_ms: None,
        error_message: None,
        status_code: None,
        duration_seconds: None,
    }
}

/// Execute a single smoke test
async fn execute_single_smoke_test(
    test: &SmokeTestResult,
    context: &SmokeTestContext,
) -> Result<(u16, u64)> {
    let url = format!("{}{}", context.base_url, test.path);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(context.timeout_seconds))
        .build()
        .map_err(|e| Error::internal(format!("Failed to create HTTP client: {}", e)))?;

    let start_time = std::time::Instant::now();

    let response = match test.method.as_str() {
        "GET" => client.get(&url).send().await,
        "POST" => client.post(&url).send().await,
        "PUT" => client.put(&url).send().await,
        "DELETE" => client.delete(&url).send().await,
        "PATCH" => client.patch(&url).send().await,
        "HEAD" => client.head(&url).send().await,
        "OPTIONS" => client.request(reqwest::Method::OPTIONS, &url).send().await,
        _ => {
            return Err(Error::internal(format!("Unsupported HTTP method: {}", test.method)));
        }
    };

    let response_time = start_time.elapsed();
    let response_time_ms = response_time.as_millis() as u64;

    match response {
        Ok(resp) => {
            let status_code = resp.status().as_u16();
            if (200..400).contains(&status_code) {
                Ok((status_code, response_time_ms))
            } else {
                Err(Error::internal(format!(
                    "HTTP error: {} {}",
                    status_code,
                    resp.status().canonical_reason().unwrap_or("Unknown")
                )))
            }
        }
        Err(e) => Err(Error::internal(format!("Request failed: {}", e))),
    }
}

#[derive(Debug, Deserialize)]
pub struct PluginInstallRequest {
    pub source: String,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub skip_validation: bool,
    #[serde(default)]
    pub no_verify: bool,
    #[serde(default)]
    pub allow_unsigned: bool,
    pub checksum: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PluginValidateRequest {
    pub source: String,
}

fn find_plugin_directory(path: &std::path::Path) -> Option<std::path::PathBuf> {
    if path.join("plugin.yaml").exists() {
        return Some(path.to_path_buf());
    }

    let entries = std::fs::read_dir(path).ok()?;
    for entry in entries.filter_map(|e| e.ok()) {
        let child = entry.path();
        if child.is_dir() && child.join("plugin.yaml").exists() {
            return Some(child);
        }
    }

    None
}

async fn resolve_plugin_source_path(
    source: PluginSource,
    checksum: Option<&str>,
) -> std::result::Result<std::path::PathBuf, String> {
    match source {
        PluginSource::Local(path) => Ok(path),
        PluginSource::Url { url, .. } => {
            let loader = RemotePluginLoader::new(RemotePluginConfig::default())
                .map_err(|e| format!("Failed to initialize remote plugin loader: {}", e))?;
            loader
                .download_with_checksum(&url, checksum)
                .await
                .map_err(|e| format!("Failed to download plugin from URL: {}", e))
        }
        PluginSource::Git(git_source) => {
            let loader = GitPluginLoader::new(GitPluginConfig::default())
                .map_err(|e| format!("Failed to initialize git plugin loader: {}", e))?;
            loader
                .clone_from_git(&git_source)
                .await
                .map_err(|e| format!("Failed to clone plugin from git: {}", e))
        }
        PluginSource::Registry { name, version } => Err(format!(
            "Registry plugin installation is not yet supported from the admin API (requested {}@{})",
            name,
            version.unwrap_or_else(|| "latest".to_string())
        )),
    }
}

/// Install a plugin from a path, URL, or Git source and register it in-process.
pub async fn install_plugin(
    State(state): State<AdminState>,
    Json(request): Json<PluginInstallRequest>,
) -> impl IntoResponse {
    let source = request.source.trim().to_string();
    if source.is_empty() {
        return Json(json!({
            "success": false,
            "error": "Plugin source is required"
        }));
    }

    if request.skip_validation {
        return Json(json!({
            "success": false,
            "error": "Skipping validation is not supported in admin install flow."
        }));
    }

    if request.no_verify {
        return Json(json!({
            "success": false,
            "error": "Disabling signature verification is not supported in admin install flow."
        }));
    }

    let force = request.force;
    let allow_unsigned = request.allow_unsigned;
    let checksum = request.checksum.clone();
    let state_for_install = state.clone();

    let install_result = tokio::task::spawn_blocking(
        move || -> std::result::Result<(String, String, String), String> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("Failed to initialize install runtime: {}", e))?;

            let (plugin_instance, plugin_id, plugin_name, plugin_version) =
                runtime.block_on(async move {
                    let parsed_source = PluginSource::parse(&source)
                        .map_err(|e| format!("Invalid plugin source: {}", e))?;

                    let source_path =
                        resolve_plugin_source_path(parsed_source, checksum.as_deref()).await?;

                    let plugin_root = if source_path.is_dir() {
                        find_plugin_directory(&source_path).unwrap_or(source_path.clone())
                    } else {
                        source_path.clone()
                    };

                    if !plugin_root.exists() || !plugin_root.is_dir() {
                        return Err(format!(
                            "Resolved plugin path is not a directory: {}",
                            plugin_root.display()
                        ));
                    }

                    let verified_config = plugin_install_security::verified_plugin_config(
                        &plugin_root,
                        allow_unsigned,
                    )?;
                    let loader = PluginLoader::new(verified_config.clone());
                    let manifest = loader
                        .validate_plugin(&plugin_root)
                        .await
                        .map_err(|e| format!("Failed to validate plugin: {}", e))?;

                    let plugin_id = manifest.info.id.clone();
                    let plugin_name = manifest.info.name.clone();
                    let plugin_version = manifest.info.version.to_string();

                    let runtime_loader = PluginLoader::new(verified_config);

                    runtime_loader
                        .load_plugin_from_path(&plugin_root)
                        .await
                        .map_err(|e| format!("Failed to load plugin into runtime: {}", e))?;

                    let plugin_instance =
                        runtime_loader.get_plugin(&plugin_id).await.ok_or_else(|| {
                            "Plugin loaded but instance was not retrievable from loader".to_string()
                        })?;

                    Ok::<_, String>((
                        plugin_instance,
                        plugin_id.to_string(),
                        plugin_name,
                        plugin_version,
                    ))
                })?;

            let mut registry = state_for_install.plugin_registry.blocking_write();

            if let Some(existing_id) =
                registry.list_plugins().into_iter().find(|id| id.as_str() == plugin_id)
            {
                if force {
                    registry.remove_plugin(&existing_id).map_err(|e| {
                        format!("Failed to remove existing plugin before reinstall: {}", e)
                    })?;
                } else {
                    return Err(format!(
                        "Plugin '{}' is already installed. Use force=true to reinstall.",
                        plugin_id
                    ));
                }
            }

            registry
                .add_plugin(plugin_instance)
                .map_err(|e| format!("Failed to register plugin in admin registry: {}", e))?;

            Ok((plugin_id, plugin_name, plugin_version))
        },
    )
    .await;

    let (plugin_id, plugin_name, plugin_version) = match install_result {
        Ok(Ok(result)) => result,
        Ok(Err(err)) => {
            return Json(json!({
                "success": false,
                "error": err
            }))
        }
        Err(err) => {
            return Json(json!({
                "success": false,
                "error": format!("Plugin installation task failed: {}", err)
            }))
        }
    };

    Json(json!({
        "success": true,
        "data": {
            "plugin_id": plugin_id,
            "name": plugin_name,
            "version": plugin_version
        },
        "message": "Plugin installed and registered in runtime."
    }))
}

/// Validate a plugin source without installing it.
pub async fn validate_plugin(Json(request): Json<PluginValidateRequest>) -> impl IntoResponse {
    let source = request.source.trim();
    if source.is_empty() {
        return Json(json!({
            "success": false,
            "error": "Plugin source is required"
        }));
    }

    let source = match PluginSource::parse(source) {
        Ok(source) => source,
        Err(e) => {
            return Json(json!({
                "success": false,
                "error": format!("Invalid plugin source: {}", e)
            }));
        }
    };

    let path = match source.clone() {
        PluginSource::Local(path) => path,
        PluginSource::Url { .. } | PluginSource::Git(_) => {
            match resolve_plugin_source_path(source, None).await {
                Ok(path) => path,
                Err(err) => {
                    return Json(json!({
                        "success": false,
                        "error": err
                    }))
                }
            }
        }
        PluginSource::Registry { .. } => {
            return Json(json!({
                "success": false,
                "error": "Registry plugin validation is not yet supported from the admin API."
            }))
        }
    };

    let plugin_root = if path.is_dir() {
        find_plugin_directory(&path).unwrap_or(path.clone())
    } else {
        path
    };

    let loader = PluginLoader::new(PluginLoaderConfig::default());
    match loader.validate_plugin(&plugin_root).await {
        Ok(manifest) => Json(json!({
            "success": true,
            "data": {
                "valid": true,
                "id": manifest.info.id.to_string(),
                "name": manifest.info.name,
                "version": manifest.info.version.to_string()
            }
        })),
        Err(e) => Json(json!({
            "success": false,
            "data": { "valid": false },
            "error": format!("Plugin validation failed: {}", e)
        })),
    }
}

// Missing handler functions that routes.rs expects
pub async fn update_traffic_shaping(
    State(state): State<AdminState>,
    Json(config): Json<TrafficShapingConfig>,
) -> Json<ApiResponse<String>> {
    if config.burst_loss.burst_probability > 1.0
        || config.burst_loss.loss_rate_during_burst > 1.0
        || config.burst_loss.burst_probability < 0.0
        || config.burst_loss.loss_rate_during_burst < 0.0
    {
        return Json(ApiResponse::error(
            "Burst loss probabilities must be between 0.0 and 1.0".to_string(),
        ));
    }

    {
        let mut cfg = state.config.write().await;
        cfg.traffic_shaping = config.clone();
    }

    if let Some(ref chaos_api_state) = state.chaos_api_state {
        let mut chaos_config = chaos_api_state.config.write().await;
        chaos_config.traffic_shaping = Some(mockforge_chaos::config::TrafficShapingConfig {
            enabled: config.enabled,
            bandwidth_limit_bps: config.bandwidth.max_bytes_per_sec,
            packet_loss_percent: config.burst_loss.loss_rate_during_burst * 100.0,
            max_connections: 0,
            connection_timeout_ms: 30000,
        });
    }

    Json(ApiResponse::success("Traffic shaping updated".to_string()))
}

pub async fn import_postman(
    State(state): State<AdminState>,
    Json(request): Json<serde_json::Value>,
) -> Json<ApiResponse<String>> {
    use mockforge_core::workspace_import::{import_postman_to_workspace, WorkspaceImportConfig};
    use uuid::Uuid;

    let content = request.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let filename = request.get("filename").and_then(|v| v.as_str());
    let environment = request.get("environment").and_then(|v| v.as_str());
    let base_url = request.get("base_url").and_then(|v| v.as_str());

    // Import the collection
    #[allow(deprecated)]
    let import_result = match mockforge_core::import::import_postman_collection(content, base_url) {
        Ok(result) => result,
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "postman".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: environment.map(|s| s.to_string()),
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.clone()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            return Json(ApiResponse::error(format!("Postman import failed: {}", e)));
        }
    };

    // Create workspace from imported routes
    let workspace_name = filename
        .and_then(|f| f.split('.').next())
        .unwrap_or("Imported Postman Collection");

    let config = WorkspaceImportConfig {
        create_folders: true,
        base_folder_name: None,
        preserve_hierarchy: true,
        max_depth: 5,
    };

    // Convert MockForgeRoute to ImportRoute
    let routes: Vec<ImportRoute> = import_result
        .routes
        .into_iter()
        .map(|route| ImportRoute {
            method: route.method,
            path: route.path,
            headers: route.headers,
            body: route.body,
            response: ImportResponse {
                status: route.response.status,
                headers: route.response.headers,
                body: route.response.body,
            },
        })
        .collect();

    match import_postman_to_workspace(routes, workspace_name.to_string(), config) {
        Ok(workspace_result) => {
            // Save the workspace to persistent storage
            if let Err(e) =
                state.workspace_persistence.save_workspace(&workspace_result.workspace).await
            {
                tracing::error!("Failed to save workspace: {}", e);
                return Json(ApiResponse::error(format!(
                    "Import succeeded but failed to save workspace: {}",
                    e
                )));
            }

            // Record successful import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "postman".to_string(),
                timestamp: Utc::now(),
                routes_count: workspace_result.request_count,
                variables_count: import_result.variables.len(),
                warnings_count: workspace_result.warnings.len(),
                success: true,
                filename: filename.map(|s| s.to_string()),
                environment: environment.map(|s| s.to_string()),
                base_url: base_url.map(|s| s.to_string()),
                error_message: None,
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::success(format!(
                "Successfully imported {} routes into workspace '{}'",
                workspace_result.request_count, workspace_name
            )))
        }
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "postman".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: environment.map(|s| s.to_string()),
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.to_string()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::error(format!("Failed to create workspace: {}", e)))
        }
    }
}

pub async fn import_insomnia(
    State(state): State<AdminState>,
    Json(request): Json<serde_json::Value>,
) -> Json<ApiResponse<String>> {
    use uuid::Uuid;

    let content = request.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let filename = request.get("filename").and_then(|v| v.as_str());
    let environment = request.get("environment").and_then(|v| v.as_str());
    let base_url = request.get("base_url").and_then(|v| v.as_str());

    // Import the export
    #[allow(deprecated)]
    let import_result = match mockforge_core::import::import_insomnia_export(content, environment) {
        Ok(result) => result,
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "insomnia".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: environment.map(|s| s.to_string()),
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.clone()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            return Json(ApiResponse::error(format!("Insomnia import failed: {}", e)));
        }
    };

    // Create workspace from imported routes
    let workspace_name = filename
        .and_then(|f| f.split('.').next())
        .unwrap_or("Imported Insomnia Collection");

    let _config = WorkspaceImportConfig {
        create_folders: true,
        base_folder_name: None,
        preserve_hierarchy: true,
        max_depth: 5,
    };

    // Extract variables count before moving import_result
    let variables_count = import_result.variables.len();

    match mockforge_core::workspace_import::create_workspace_from_insomnia(
        import_result,
        Some(workspace_name.to_string()),
    ) {
        Ok(workspace_result) => {
            // Save the workspace to persistent storage
            if let Err(e) =
                state.workspace_persistence.save_workspace(&workspace_result.workspace).await
            {
                tracing::error!("Failed to save workspace: {}", e);
                return Json(ApiResponse::error(format!(
                    "Import succeeded but failed to save workspace: {}",
                    e
                )));
            }

            // Record successful import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "insomnia".to_string(),
                timestamp: Utc::now(),
                routes_count: workspace_result.request_count,
                variables_count,
                warnings_count: workspace_result.warnings.len(),
                success: true,
                filename: filename.map(|s| s.to_string()),
                environment: environment.map(|s| s.to_string()),
                base_url: base_url.map(|s| s.to_string()),
                error_message: None,
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::success(format!(
                "Successfully imported {} routes into workspace '{}'",
                workspace_result.request_count, workspace_name
            )))
        }
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "insomnia".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: environment.map(|s| s.to_string()),
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.to_string()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::error(format!("Failed to create workspace: {}", e)))
        }
    }
}

/// Import an OpenAPI 3.0, OpenAPI 3.1 or Swagger 2.0 document as a new workspace.
///
/// `selected_routes` holds the indexes of the routes the user left ticked on the
/// preview, as the registry's workspace import does. Without it every route is
/// imported, as with the other formats.
pub async fn import_openapi(
    State(state): State<AdminState>,
    Json(request): Json<serde_json::Value>,
) -> Json<ApiResponse<String>> {
    use uuid::Uuid;

    let content = request.get("content").and_then(|v| v.as_str()).unwrap_or("");
    // The page sends an empty name for a pasted document, which counts as none.
    let filename = request.get("filename").and_then(|v| v.as_str()).filter(|name| !name.is_empty());
    let base_url = request.get("base_url").and_then(|v| v.as_str());
    let selected_routes =
        request.get("selected_routes").and_then(|v| v.as_array()).map(|indexes| {
            indexes
                .iter()
                .filter_map(|index| index.as_u64())
                .map(|index| index as usize)
                .collect::<Vec<_>>()
        });

    // Parse the document
    let (mut import_result, _kind) = match import_spec::parse_openapi(content, base_url) {
        Ok(parsed) => parsed,
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "openapi".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: None,
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.clone()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            return Json(ApiResponse::error(format!("OpenAPI import failed: {}", e)));
        }
    };

    // Keep only the routes ticked on the preview
    if let Some(selected) = selected_routes.as_deref() {
        if selected.is_empty() {
            return Json(ApiResponse::error("Select at least one route to import".to_string()));
        }
        import_spec::retain_selected_routes(&mut import_result.routes, selected);
    }

    // A pasted document has no file name, so the workspace takes the title the
    // document declares.
    let title = import_result.spec_info.title.clone();
    let workspace_name = filename
        .and_then(|f| f.split('.').next())
        .filter(|stem| !stem.is_empty())
        .unwrap_or(&title)
        .to_string();
    let warnings_count = import_result.warnings.len();

    match mockforge_core::workspace_import::create_workspace_from_openapi(
        import_result,
        Some(workspace_name.clone()),
    ) {
        Ok(workspace_result) => {
            // Save the workspace to persistent storage
            if let Err(e) =
                state.workspace_persistence.save_workspace(&workspace_result.workspace).await
            {
                tracing::error!("Failed to save workspace: {}", e);
                return Json(ApiResponse::error(format!(
                    "Import succeeded but failed to save workspace: {}",
                    e
                )));
            }

            // Record successful import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "openapi".to_string(),
                timestamp: Utc::now(),
                routes_count: workspace_result.request_count,
                variables_count: 0, // OpenAPI documents carry no environment variables
                warnings_count,
                success: true,
                // A pasted document is listed under its title, where a file name would be.
                filename: Some(filename.map(|s| s.to_string()).unwrap_or(title)),
                environment: None,
                base_url: base_url.map(|s| s.to_string()),
                error_message: None,
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::success(format!(
                "Successfully imported {} routes into workspace '{}'",
                workspace_result.request_count, workspace_name
            )))
        }
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "openapi".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: None,
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.to_string()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::error(format!("Failed to create workspace: {}", e)))
        }
    }
}

pub async fn import_curl(
    State(state): State<AdminState>,
    Json(request): Json<serde_json::Value>,
) -> Json<ApiResponse<String>> {
    use uuid::Uuid;

    let content = request.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let filename = request.get("filename").and_then(|v| v.as_str());
    let base_url = request.get("base_url").and_then(|v| v.as_str());

    // Import the commands
    #[allow(deprecated)]
    let import_result = match mockforge_core::import::import_curl_commands(content, base_url) {
        Ok(result) => result,
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "curl".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: None,
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.clone()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            return Json(ApiResponse::error(format!("Curl import failed: {}", e)));
        }
    };

    // Create workspace from imported routes
    let workspace_name =
        filename.and_then(|f| f.split('.').next()).unwrap_or("Imported Curl Commands");

    match mockforge_core::workspace_import::create_workspace_from_curl(
        import_result,
        Some(workspace_name.to_string()),
    ) {
        Ok(workspace_result) => {
            // Save the workspace to persistent storage
            if let Err(e) =
                state.workspace_persistence.save_workspace(&workspace_result.workspace).await
            {
                tracing::error!("Failed to save workspace: {}", e);
                return Json(ApiResponse::error(format!(
                    "Import succeeded but failed to save workspace: {}",
                    e
                )));
            }

            // Record successful import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "curl".to_string(),
                timestamp: Utc::now(),
                routes_count: workspace_result.request_count,
                variables_count: 0, // Curl doesn't have variables
                warnings_count: workspace_result.warnings.len(),
                success: true,
                filename: filename.map(|s| s.to_string()),
                environment: None,
                base_url: base_url.map(|s| s.to_string()),
                error_message: None,
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::success(format!(
                "Successfully imported {} routes into workspace '{}'",
                workspace_result.request_count, workspace_name
            )))
        }
        Err(e) => {
            // Record failed import
            let entry = ImportHistoryEntry {
                id: Uuid::new_v4().to_string(),
                format: "curl".to_string(),
                timestamp: Utc::now(),
                routes_count: 0,
                variables_count: 0,
                warnings_count: 0,
                success: false,
                filename: filename.map(|s| s.to_string()),
                environment: None,
                base_url: base_url.map(|s| s.to_string()),
                error_message: Some(e.to_string()),
            };
            let mut history = state.import_history.write().await;
            history.push(entry);

            Json(ApiResponse::error(format!("Failed to create workspace: {}", e)))
        }
    }
}

pub async fn preview_import(
    State(_state): State<AdminState>,
    Json(request): Json<serde_json::Value>,
) -> Json<ApiResponse<serde_json::Value>> {
    #[allow(deprecated)]
    use mockforge_core::import::{
        import_curl_commands, import_insomnia_export, import_postman_collection,
    };

    let content = request.get("content").and_then(|v| v.as_str()).unwrap_or("");
    let filename = request.get("filename").and_then(|v| v.as_str());
    let environment = request.get("environment").and_then(|v| v.as_str());
    let base_url = request.get("base_url").and_then(|v| v.as_str());

    // The format the user picked, when the caller sends one. It is exact: the file
    // name of a specification (`claims-api.yaml`) gives the detection below nothing
    // to go on (#1902). A caller that only sends a document keeps that detection.
    let requested_format = request
        .get("format")
        .and_then(|v| v.as_str())
        .map(|format| format.to_ascii_lowercase());
    if let Some(format) = requested_format.as_deref() {
        if !matches!(format, "postman" | "insomnia" | "curl" | "openapi" | "swagger") {
            return Json(ApiResponse::error(format!(
                "Unsupported import format '{}'. Expected one of: postman, insomnia, curl, openapi",
                format
            )));
        }
    }

    // Detect format from filename or content
    let format = if let Some(format) = requested_format.as_deref() {
        format
    } else if let Some(fname) = filename {
        if fname.to_lowercase().contains("postman")
            || fname.to_lowercase().ends_with(".postman_collection")
        {
            "postman"
        } else if fname.to_lowercase().contains("insomnia")
            || fname.to_lowercase().ends_with(".insomnia")
        {
            "insomnia"
        } else if fname.to_lowercase().contains("curl")
            || fname.to_lowercase().ends_with(".sh")
            || fname.to_lowercase().ends_with(".curl")
        {
            "curl"
        } else {
            "unknown"
        }
    } else {
        "unknown"
    };

    match format {
        "postman" => match import_postman_collection(content, base_url) {
            Ok(import_result) => {
                let routes: Vec<serde_json::Value> = import_result
                    .routes
                    .into_iter()
                    .map(|route| {
                        serde_json::json!({
                            "method": route.method,
                            "path": route.path,
                            "headers": route.headers,
                            "body": route.body,
                            "status_code": route.response.status,
                            "response": serde_json::json!({
                                "status": route.response.status,
                                "headers": route.response.headers,
                                "body": route.response.body
                            })
                        })
                    })
                    .collect();

                let response = serde_json::json!({
                    // The page enables its Import button on this flag.
                    "success": true,
                    "routes": routes,
                    "variables": import_result.variables,
                    "warnings": import_result.warnings
                });

                Json(ApiResponse::success(response))
            }
            Err(e) => Json(ApiResponse::error(format!("Postman import failed: {}", e))),
        },
        "insomnia" => match import_insomnia_export(content, environment) {
            Ok(import_result) => {
                let routes: Vec<serde_json::Value> = import_result
                    .routes
                    .into_iter()
                    .map(|route| {
                        serde_json::json!({
                            "method": route.method,
                            "path": route.path,
                            "headers": route.headers,
                            "body": route.body,
                            "status_code": route.response.status,
                            "response": serde_json::json!({
                                "status": route.response.status,
                                "headers": route.response.headers,
                                "body": route.response.body
                            })
                        })
                    })
                    .collect();

                let response = serde_json::json!({
                    // The page enables its Import button on this flag.
                    "success": true,
                    "routes": routes,
                    "variables": import_result.variables,
                    "warnings": import_result.warnings
                });

                Json(ApiResponse::success(response))
            }
            Err(e) => Json(ApiResponse::error(format!("Insomnia import failed: {}", e))),
        },
        "curl" => match import_curl_commands(content, base_url) {
            Ok(import_result) => {
                let routes: Vec<serde_json::Value> = import_result
                    .routes
                    .into_iter()
                    .map(|route| {
                        serde_json::json!({
                            "method": route.method,
                            "path": route.path,
                            "headers": route.headers,
                            "body": route.body,
                            "status_code": route.response.status,
                            "response": serde_json::json!({
                                "status": route.response.status,
                                "headers": route.response.headers,
                                "body": route.response.body
                            })
                        })
                    })
                    .collect();

                let response = serde_json::json!({
                    // The page enables its Import button on this flag.
                    "success": true,
                    "routes": routes,
                    "variables": serde_json::json!({}),
                    "warnings": import_result.warnings
                });

                Json(ApiResponse::success(response))
            }
            Err(e) => Json(ApiResponse::error(format!("Curl import failed: {}", e))),
        },
        // OpenAPI 3.0, OpenAPI 3.1 and Swagger 2.0 share the other formats' preview
        // flow: parse, show the routes, then import the ones still selected.
        "openapi" | "swagger" => match import_spec::parse_openapi(content, base_url) {
            Ok((result, kind)) => {
                Json(ApiResponse::success(import_spec::preview_payload(&result, &kind)))
            }
            Err(e) => Json(ApiResponse::error(format!("OpenAPI import failed: {}", e))),
        },
        _ => Json(ApiResponse::error("Unsupported import format".to_string())),
    }
}

pub async fn get_import_history(
    State(state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    let history = state.import_history.read().await;
    let total = history.len();

    let imports: Vec<serde_json::Value> = history
        .iter()
        .rev()
        .take(50)
        .map(|entry| {
            serde_json::json!({
                "id": entry.id,
                "format": entry.format,
                "timestamp": entry.timestamp.to_rfc3339(),
                "routes_count": entry.routes_count,
                "variables_count": entry.variables_count,
                "warnings_count": entry.warnings_count,
                "success": entry.success,
                "filename": entry.filename,
                "environment": entry.environment,
                "base_url": entry.base_url,
                "error_message": entry.error_message
            })
        })
        .collect();

    let response = serde_json::json!({
        "imports": imports,
        "total": total
    });

    Json(ApiResponse::success(response))
}

pub async fn get_admin_api_state(
    State(_state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    Json(ApiResponse::success(serde_json::json!({
        "status": "active"
    })))
}

pub async fn get_admin_api_replay(
    State(_state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    Json(ApiResponse::success(serde_json::json!({
        "replay": []
    })))
}

pub async fn get_sse_status(
    State(_state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    Json(ApiResponse::success(serde_json::json!({
        "available": true,
        "endpoint": "/sse",
        "config": {
            "event_type": "status",
            "interval_ms": 1000,
            "data_template": "{}"
        }
    })))
}

pub async fn get_sse_connections(
    State(_state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    Json(ApiResponse::success(serde_json::json!({
        "active_connections": 0
    })))
}

// Reality Slider API handlers

/// Get current reality level
pub async fn get_reality_level(
    State(state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    let engine = state.reality_engine.read().await;
    let level = engine.get_level().await;
    let config = engine.get_config().await;

    Json(ApiResponse::success(serde_json::json!({
        "level": level.value(),
        "level_name": level.name(),
        "description": level.description(),
        "chaos": {
            "enabled": config.chaos.enabled,
            "error_rate": config.chaos.error_rate,
            "delay_rate": config.chaos.delay_rate,
        },
        "latency": {
            "base_ms": config.latency.base_ms,
            "jitter_ms": config.latency.jitter_ms,
        },
        "mockai": {
            "enabled": config.mockai.enabled,
        },
    })))
}

/// Set reality level
#[derive(Deserialize)]
pub struct SetRealityLevelRequest {
    pub level: u8,
}

pub async fn set_reality_level(
    State(state): State<AdminState>,
    Json(request): Json<SetRealityLevelRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    let level = match mockforge_core::RealityLevel::from_value(request.level) {
        Some(l) => l,
        None => {
            return Json(ApiResponse::error(format!(
                "Invalid reality level: {}. Must be between 1 and 5.",
                request.level
            )));
        }
    };

    // Update reality engine
    let engine = state.reality_engine.write().await;
    engine.set_level(level).await;
    let config = engine.get_config().await;
    drop(engine); // Release lock early

    // Apply hot-reload updates to subsystems
    let mut update_errors = Vec::new();

    // Update chaos config if available
    if let Some(ref chaos_api_state) = state.chaos_api_state {
        let mut chaos_config = chaos_api_state.config.write().await;

        // Convert reality config to chaos config using helper function
        // This ensures proper mapping of all fields
        use mockforge_chaos::config::{FaultInjectionConfig, LatencyConfig};

        let latency_config = if config.latency.base_ms > 0 {
            Some(LatencyConfig {
                enabled: true,
                fixed_delay_ms: Some(config.latency.base_ms),
                random_delay_range_ms: config
                    .latency
                    .max_ms
                    .map(|max| (config.latency.min_ms, max)),
                jitter_percent: if config.latency.jitter_ms > 0 {
                    (config.latency.jitter_ms as f64 / config.latency.base_ms as f64).min(1.0)
                } else {
                    0.0
                },
                probability: 1.0,
            })
        } else {
            None
        };

        let fault_injection_config = if config.chaos.enabled {
            Some(FaultInjectionConfig {
                enabled: true,
                http_errors: config.chaos.status_codes.clone(),
                http_error_probability: config.chaos.error_rate,
                connection_errors: false,
                connection_error_probability: 0.0,
                connection_error_kind: mockforge_chaos::config::ConnectionErrorKind::Http503,
                timeout_errors: config.chaos.inject_timeouts,
                timeout_ms: config.chaos.timeout_ms,
                timeout_probability: if config.chaos.inject_timeouts {
                    config.chaos.error_rate
                } else {
                    0.0
                },
                partial_responses: false,
                partial_response_probability: 0.0,
                payload_corruption: false,
                payload_corruption_probability: 0.0,
                corruption_type: mockforge_chaos::config::CorruptionType::None,
                error_pattern: Some(mockforge_chaos::config::ErrorPattern::Random {
                    probability: config.chaos.error_rate,
                }),
                mockai_enabled: false,
                request_matcher: None,
            })
        } else {
            None
        };

        // Update chaos config from converted config
        chaos_config.enabled = config.chaos.enabled;
        chaos_config.latency = latency_config;
        chaos_config.fault_injection = fault_injection_config;

        drop(chaos_config);
        tracing::info!("✅ Updated chaos config for reality level {}", level.value());

        // Update middleware injectors if middleware is accessible
        // Note: The middleware reads from shared config, so injectors will be updated
        // on next request, but we can also trigger an update if middleware is stored
        // For now, the middleware reads config directly, so this is sufficient
    }

    // Update latency injector if available
    if let Some(ref latency_injector) = state.latency_injector {
        match mockforge_foundation::latency::LatencyInjector::update_profile_async(
            latency_injector,
            config.latency.clone(),
        )
        .await
        {
            Ok(_) => {
                tracing::info!("✅ Updated latency injector for reality level {}", level.value());
            }
            Err(e) => {
                let error_msg = format!("Failed to update latency injector: {}", e);
                tracing::warn!("{}", error_msg);
                update_errors.push(error_msg);
            }
        }
    }

    // Update MockAI if available
    if let Some(ref mockai) = state.mockai {
        match mockforge_core::intelligent_behavior::MockAI::update_config_async(
            mockai,
            config.mockai.clone(),
        )
        .await
        {
            Ok(_) => {
                tracing::info!("✅ Updated MockAI config for reality level {}", level.value());
            }
            Err(e) => {
                let error_msg = format!("Failed to update MockAI: {}", e);
                tracing::warn!("{}", error_msg);
                update_errors.push(error_msg);
            }
        }
    }

    // Build response
    let mut response = serde_json::json!({
        "level": level.value(),
        "level_name": level.name(),
        "description": level.description(),
        "chaos": {
            "enabled": config.chaos.enabled,
            "error_rate": config.chaos.error_rate,
            "delay_rate": config.chaos.delay_rate,
        },
        "latency": {
            "base_ms": config.latency.base_ms,
            "jitter_ms": config.latency.jitter_ms,
        },
        "mockai": {
            "enabled": config.mockai.enabled,
        },
    });

    // Add warnings if any updates failed
    if !update_errors.is_empty() {
        response["warnings"] = serde_json::json!(update_errors);
        tracing::warn!(
            "Reality level updated to {} but some subsystems failed to update: {:?}",
            level.value(),
            update_errors
        );
    } else {
        tracing::info!(
            "✅ Reality level successfully updated to {} (hot-reload applied)",
            level.value()
        );
    }

    // #677 — record the level change so the RealityLevelStaleness dashboard
    // has data. staleness_days=0 means "freshly updated right now". No-op
    // when the analytics database hasn't been installed.
    mockforge_analytics::record_reality_level_staleness_async(
        String::new(), // workspace scoping comes when we plumb tenant ID
        None,
        Some(level.name().to_lowercase().replace(' ', "_")),
        Some(0),
    );

    Json(ApiResponse::success(response))
}

/// List all available reality presets
pub async fn list_reality_presets(
    State(state): State<AdminState>,
) -> Json<ApiResponse<Vec<serde_json::Value>>> {
    let persistence = &state.workspace_persistence;
    match persistence.list_reality_presets().await {
        Ok(preset_paths) => {
            let presets: Vec<serde_json::Value> = preset_paths
                .iter()
                .map(|path| {
                    serde_json::json!({
                        "id": path.file_name().and_then(|n| n.to_str()).unwrap_or("unknown"),
                        "path": path.to_string_lossy(),
                        "name": path.file_stem().and_then(|n| n.to_str()).unwrap_or("unknown"),
                    })
                })
                .collect();
            Json(ApiResponse::success(presets))
        }
        Err(e) => Json(ApiResponse::error(format!("Failed to list presets: {}", e))),
    }
}

/// Import a reality preset
#[derive(Deserialize)]
pub struct ImportPresetRequest {
    path: String,
}

pub async fn import_reality_preset(
    State(state): State<AdminState>,
    Json(request): Json<ImportPresetRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    let persistence = &state.workspace_persistence;
    let path = std::path::Path::new(&request.path);

    match persistence.import_reality_preset(path).await {
        Ok(preset) => {
            // Apply the preset to the reality engine
            let engine = state.reality_engine.write().await;
            engine.apply_preset(preset.clone()).await;

            Json(ApiResponse::success(serde_json::json!({
                "name": preset.name,
                "description": preset.description,
                "level": preset.config.level.value(),
                "level_name": preset.config.level.name(),
            })))
        }
        Err(e) => Json(ApiResponse::error(format!("Failed to import preset: {}", e))),
    }
}

/// Export current reality configuration as a preset
#[derive(Deserialize)]
pub struct ExportPresetRequest {
    name: String,
    description: Option<String>,
}

pub async fn export_reality_preset(
    State(state): State<AdminState>,
    Json(request): Json<ExportPresetRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    let engine = state.reality_engine.read().await;
    let preset = engine.create_preset(request.name.clone(), request.description.clone()).await;

    let persistence = &state.workspace_persistence;
    let presets_dir = persistence.presets_dir();
    let filename = format!("{}.json", request.name.replace(' ', "_").to_lowercase());
    let output_path = presets_dir.join(&filename);

    match persistence.export_reality_preset(&preset, &output_path).await {
        Ok(_) => Json(ApiResponse::success(serde_json::json!({
            "name": preset.name,
            "description": preset.description,
            "path": output_path.to_string_lossy(),
            "level": preset.config.level.value(),
        }))),
        Err(e) => Json(ApiResponse::error(format!("Failed to export preset: {}", e))),
    }
}

// Reality Continuum API handlers

/// Get current blend ratio for a path
pub async fn get_continuum_ratio(
    State(state): State<AdminState>,
    Query(params): Query<HashMap<String, String>>,
) -> Json<ApiResponse<serde_json::Value>> {
    let path = params.get("path").cloned().unwrap_or_else(|| "/".to_string());
    let engine = state.continuum_engine.read().await;
    let ratio = engine.get_blend_ratio(&path).await;
    let config = engine.get_config().await;
    let enabled = engine.is_enabled().await;

    Json(ApiResponse::success(serde_json::json!({
        "path": path,
        "blend_ratio": ratio,
        "enabled": enabled,
        "transition_mode": format!("{:?}", config.transition_mode),
        "merge_strategy": format!("{:?}", config.merge_strategy),
        "default_ratio": config.default_ratio,
    })))
}

/// Set blend ratio for a path
#[derive(Deserialize)]
pub struct SetContinuumRatioRequest {
    path: String,
    ratio: f64,
}

pub async fn set_continuum_ratio(
    State(state): State<AdminState>,
    Json(request): Json<SetContinuumRatioRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    let ratio = request.ratio.clamp(0.0, 1.0);
    let engine = state.continuum_engine.read().await;
    engine.set_blend_ratio(&request.path, ratio).await;

    Json(ApiResponse::success(serde_json::json!({
        "path": request.path,
        "blend_ratio": ratio,
    })))
}

/// Get time schedule
pub async fn get_continuum_schedule(
    State(state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    let engine = state.continuum_engine.read().await;
    let schedule = engine.get_time_schedule().await;

    match schedule {
        Some(s) => Json(ApiResponse::success(serde_json::json!({
            "start_time": s.start_time.to_rfc3339(),
            "end_time": s.end_time.to_rfc3339(),
            "start_ratio": s.start_ratio,
            "end_ratio": s.end_ratio,
            "curve": format!("{:?}", s.curve),
            "duration_days": s.duration().num_days(),
        }))),
        None => Json(ApiResponse::success(serde_json::json!(null))),
    }
}

/// Update time schedule
#[derive(Deserialize)]
pub struct SetContinuumScheduleRequest {
    start_time: String,
    end_time: String,
    start_ratio: f64,
    end_ratio: f64,
    curve: Option<String>,
}

pub async fn set_continuum_schedule(
    State(state): State<AdminState>,
    Json(request): Json<SetContinuumScheduleRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    let start_time = chrono::DateTime::parse_from_rfc3339(&request.start_time)
        .map_err(|e| format!("Invalid start_time: {}", e))
        .map(|dt| dt.with_timezone(&Utc));

    let end_time = chrono::DateTime::parse_from_rfc3339(&request.end_time)
        .map_err(|e| format!("Invalid end_time: {}", e))
        .map(|dt| dt.with_timezone(&Utc));

    match (start_time, end_time) {
        (Ok(start), Ok(end)) => {
            let curve = request
                .curve
                .as_deref()
                .map(|c| match c {
                    "linear" => mockforge_core::TransitionCurve::Linear,
                    "exponential" => mockforge_core::TransitionCurve::Exponential,
                    "sigmoid" => mockforge_core::TransitionCurve::Sigmoid,
                    _ => mockforge_core::TransitionCurve::Linear,
                })
                .unwrap_or(mockforge_core::TransitionCurve::Linear);

            let schedule = mockforge_core::TimeSchedule::with_curve(
                start,
                end,
                request.start_ratio.clamp(0.0, 1.0),
                request.end_ratio.clamp(0.0, 1.0),
                curve,
            );

            let engine = state.continuum_engine.read().await;
            engine.set_time_schedule(schedule.clone()).await;

            Json(ApiResponse::success(serde_json::json!({
                "start_time": schedule.start_time.to_rfc3339(),
                "end_time": schedule.end_time.to_rfc3339(),
                "start_ratio": schedule.start_ratio,
                "end_ratio": schedule.end_ratio,
                "curve": format!("{:?}", schedule.curve),
            })))
        }
        (Err(e), _) | (_, Err(e)) => Json(ApiResponse::error(e)),
    }
}

/// Manually advance blend ratio
#[derive(Deserialize)]
pub struct AdvanceContinuumRatioRequest {
    increment: Option<f64>,
}

pub async fn advance_continuum_ratio(
    State(state): State<AdminState>,
    Json(request): Json<AdvanceContinuumRatioRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    let increment = request.increment.unwrap_or(0.1);
    let engine = state.continuum_engine.read().await;
    engine.advance_ratio(increment).await;
    let config = engine.get_config().await;

    Json(ApiResponse::success(serde_json::json!({
        "default_ratio": config.default_ratio,
        "increment": increment,
    })))
}

/// Enable or disable continuum
#[derive(Deserialize)]
pub struct SetContinuumEnabledRequest {
    enabled: bool,
}

pub async fn set_continuum_enabled(
    State(state): State<AdminState>,
    Json(request): Json<SetContinuumEnabledRequest>,
) -> Json<ApiResponse<serde_json::Value>> {
    let engine = state.continuum_engine.read().await;
    engine.set_enabled(request.enabled).await;

    Json(ApiResponse::success(serde_json::json!({
        "enabled": request.enabled,
    })))
}

/// Get all manual overrides
pub async fn get_continuum_overrides(
    State(state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    let engine = state.continuum_engine.read().await;
    let overrides = engine.get_manual_overrides().await;

    Json(ApiResponse::success(serde_json::json!(overrides)))
}

/// Clear all manual overrides
pub async fn clear_continuum_overrides(
    State(state): State<AdminState>,
) -> Json<ApiResponse<serde_json::Value>> {
    let engine = state.continuum_engine.read().await;
    engine.clear_manual_overrides().await;

    Json(ApiResponse::success(serde_json::json!({
        "message": "All manual overrides cleared",
    })))
}

pub async fn clear_import_history(State(state): State<AdminState>) -> Json<ApiResponse<String>> {
    let mut history = state.import_history.write().await;
    history.clear();
    Json(ApiResponse::success("Import history cleared".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A logged request as a server writes it.
    fn logged(
        server_type: &str,
        status_code: u16,
        metadata: &[(&str, &str)],
    ) -> mockforge_core::request_logger::RequestLogEntry {
        let mut entry = mockforge_core::create_grpc_log_entry(
            "demo.Service",
            "Method",
            status_code,
            7,
            None,
            10,
            20,
            None,
        );
        entry.server_type = server_type.to_string();
        for (name, value) in metadata {
            entry.metadata.insert((*name).to_string(), (*value).to_string());
        }
        entry
    }

    #[test]
    fn test_a_forwarded_call_is_shown_as_proxied_with_its_target() {
        let shown =
            logged_request(logged("gRPC", 0, &[("passthrough_target", "http://localhost:50052")]));

        assert_eq!(shown.server_type.as_deref(), Some("gRPC"));
        assert!(shown.proxied);
        assert_eq!(shown.passthrough_target.as_deref(), Some("http://localhost:50052"));
        assert_eq!(shown.method, "demo.Service/Method");
        assert_eq!(shown.status_code, 0);
    }

    #[test]
    fn test_a_call_that_was_not_forwarded_is_shown_without_the_mark() {
        let shown = logged_request(logged("HTTP", 200, &[]));

        assert_eq!(shown.server_type.as_deref(), Some("HTTP"));
        assert!(!shown.proxied);
        assert_eq!(shown.passthrough_target, None);
    }

    #[test]
    fn test_a_grpc_status_fails_unless_it_is_ok() {
        assert!(!request_failed(&logged("gRPC", 0, &[])));
        assert!(request_failed(&logged("gRPC", 5, &[])));
        assert!(request_failed(&logged("gRPC", 14, &[])));
        // An HTTP status is read by its range, as before.
        assert!(!request_failed(&logged("HTTP", 302, &[])));
        assert!(!request_failed(&logged("HTTP", 399, &[])));
        assert!(request_failed(&logged("HTTP", 400, &[])));
        assert!(request_failed(&logged("HTTP", 500, &[])));
    }

    #[tokio::test]
    async fn test_the_logs_endpoint_answers_with_the_mark_of_a_forwarded_call() {
        let logger = mockforge_core::init_global_logger(1000);
        let mut entry = logged("gRPC", 5, &[("passthrough_target", "http://localhost:50052")]);
        entry.id = "a-forwarded-grpc-call".to_string();
        logger.log_request(entry).await;

        let http_addr: std::net::SocketAddr = "127.0.0.1:3000".parse().unwrap();
        let state = AdminState::new(
            Some(http_addr),
            None,
            None,
            None,
            true,
            8080,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );
        let Json(response) = get_logs(State(state), Query(HashMap::new())).await;

        let logs = response.data.expect("the logs");
        let shown = logs
            .iter()
            .find(|log| log.id == "a-forwarded-grpc-call")
            .expect("the forwarded call is listed");
        assert_eq!(shown.server_type.as_deref(), Some("gRPC"));
        assert!(shown.proxied);
        assert_eq!(shown.passthrough_target.as_deref(), Some("http://localhost:50052"));
    }

    #[test]
    fn test_request_metrics_creation() {
        use std::collections::HashMap;

        let metrics = RequestMetrics {
            total_requests: 100,
            active_connections: 5,
            requests_by_endpoint: HashMap::new(),
            response_times: vec![10, 20, 30],
            response_times_by_endpoint: HashMap::new(),
            errors_by_endpoint: HashMap::new(),
            last_request_by_endpoint: HashMap::new(),
        };

        assert_eq!(metrics.total_requests, 100);
        assert_eq!(metrics.active_connections, 5);
        assert_eq!(metrics.response_times.len(), 3);
    }

    #[test]
    fn test_system_metrics_creation() {
        let metrics = SystemMetrics {
            cpu_usage_percent: 45.5,
            memory_usage_mb: 100,
            active_threads: 10,
            peak_memory_usage_mb: 100,
            peak_cpu_usage_percent: 45.5,
            peak_error_rate: 0.0,
            peaks_since: Utc::now(),
            tps: 0.0,
            peak_tps: 0.0,
            rps_200: 0.0,
            peak_rps_200: 0.0,
            cps: 0.0,
            peak_cps: 0.0,
            connections_open: 0,
            connections_total_opened: 0,
            connections_total_closed: 0,
            peak_connections_open: 0,
        };

        assert_eq!(metrics.active_threads, 10);
        assert!(metrics.cpu_usage_percent > 0.0);
        assert_eq!(metrics.memory_usage_mb, 100);
    }

    #[test]
    fn test_time_series_point() {
        let point = TimeSeriesPoint {
            timestamp: Utc::now(),
            value: 42.5,
        };

        assert_eq!(point.value, 42.5);
    }

    #[test]
    fn test_restart_status() {
        let status = RestartStatus {
            in_progress: true,
            initiated_at: Some(Utc::now()),
            reason: Some("Manual restart".to_string()),
            success: None,
        };

        assert!(status.in_progress);
        assert!(status.reason.is_some());
    }

    #[test]
    fn test_configuration_state() {
        use std::collections::HashMap;

        let state = ConfigurationState {
            latency_profile: LatencyProfile {
                name: "default".to_string(),
                base_ms: 100,
                jitter_ms: 10,
                tag_overrides: HashMap::new(),
            },
            fault_config: FaultConfig {
                enabled: false,
                failure_rate: 0.0,
                status_codes: vec![],
                active_failures: 0,
            },
            proxy_config: ProxyConfig {
                enabled: false,
                upstream_url: None,
                timeout_seconds: 30,
                requests_proxied: 0,
            },
            validation_settings: ValidationSettings {
                mode: "off".to_string(),
                aggregate_errors: false,
                validate_responses: false,
                overrides: HashMap::new(),
            },
            traffic_shaping: TrafficShapingConfig {
                enabled: false,
                bandwidth: crate::models::BandwidthConfig {
                    enabled: false,
                    max_bytes_per_sec: 1_048_576,
                    burst_capacity_bytes: 10_485_760,
                    tag_overrides: HashMap::new(),
                },
                burst_loss: crate::models::BurstLossConfig {
                    enabled: false,
                    burst_probability: 0.1,
                    burst_duration_ms: 5000,
                    loss_rate_during_burst: 0.5,
                    recovery_time_ms: 30000,
                    tag_overrides: HashMap::new(),
                },
            },
            protocols: crate::models::ProtocolsState {
                http: true,
                graphql: true,
                grpc: true,
                websocket: true,
                smtp: false,
                mqtt: false,
                ftp: false,
                kafka: false,
                rabbitmq: false,
                amqp: false,
                tcp: false,
            },
            ai_mode: None,
        };

        assert_eq!(state.latency_profile.name, "default");
        assert!(!state.fault_config.enabled);
        assert!(!state.proxy_config.enabled);
    }

    #[test]
    fn test_admin_state_new() {
        let http_addr: std::net::SocketAddr = "127.0.0.1:3000".parse().unwrap();
        let state = AdminState::new(
            Some(http_addr),
            None,
            None,
            None,
            true,
            8080,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        );

        assert_eq!(state.http_server_addr, Some(http_addr));
        assert!(state.api_enabled);
        assert_eq!(state.admin_port, 8080);
    }
}
