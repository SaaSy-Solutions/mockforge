mod feature_selection;
mod lifecycle;

use std::path::{Path, PathBuf};

#[cfg(feature = "chaos")]
use mockforge_chaos::api::create_chaos_api_router;
#[cfg(feature = "chaos")]
use mockforge_chaos::config::ChaosConfig;
use mockforge_core::encryption::init_key_store;
use mockforge_core::ServerConfig;
use mockforge_observability::prometheus::prometheus_router;
#[cfg(feature = "http")]
use mockforge_openapi::OpenApiSpec;
#[cfg(any(feature = "http", feature = "smtp"))]
use std::any::Any;
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio::sync::RwLock;

/// Arguments for building server configuration and running the serve command.
///
/// This struct consolidates the 60+ parameters that `handle_serve` previously accepted
/// as individual function arguments, improving readability and maintainability.
#[derive(Debug)]
pub(crate) struct ServeArgs {
    pub(crate) config_path: Option<PathBuf>,
    pub(crate) profile: Option<String>,
    pub(crate) http_port: Option<u16>,
    /// HTTPS server port. When set, an additional TLS listener runs
    /// alongside `http_port` (which always serves plain HTTP in this mode).
    /// Requires `tls_cert` + `tls_key`.
    pub(crate) https_port: Option<u16>,
    pub(crate) ws_port: Option<u16>,
    pub(crate) grpc_port: Option<u16>,
    pub(crate) tcp_port: Option<u16>,
    pub(crate) admin: bool,
    pub(crate) admin_port: Option<u16>,
    /// Round 38 (#79) — bind host for the admin UI / API. `None` falls
    /// back to the config-file value (loopback by default; `::` inside
    /// containers per the AdminConfig::default heuristic).
    pub(crate) admin_host: Option<String>,
    pub(crate) metrics: bool,
    pub(crate) metrics_port: Option<u16>,
    pub(crate) tracing: bool,
    pub(crate) tracing_service_name: String,
    pub(crate) tracing_environment: String,
    pub(crate) jaeger_endpoint: String,
    pub(crate) tracing_sampling_rate: f64,
    pub(crate) recorder: bool,
    pub(crate) recorder_db: String,
    pub(crate) recorder_no_api: bool,
    pub(crate) recorder_api_port: Option<u16>,
    pub(crate) recorder_max_requests: i64,
    pub(crate) recorder_retention_days: i64,
    pub(crate) chaos: bool,
    pub(crate) chaos_scenario: Option<String>,
    pub(crate) chaos_latency_ms: Option<u64>,
    pub(crate) chaos_latency_range: Option<String>,
    pub(crate) chaos_latency_probability: f64,
    pub(crate) chaos_http_errors: Option<String>,
    pub(crate) chaos_http_error_probability: f64,
    pub(crate) chaos_rate_limit: Option<u32>,
    pub(crate) chaos_bandwidth_limit: Option<u64>,
    pub(crate) chaos_packet_loss: Option<f64>,
    pub(crate) spec: Vec<PathBuf>,
    pub(crate) spec_dir: Option<PathBuf>,
    pub(crate) merge_conflicts: String,
    pub(crate) api_versioning: String,
    pub(crate) base_path: Option<String>,
    pub(crate) tls_enabled: bool,
    pub(crate) tls_cert: Option<PathBuf>,
    pub(crate) tls_key: Option<PathBuf>,
    pub(crate) tls_ca: Option<PathBuf>,
    pub(crate) tls_min_version: String,
    pub(crate) mtls: String,
    pub(crate) ws_replay_file: Option<PathBuf>,
    pub(crate) graphql: Option<PathBuf>,
    pub(crate) graphql_port: Option<u16>,
    pub(crate) graphql_upstream: Option<String>,
    // Read where the GraphQL router is mounted, under the `graphql` feature.
    #[cfg_attr(not(feature = "graphql"), allow(dead_code))]
    pub(crate) graphql_always_200: bool,
    pub(crate) traffic_shaping: bool,
    pub(crate) bandwidth_limit: u64,
    pub(crate) burst_size: u64,
    pub(crate) ai_enabled: bool,
    pub(crate) rag_provider: Option<String>,
    pub(crate) rag_model: Option<String>,
    pub(crate) rag_api_key: Option<String>,
    pub(crate) network_profile: Option<String>,
    pub(crate) chaos_random: bool,
    /// Random chaos: error injection rate (0.0-1.0)
    pub(crate) chaos_random_error_rate: f64,
    /// Random chaos: delay injection rate (0.0-1.0)
    pub(crate) chaos_random_delay_rate: f64,
    /// Random chaos: minimum delay in milliseconds
    pub(crate) chaos_random_min_delay: u64,
    /// Random chaos: maximum delay in milliseconds
    pub(crate) chaos_random_max_delay: u64,
    pub(crate) reality_level: Option<u8>,
    pub(crate) dry_run: bool,
    #[allow(dead_code)]
    pub(crate) progress: bool,
    #[allow(dead_code)]
    pub(crate) verbose: bool,
    /// Skip auto-discovery of mockforge config files from the current working
    /// directory and its ancestors. Useful for embedded/SDK usage where the
    /// host project may happen to contain a `mockforge.yaml` that would
    /// otherwise be picked up and override explicit flags.
    pub(crate) no_config: bool,
    /// Disable the built-in HTTP rate limiter (sets `MOCKFORGE_RATE_LIMIT_ENABLED=false`).
    pub(crate) no_rate_limit: bool,
    /// Enable the per-endpoint circuit breaker resilience pattern (#468 follow-up).
    pub(crate) circuit_breaker: bool,
    pub(crate) circuit_breaker_failure_threshold: u64,
    pub(crate) circuit_breaker_success_threshold: u64,
    pub(crate) circuit_breaker_timeout_ms: u64,
    pub(crate) circuit_breaker_failure_rate: f64,
    /// Enable the global bulkhead resilience pattern (#468 follow-up).
    pub(crate) bulkhead: bool,
    pub(crate) bulkhead_max_concurrent: u32,
    pub(crate) bulkhead_max_queue: u32,
    pub(crate) bulkhead_queue_timeout_ms: u64,
    /// `--llm-mock` (#912): mount OpenAI/Anthropic-compatible mock LLM
    /// endpoints (`/v1/chat/completions`, `/v1/messages`, `/v1/models`).
    pub(crate) llm_mock: bool,
    /// `--llm-mock-mode` (#915): `mock` | `proxy` | `record` | `replay`.
    pub(crate) llm_mock_mode: String,
    /// `--llm-mock-upstream` (#915): upstream base URL for proxy/record.
    pub(crate) llm_mock_upstream: Option<String>,
    /// `--llm-mock-api-key` (#915): key forwarded to the upstream.
    pub(crate) llm_mock_api_key: Option<String>,
    /// `--llm-mock-cassette` (#915): cassette file for record/replay.
    pub(crate) llm_mock_cassette: Option<PathBuf>,
    /// `--mcp-mock` (#913): mount the mock MCP server (JSON-RPC over HTTP at
    /// `/mcp`).
    pub(crate) mcp_mock: bool,
    /// `--mcp-mock-catalog`: the mock MCP server's catalog file, a catalog or
    /// a pinned contract to replay. The built-in catalog when absent.
    pub(crate) mcp_mock_catalog: Option<PathBuf>,
    /// `--mcp-mock-record`: where the mock MCP server writes down every
    /// request it receives. Nowhere when absent.
    pub(crate) mcp_mock_record: Option<PathBuf>,
    /// `--exchange-log`: where the mock writes down every request it receives
    /// and the answer it gives. Nowhere when absent.
    pub(crate) exchange_log: Option<PathBuf>,
    /// `--webhooks`: the file of the webhooks the mock sends as a provider.
    /// None when the mock is to send none.
    pub(crate) webhooks: Option<PathBuf>,
    /// `--webhook-log`: where the mock writes down every sending of those
    /// webhooks. Nowhere when absent.
    pub(crate) webhook_log: Option<PathBuf>,
    /// `--conformance-buffer-size` (round 31). Mirrors
    /// `MOCKFORGE_CONFORMANCE_BUFFER_SIZE`. None = honour env or default 256.
    pub(crate) conformance_buffer_size: Option<usize>,
    /// `--conformance-buffer-unique` (round 31). Mirrors
    /// `MOCKFORGE_CONFORMANCE_BUFFER_UNIQUE=true`.
    pub(crate) conformance_buffer_unique: bool,
    /// `--inject-response-violations` (round 33, #822). Mirrors
    /// `MOCKFORGE_INJECT_RESPONSE_VIOLATIONS=true`. Drops the first
    /// required field from synthesized 2xx response bodies.
    pub(crate) inject_response_violations: bool,
}

impl Default for ServeArgs {
    fn default() -> Self {
        Self {
            config_path: None,
            profile: None,
            http_port: None,
            https_port: None,
            ws_port: None,
            grpc_port: None,
            tcp_port: None,
            admin: false,
            admin_port: None,
            admin_host: None,
            metrics: false,
            metrics_port: None,
            tracing: false,
            tracing_service_name: "mockforge".to_string(),
            tracing_environment: "development".to_string(),
            jaeger_endpoint: String::new(),
            tracing_sampling_rate: 1.0,
            recorder: false,
            recorder_db: String::new(),
            recorder_no_api: false,
            recorder_api_port: None,
            recorder_max_requests: 0,
            recorder_retention_days: 0,
            chaos: false,
            chaos_scenario: None,
            chaos_latency_ms: None,
            chaos_latency_range: None,
            chaos_latency_probability: 0.0,
            chaos_http_errors: None,
            chaos_http_error_probability: 0.0,
            chaos_rate_limit: None,
            chaos_bandwidth_limit: None,
            chaos_packet_loss: None,
            spec: Vec::new(),
            spec_dir: None,
            merge_conflicts: "overwrite".to_string(),
            api_versioning: "none".to_string(),
            base_path: None,
            tls_enabled: false,
            tls_cert: None,
            tls_key: None,
            tls_ca: None,
            tls_min_version: "1.2".to_string(),
            mtls: "off".to_string(),
            ws_replay_file: None,
            graphql: None,
            graphql_port: None,
            graphql_upstream: None,
            graphql_always_200: false,
            traffic_shaping: false,
            bandwidth_limit: 0,
            burst_size: 0,
            ai_enabled: false,
            rag_provider: None,
            rag_model: None,
            rag_api_key: None,
            network_profile: None,
            chaos_random: false,
            chaos_random_error_rate: 0.0,
            chaos_random_delay_rate: 0.0,
            chaos_random_min_delay: 0,
            chaos_random_max_delay: 0,
            reality_level: None,
            dry_run: false,
            progress: false,
            verbose: false,
            no_config: false,
            no_rate_limit: false,
            circuit_breaker: false,
            circuit_breaker_failure_threshold: 5,
            circuit_breaker_success_threshold: 2,
            circuit_breaker_timeout_ms: 60_000,
            circuit_breaker_failure_rate: 50.0,
            bulkhead: false,
            bulkhead_max_concurrent: 100,
            bulkhead_max_queue: 10,
            bulkhead_queue_timeout_ms: 5000,
            llm_mock: false,
            llm_mock_mode: "mock".to_string(),
            llm_mock_upstream: None,
            llm_mock_api_key: None,
            llm_mock_cassette: None,
            mcp_mock: false,
            mcp_mock_catalog: None,
            mcp_mock_record: None,
            exchange_log: None,
            webhooks: None,
            webhook_log: None,
            conformance_buffer_size: None,
            conformance_buffer_unique: false,
            inject_response_violations: false,
        }
    }
}

/// Build ServerConfig from CLI arguments, config file, and environment variables
/// Precedence: CLI args > Env vars > Profile > Config file > Defaults
pub(crate) async fn build_server_config_from_cli(serve_args: &ServeArgs) -> ServerConfig {
    use mockforge_core::apply_env_overrides;
    use mockforge_core::config::{
        discover_config_file_all_formats, load_config_auto, load_config_with_profile,
    };

    // Step 1: Load config from file if provided, otherwise try to auto-discover, otherwise use defaults
    let mut config = if let Some(path) = &serve_args.config_path {
        println!("📄 Loading configuration from: {}", path.display());

        // Try auto-format detection (supports .ts, .js, .yaml, .yml, .json)
        match load_config_auto(path).await {
            Ok(cfg) => {
                // Apply profile if specified
                if let Some(profile_name) = &serve_args.profile {
                    match load_config_with_profile(path, Some(profile_name)).await {
                        Ok(cfg_with_profile) => {
                            println!("✅ Applied profile: {}", profile_name);
                            cfg_with_profile
                        }
                        Err(e) => {
                            eprintln!("⚠️  Failed to apply profile '{}': {}", profile_name, e);
                            eprintln!("   Using base configuration without profile");
                            cfg
                        }
                    }
                } else {
                    cfg
                }
            }
            Err(e) => {
                eprintln!("⚠️  Failed to load config file: {}", e);
                eprintln!("   Using default configuration");
                ServerConfig::default()
            }
        }
    } else if serve_args.no_config {
        // Caller (e.g. @mockforge-dev/sdk) opted out of auto-discovery so
        // local mockforge.yaml files can't silently change behavior.
        ServerConfig::default()
    } else {
        // Try to auto-discover config file (now supports all formats)
        match discover_config_file_all_formats().await {
            Ok(discovered_path) => {
                println!("📄 Auto-discovered configuration from: {}", discovered_path.display());

                match load_config_auto(&discovered_path).await {
                    Ok(cfg) => {
                        // Apply profile if specified
                        if let Some(profile_name) = &serve_args.profile {
                            match load_config_with_profile(&discovered_path, Some(profile_name))
                                .await
                            {
                                Ok(cfg_with_profile) => {
                                    println!("✅ Applied profile: {}", profile_name);
                                    cfg_with_profile
                                }
                                Err(e) => {
                                    eprintln!(
                                        "⚠️  Failed to apply profile '{}': {}",
                                        profile_name, e
                                    );
                                    eprintln!("   Using base configuration without profile");
                                    cfg
                                }
                            }
                        } else {
                            cfg
                        }
                    }
                    Err(e) => {
                        eprintln!("⚠️  Failed to load auto-discovered config: {}", e);
                        ServerConfig::default()
                    }
                }
            }
            Err(_) => {
                // No config file found
                if serve_args.profile.is_some() {
                    eprintln!("⚠️  Profile specified but no config file found");
                    eprintln!("   Using default configuration");
                }
                ServerConfig::default()
            }
        }
    };

    // Step 2: Apply environment variable overrides
    config = apply_env_overrides(config);

    // Step 3: Apply CLI argument overrides (CLI takes highest precedence)

    // HTTP configuration
    if let Some(http_port) = serve_args.http_port {
        config.http.port = http_port;
    }
    // Handle spec files - use first spec for backward compatibility with config
    // Full multi-spec handling will be done in HTTP server integration
    if let Some(spec_path) = serve_args.spec.first() {
        config.http.openapi_spec = Some(spec_path.to_string_lossy().to_string());
    }

    // WebSocket configuration
    if let Some(ws_port) = serve_args.ws_port {
        config.websocket.port = ws_port;
    }
    if let Some(replay_path) = &serve_args.ws_replay_file {
        config.websocket.replay_file = Some(replay_path.to_string_lossy().to_string());
    }

    // GraphQL configuration
    if let Some(graphql_port) = serve_args.graphql_port {
        config.graphql.port = graphql_port;
    }
    if let Some(schema_path) = &serve_args.graphql {
        config.graphql.schema_path = Some(schema_path.to_string_lossy().to_string());
    }
    if let Some(upstream_url) = &serve_args.graphql_upstream {
        config.graphql.upstream_url = Some(upstream_url.clone());
    }

    // gRPC configuration
    if let Some(grpc_port) = serve_args.grpc_port {
        config.grpc.port = grpc_port;
    }

    // TCP configuration
    if let Some(tcp_port) = serve_args.tcp_port {
        config.tcp.port = tcp_port;
    }

    // Protocol-specific configurations are handled by their respective modules
    // MQTT, Kafka, and AMQP ports are configured through their individual modules

    // Admin configuration
    if serve_args.admin {
        config.admin.enabled = true;
    }
    if let Some(admin_port) = serve_args.admin_port {
        config.admin.port = admin_port;
    }
    // Round 38 (#79) — Srikanth on 0.3.182: admin port was only
    // listening on 127.0.0.1 when he ran mockforge in a VM, so a TUI
    // on another machine could not connect. `--admin-host 0.0.0.0`
    // (or `::` for dual-stack) overrides the loopback default.
    if let Some(ref host) = serve_args.admin_host {
        config.admin.host = host.clone();
    }

    // Prometheus metrics configuration
    if serve_args.metrics {
        config.observability.prometheus.enabled = true;
    }
    if let Some(metrics_port) = serve_args.metrics_port {
        config.observability.prometheus.port = metrics_port;
    }

    // OpenTelemetry tracing configuration
    //
    // Resolution order:
    //   1. Explicit `--tracing` CLI flag (highest priority — user intent).
    //   2. Standard OTel env vars (`OTEL_EXPORTER_OTLP_ENDPOINT`,
    //      `OTEL_EXPORTER_JAEGER_ENDPOINT`, …). This is the "zero-config OTel"
    //      path documented in #687: a user who follows standard OpenTelemetry
    //      onboarding gets spans without editing config or passing CLI flags.
    //   3. Whatever the config file said (default: disabled).
    if serve_args.tracing {
        config.observability.opentelemetry = Some(mockforge_core::config::OpenTelemetryConfig {
            enabled: true,
            service_name: serve_args.tracing_service_name.clone(),
            environment: serve_args.tracing_environment.clone(),
            jaeger_endpoint: serve_args.jaeger_endpoint.clone(),
            otlp_endpoint: None,
            protocol: "grpc".to_string(),
            sampling_rate: serve_args.tracing_sampling_rate,
        });
    } else if config.observability.opentelemetry.as_ref().is_none_or(|c| !c.enabled) {
        // Only auto-detect when nothing else has already enabled OTel — we
        // don't want to clobber a config-file-driven setup.
        if let Some(env_cfg) = mockforge_core::config::OpenTelemetryConfig::from_env() {
            tracing::info!(
                "OpenTelemetry auto-enabled from environment (endpoint {:?})",
                env_cfg.otlp_endpoint.as_deref().unwrap_or(env_cfg.jaeger_endpoint.as_str())
            );
            config.observability.opentelemetry = Some(env_cfg);
        }
    }

    // API Flight Recorder configuration
    if serve_args.recorder {
        config.observability.recorder = Some(mockforge_core::config::RecorderConfig {
            enabled: true,
            database_path: serve_args.recorder_db.clone(),
            api_enabled: !serve_args.recorder_no_api,
            api_port: serve_args.recorder_api_port,
            max_requests: serve_args.recorder_max_requests,
            retention_days: serve_args.recorder_retention_days,
            record_http: true,
            record_grpc: true,
            record_websocket: true,
            record_graphql: true,
            record_proxy: true,
        });
    }

    // Chaos engineering configuration
    if serve_args.chaos {
        let mut chaos_config = mockforge_core::config::ChaosEngConfig {
            enabled: true,
            scenario: serve_args.chaos_scenario.clone(),
            latency: None,
            fault_injection: None,
            rate_limit: None,
            traffic_shaping: None,
        };

        // Configure latency injection
        if serve_args.chaos_latency_ms.is_some() || serve_args.chaos_latency_range.is_some() {
            let random_delay_range_ms = serve_args.chaos_latency_range.as_ref().and_then(|range| {
                let parts: Vec<&str> = range.split('-').collect();
                if parts.len() == 2 {
                    let min = parts[0].parse::<u64>().ok()?;
                    let max = parts[1].parse::<u64>().ok()?;
                    Some((min, max))
                } else {
                    None
                }
            });

            chaos_config.latency = Some(mockforge_core::config::LatencyInjectionConfig {
                enabled: true,
                fixed_delay_ms: serve_args.chaos_latency_ms,
                random_delay_range_ms,
                jitter_percent: 0.0,
                probability: serve_args.chaos_latency_probability,
            });
        }

        // Configure fault injection
        if serve_args.chaos_http_errors.is_some() {
            let http_errors = serve_args
                .chaos_http_errors
                .as_ref()
                .map(|errors| {
                    errors.split(',').filter_map(|s| s.trim().parse::<u16>().ok()).collect()
                })
                .unwrap_or_default();

            chaos_config.fault_injection = Some(mockforge_core::config::FaultConfig {
                enabled: true,
                http_errors,
                http_error_probability: serve_args.chaos_http_error_probability,
                connection_errors: false,
                connection_error_probability: 0.0,
                timeout_errors: false,
                timeout_ms: 30000,
                timeout_probability: 0.0,
                ..Default::default()
            });
        }

        // Configure rate limiting
        if let Some(rps) = serve_args.chaos_rate_limit {
            chaos_config.rate_limit = Some(mockforge_core::config::RateLimitingConfig {
                enabled: true,
                requests_per_second: rps,
                burst_size: rps * 2,
                per_ip: false,
                per_endpoint: false,
            });
        }

        // Configure traffic shaping
        if serve_args.chaos_bandwidth_limit.is_some() || serve_args.chaos_packet_loss.is_some() {
            chaos_config.traffic_shaping = Some(mockforge_core::config::NetworkShapingConfig {
                enabled: true,
                bandwidth_limit_bps: serve_args.chaos_bandwidth_limit.unwrap_or(1_000_000),
                packet_loss_percent: serve_args.chaos_packet_loss.unwrap_or(0.0),
                max_connections: 100,
            });
        }

        config.observability.chaos = Some(chaos_config);
    }

    // Traffic shaping configuration (core feature)
    if serve_args.traffic_shaping {
        config.core.traffic_shaping_enabled = true;
        config.core.traffic_shaping.bandwidth.enabled = true;
        config.core.traffic_shaping.bandwidth.max_bytes_per_sec = serve_args.bandwidth_limit;
        config.core.traffic_shaping.bandwidth.burst_capacity_bytes = serve_args.burst_size;
    }

    // AI/RAG configuration
    if serve_args.ai_enabled {
        config.data.rag.enabled = true;
        if let Some(provider) = &serve_args.rag_provider {
            config.data.rag.provider = provider.clone();
        }
        if let Some(model) = &serve_args.rag_model {
            config.data.rag.model = Some(model.clone());
        }
        if let Some(api_key) = &serve_args.rag_api_key {
            config.data.rag.api_key = Some(api_key.clone());
        }
    }

    // Reality level configuration
    if let Some(level_value) = serve_args.reality_level {
        if let Some(level) = mockforge_core::RealityLevel::from_value(level_value) {
            config.reality.level = level;
            config.reality.enabled = true;
            println!("🎚️  Reality level set to {} ({})", level.value(), level.name());

            // Apply reality configuration to subsystems
            let reality_engine = mockforge_core::RealityEngine::with_level(level);
            mockforge_core::reality_apply::apply_reality_to_server_config(
                &reality_engine,
                &mut config,
            )
            .await;
        } else {
            eprintln!(
                "⚠️  Invalid reality level: {}. Must be between 1 and 5. Using default.",
                level_value
            );
        }
    } else if config.reality.enabled {
        // Apply reality configuration from config file if enabled
        let level = config.reality.level;
        let reality_engine = mockforge_core::RealityEngine::with_level(level);
        mockforge_core::reality_apply::apply_reality_to_server_config(&reality_engine, &mut config)
            .await;
    }

    config
}

/// Refuse to start when an HTTP CORS origin entry is malformed (#1017).
///
/// The CORS layer itself fails closed (a bad entry denies every origin), but
/// a typo in `MOCKFORGE_CORS_ALLOWED_ORIGINS` or `http.cors.allowed_origins`
/// should stop startup with a clear message instead of a quietly broken
/// deployment that only logs an error.
#[cfg(feature = "http")]
pub(crate) fn validate_cors_origins(config: &ServerConfig) -> Result<(), String> {
    let Some(cors) = config.http.cors.as_ref().filter(|c| c.enabled) else {
        return Ok(());
    };
    mockforge_http::cors_policy::origin_policy(&cors.allowed_origins)
        .map(|_| ())
        .map_err(|e| {
            format!(
                "{e}. Fix MOCKFORGE_CORS_ALLOWED_ORIGINS (or http.cors.allowed_origins): \
                 use exact scheme://host[:port] origins, `localhost`, `null` or `*`"
            )
        })
}

#[cfg(all(test, feature = "http"))]
mod cors_startup_tests {
    use super::*;

    fn config_with_origins(origins: &[&str], enabled: bool) -> ServerConfig {
        let mut config = ServerConfig::default();
        let cors = config.http.cors.get_or_insert_with(Default::default);
        cors.enabled = enabled;
        cors.allowed_origins = origins.iter().map(|o| (*o).to_string()).collect();
        config
    }

    #[test]
    fn malformed_cors_origin_refuses_to_start() {
        for bad in [
            "example.com",
            "ftp://example.com",
            "https://example.com/path",
            "https://*.example.com",
        ] {
            let config = config_with_origins(&["https://ok.example", bad], true);
            let err = validate_cors_origins(&config)
                .expect_err("a malformed CORS origin must stop startup");
            assert!(err.contains(bad), "error names the bad entry {bad:?}: {err}");
            assert!(
                err.contains("MOCKFORGE_CORS_ALLOWED_ORIGINS"),
                "error says what to fix: {err}"
            );
        }
    }

    #[test]
    fn valid_or_absent_cors_origins_start() {
        for origins in [
            &[][..],
            &["*"][..],
            &["localhost"][..],
            &["null"][..],
            &["https://a.example", "http://b.example:8080/"][..],
        ] {
            let config = config_with_origins(origins, true);
            assert!(validate_cors_origins(&config).is_ok(), "{origins:?} should be accepted");
        }
        let mut no_cors = ServerConfig::default();
        no_cors.http.cors = None;
        assert!(validate_cors_origins(&no_cors).is_ok());
    }

    #[test]
    fn disabled_cors_is_not_validated() {
        let config = config_with_origins(&["not an origin"], false);
        assert!(validate_cors_origins(&config).is_ok());
    }
}

pub(crate) fn ensure_ports_available(ports: &[(u16, &str)]) -> Result<(), String> {
    let mut unavailable_ports = Vec::new();

    for (port, name) in ports {
        match std::net::TcpListener::bind(("127.0.0.1", *port)) {
            Ok(_) => {}
            Err(err) => unavailable_ports.push((*port, *name, err)),
        }
    }

    if unavailable_ports.is_empty() {
        return Ok(());
    }

    let mut error_msg = String::from("One or more ports are already in use:\n\n");
    for (port, name, err) in &unavailable_ports {
        error_msg.push_str(&format!("  • {} port {}: {}\n", name, port, err));
    }
    error_msg.push_str("\nPossible solutions:\n");
    error_msg.push_str("  1. Stop the process using these ports\n");
    error_msg.push_str("  2. Use different ports with flags like --http-port, --ws-port, etc.\n");
    error_msg.push_str(
        "  3. Find the process using the port with: lsof -i :<port> or netstat -tulpn | grep <port>\n",
    );

    Err(error_msg)
}

/// Validate server configuration before starting
pub(crate) async fn validate_serve_config(
    config_path: &Option<PathBuf>,
    spec_paths: &[PathBuf],
    ports: &[(u16, &str)],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use std::fs;

    // Validate config file if provided
    if let Some(config) = config_path {
        if !config.exists() {
            return Err(format!(
                "Configuration file not found: {}\n\n\
                 Hint: Check that the path is correct and the file exists.",
                config.display()
            )
            .into());
        }

        // Try to read the file to ensure it's accessible
        if let Err(e) = fs::read_to_string(config) {
            return Err(format!(
                "Cannot read configuration file: {}\n\n\
                 Error: {}\n\
                 Hint: Check file permissions and ensure the file is readable.",
                config.display(),
                e
            )
            .into());
        }
    }

    // Validate spec files if provided
    for spec in spec_paths {
        if !spec.exists() {
            return Err(format!(
                "OpenAPI spec file not found: {}\n\n\
                 Hint: Check that the path is correct and the file exists.",
                spec.display()
            )
            .into());
        }

        // Try to read the file to ensure it's accessible
        if let Err(e) = fs::read_to_string(spec) {
            return Err(format!(
                "Cannot read OpenAPI spec file: {}\n\n\
                 Error: {}\n\
                 Hint: Check file permissions and ensure the file is readable.",
                spec.display(),
                e
            )
            .into());
        }
    }

    if let Err(err) = ensure_ports_available(ports) {
        return Err(err.into());
    }

    Ok(())
}

/// Initialize OpenTelemetry tracing with the given configuration
#[cfg(feature = "tracing")]
pub(crate) fn initialize_opentelemetry_tracing(
    otel_config: &mockforge_core::config::OpenTelemetryConfig,
    logging_config: &mockforge_observability::LoggingConfig,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use mockforge_tracing::{init_tracer, TracingConfig};
    use tracing_opentelemetry::OpenTelemetryLayer;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    use tracing_subscriber::EnvFilter;

    // Create tracing configuration from OpenTelemetry config
    let tracing_config = if let Some(ref otlp_endpoint) = otel_config.otlp_endpoint {
        TracingConfig::with_otlp(otel_config.service_name.clone(), otlp_endpoint.clone())
    } else {
        TracingConfig::with_jaeger(
            otel_config.service_name.clone(),
            otel_config.jaeger_endpoint.clone(),
        )
    }
    .with_sampling_rate(otel_config.sampling_rate)
    .with_environment(otel_config.environment.clone());

    // Initialize the tracer (this sets up the global tracer provider)
    // The global tracer provider is what the OpenTelemetry layer will use
    let _tracer = init_tracer(tracing_config)?;

    // Create OpenTelemetry layer that uses the global tracer provider
    // The layer() function automatically uses the global tracer provider set by init_tracer
    let otel_layer = OpenTelemetryLayer::default();

    // Parse log level
    let log_level = logging_config.level.clone();
    let env_filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(&log_level))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    // Build the subscriber with OpenTelemetry layer
    // We need to reinitialize the subscriber to add the OpenTelemetry layer
    let registry = tracing_subscriber::registry().with(env_filter).with(otel_layer);

    // Add console layer based on config
    if logging_config.json_format {
        use tracing_subscriber::fmt;
        registry.with(fmt::layer().json()).init();
    } else {
        use tracing_subscriber::fmt;
        registry.with(fmt::layer()).init();
    }

    tracing::info!("OpenTelemetry tracing initialized successfully with layer integration");
    Ok(())
}

/// The spec the environment gives, when no file does. `MOCKFORGE_CONFIG`
/// holds the spec itself; `MOCKFORGE_OPENAPI_SPEC_URL` holds a URL to download
/// it from, or else a path, which is taken as it is. A spec that is written
/// goes to a file of this run, which `written` keeps for as long as the mock
/// runs.
async fn spec_from_environment(
    config: Option<String>,
    location: Option<String>,
    written: &mut Vec<crate::scratch::File>,
) -> Vec<PathBuf> {
    if let Some(spec) = config {
        // MOCKFORGE_CONFIG contains the OpenAPI spec as JSON
        match crate::scratch::File::write_async("spec.json", spec).await {
            Ok(file) => {
                tracing::info!("Loaded spec from MOCKFORGE_CONFIG env var");
                let path = file.path().to_path_buf();
                written.push(file);
                vec![path]
            }
            Err(e) => {
                tracing::error!("Failed to write spec from MOCKFORGE_CONFIG: {}", e);
                vec![]
            }
        }
    } else if let Some(location) = location {
        if location.starts_with("http://") || location.starts_with("https://") {
            tracing::info!("Downloading spec from URL: {}", location);
            match reqwest::get(&location).await {
                Ok(response) if response.status().is_success() => match response.bytes().await {
                    Ok(bytes) => {
                        match crate::scratch::File::write_async("spec.json", bytes).await {
                            Ok(file) => {
                                tracing::info!("Spec downloaded to {}", file.path().display());
                                let path = file.path().to_path_buf();
                                written.push(file);
                                vec![path]
                            }
                            Err(e) => {
                                tracing::error!("Failed to write spec file: {}", e);
                                vec![]
                            }
                        }
                    }
                    Err(e) => {
                        tracing::error!("Failed to read spec response: {}", e);
                        vec![]
                    }
                },
                Ok(response) => {
                    tracing::error!("Failed to download spec: HTTP {}", response.status());
                    vec![]
                }
                Err(e) => {
                    tracing::error!("Failed to download spec: {}", e);
                    vec![]
                }
            }
        } else {
            vec![PathBuf::from(location)]
        }
    } else {
        vec![]
    }
}

/// Writes a spec `serve` made itself to a file of this run, and gives its
/// path as the mock takes one.
fn write_spec(
    written: &mut Vec<crate::scratch::File>,
    spec: String,
    what: &str,
) -> Result<String, String> {
    let file = crate::scratch::File::write("spec.json", spec)
        .map_err(|e| format!("Failed to write {what}: {e}"))?;
    let path = file.path().to_string_lossy().to_string();
    written.push(file);
    Ok(path)
}

/// Start the MockForge server with the given configuration
///
/// This function is public so it can be called from other commands like deploy
pub async fn handle_serve(
    serve_args: ServeArgs,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Install Unix handlers before exposing listeners so an immediate
    // container stop cannot race signal registration.
    let shutdown = crate::shutdown::signal()?;
    // CLI flags that influence library behavior via env vars must be applied
    // before the HTTP router is constructed. `--no-rate-limit` only adds to
    // (never overrides) what the operator already set in the environment, so
    // a user who already disabled the limiter via env var sees no surprise.
    if serve_args.no_rate_limit && std::env::var_os("MOCKFORGE_RATE_LIMIT_ENABLED").is_none() {
        std::env::set_var("MOCKFORGE_RATE_LIMIT_ENABLED", "false");
    }

    // Issue #79 round 31 — Srikanth: "is it possible give in the
    // mockforge server command as opposed to environmental variable
    // which I sometime forget". Mirror the round-29/round-30 env vars
    // as first-class flags. Flag-set values WIN over what the env says,
    // because the user just typed the flag and expects it to take effect.
    if let Some(n) = serve_args.conformance_buffer_size {
        std::env::set_var("MOCKFORGE_CONFORMANCE_BUFFER_SIZE", n.to_string());
    }
    if serve_args.conformance_buffer_unique {
        std::env::set_var("MOCKFORGE_CONFORMANCE_BUFFER_UNIQUE", "true");
    }
    // Round 33 (#822) — propagate `--inject-response-violations` to
    // the env so the deep-stack response generator in mockforge-openapi
    // picks it up without a separate plumbing path.
    if serve_args.inject_response_violations {
        std::env::set_var("MOCKFORGE_INJECT_RESPONSE_VIOLATIONS", "true");
    }

    // Issue #79 round 20 — propagate `--base-path` so the management
    // layer can gate shadow-mode 200 responses on path prefix. Pre-
    // round-20, shadow returned 200 for every unmatched path, even
    // ones outside the configured `--base-path` (Srikanth: client used
    // /api123 against a server configured for /api and saw 200 instead
    // of 404). Setting the env var here keeps `mockforge-http` (which
    // doesn't take a base_path argument on its public router entry
    // points) library-clean while letting the lib read the value at
    // ManagementState construction time.
    if let Some(bp) = serve_args.base_path.as_deref() {
        if !bp.is_empty() {
            std::env::set_var("MOCKFORGE_API_BASE_PATH", bp);
        }
    }

    // Opt-in federation scenario poller. If the four env vars
    // (MOCKFORGE_FEDERATION_POLL_URL / WORKSPACE_ID / POLL_TOKEN /
    // POLL_INTERVAL_SECS) aren't set this is a no-op; otherwise a tokio
    // task runs for the lifetime of the serve process, observing federation
    // scenario overrides applied to this workspace. The logging applicator
    // emits tracing events but does not mutate chaos/latency actuators —
    // embedders who want real application can replace `LoggingApplicator`
    // with their own `ScenarioApplicator` implementation.
    #[cfg(feature = "scenarios")]
    let _federation_scenario_poller = match mockforge_scenarios::spawn_federation_scenario_poller(
        mockforge_scenarios::LoggingApplicator,
    ) {
        Ok(handle) => handle,
        Err(err) => {
            tracing::warn!(error = %err, "Federation scenario poller disabled due to config error");
            None
        }
    };

    // Auto-discover config file if not provided
    let effective_config_path = if serve_args.config_path.is_some() {
        serve_args.config_path.clone()
    } else {
        // Try to discover config file
        if let Ok(current_dir) = std::env::current_dir() {
            let config_names = vec![
                "mockforge.yaml",
                "mockforge.yml",
                ".mockforge.yaml",
                ".mockforge.yml",
            ];

            // Check current directory
            let mut discovered = None;
            for name in &config_names {
                let path = current_dir.join(name);
                if path.exists() {
                    discovered = Some(path);
                    break;
                }
            }
            discovered
        } else {
            None
        }
    };

    // Specs supplied through MOCKFORGE_CONFIG / MOCKFORGE_OPENAPI_SPEC_URL are
    // remote content, so their directory is never a `{{fs.readFile}}` root (#1015).
    let spec_from_env = serve_args.spec.is_empty()
        && (std::env::var("MOCKFORGE_CONFIG").is_ok()
            || std::env::var("MOCKFORGE_OPENAPI_SPEC_URL").is_ok());

    // The files `serve` writes for the mock it starts. They live as long as it
    // does: here, and removed when this returns.
    let mut written = Vec::new();

    // If no spec files provided, check MOCKFORGE_CONFIG env var (inline spec content)
    // or MOCKFORGE_OPENAPI_SPEC_URL env var (URL or local path to spec)
    let spec = if serve_args.spec.is_empty() {
        spec_from_environment(
            std::env::var("MOCKFORGE_CONFIG").ok(),
            std::env::var("MOCKFORGE_OPENAPI_SPEC_URL").ok(),
            &mut written,
        )
        .await
    } else {
        serve_args.spec.clone()
    };

    // Rebuild serve_args with effective config path and resolved spec
    let serve_args = ServeArgs {
        config_path: effective_config_path.clone(),
        spec,
        reality_level: serve_args.reality_level.or_else(|| {
            // Check environment variable as fallback
            std::env::var("MOCKFORGE_REALITY_LEVEL").ok().and_then(|v| v.parse::<u8>().ok())
        }),
        ..serve_args
    };

    // Validate config and spec paths (skip port checks for now)
    validate_serve_config(&serve_args.config_path, &serve_args.spec, &[]).await?;

    // Merge configuration sources
    let mut config = build_server_config_from_cli(&serve_args).await;

    register_template_fs_root(
        spec_from_env,
        serve_args.spec_dir.as_deref(),
        config.http.openapi_spec.as_deref(),
    );
    feature_selection::validate(&serve_args, &config)?;
    #[cfg(feature = "http")]
    validate_cors_origins(&config)?;

    // Validate only listeners present in this build. A standalone protocol
    // must not fail because another protocol's default port is occupied.
    let mut final_ports = Vec::new();
    if cfg!(feature = "http") {
        final_ports.push((config.http.port, "HTTP"));
    }
    if cfg!(feature = "ws") && config.websocket.port != 0 {
        final_ports.push((config.websocket.port, "WebSocket"));
    }
    if cfg!(feature = "grpc") && config.grpc.enabled && config.grpc.port != 0 {
        final_ports.push((config.grpc.port, "gRPC"));
    }
    if config.admin.enabled {
        if !cfg!(feature = "admin") {
            return Err("Admin startup requires the admin Cargo feature".into());
        }
        final_ports.push((config.admin.port, "Admin UI"));
    }
    if !cfg!(feature = "http") && serve_args.http_port.is_some() {
        return Err("HTTP startup requires the http Cargo feature".into());
    }
    if !cfg!(feature = "tunnel")
        && config.deceptive_deploy.enabled
        && config.deceptive_deploy.auto_tunnel
    {
        return Err("Automatic tunnel startup requires the tunnel Cargo feature".into());
    }

    if config.observability.prometheus.enabled {
        final_ports.push((config.observability.prometheus.port, "Metrics"));
    }

    // Skip port check for dry-run mode since we're not actually binding
    if !serve_args.dry_run {
        if let Err(port_error) = ensure_ports_available(&final_ports) {
            return Err(port_error.into());
        }
    }

    if serve_args.dry_run {
        println!("✅ Configuration validation passed!");
        if serve_args.config_path.is_some() {
            println!("✅ Configuration file is valid");
        }
        if !serve_args.spec.is_empty() {
            println!("✅ OpenAPI spec file(s) are valid");
        }
        if serve_args.spec_dir.is_some() {
            println!("✅ OpenAPI spec directory is valid");
        }
        println!("\n🎉 Dry run successful - no issues found!");
        return Ok(());
    }

    if !config.routes.is_empty() {
        println!("📄 Found {} routes in config", config.routes.len());
    } else {
        println!("📄 No routes found in config");
    }

    // Apply network profile if specified
    if let Some(profile_name) = serve_args.network_profile {
        use mockforge_core::network_profiles::NetworkProfileCatalog;
        let catalog = NetworkProfileCatalog::new();

        if let Some(profile) = catalog.get(&profile_name) {
            println!("📡 Applying network profile: {} - {}", profile.name, profile.description);
            let (latency_profile, traffic_shaping_config) = profile.apply();

            // Apply latency profile
            config.core.default_latency = latency_profile;
            config.core.latency_enabled = true;

            // Apply traffic shaping
            config.core.traffic_shaping = traffic_shaping_config;
            config.core.traffic_shaping_enabled = true;
        } else {
            eprintln!("⚠️  Warning: Unknown network profile '{}'. Use --list-network-profiles to see available profiles.", profile_name);
        }
    }

    // Enable random chaos mode if specified
    if serve_args.chaos_random {
        use mockforge_foundation::chaos_utilities::ChaosConfig;

        println!("🎲 Random chaos mode enabled");
        println!("   Error rate: {:.1}%", serve_args.chaos_random_error_rate * 100.0);
        println!("   Delay rate: {:.1}%", serve_args.chaos_random_delay_rate * 100.0);
        println!(
            "   Delay range: {}-{} ms",
            serve_args.chaos_random_min_delay, serve_args.chaos_random_max_delay
        );

        // Create and apply chaos config
        let chaos_config = ChaosConfig::new(
            serve_args.chaos_random_error_rate,
            serve_args.chaos_random_delay_rate,
        )
        .with_delay_range(serve_args.chaos_random_min_delay, serve_args.chaos_random_max_delay);

        config.core.chaos_random = Some(chaos_config);
    }

    // Re-initialize logging with configuration from config file
    // This allows JSON logging, file output, and OpenTelemetry integration
    #[cfg(feature = "tracing")]
    let logging_config = mockforge_observability::LoggingConfig {
        level: config.logging.level.clone(),
        json_format: config.logging.json_format,
        file_path: config.logging.file_path.as_ref().map(|p| p.into()),
        max_file_size_mb: config.logging.max_file_size_mb,
        max_files: config.logging.max_files,
    };

    // If OpenTelemetry tracing is enabled, initialize with tracing layer
    if let Some(ref otel_config) = config.observability.opentelemetry {
        if otel_config.enabled {
            #[cfg(not(feature = "tracing"))]
            return Err("OpenTelemetry startup requires the tracing Cargo feature".into());
            #[cfg(feature = "tracing")]
            {
                // Initialize OpenTelemetry tracer
                if let Err(e) = initialize_opentelemetry_tracing(otel_config, &logging_config) {
                    tracing::warn!("Failed to initialize OpenTelemetry tracing: {}", e);
                    // Fall back to standard logging
                    if let Err(e) = mockforge_observability::init_logging(logging_config) {
                        eprintln!("Failed to initialize logging: {}", e);
                    }
                }
            }
        }
    }

    println!("🚀 Starting MockForge servers...");

    // Issue #79 round 14 — surface shadow mode loudly at startup so an
    // operator never wonders why a 404/validation-rejection came back
    // as 200. Shadow mode returns 200 for unknown paths + spec
    // violations while still recording them to the conformance and
    // unknown-paths buffers (report-only / monitor mode).
    if mockforge_foundation::unknown_paths::shadow_mode_enabled() {
        println!(
            "👻 SHADOW MODE ON (MOCKFORGE_SHADOW_MODE) — unknown paths and spec violations \
             return 200 but are still recorded to the Conformance tab"
        );
    }

    // Initialize the global request logger early, BEFORE any server tasks are spawned.
    // This ensures HTTP request logs are captured from the very first request,
    // not just after the admin UI router happens to initialize.
    mockforge_core::init_global_logger(1000);

    println!("📡 HTTP server on port {}", config.http.port);
    println!("🔌 WebSocket server on port {}", config.websocket.port);
    println!("⚡ gRPC server on port {}", config.grpc.port);
    if config.tcp.enabled {
        println!("🔌 TCP server on port {}", config.tcp.port);
    }

    if config.admin.enabled {
        println!("🎛️ Admin UI on port {}", config.admin.port);
    }

    if config.observability.prometheus.enabled {
        println!("📊 Metrics endpoint on port {}", config.observability.prometheus.port);
    }

    if let Some(ref tracing_config) = config.observability.opentelemetry {
        if tracing_config.enabled {
            println!("🔍 OpenTelemetry tracing enabled");
            println!("   Service: {}", tracing_config.service_name);
            println!("   Environment: {}", tracing_config.environment);
            println!("   Jaeger endpoint: {}", tracing_config.jaeger_endpoint);
        }
    }

    if let Some(ref recorder_config) = config.observability.recorder {
        if recorder_config.enabled {
            println!("📹 API Flight Recorder enabled");
            println!("   Database: {}", recorder_config.database_path);
            println!("   Max requests: {}", recorder_config.max_requests);
        }
    }

    if let Some(ref chaos_config) = config.observability.chaos {
        if chaos_config.enabled {
            println!("🌀 Chaos engineering enabled");
            if let Some(ref scenario) = chaos_config.scenario {
                println!("   Scenario: {}", scenario);
            }
        }
    }

    if config.data.rag.enabled {
        println!("🧠 AI features enabled");
        println!("   Provider: {}", config.data.rag.provider);
        if let Some(ref model) = config.data.rag.model {
            println!("   Model: {}", model);
        }
    }

    if config.core.traffic_shaping_enabled {
        println!("🚦 Traffic shaping enabled");
        println!(
            "   Bandwidth limit: {} bytes/sec",
            config.core.traffic_shaping.bandwidth.max_bytes_per_sec
        );
    }

    // Set AI environment variables if configured
    if let Some(ref api_key) = config.data.rag.api_key {
        std::env::set_var("MOCKFORGE_RAG_API_KEY", api_key);
    }
    std::env::set_var("MOCKFORGE_RAG_PROVIDER", &config.data.rag.provider);
    if let Some(ref model) = config.data.rag.model {
        std::env::set_var("MOCKFORGE_RAG_MODEL", model);
    }

    // Initialize key store at startup (lightweight operation, keep synchronous)
    init_key_store();

    // Initialize request capture manager lazily (defer until first use)
    // This is lightweight but can be deferred to improve startup time
    tokio::spawn(async {
        use mockforge_core::request_capture::init_global_capture_manager;
        init_global_capture_manager(1000); // Keep last 1000 requests
        tracing::info!(
            "Request capture manager initialized for contract diff analysis (lazy-loaded)"
        );
    });

    // Initialize SIEM emitter lazily (defer until first use to improve startup time)
    let siem_config = config.security.monitoring.siem.clone();
    if siem_config.enabled {
        use mockforge_core::security::init_global_siem_emitter;
        // Spawn async task to initialize SIEM emitter in background (non-blocking)
        tokio::spawn(async move {
            if let Err(e) = init_global_siem_emitter(siem_config.clone()).await {
                tracing::warn!("Failed to initialize SIEM emitter: {}", e);
            } else {
                tracing::info!(
                    "SIEM emitter initialized with {} destinations (lazy-loaded)",
                    siem_config.destinations.len()
                );
            }
        });
    }

    // Initialize access review system if enabled
    let _access_review_scheduler_handle = if config.security.monitoring.access_review.enabled {
        use mockforge_core::security::{
            access_review::AccessReviewEngine,
            access_review_notifications::{AccessReviewNotificationService, NotificationConfig},
            access_review_scheduler::AccessReviewScheduler,
            access_review_service::AccessReviewService,
            api_tokens::InMemoryApiTokenStorage,
            justification_storage::InMemoryJustificationStorage,
            mfa_tracking::InMemoryMfaStorage,
        };
        use std::sync::Arc;
        use tokio::sync::RwLock;

        // Create storage backends (in-memory for now, can be replaced with database-backed implementations)
        let _token_storage: Arc<dyn mockforge_core::security::ApiTokenStorage> =
            Arc::new(InMemoryApiTokenStorage::new());
        let _mfa_storage: Arc<dyn mockforge_core::security::MfaStorage> =
            Arc::new(InMemoryMfaStorage::new());
        let _justification_storage: Arc<dyn mockforge_core::security::JustificationStorage> =
            Arc::new(InMemoryJustificationStorage::new());

        // Create a simple user data provider (placeholder - would use CollabUserDataProvider if collab is enabled)
        // For now, we'll create a minimal implementation that can be extended
        struct SimpleUserDataProvider;
        #[async_trait::async_trait]
        impl mockforge_core::security::UserDataProvider for SimpleUserDataProvider {
            async fn get_all_users(
                &self,
            ) -> Result<Vec<mockforge_core::security::UserAccessInfo>, mockforge_core::Error>
            {
                // Return empty list - would be populated from actual user management system
                Ok(Vec::new())
            }
            async fn get_privileged_users(
                &self,
            ) -> Result<Vec<mockforge_core::security::PrivilegedAccessInfo>, mockforge_core::Error>
            {
                Ok(Vec::new())
            }
            async fn get_api_tokens(
                &self,
            ) -> Result<Vec<mockforge_core::security::ApiTokenInfo>, mockforge_core::Error>
            {
                Ok(Vec::new())
            }
            async fn get_user(
                &self,
                _user_id: uuid::Uuid,
            ) -> Result<Option<mockforge_core::security::UserAccessInfo>, mockforge_core::Error>
            {
                Ok(None)
            }
            async fn get_last_login(
                &self,
                _user_id: uuid::Uuid,
            ) -> Result<Option<chrono::DateTime<chrono::Utc>>, mockforge_core::Error> {
                Ok(None)
            }
            async fn revoke_user_access(
                &self,
                _user_id: uuid::Uuid,
                _reason: String,
            ) -> Result<(), mockforge_core::Error> {
                Ok(())
            }
            async fn update_user_permissions(
                &self,
                _user_id: uuid::Uuid,
                _roles: Vec<String>,
                _permissions: Vec<String>,
            ) -> Result<(), mockforge_core::Error> {
                Ok(())
            }
        }

        let user_provider = SimpleUserDataProvider;

        // Create access review engine and service
        let review_config = config.security.monitoring.access_review.clone();
        let review_config_for_scheduler = review_config.clone();
        let engine = AccessReviewEngine::new(review_config.clone());
        let review_service = AccessReviewService::new(engine, Box::new(user_provider));
        let review_service_arc = Arc::new(RwLock::new(review_service));

        // Create notification service
        let notification_config = NotificationConfig {
            enabled: review_config.notifications.enabled,
            channels: review_config
                .notifications
                .channels
                .iter()
                .map(|c| match c.as_str() {
                    "email" => mockforge_core::security::access_review_notifications::NotificationChannel::Email,
                    "slack" => mockforge_core::security::access_review_notifications::NotificationChannel::Slack,
                    "webhook" => mockforge_core::security::access_review_notifications::NotificationChannel::Webhook,
                    _ => mockforge_core::security::access_review_notifications::NotificationChannel::InApp,
                })
                .collect(),
            recipients: review_config.notifications.recipients,
            channel_config: std::collections::HashMap::new(),
        };
        let notification_service =
            Arc::new(AccessReviewNotificationService::new(notification_config));

        // Initialize global access review service for HTTP API
        use mockforge_core::security::init_global_access_review_service;
        if let Err(e) = init_global_access_review_service(review_service_arc.clone()).await {
            tracing::warn!("Failed to initialize global access review service: {}", e);
        } else {
            tracing::info!("Global access review service initialized");
        }

        // Create and start scheduler
        let scheduler = AccessReviewScheduler::with_notifications(
            review_service_arc,
            review_config_for_scheduler,
            Some(notification_service),
        );
        let handle = scheduler.start();

        tracing::info!("Access review scheduler started");
        Some(handle)
    } else {
        None
    };

    // Initialize privileged access manager if enabled
    let _privileged_access_manager = if config.security.monitoring.privileged_access.require_mfa {
        use mockforge_core::security::{
            justification_storage::InMemoryJustificationStorage, mfa_tracking::InMemoryMfaStorage,
            privileged_access::PrivilegedAccessManager,
        };
        use std::sync::Arc;

        let privileged_config = config.security.monitoring.privileged_access.clone();
        let mfa_storage: Arc<dyn mockforge_core::security::MfaStorage> =
            Arc::new(InMemoryMfaStorage::new());
        let justification_storage: Arc<dyn mockforge_core::security::JustificationStorage> =
            Arc::new(InMemoryJustificationStorage::new());

        let manager = PrivilegedAccessManager::new(
            privileged_config,
            Some(mfa_storage),
            Some(justification_storage),
        );

        // Start session cleanup task
        let manager_for_cleanup = Arc::new(RwLock::new(manager));
        let cleanup_manager = manager_for_cleanup.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(300)); // Every 5 minutes
            loop {
                interval.tick().await;
                if let Err(e) = cleanup_manager.write().await.cleanup_expired_sessions().await {
                    tracing::warn!("Failed to cleanup expired privileged sessions: {}", e);
                }
            }
        });

        // Initialize global privileged access manager for HTTP API
        use mockforge_core::security::init_global_privileged_access_manager;
        if let Err(e) = init_global_privileged_access_manager(manager_for_cleanup.clone()).await {
            tracing::warn!("Failed to initialize global privileged access manager: {}", e);
        } else {
            tracing::info!("Global privileged access manager initialized");
        }

        tracing::info!("Privileged access manager initialized");
        Some(manager_for_cleanup)
    } else {
        None
    };

    // Initialize change management engine if enabled
    let _change_management_engine = if config.security.monitoring.change_management.enabled {
        use mockforge_core::security::change_management::ChangeManagementEngine;
        use std::sync::Arc;

        let change_config = config.security.monitoring.change_management.clone();
        let engine = ChangeManagementEngine::new(change_config);
        let engine_arc = Arc::new(RwLock::new(engine));

        // Initialize global change management engine for HTTP API
        use mockforge_core::security::init_global_change_management_engine;
        if let Err(e) = init_global_change_management_engine(engine_arc.clone()).await {
            tracing::warn!("Failed to initialize global change management engine: {}", e);
        } else {
            tracing::info!("Global change management engine initialized");
        }

        tracing::info!("Change management engine initialized");
        Some(engine_arc)
    } else {
        None
    };

    // Initialize compliance dashboard engine if enabled
    let _compliance_dashboard_engine = if config.security.monitoring.compliance_dashboard.enabled {
        use mockforge_core::security::compliance_dashboard::ComplianceDashboardEngine;
        use std::sync::Arc;

        let dashboard_config = config.security.monitoring.compliance_dashboard.clone();
        let engine = ComplianceDashboardEngine::new(dashboard_config);
        let engine_arc = Arc::new(RwLock::new(engine));

        // Initialize global compliance dashboard engine for HTTP API
        use mockforge_core::security::init_global_compliance_dashboard_engine;
        if let Err(e) = init_global_compliance_dashboard_engine(engine_arc.clone()).await {
            tracing::warn!("Failed to initialize global compliance dashboard engine: {}", e);
        } else {
            tracing::info!("Global compliance dashboard engine initialized");
        }

        tracing::info!("Compliance dashboard engine initialized");
        Some(engine_arc)
    } else {
        None
    };

    // Initialize risk assessment engine if enabled
    let _risk_assessment_engine = if config.security.monitoring.risk_assessment.enabled {
        use mockforge_core::security::risk_assessment::RiskAssessmentEngine;
        use std::sync::Arc;

        let risk_config = config.security.monitoring.risk_assessment.clone();
        let engine = RiskAssessmentEngine::new(risk_config);
        let engine_arc = Arc::new(RwLock::new(engine));

        // Initialize global risk assessment engine for HTTP API
        use mockforge_core::security::init_global_risk_assessment_engine;
        if let Err(e) = init_global_risk_assessment_engine(engine_arc.clone()).await {
            tracing::warn!("Failed to initialize global risk assessment engine: {}", e);
        } else {
            tracing::info!("Global risk assessment engine initialized");
        }

        tracing::info!("Risk assessment engine initialized");
        Some(engine_arc)
    } else {
        None
    };

    // Build HTTP router with OpenAPI spec, chain support, multi-tenant, and traffic shaping if enabled
    #[cfg(feature = "http")]
    let multi_tenant_config = if config.multi_tenant.enabled {
        Some(config.multi_tenant.clone())
    } else {
        None
    };

    // Create SMTP registry if enabled
    #[cfg(feature = "smtp")]
    let smtp_registry = if config.smtp.enabled {
        use mockforge_smtp::SmtpSpecRegistry;
        use std::sync::Arc;

        let mut registry = SmtpSpecRegistry::new();

        if let Some(fixtures_dir) = &config.smtp.fixtures_dir {
            if fixtures_dir.exists() {
                if let Err(e) = registry.load_fixtures(fixtures_dir) {
                    eprintln!(
                        "⚠️  Warning: Failed to load SMTP fixtures from {:?}: {}",
                        fixtures_dir, e
                    );
                } else {
                    println!("   Loaded SMTP fixtures from {:?}", fixtures_dir);
                }
            } else {
                println!("   No SMTP fixtures directory found at {:?}", fixtures_dir);
            }
        }

        Some(Arc::new(registry) as Arc<dyn Any + Send + Sync>)
    } else {
        None
    };
    #[cfg(all(feature = "http", not(feature = "smtp")))]
    let smtp_registry = None::<Arc<dyn Any + Send + Sync>>;

    #[cfg(feature = "mqtt")]
    // Loaded for its fixture-validation side effects + user-facing logs. The
    // listener now runs on the shared SessionManager (issue #730) and does not
    // consume this registry, so it is intentionally unused after construction.
    let _mqtt_registry = if config.mqtt.enabled {
        use mockforge_mqtt::MqttSpecRegistry;
        use std::sync::Arc;

        let mut registry = MqttSpecRegistry::new();

        if let Some(fixtures_dir) = &config.mqtt.fixtures_dir {
            if fixtures_dir.exists() {
                if let Err(e) = registry.load_fixtures(fixtures_dir) {
                    eprintln!(
                        "⚠️  Warning: Failed to load MQTT fixtures from {:?}: {}",
                        fixtures_dir, e
                    );
                } else {
                    println!("   Loaded MQTT fixtures from {:?}", fixtures_dir);
                }
            } else {
                println!("   No MQTT fixtures directory found at {:?}", fixtures_dir);
            }
        }

        Some(Arc::new(registry))
    } else {
        None
    };

    // Build one MQTT SessionManager up front and share it between the
    // protocol listener and the HTTP admin API, so the admin reflects the
    // clients/topics the running broker actually serves (issue #730). The
    // listener used to spin up its own SessionManager internally, leaving the
    // admin reading a disconnected `MqttBroker`.
    #[cfg(feature = "mqtt")]
    let (mqtt_session_manager, mqtt_metrics) = if config.mqtt.enabled {
        use mockforge_mqtt::{MqttMetrics, SessionManager};
        let metrics = Arc::new(MqttMetrics::new());
        let session_manager =
            Arc::new(SessionManager::new(config.mqtt.max_connections, Some(metrics.clone())));
        (Some(session_manager), Some(metrics))
    } else {
        (None, None)
    };

    #[cfg(all(feature = "http", feature = "mqtt"))]
    let mqtt_broker_for_http = mqtt_session_manager
        .as_ref()
        .map(|sm| Arc::clone(sm) as Arc<dyn Any + Send + Sync>);
    #[cfg(all(feature = "http", not(feature = "mqtt")))]
    let mqtt_broker_for_http = None::<Arc<dyn Any + Send + Sync>>;

    // Build the AMQP broker once, up front, so the same instance backs both
    // the protocol listener (spawned later) and the HTTP admin API. Unlike the
    // MQTT path — where the listener runs its own broker — this keeps the
    // admin UI showing the live exchanges/queues clients actually hit.
    #[cfg(feature = "amqp")]
    let amqp_broker = if config.amqp.enabled {
        use mockforge_amqp::{AmqpBroker, AmqpSpecRegistry};
        let amqp_config = config.amqp.clone();
        match AmqpSpecRegistry::new(amqp_config.clone()).await {
            Ok(registry) => Some(Arc::new(AmqpBroker::new(amqp_config, Arc::new(registry)))),
            Err(e) => {
                tracing::error!("Failed to create AMQP spec registry: {:?}", e);
                None
            }
        }
    } else {
        None
    };
    #[cfg(all(feature = "http", feature = "amqp"))]
    let amqp_broker_for_http = amqp_broker
        .as_ref()
        .map(|broker| Arc::clone(broker) as Arc<dyn Any + Send + Sync>);
    #[cfg(all(feature = "http", not(feature = "amqp")))]
    let amqp_broker_for_http = None::<Arc<dyn Any + Send + Sync>>;

    // Same shared-broker pattern for Kafka: one `Arc<KafkaMockBroker>` backs
    // both the protocol listener and the HTTP admin API, so the admin page
    // reflects the topics/consumer-groups clients actually produce to.
    #[cfg(feature = "kafka")]
    let kafka_broker = if config.kafka.enabled {
        use mockforge_kafka::KafkaMockBroker;
        match KafkaMockBroker::new(config.kafka.clone()).await {
            Ok(broker) => Some(Arc::new(broker)),
            Err(e) => {
                tracing::error!("Failed to initialize Kafka broker: {:?}", e);
                None
            }
        }
    } else {
        None
    };
    #[cfg(all(feature = "http", feature = "kafka"))]
    let kafka_broker_for_http = kafka_broker
        .as_ref()
        .map(|broker| Arc::clone(broker) as Arc<dyn Any + Send + Sync>);
    #[cfg(all(feature = "http", not(feature = "kafka")))]
    let kafka_broker_for_http = None::<Arc<dyn Any + Send + Sync>>;

    // Create health manager for Kubernetes-native health checks
    #[cfg(feature = "http")]
    use mockforge_http::HealthManager;
    use std::sync::Arc;
    use std::time::Duration;

    #[cfg(feature = "http")]
    let health_manager = Arc::new(HealthManager::with_init_timeout(Duration::from_secs(60)));
    #[cfg(feature = "http")]
    let health_manager_for_router = health_manager.clone();

    // Initialize TimeTravelManager if configured
    use mockforge_core::TimeTravelManager;
    #[cfg(feature = "admin")]
    use mockforge_ui::time_travel_handlers;

    let time_travel_manager = {
        let time_travel_config = config.core.time_travel.clone();
        let manager = Arc::new(TimeTravelManager::new(time_travel_config));

        // Initialize the global time travel manager for UI handlers
        #[cfg(feature = "admin")]
        time_travel_handlers::init_time_travel_manager(manager.clone());
        // Mirror the same handle into mockforge-http's process-wide
        // OnceLock so the time-travel routes mounted on the main HTTP
        // app (reachable on hosted mocks where the admin port isn't
        // exposed publicly) operate against the same manager.
        #[cfg(feature = "http")]
        mockforge_http::time_travel_api::init_time_travel_manager(manager.clone());

        if manager.clock().is_enabled() {
            println!("⏰ Time travel enabled");
            if let Some(virtual_time) = manager.clock().status().current_time {
                println!("   Virtual time: {}", virtual_time);
            }
            println!("   Scale factor: {}x", manager.clock().get_scale());
        }

        // Start cron scheduler background task
        let cron_scheduler = manager.cron_scheduler();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                if let Err(e) = cron_scheduler.check_and_execute().await {
                    tracing::warn!("Error checking cron jobs: {}", e);
                }
            }
        });

        manager
    };

    // Initialize MutationRuleManager for time-based data mutations
    #[cfg(all(feature = "admin", feature = "vbr"))]
    use mockforge_vbr::MutationRuleManager;
    #[cfg(all(feature = "admin", feature = "vbr"))]
    let mutation_rule_manager = Arc::new(MutationRuleManager::new());
    #[cfg(all(feature = "admin", feature = "vbr"))]
    time_travel_handlers::init_mutation_rule_manager(mutation_rule_manager.clone());

    #[cfg(not(feature = "admin"))]
    let _ = &time_travel_manager;

    #[cfg(feature = "http")]
    let http_setup = {
        // Initialize MockAI in parallel with router building to improve startup time
        // This allows MockAI initialization to happen concurrently with HTTP router setup
        let mockai = if config.mockai.enabled {
            use mockforge_core::intelligent_behavior::MockAI;
            use std::sync::Arc;
            use tokio::sync::RwLock;
            use tracing::{debug, info};

            let behavior_config = config.mockai.intelligent_behavior.clone();
            let spec_path = config.http.openapi_spec.clone();

            // Create MockAI with a default instance first (fast), then upgrade in background
            // This allows the server to start immediately while MockAI initializes
            let mockai_arc = Arc::new(RwLock::new(MockAI::new(behavior_config.clone())));
            let mockai_for_upgrade = mockai_arc.clone();
            let behavior_config_for_upgrade = behavior_config.clone();

            // Spawn task to upgrade MockAI with OpenAPI spec if available (non-blocking)
            tokio::spawn(async move {
                if let Some(ref spec_path) = spec_path {
                    match OpenApiSpec::from_file(spec_path).await {
                        Ok(openapi_spec) => {
                            match MockAI::from_openapi(&openapi_spec, behavior_config_for_upgrade)
                                .await
                            {
                                Ok(instance) => {
                                    *mockai_for_upgrade.write().await = instance;
                                    info!("✅ MockAI upgraded with OpenAPI spec (background initialization)");
                                }
                                Err(e) => {
                                    debug!(
                                        "MockAI not available (no OpenAI API key configured): {}",
                                        e
                                    );
                                    // Keep default instance
                                }
                            }
                        }
                        Err(e) => {
                            debug!("Failed to load OpenAPI spec for MockAI: {}", e);
                            // Keep default instance
                        }
                    }
                }
            });

            Some(mockai_arc)
        } else {
            None
        };

        // Create ValidationOptions from config for template expansion
        use mockforge_openapi::openapi_routes::{ValidationMode, ValidationOptions};
        let request_mode = if let Some(ref validation) = config.http.validation {
            match validation.mode.as_str() {
                "off" | "disable" | "disabled" => ValidationMode::Disabled,
                "warn" | "warning" => ValidationMode::Warn,
                _ => ValidationMode::Enforce,
            }
        } else {
            ValidationMode::Enforce
        };

        let validation_options = ValidationOptions {
            request_mode,
            aggregate_errors: config.http.aggregate_validation_errors,
            validate_responses: config.http.validate_responses,
            overrides: std::collections::HashMap::new(),
            admin_skip_prefixes: vec!["/__mockforge".to_string(), "/health".to_string()],
            response_template_expand: config.http.response_template_expand,
            validation_status: config.http.validation_status,
        };

        // Process multiple specs if provided
        let final_spec_path = if !serve_args.spec.is_empty() || serve_args.spec_dir.is_some() {
            use mockforge_openapi::multi_spec::{
                group_specs_by_api_version, group_specs_by_openapi_version,
                load_specs_from_directory, load_specs_from_files, merge_specs, ConflictStrategy,
            };

            // Load specs
            let specs = if !serve_args.spec.is_empty() {
                load_specs_from_files(serve_args.spec.clone())
                    .await
                    .map_err(|e| format!("Failed to load spec files: {}", e))?
            } else if let Some(ref spec_dir) = serve_args.spec_dir {
                load_specs_from_directory(spec_dir)
                    .await
                    .map_err(|e| format!("Failed to load specs from directory: {}", e))?
            } else {
                Vec::new()
            };

            if specs.is_empty() {
                config.http.openapi_spec.clone()
            } else {
                // Determine conflict strategy
                let conflict_strategy = ConflictStrategy::from(serve_args.merge_conflicts.as_str());

                // Group by OpenAPI doc version first
                let openapi_groups = group_specs_by_openapi_version(specs);

                // Process each OpenAPI version group
                let mut merged_specs: Vec<(String, OpenApiSpec)> = Vec::new();
                for (_openapi_version, version_specs) in openapi_groups {
                    // Apply API versioning grouping if enabled
                    let api_versioning = serve_args.api_versioning.as_str();
                    match api_versioning {
                        "info" | "path-prefix" => {
                            // Group by API version
                            let api_groups = group_specs_by_api_version(version_specs);
                            for (api_version, api_specs) in api_groups {
                                // Merge specs in this API version group
                                match merge_specs(api_specs, conflict_strategy) {
                                    Ok(merged) => merged_specs.push((api_version, merged)),
                                    Err(e) => {
                                        return Err(format!("Failed to merge specs: {}", e).into());
                                    }
                                }
                            }
                        }
                        _ => {
                            // Merge all specs in this OpenAPI version group
                            match merge_specs(version_specs, conflict_strategy) {
                                Ok(merged) => merged_specs.push(("default".to_string(), merged)),
                                Err(e) => {
                                    return Err(format!("Failed to merge specs: {}", e).into());
                                }
                            }
                        }
                    }
                }

                // If we have multiple merged specs (different API versions), we need to handle them
                // For now, merge them all into one (or we could create separate routers with path prefixes)
                if merged_specs.len() == 1 {
                    // Single merged spec - write to a file of this run
                    let merged = &merged_specs[0].1;
                    let raw_doc = merged
                        .raw_document
                        .as_ref()
                        .ok_or_else(|| "Merged spec has no raw document".to_string())?;
                    let merged_json = serde_json::to_string_pretty(raw_doc)
                        .map_err(|e| format!("Failed to serialize merged spec: {}", e))?;

                    Some(write_spec(&mut written, merged_json, "merged spec")?)
                } else if merged_specs.is_empty() {
                    config.http.openapi_spec.clone()
                } else if serve_args.api_versioning == "path-prefix" {
                    let mut prefixed_specs: Vec<(PathBuf, OpenApiSpec)> = Vec::new();

                    for (api_version, spec) in merged_specs {
                        let version_suffix = api_version.trim().trim_start_matches('v');
                        let prefix = format!("/v{}", version_suffix);
                        let mut spec_json = spec.raw_document.clone().ok_or_else(|| {
                            format!("Merged spec for version '{}' has no raw document", api_version)
                        })?;

                        if let Some(paths_obj) =
                            spec_json.get_mut("paths").and_then(|p| p.as_object_mut())
                        {
                            let old_paths = std::mem::take(paths_obj);
                            let mut new_paths = serde_json::Map::new();
                            for (path, value) in old_paths {
                                let normalized_path = if path.starts_with('/') {
                                    path
                                } else {
                                    format!("/{}", path)
                                };
                                new_paths.insert(format!("{}{}", prefix, normalized_path), value);
                            }
                            *paths_obj = new_paths;
                        }

                        let prefixed_spec = OpenApiSpec::from_json(spec_json).map_err(|e| {
                            format!(
                                "Failed to build prefixed spec for API version '{}': {}",
                                api_version, e
                            )
                        })?;

                        prefixed_specs
                            .push((PathBuf::from(format!("api-{}", api_version)), prefixed_spec));
                    }

                    match merge_specs(prefixed_specs, conflict_strategy) {
                        Ok(final_merged) => {
                            let raw_doc = final_merged.raw_document.as_ref().ok_or_else(|| {
                                "Final merged prefixed spec has no raw document".to_string()
                            })?;
                            let merged_json =
                                serde_json::to_string_pretty(raw_doc).map_err(|e| {
                                    format!("Failed to serialize prefixed merged spec: {}", e)
                                })?;

                            Some(write_spec(&mut written, merged_json, "prefixed merged spec")?)
                        }
                        Err(e) => {
                            return Err(format!(
                                "Failed to merge path-prefixed API version specs: {}",
                                e
                            )
                            .into());
                        }
                    }
                } else {
                    // Multiple merged specs - for now, merge them all
                    let all_specs: Vec<_> = merged_specs
                        .into_iter()
                        .map(|(_, s)| (PathBuf::from("merged"), s))
                        .collect();
                    match merge_specs(all_specs, conflict_strategy) {
                        Ok(final_merged) => {
                            let raw_doc = final_merged.raw_document.as_ref().ok_or_else(|| {
                                "Final merged spec has no raw document".to_string()
                            })?;
                            let merged_json =
                                serde_json::to_string_pretty(raw_doc).map_err(|e| {
                                    format!("Failed to serialize final merged spec: {}", e)
                                })?;

                            Some(write_spec(&mut written, merged_json, "merged spec")?)
                        }
                        Err(e) => {
                            return Err(format!(
                                "Failed to merge multiple API version specs: {}",
                                e
                            )
                            .into());
                        }
                    }
                }
            }
        } else {
            config.http.openapi_spec.clone()
        };

        // Apply --base-path override: prefix all paths in the OpenAPI spec
        let final_spec_path = if let Some(ref bp) = serve_args.base_path {
            if let Some(ref spec) = final_spec_path {
                let spec_content = tokio::fs::read_to_string(spec)
                    .await
                    .map_err(|e| format!("Failed to read spec for --base-path injection: {}", e))?;
                let mut spec_json: serde_json::Value =
                    if spec.ends_with(".yaml") || spec.ends_with(".yml") {
                        serde_yaml::from_str(&spec_content)
                            .map_err(|e| format!("Failed to parse spec YAML: {}", e))?
                    } else {
                        serde_json::from_str(&spec_content)
                            .map_err(|e| format!("Failed to parse spec JSON: {}", e))?
                    };

                // Normalize base path: ensure leading slash, strip trailing slash
                let base = {
                    let mut p = bp.clone();
                    if !p.starts_with('/') {
                        p.insert(0, '/');
                    }
                    p.trim_end_matches('/').to_string()
                };

                // Rewrite the paths object: prefix every path key with the base path
                if let Some(paths_obj) = spec_json.get("paths").and_then(|v| v.as_object()).cloned()
                {
                    let mut new_paths = serde_json::Map::new();
                    for (path_key, path_value) in paths_obj {
                        let prefixed = format!("{}{}", base, path_key);
                        new_paths.insert(prefixed, path_value);
                    }
                    spec_json["paths"] = serde_json::Value::Object(new_paths);
                }

                let modified_json = serde_json::to_string_pretty(&spec_json)
                    .map_err(|e| format!("Failed to serialize spec with base path: {}", e))?;
                let path = write_spec(&mut written, modified_json, "base-path spec")?;

                tracing::info!(
                    "Applied --base-path '{}': prefixed all spec paths with '{}'",
                    bp,
                    base
                );
                Some(path)
            } else {
                final_spec_path
            }
        } else {
            final_spec_path
        };

        // Issue #929 — fail fast on a broken OpenAPI spec instead of silently
        // starting with zero routes and reporting `healthy`. If a spec path is
        // configured but the file is missing or unparsable, the HTTP builder used
        // to log a single WARN and start "without OpenAPI integration", so every
        // spec route 404'd while /health still said healthy — very hard to debug.
        // We pre-flight the load here and refuse to start. Operators who genuinely
        // want to boot without the spec can set MOCKFORGE_ALLOW_MISSING_SPEC=1.
        if let Some(ref spec) = final_spec_path {
            let allow_missing = std::env::var("MOCKFORGE_ALLOW_MISSING_SPEC")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            if let Err(e) = OpenApiSpec::from_file(spec).await {
                if allow_missing {
                    tracing::error!(
                        "OpenAPI spec '{}' failed to load: {}. Continuing without it \
                         (MOCKFORGE_ALLOW_MISSING_SPEC is set) — spec routes will 404.",
                        spec,
                        e
                    );
                } else {
                    return Err(format!(
                        "OpenAPI spec '{spec}' is configured but failed to load: {e}\n\
                         The server would otherwise start with no spec routes while /health \
                         still reports healthy (issue #929). Fix the path/spec, or set \
                         MOCKFORGE_ALLOW_MISSING_SPEC=1 to start anyway."
                    )
                    .into());
                }
            }
        }

        // Configure traffic shaping for HTTP middleware when enabled
        let traffic_shaping_enabled = config.core.traffic_shaping_enabled;
        let traffic_shaper = if traffic_shaping_enabled {
            Some(mockforge_core::TrafficShaper::new(config.core.traffic_shaping.clone()))
        } else {
            None
        };

        // One live rule set, applied by the HTTP router and editable through
        // the admin server's /__mockforge/overrides API.
        let overrides = mockforge_core::SharedOverrides::load(config.overrides.clone()).await;

        // Use standard router
        let mut http_app = mockforge_http::build_router_with_chains_and_multi_tenant(
            final_spec_path,
            Some(validation_options),
            None, // circling_config
            multi_tenant_config,
            Some(config.routes.clone()),
            config.http.cors.clone(),
            None, // ai_generator
            smtp_registry.as_ref().cloned(),
            mqtt_broker_for_http,
            amqp_broker_for_http,
            kafka_broker_for_http,
            traffic_shaper,                        // traffic_shaper
            traffic_shaping_enabled,               // traffic_shaping_enabled
            Some(health_manager_for_router),       // health_manager
            mockai.clone(),                        // mockai
            Some(config.deceptive_deploy.clone()), // deceptive_deploy_config
            None,                                  // proxy_config (ProxyConfig not in ServerConfig)
            overrides.clone(),
        )
        .await;

        #[cfg(feature = "chaos")]
        let (
            chaos_config,
            chaos_config_arc,
            latency_tracker,
            chaos_api_state,
            resilience_mw_state,
            resilience_api_state,
        ) = {
            // CLI-flag overrides for the #468 resilience patterns. The YAML
            // `ChaosEngConfig` doesn't carry `circuit_breaker` / `bulkhead` fields
            // today, so CLI is the only way to turn these on. `None` falls back to
            // the chaos crate's defaults (which keep `enabled: false`), so the
            // middleware stays a no-op until the operator opts in.
            let cli_circuit_breaker = serve_args.circuit_breaker.then_some(
                mockforge_chaos::config::CircuitBreakerConfig {
                    enabled: true,
                    failure_threshold: serve_args.circuit_breaker_failure_threshold,
                    success_threshold: serve_args.circuit_breaker_success_threshold,
                    timeout_ms: serve_args.circuit_breaker_timeout_ms,
                    failure_rate_threshold: serve_args.circuit_breaker_failure_rate,
                    half_open_max_requests: 3,
                    min_requests_for_rate: 10,
                    rolling_window_ms: 10_000,
                },
            );
            let cli_bulkhead =
                serve_args.bulkhead.then_some(mockforge_chaos::config::BulkheadConfig {
                    enabled: true,
                    max_concurrent_requests: serve_args.bulkhead_max_concurrent,
                    max_queue_size: serve_args.bulkhead_max_queue,
                    queue_timeout_ms: serve_args.bulkhead_queue_timeout_ms,
                });

            // Integrate chaos engineering API router
            // Convert from ServerConfig's ChaosEngConfig to mockforge-chaos's ChaosConfig
            let chaos_config = if let Some(ref chaos_eng_config) = config.observability.chaos {
                // Convert ChaosEngConfig to ChaosConfig
                let chaos_cfg = ChaosConfig {
                    enabled: chaos_eng_config.enabled,
                    latency: chaos_eng_config.latency.as_ref().map(|l| {
                        mockforge_chaos::config::LatencyConfig {
                            enabled: l.enabled,
                            fixed_delay_ms: l.fixed_delay_ms,
                            random_delay_range_ms: l.random_delay_range_ms,
                            jitter_percent: l.jitter_percent,
                            probability: l.probability,
                        }
                    }),
                    fault_injection: chaos_eng_config
                        .fault_injection
                        .as_ref()
                        .map(fault_config_to_chaos),
                    rate_limit: chaos_eng_config.rate_limit.as_ref().map(|r| {
                        mockforge_chaos::config::RateLimitConfig {
                            enabled: r.enabled,
                            requests_per_second: r.requests_per_second,
                            burst_size: r.burst_size,
                            per_ip: r.per_ip,
                            per_endpoint: r.per_endpoint,
                        }
                    }),
                    traffic_shaping: chaos_eng_config.traffic_shaping.as_ref().map(|t| {
                        mockforge_chaos::config::TrafficShapingConfig {
                            enabled: t.enabled,
                            bandwidth_limit_bps: t.bandwidth_limit_bps,
                            packet_loss_percent: t.packet_loss_percent,
                            max_connections: 0,
                            connection_timeout_ms: 30000,
                        }
                    }),
                    circuit_breaker: cli_circuit_breaker.clone(),
                    bulkhead: cli_bulkhead.clone(),
                };
                chaos_cfg
            } else {
                // Default chaos config if not configured — still honour CLI flags
                // for the resilience patterns so `--circuit-breaker` works without
                // a chaos YAML.
                ChaosConfig {
                    circuit_breaker: cli_circuit_breaker.clone(),
                    bulkhead: cli_bulkhead.clone(),
                    ..ChaosConfig::default()
                }
            };

            // Create and merge chaos API router
            // Pass MockAI instance if available for dynamic error message generation
            // Note: Temporarily passing None to avoid type mismatch between different versions of MockAI
            if mockai.is_some() && chaos_config.enabled {
                tracing::warn!(
                    "Chaos API is running without MockAI-assisted fault generation due temporary cross-crate type compatibility limits"
                );
            }
            let (chaos_router, chaos_config_arc, latency_tracker, chaos_api_state) =
                create_chaos_api_router(chaos_config.clone(), None);
            http_app = http_app.merge(mockforge_http::management_auth::protect(chaos_router));
            println!("✅ Chaos Engineering API available at /api/chaos/*");

            // Resilience middleware + dashboard state (#468 Phase 2 + CLI follow-up).
            //
            // We hand the same `Option<...Config>` values to both the chaos config
            // (above) and the resilience state builder so `/api/chaos/*` and
            // `/api/resilience/*` report identical settings. When both CLI flags
            // are unset, the builder falls back to the disabled defaults and the
            // middleware short-circuits per-request — effectively free.
            let (resilience_mw_state, resilience_api_state) =
                mockforge_chaos::resilience_state_from_configs(
                    cli_circuit_breaker.clone(),
                    cli_bulkhead.clone(),
                );

            (
                chaos_config,
                chaos_config_arc,
                latency_tracker,
                chaos_api_state,
                resilience_mw_state,
                resilience_api_state,
            )
        };

        // Merge WebSocket router onto the HTTP app so `/ws` and `/ws/{*path}` are
        // reachable on the same port as HTTP. This is required for hosted mocks,
        // where Fly.io only exposes port 3000. The separate WS listener below
        // (config.websocket.port) continues to run for local-dev convenience; set
        // MOCKFORGE_WS_PORT=0 to skip it.
        #[cfg(feature = "ws")]
        {
            http_app = http_app.merge(mockforge_ws::router());
            println!("✅ WebSocket endpoint available at /ws (HTTP upgrade)");
        }

        // Mount the GraphQL router on the HTTP app at /graphql so it's reachable
        // on the same port as HTTP. Uses the library's default schema generator;
        // the schema_path config hook is wired separately. The endpoint answers
        // as the GraphQL over HTTP specification has it, unless the mock stands
        // in for a server from before it.
        #[cfg(feature = "graphql")]
        {
            let wire = if serve_args.graphql_always_200 {
                mockforge_graphql::Wire::Always200
            } else {
                mockforge_graphql::Wire::Spec
            };
            match mockforge_graphql::create_router_answering(None, wire).await {
                Ok(gql_router) => {
                    http_app = http_app.merge(gql_router);
                    println!(
                        "✅ GraphQL endpoint available at /graphql (POST queries, GET playground)"
                    );
                }
                Err(e) => {
                    tracing::warn!("Failed to build GraphQL router; skipping: {}", e);
                }
            }
        }

        // Mount the mock LLM endpoint (#912) so an agent can point its base URL
        // at MockForge and get OpenAI/Anthropic-shaped completions (with SSE
        // streaming) for scale / offline / failure testing. Opt-in via --llm-mock.
        // #915 adds proxy/record/replay modes over a real upstream.
        if serve_args.llm_mock {
            let mode = serve_args
                .llm_mock_mode
                .parse::<mockforge_http::llm_mock::LlmMockMode>()
                .unwrap_or_else(|e| {
                    tracing::warn!(target: "mockforge::serve", "{e}; defaulting to mock");
                    mockforge_http::llm_mock::LlmMockMode::Mock
                });
            // API key: explicit flag wins, else fall back to the conventional env
            // vars so `proxy`/`record` against a real provider needs no secret on
            // the command line.
            let api_key = serve_args.llm_mock_api_key.clone().or_else(|| {
                std::env::var("OPENAI_API_KEY")
                    .ok()
                    .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok())
            });
            let llm_cfg = mockforge_http::llm_mock::LlmMockConfig {
                mode,
                upstream_base_url: serve_args.llm_mock_upstream.clone(),
                upstream_api_key: api_key,
                cassette_path: serve_args.llm_mock_cassette.clone(),
                ..Default::default()
            };
            http_app = http_app.merge(mockforge_http::llm_mock::router(llm_cfg));
            println!(
                "✅ Mock LLM endpoint available at POST /v1/chat/completions, POST /v1/messages, GET /v1/models (OpenAI + Anthropic shapes, SSE streaming; mode={})",
                mode
            );
        }

        // The exchange log is opened before anything listens, so a file that
        // cannot be written stops startup with the reason.
        let exchange_log = match &serve_args.exchange_log {
            Some(path) => Some(Arc::new(
                mockforge_http::exchange_log::ExchangeLog::create(path)
                    .await
                    .map_err(|error| format!("--exchange-log {}: {error}", path.display()))?,
            )),
            None => None,
        };
        if let Some(path) = &serve_args.exchange_log {
            println!("📝 Exchanges recorded to {}, one JSON line per request", path.display());
        }

        // The webhooks the mock is to send are read before anything listens,
        // so a file the provider cannot send from stops startup with the
        // reason. The inbox goes under the management API, which the control
        // plane's own guard protects like the rest of it.
        let webhooks = match &serve_args.webhooks {
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .map_err(|error| format!("--webhooks {}: {error}", path.display()))?;
                let webhooks = Arc::new(
                    mockforge_contracts::webhooks::Webhooks::from_json(
                        &text,
                        &path.display().to_string(),
                    )
                    .map_err(|error| format!("--webhooks {error}"))?,
                );
                let provider = mockforge_http::webhooks::Provider::start(
                    webhooks.clone(),
                    serve_args.webhook_log.as_deref(),
                )
                .await?;
                println!(
                    "📧 Playing `{}` to {}: {} event(s), each signed and sent again until taken",
                    webhooks.provider,
                    webhooks.to,
                    webhooks.events.len()
                );
                if let Some(log) = &serve_args.webhook_log {
                    println!(
                        "📝 Sendings recorded to {}, one JSON line per sending",
                        log.display()
                    );
                }
                // Wrapped in the guard itself, as every control router is,
                // beside the policy the control plane installs over all of them.
                http_app = http_app.merge(axum::Router::new().nest(
                    "/__mockforge/api/webhooks",
                    mockforge_http::management_auth::protect(mockforge_http::webhooks::router(
                        provider.clone(),
                    )),
                ));
                Some(provider)
            }
            None => None,
        };

        // Mount the mock MCP server (#913) so an agent acting as an MCP client can
        // talk to MockForge over JSON-RPC. Opt-in via --mcp-mock.
        let mut mcp_tools = None;
        if serve_args.mcp_mock {
            // A catalog file is read before anything listens, so a file that
            // cannot be served stops startup with the reason.
            let mut catalog = match &serve_args.mcp_mock_catalog {
                Some(path) => mockforge_http::mcp_mock::McpMockConfig::from_file(path)?,
                None => mockforge_http::mcp_mock::McpMockConfig::default(),
            };
            // With the mock playing a webhook provider, its inbox is a set of
            // tools too. A tool of the catalog with the same name is kept over
            // the one of the inbox.
            if let Some(provider) = &webhooks {
                let mut named: Vec<String> =
                    catalog.tools.iter().map(|tool| tool.name().to_string()).collect();
                let mut added = Vec::new();
                for tool in mockforge_http::webhooks::mcp_tools() {
                    if !named.iter().any(|name| name == tool.name()) {
                        named.push(tool.name().to_string());
                        added.push(tool.name().to_string());
                        catalog.tools.push(tool);
                    }
                }
                catalog.inbox = Some(provider.clone());
                println!(
                    "📧 The inbox of the webhooks is {} tool(s) of the MCP server: {}",
                    added.len(),
                    added.join(", ")
                );
            }
            // The log is opened before anything listens, so a file that cannot
            // be written stops startup with the reason.
            if let Some(path) = &serve_args.mcp_mock_record {
                catalog.record =
                    Some(mockforge_http::mcp_mock::McpCallLog::create(path).await.map_err(
                        |error| format!("--mcp-mock-record {}: {error}", path.display()),
                    )?);
            }
            // A tool that is an operation of the mock's own API asks the app once it
            // is whole, below.
            mcp_tools = Some(catalog.api.clone());
            // A server on this machine answers the mock only under this
            // machine's name and address, as the standard's chapter on MCP asks.
            catalog.loopback = Some(mockforge_http::mcp_mock::is_this_machine(&config.http.host));
            // The pages the server's CORS policy allows may reach the mock
            // from wherever they are served.
            catalog.allowed_origins = config
                .http
                .cors
                .as_ref()
                .filter(|cors| cors.enabled)
                .map(|cors| cors.allowed_origins.clone())
                .unwrap_or_default();
            http_app = http_app.merge(mockforge_http::mcp_mock::router(catalog.clone()));
            println!(
                "✅ Mock MCP server available at POST /mcp (JSON-RPC: initialize, tools/list, tools/call, resources/list, prompts/list)"
            );
            if let Some(path) = &serve_args.mcp_mock_catalog {
                println!(
                    "📖 Mock MCP catalog {}: server `{}` {}, {} tool(s), {} resource(s), {} prompt(s)",
                    path.display(),
                    catalog.server_info["name"].as_str().unwrap_or("?"),
                    catalog.server_info["version"].as_str().unwrap_or("?"),
                    catalog.tools.len(),
                    catalog.resources.len(),
                    catalog.prompts.len()
                );
            }
            if let Some(path) = &serve_args.mcp_mock_record {
                println!(
                    "📝 Mock MCP calls recorded to {}, one JSON line per request",
                    path.display()
                );
            }
        }

        // Mount the recorder API on the public HTTP app so callers can list,
        // search, replay, and export captured requests on hosted-mock deployments
        // (where the admin port 9080 isn't exposed). The recorder is opt-in via
        // `config.observability.recorder.enabled`; if disabled or DB init fails
        // the recorder middleware doesn't capture and these endpoints aren't
        // mounted, mirroring the existing behaviour on the admin server.
        //
        // Storage caveat: today the recorder writes to a local SQLite file
        // (`recorder_config.database_path`). Fly machines don't have a volume
        // mounted by default, so on hosted mocks the capture log is wiped on
        // every machine restart. Persistence is tracked in #234 and is a
        // companion to the in-container log shipper (#232).
        // Initialise the cloud log shipper (#232). When the orchestrator has
        // wired `MOCKFORGE_LOG_INGEST_URL` + `MOCKFORGE_LOG_INGEST_TOKEN` into
        // the Fly machine env, this builds an active shipper; otherwise it's a
        // no-op handle that drops events silently. Layer the capture middleware
        // onto `http_app` unconditionally — the cost when disabled is one
        // function call per request.
        let log_shipper_handle = mockforge_observability::log_shipper::from_env();
        if log_shipper_handle.is_active() {
            println!("✅ Cloud log shipper active — request logs forwarded to MockForge Cloud");
        }
        {
            use axum::extract::ConnectInfo;
            use axum::extract::Request as AxumRequest;
            use axum::middleware::{from_fn, Next};
            use axum::response::Response as AxumResponse;
            use mockforge_observability::log_shipper::{LogShipperHandle, RequestLogEvent};
            use std::net::SocketAddr;

            async fn shipper_layer(
                shipper: LogShipperHandle,
                connect_info: Option<ConnectInfo<SocketAddr>>,
                req: AxumRequest,
                next: Next,
            ) -> AxumResponse {
                if !shipper.is_active() {
                    return next.run(req).await;
                }
                let started = std::time::Instant::now();
                let method = req.method().to_string();
                let path = req.uri().path().to_string();
                let user_agent = req
                    .headers()
                    .get("user-agent")
                    .and_then(|h| h.to_str().ok())
                    .map(|s| s.to_string());
                let request_id = req
                    .headers()
                    .get("x-request-id")
                    .and_then(|h| h.to_str().ok())
                    .map(|s| s.to_string());
                let bytes_in = req
                    .headers()
                    .get("content-length")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());
                let client_ip = connect_info.map(|ci| ci.0.ip().to_string());

                let response = next.run(req).await;
                let status = response.status().as_u16();
                let latency_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
                let bytes_out = response
                    .headers()
                    .get("content-length")
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok());

                shipper.enqueue(RequestLogEvent {
                    timestamp: chrono::Utc::now(),
                    method,
                    path,
                    status,
                    latency_ms,
                    matched_route: None,
                    client_ip,
                    user_agent,
                    request_id,
                    bytes_in,
                    bytes_out,
                });

                response
            }

            let shipper_clone = log_shipper_handle.clone();
            http_app = http_app.layer(from_fn(move |req: AxumRequest, next: Next| {
                let shipper = shipper_clone.clone();
                async move {
                    let connect_info = req.extensions().get::<ConnectInfo<SocketAddr>>().cloned();
                    shipper_layer(shipper, connect_info, req, next).await
                }
            }));
        }

        #[cfg(feature = "recorder")]
        if let Some(ref recorder_config) = config.observability.recorder {
            if recorder_config.enabled {
                use axum::extract::ConnectInfo;
                use axum::extract::Request as AxumRequest;
                use axum::middleware::{from_fn, Next};
                use std::net::SocketAddr;
                use std::sync::Arc;

                match mockforge_recorder::RecorderDatabase::new(&recorder_config.database_path)
                    .await
                {
                    Ok(db) => {
                        // Attach the cloud captures forwarder when running
                        // on a hosted mock (#553, supersedes #234 part 2).
                        // The forwarder POSTs each capture to the registry
                        // ingest endpoint as it lands, treating cloud
                        // Postgres as the durable source-of-truth. On
                        // local / self-hosted runs the env vars are absent
                        // and the handle is a no-op.
                        let cloud_sync = mockforge_recorder::cloud_sync::from_env();
                        if cloud_sync.is_active() {
                            println!("✅ Recorder capture forwarder enabled — captures will forward to MockForge Cloud");
                        }
                        let recorder = Arc::new(
                            mockforge_recorder::Recorder::new(db).with_cloud_sync(cloud_sync),
                        );

                        // Wire the recording middleware so HTTP requests actually
                        // populate the recorder's database. Without this layer
                        // the API mounts but `/api/recorder/requests` always
                        // returns an empty list.
                        let recorder_for_layer = recorder.clone();
                        http_app = http_app.layer(from_fn(move |req: AxumRequest, next: Next| {
                            let recorder = recorder_for_layer.clone();
                            async move {
                                let connect_info =
                                    req.extensions().get::<ConnectInfo<SocketAddr>>().cloned();
                                match connect_info {
                                    Some(ci) => {
                                        mockforge_recorder::recording_middleware(
                                            recorder, ci, req, next,
                                        )
                                        .await
                                    }
                                    None => next.run(req).await,
                                }
                            }
                        }));

                        let recorder_router = mockforge_recorder::create_api_router(recorder, None);
                        http_app = http_app
                            .merge(mockforge_http::management_auth::protect(recorder_router));
                        println!(
                            "✅ Recorder API available at /api/recorder/* (DB: {})",
                            recorder_config.database_path
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Recorder DB init failed; /api/recorder routes will not be mounted: {}",
                            e
                        );
                    }
                }
            }
        }

        // Store chaos_api_state for passing to admin server (Phase 3)
        #[cfg(feature = "chaos")]
        #[cfg(feature = "admin")]
        let chaos_api_state_for_admin = Some(chaos_api_state.clone());
        #[cfg(not(feature = "chaos"))]
        #[cfg(feature = "admin")]
        let chaos_api_state_for_admin = None;

        // Integrate chaos middleware if chaos is enabled
        #[cfg(feature = "chaos")]
        if chaos_config.enabled {
            use axum::middleware::from_fn;
            use mockforge_chaos::middleware::{chaos_middleware_with_state, ChaosMiddleware};
            use std::sync::{Arc, OnceLock};

            // Create chaos middleware with shared config for hot-reload support
            // Pass the shared config Arc from chaos_api_state
            let chaos_middleware_instance =
                Arc::new(ChaosMiddleware::new(chaos_config_arc.clone(), latency_tracker));

            // Initialize middleware injectors from actual config (async, but we spawn it)
            let middleware_init = chaos_middleware_instance.clone();
            tokio::spawn(async move {
                middleware_init.init_from_config().await;
            });

            // Store the middleware in a static OnceLock to avoid Send issues with closures
            // This middleware will record latencies for the latency graph
            static CHAOS_MIDDLEWARE: OnceLock<Arc<ChaosMiddleware>> = OnceLock::new();
            let _ = CHAOS_MIDDLEWARE.set(chaos_middleware_instance.clone());

            // Use a closure that accesses the static - this is Send-safe because
            // the static is accessed inside the async block, not captured in the closure.
            // The RNG used by the middleware is thread-local and created fresh each time,
            // so it's safe even though the compiler can't prove it statically.
            // SAFETY: rand::rng() uses thread-local storage, so each thread gets its own RNG instance.
            // The RNG is created fresh on each call and never sent across threads, so this is Send-safe.
            // We use a wrapper to assert Send safety for the future.
            struct SendSafeWrapper<F>(F);
            unsafe impl<F> Send for SendSafeWrapper<F> {}
            impl<F: std::future::Future<Output = axum::response::Response>> std::future::Future
                for SendSafeWrapper<F>
            {
                type Output = axum::response::Response;
                fn poll(
                    self: std::pin::Pin<&mut Self>,
                    cx: &mut std::task::Context<'_>,
                ) -> std::task::Poll<Self::Output> {
                    unsafe {
                        std::pin::Pin::new_unchecked(&mut self.get_unchecked_mut().0).poll(cx)
                    }
                }
            }

            http_app = http_app.layer(from_fn(
                |req: axum::extract::Request, next: axum::middleware::Next| {
                    SendSafeWrapper(async move {
                        if let Some(state) = CHAOS_MIDDLEWARE.get() {
                            chaos_middleware_with_state(state.clone(), req, next).await
                        } else {
                            // Chaos middleware not initialized, pass through
                            next.run(req).await
                        }
                    })
                },
            ));
            println!("✅ Chaos middleware integrated - latency recording enabled");
        }

        // Layer the HTTP metrics middleware as the outermost wrapper so every
        // response — including chaos-mutated ones — bumps the rate-counter
        // snapshot the dashboard's TPS / RPS200 sampler reads from. Without
        // this layer those gauges stay flat at 0 even under heavy traffic
        // (issue #79: `record_response` was wired but never on the request
        // path).
        {
            use axum::middleware::from_fn;
            http_app = http_app.layer(from_fn(mockforge_http::collect_http_metrics));
        }

        // Layer the resilience middleware (#468 Phase 2). Cheap when the
        // managers are disabled (the default) — every request shortcuts
        // through `allow_request` / `try_acquire` without taking either
        // lock for long. When the operator turns the patterns on (planned
        // CLI wiring), this layer is where each request's outcome gets
        // attributed back to the per-endpoint circuit breaker.
        #[cfg(feature = "chaos")]
        {
            use axum::middleware::from_fn_with_state;
            http_app = http_app.layer(from_fn_with_state(
                resilience_mw_state.clone(),
                mockforge_chaos::resilience_middleware,
            ));
        }

        #[cfg(feature = "chaos")]
        #[cfg(feature = "admin")]
        let resilience_api_state = Some(resilience_api_state);
        #[cfg(not(feature = "chaos"))]
        #[cfg(feature = "admin")]
        let resilience_api_state = None;

        // Outermost, after every router is merged: every control-plane request,
        // read or write, needs the management credential (#1011, #1085).
        let http_bind_ip = mockforge_http::resolve_bind_ip(&config.http.host);
        let control_plane_policy = {
            use mockforge_http::management_auth::{AdminCredential, ControlPlanePolicy};
            let admin = match (&config.admin.username, &config.admin.password) {
                (Some(user), Some(pass)) => AdminCredential::new(user.clone(), pass.clone()),
                _ => None,
            };
            ControlPlanePolicy::from_env(http_bind_ip, admin).map_err(|e| e.to_string())?
        };
        if control_plane_policy.is_locked() {
            println!(
                "🔒 Control plane (/__mockforge/*, /api/chaos, ...) is locked on the HTTP port: \
                 set MOCKFORGE_MANAGEMENT_TOKEN (32+ characters) to use it"
            );
        } else if control_plane_policy.is_unauthenticated() {
            tracing::warn!(
                "MOCKFORGE_INSECURE_MANAGEMENT is set: the control plane on {} needs no \
                 credential (loopback only)",
                http_bind_ip
            );
        }
        let http_app = mockforge_http::management_auth::install(http_app, control_plane_policy);

        // The provider is told of every request once the mock has answered
        // it, so that an event a request fires follows that answer. The
        // exchange log stays the outermost layer.
        let http_app = match &webhooks {
            Some(provider) => {
                use axum::extract::Request as AxumRequest;
                use axum::middleware::{from_fn, Next};
                let provider = provider.clone();
                http_app.layer(from_fn(move |req: AxumRequest, next: Next| {
                    let provider = provider.clone();
                    async move { mockforge_http::webhooks::watch(provider, req, next).await }
                }))
            }
            None => http_app,
        };
        // The exchange log is the outermost layer, after every other: it
        // writes down a request whoever answered it, the mock's API, its
        // management API, or no route at all.
        let http_app = match exchange_log {
            Some(log) => {
                use axum::extract::Request as AxumRequest;
                use axum::middleware::{from_fn, Next};
                http_app.layer(from_fn(move |req: AxumRequest, next: Next| {
                    let log = log.clone();
                    async move { mockforge_http::exchange_log::record(log, req, next).await }
                }))
            }
            None => http_app,
        };
        // A tool that is an operation of the mock's own API asks the app as it is
        // now, exchange log and all, as a request arriving would.
        if let Some(tools) = &mcp_tools {
            let _ = tools.set(http_app.clone());
        }

        #[cfg(feature = "chaos")]
        let chaos_listener_cfg = if chaos_config.enabled
            && chaos_config
                .fault_injection
                .as_ref()
                .map(|f| {
                    f.enabled
                        && f.connection_errors
                        && !matches!(
                            f.connection_error_kind,
                            mockforge_chaos::ConnectionErrorKind::Http503
                        )
                })
                .unwrap_or(false)
        {
            Some(chaos_config_arc.clone())
        } else {
            None
        };
        #[cfg(not(feature = "chaos"))]
        let chaos_listener_cfg = None;

        #[cfg(feature = "admin")]
        {
            (
                http_app,
                chaos_api_state_for_admin,
                resilience_api_state,
                mockai,
                overrides,
                chaos_listener_cfg,
                webhooks,
            )
        }
        #[cfg(not(feature = "admin"))]
        {
            #[cfg(feature = "chaos")]
            let _ = &resilience_api_state;
            (http_app, chaos_listener_cfg)
        }
    };
    #[cfg(all(feature = "http", feature = "admin"))]
    let (
        http_app,
        chaos_api_state_for_admin,
        resilience_api_state,
        mockai,
        overrides,
        chaos_listener_cfg,
        webhooks,
    ) = http_setup;
    #[cfg(all(feature = "http", not(feature = "admin")))]
    let (http_app, chaos_listener_cfg) = http_setup;
    // Same resolution the control-plane policy used above.
    let http_bind_ip = mockforge_http::resolve_bind_ip(&config.http.host);

    // Note: OData URI rewrite is applied at the service level in serve_router_with_tls()

    #[cfg(feature = "http")]
    println!(
        "✅ HTTP server configured with health checks at http://localhost:{}/health (live, ready, startup)",
        config.http.port
    );
    if !config.routes.is_empty() {
        println!("✅ Loaded {} custom routes", config.routes.len());
    }
    #[cfg(feature = "ws")]
    println!("✅ WebSocket server configured at ws://localhost:{}/ws", config.websocket.port);
    #[cfg(feature = "grpc")]
    println!("✅ gRPC server configured at localhost:{}", config.grpc.port);
    if config.admin.enabled {
        println!("✅ Admin UI configured at http://localhost:{}", config.admin.port);
    }

    println!("💡 Press Ctrl+C to stop");

    // Serve the GLOBAL metrics registry — the same instance the HTTP/drift/
    // coverage middleware, the system-metrics collector, and the protocol
    // updaters below all record into. A fresh `MetricsRegistry::new()` here
    // would export an empty registry while real metrics went to the global
    // one (#743).
    let metrics_registry = mockforge_observability::get_global_registry_arc();

    // Start system metrics collector if Prometheus is enabled
    if config.observability.prometheus.enabled {
        use mockforge_observability::{get_global_registry, SystemMetricsConfig};
        let system_metrics_config = SystemMetricsConfig {
            enabled: true,
            interval_seconds: 15,
        };
        mockforge_observability::system_metrics::start_with_config(
            get_global_registry(),
            system_metrics_config,
        );
        println!("📈 System metrics collector started (interval: 15s)");

        // Export async-protocol broker metrics to Prometheus by periodically
        // snapshotting each running broker's internal counters into the global
        // registry's gauges (#684). Each broker exposes Arc-internal atomics, so
        // a 5s snapshot is cheap and lock-light.
        #[cfg(feature = "kafka")]
        if let Some(broker) = kafka_broker.as_ref() {
            let m = Arc::clone(broker.metrics());
            tokio::spawn(async move {
                let reg = get_global_registry();
                let mut ticker = tokio::time::interval(Duration::from_secs(5));
                loop {
                    ticker.tick().await;
                    let s = m.snapshot();
                    reg.kafka_connections_active.set(s.connections_active as i64);
                    reg.kafka_messages_produced_total.set(s.messages_produced_total as i64);
                    reg.kafka_messages_consumed_total.set(s.messages_consumed_total as i64);
                    reg.kafka_topics_total
                        .set(s.topics_created_total.saturating_sub(s.topics_deleted_total) as i64);
                    reg.kafka_partitions_total.set(s.partitions_total as i64);
                    reg.kafka_consumer_groups_total.set(s.consumer_groups_total as i64);
                    reg.kafka_errors_total.set(s.errors_total as i64);
                }
            });
        }

        #[cfg(feature = "amqp")]
        if let Some(broker) = amqp_broker.as_ref() {
            let m = broker.metrics();
            tokio::spawn(async move {
                let reg = get_global_registry();
                let mut ticker = tokio::time::interval(Duration::from_secs(5));
                loop {
                    ticker.tick().await;
                    let s = m.snapshot();
                    reg.amqp_connections_active.set(s.connections_active as i64);
                    reg.amqp_channels_active.set(s.channels_active as i64);
                    reg.amqp_messages_published_total.set(s.messages_published_total as i64);
                    reg.amqp_messages_consumed_total.set(s.messages_consumed_total as i64);
                    reg.amqp_messages_acked_total.set(s.messages_acked_total as i64);
                    reg.amqp_queues_total.set(s.queues_total as i64);
                    reg.amqp_exchanges_total.set(s.exchanges_total as i64);
                    reg.amqp_bindings_total.set(s.bindings_total as i64);
                    reg.amqp_errors_total.set(s.errors_total as i64);
                }
            });
        }

        #[cfg(feature = "mqtt")]
        if let Some(m) = mqtt_metrics.clone() {
            tokio::spawn(async move {
                let reg = get_global_registry();
                let mut ticker = tokio::time::interval(Duration::from_secs(5));
                loop {
                    ticker.tick().await;
                    let s = m.snapshot();
                    reg.mqtt_connections_active.set(s.connections_active as i64);
                    reg.mqtt_topics_active.set(s.topics_total as i64);
                    reg.mqtt_subscriptions_active.set(s.subscriptions_active as i64);
                    reg.mqtt_retained_messages.set(s.retained_messages_total as i64);
                }
            });
        }
    }

    // Create a cancellation token for graceful shutdown
    use tokio_util::sync::CancellationToken;
    let shutdown_token = CancellationToken::new();

    #[cfg(feature = "http")]
    {
        // Set up graceful shutdown integration with health manager
        let health_manager_for_shutdown = health_manager.clone();
        let shutdown_token_for_health = shutdown_token.clone();
        tokio::spawn(async move {
            shutdown_token_for_health.cancelled().await;
            health_manager_for_shutdown.trigger_shutdown().await;
        });
    }

    #[cfg(feature = "http")]
    let (http_handle, https_handle) = {
        // Start HTTP server
        let http_port = config.http.port;

        // Build TLS config: CLI flags take precedence over config file
        let mut http_tls_config = config.http.tls.clone();

        // Override with CLI flags if provided
        if serve_args.tls_enabled || serve_args.https_port.is_some() {
            http_tls_config = Some(mockforge_core::config::HttpTlsConfig {
                enabled: true,
                cert_file: serve_args
                    .tls_cert
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| {
                        http_tls_config.as_ref().map(|t| t.cert_file.clone()).unwrap_or_default()
                    }),
                key_file: serve_args
                    .tls_key
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| {
                        http_tls_config.as_ref().map(|t| t.key_file.clone()).unwrap_or_default()
                    }),
                ca_file: serve_args
                    .tls_ca
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .or_else(|| http_tls_config.as_ref().and_then(|t| t.ca_file.clone())),
                min_version: serve_args.tls_min_version.clone(),
                cipher_suites: http_tls_config
                    .as_ref()
                    .map(|t| t.cipher_suites.clone())
                    .unwrap_or_default(),
                require_client_cert: serve_args.mtls == "required",
                mtls_mode: serve_args.mtls.clone(),
            });
        } else if let Some(ref mut tls) = http_tls_config {
            // Update mtls_mode from CLI if provided, even if TLS wasn't enabled via CLI
            if serve_args.mtls != "off" {
                tls.mtls_mode = serve_args.mtls.clone();
                if serve_args.mtls == "required" {
                    tls.require_client_cert = true;
                }
            }
        }

        let http_tls_config_final = http_tls_config.clone();
        let http_shutdown = shutdown_token.clone();
        let (http_bound_tx, http_bound_rx) = tokio::sync::oneshot::channel::<u16>();
        let http_tls_for_log = http_tls_config_final.clone();
        tokio::spawn(async move {
            if let Ok(actual_port) = http_bound_rx.await {
                match http_tls_for_log.as_ref() {
                    Some(tls) if tls.enabled => {
                        println!("🔒 HTTPS server listening on https://localhost:{}", actual_port);
                    }
                    _ => {
                        println!("📡 HTTP server listening on http://localhost:{}", actual_port);
                    }
                }
            }
        });
        // If chaos is enabled AND uses TCP-level connection errors, wrap the HTTP
        // listener so RST / FIN faults are surfaced before axum/hyper see the socket.
        // For HTTP-503 mode (or chaos disabled), use the plain serve path so existing
        // `ConnectInfo<SocketAddr>` handlers keep working.
        // Dual HTTP+HTTPS mode: when --https-port is set, the HTTP listener on
        // --http-port is forced to plain HTTP and a second TLS listener is
        // spawned on --https-port. Mirrors how nginx/apache let you serve the
        // same routes on 80 and 443 simultaneously.
        let dual_https_port = serve_args.https_port;
        let plain_http_tls_config = if dual_https_port.is_some() {
            None
        } else {
            http_tls_config_final.clone()
        };
        // Clones for the parallel HTTPS listener (taken before the HTTP spawn
        // moves the originals). `Router` and `Option<Arc<RwLock<ChaosConfig>>>`
        // are both cheap to clone.
        let http_app_clone_for_dual = http_app.clone();
        let chaos_listener_cfg_for_dual = chaos_listener_cfg.clone();
        let http_handle = tokio::spawn(async move {
            mockforge_http::serve_router_with_tls_notify_chaos_shutdown_on(
                http_bind_ip,
                http_port,
                http_app,
                plain_http_tls_config,
                Some(http_bound_tx),
                chaos_listener_cfg,
                http_shutdown.cancelled_owned(),
            )
            .await
            .map_err(|e| format!("HTTP server error: {}", e))
        });

        // Spawn the parallel HTTPS listener on --https-port if requested.
        // Reuses the same router (cloned) and the TLS config built above.
        let https_handle = if let Some(https_port) = dual_https_port {
            // --https-port also constructs the enabled certificate configuration
            // above, while the primary listener stays plain HTTP in dual mode.
            let https_tls = http_tls_config_final.clone();
            let https_app = http_app_clone_for_dual.clone();
            let https_shutdown = shutdown_token.clone();
            let chaos_listener_cfg_https = chaos_listener_cfg_for_dual.clone();
            Some(tokio::spawn(async move {
                println!("🔒 HTTPS server listening on https://localhost:{}", https_port);
                mockforge_http::serve_router_with_tls_notify_chaos_shutdown_on(
                    http_bind_ip,
                    https_port,
                    https_app,
                    https_tls,
                    None,
                    chaos_listener_cfg_https,
                    https_shutdown.cancelled_owned(),
                )
                .await
                .map_err(|e| format!("HTTPS server error: {}", e))
            }))
        } else {
            None
        };

        (http_handle, https_handle)
    };
    #[cfg(not(feature = "http"))]
    let http_handle = {
        let shutdown = shutdown_token.clone();
        tokio::spawn(async move {
            shutdown.cancelled().await;
            Ok::<(), String>(())
        })
    };
    #[cfg(not(feature = "http"))]
    let https_handle: Option<tokio::task::JoinHandle<Result<(), String>>> = None;
    #[cfg(feature = "tunnel")]
    let http_port = config.http.port;

    // Start WebSocket server
    let ws_handle: tokio::task::JoinHandle<Result<(), String>> = {
        #[cfg(feature = "ws")]
        {
            let ws_port = config.websocket.port;
            let ws_host = config.websocket.host.clone();
            let ws_shutdown = shutdown_token.clone();
            // The WS handler reads MOCKFORGE_WS_REPLAY_FILE at connection time
            // to decide between replay mode and echo mode. Config is the
            // source of truth — whether it was set by --ws-replay-file, a
            // YAML file, or the env var itself, push the final value back
            // into the env so the handler sees it. Without this, the CLI
            // flag was silently ignored (it wrote to config but the handler
            // only consulted the env var).
            if let Some(path) = &config.websocket.replay_file {
                std::env::set_var("MOCKFORGE_WS_REPLAY_FILE", path);
            }
            tokio::spawn(async move {
                // The host as it was set, an IPv6 one in brackets. The ws crate logs
                // the address it binds.
                println!(
                    "🔌 WebSocket server listening on ws://{}",
                    crate::progress::format_bind_address(&ws_host, ws_port)
                );
                tokio::select! {
                    result = mockforge_ws::start_with_latency_and_host(ws_port, &ws_host, None) => {
                        result.map_err(|e| format!("WebSocket server error: {}", e))
                    }
                    _ = ws_shutdown.cancelled() => {
                        Ok(())
                    }
                }
            })
        }
        #[cfg(not(feature = "ws"))]
        {
            let shutdown = shutdown_token.clone();
            tokio::spawn(async move {
                shutdown.cancelled().await;
                Ok(())
            })
        }
    };

    // Start gRPC server (only if enabled and port is not 0)
    let grpc_handle: tokio::task::JoinHandle<Result<(), String>> = {
        #[cfg(feature = "grpc")]
        {
            let grpc_port = config.grpc.port;
            let grpc_enabled = config.grpc.enabled;
            let grpc_shutdown = shutdown_token.clone();
            if grpc_enabled && grpc_port != 0 {
                // What the `grpc` section of the file says, and the address it names.
                // The server used to take the default configuration and to
                // listen on every interface whatever the host was.
                let grpc_config = mockforge_grpc::DynamicGrpcConfig::from_config(&config.grpc);
                let grpc_bind_addr = SocketAddr::new(
                    mockforge_core::server_utils::resolve_bind_ip("gRPC", &config.grpc.host),
                    grpc_port,
                );
                tokio::spawn(async move {
                    println!("⚡ gRPC server listening on {}", grpc_bind_addr);
                    if let Some(ref target) = grpc_config.passthrough {
                        println!("⚡ gRPC calls to methods that are not mocked go to {}", target);
                    }
                    let listener = TcpListener::bind(grpc_bind_addr).await.map_err(|e| {
                        format!("Failed to bind gRPC server to {}: {}", grpc_bind_addr, e)
                    })?;
                    tokio::select! {
                        result = mockforge_grpc::start_with_listener(listener, None, grpc_config) => {
                            result.map_err(|e| format!("gRPC server error: {}", e))
                        }
                        _ = grpc_shutdown.cancelled() => {
                            Ok(())
                        }
                    }
                })
            } else {
                tracing::debug!(
                    "gRPC server disabled (enabled: {}, port: {})",
                    grpc_enabled,
                    grpc_port
                );
                tokio::spawn(async move {
                    grpc_shutdown.cancelled().await;
                    Ok(())
                })
            }
        }
        #[cfg(not(feature = "grpc"))]
        {
            let shutdown = shutdown_token.clone();
            tokio::spawn(async move {
                shutdown.cancelled().await;
                Ok(())
            })
        }
    };

    #[cfg(feature = "smtp")]
    let _smtp_handle = if let Some(ref smtp_registry) = smtp_registry {
        let smtp_config = config.smtp.clone();
        let smtp_shutdown = shutdown_token.clone();

        // Convert core SmtpConfig to mockforge_smtp::SmtpConfig
        let server_config = mockforge_smtp::SmtpConfig {
            port: smtp_config.port,
            host: smtp_config.host.clone(),
            hostname: smtp_config.hostname.clone(),
            fixtures_dir: smtp_config.fixtures_dir.clone(),
            timeout_secs: smtp_config.timeout_secs,
            max_connections: smtp_config.max_connections,
            enable_mailbox: smtp_config.enable_mailbox,
            max_mailbox_messages: smtp_config.max_mailbox_messages,
            enable_starttls: smtp_config.enable_starttls,
            tls_cert_path: smtp_config.tls_cert_path.clone(),
            tls_key_path: smtp_config.tls_key_path.clone(),
            // Use the mock-SMTP crate default for the DATA size cap (#754);
            // the core protocol config doesn't surface this field.
            ..Default::default()
        };

        // Downcast the registry with proper error handling
        let smtp_reg = match smtp_registry.clone().downcast::<mockforge_smtp::SmtpSpecRegistry>() {
            Ok(reg) => reg,
            Err(_) => {
                use crate::progress::{CliError, ExitCode};
                CliError::new(
                    "SMTP registry type mismatch - failed to downcast registry".to_string(),
                    ExitCode::ConfigurationError,
                )
                .with_suggestion(
                    "Ensure SMTP registry is properly configured and initialized".to_string(),
                )
                .display_and_exit();
            }
        };

        Some(tokio::spawn(async move {
            println!("📧 SMTP server listening on {}:{}", smtp_config.host, smtp_config.port);

            tokio::select! {
                result = async {
                    let server = mockforge_smtp::SmtpServer::new(server_config, smtp_reg)?;
                    server.start().await
                } => {
                    result.map_err(|e| format!("SMTP server error: {}", e))
                }
                _ = smtp_shutdown.cancelled() => {
                    println!("🛑 Shutting down SMTP server...");
                    Ok(())
                }
            }
        }))
    } else {
        None
    };

    #[cfg(feature = "mqtt")]
    let _mqtt_handle = if let (Some(session_manager), Some(metrics)) =
        (mqtt_session_manager.as_ref(), mqtt_metrics.as_ref())
    {
        let mqtt_config = config.mqtt.clone();
        let mqtt_shutdown = shutdown_token.clone();
        let session_manager = Arc::clone(session_manager);
        let metrics = Arc::clone(metrics);

        // Convert core MqttConfig to mockforge_mqtt::MqttConfig
        let broker_config = mockforge_mqtt::broker::MqttConfig {
            port: mqtt_config.port,
            host: mqtt_config.host.clone(),
            max_connections: mqtt_config.max_connections,
            max_packet_size: mqtt_config.max_packet_size,
            keep_alive_secs: mqtt_config.keep_alive_secs,
            version: mockforge_mqtt::broker::MqttVersion::default(),
            // TLS defaults (not yet exposed in core config)
            tls_enabled: false,
            tls_port: 8883,
            tls_cert_path: None,
            tls_key_path: None,
            tls_ca_path: None,
            tls_client_auth: false,
        };

        Some(tokio::spawn(async move {
            use mockforge_mqtt::start_mqtt_server_with_session_manager;

            println!("📡 MQTT broker listening on {}:{}", mqtt_config.host, mqtt_config.port);

            // Start the listener on the SHARED session manager so the admin API
            // sees the same clients/topics this listener serves.
            tokio::select! {
                result = start_mqtt_server_with_session_manager(session_manager, metrics, broker_config) => {
                    result.map_err(|e| format!("MQTT server error: {:?}", e))
                }
                _ = mqtt_shutdown.cancelled() => {
                    println!("🛑 Shutting down MQTT broker...");
                    Ok(())
                }
            }
        }))
    } else {
        None
    };
    #[cfg(not(feature = "mqtt"))]
    let _mqtt_handle: Option<tokio::task::JoinHandle<Result<(), String>>> = None;

    // Auto-start tunnel if deceptive deploy is enabled with auto_tunnel
    #[cfg(feature = "tunnel")]
    let _tunnel_handle = if config.deceptive_deploy.enabled && config.deceptive_deploy.auto_tunnel {
        use mockforge_tunnel::{TunnelConfig, TunnelManager, TunnelProvider};

        use tokio::time::{sleep, Duration};

        let local_url = format!("http://localhost:{}", http_port);
        let deploy_config = config.deceptive_deploy.clone();
        let tunnel_shutdown = shutdown_token.clone();

        Some(tokio::spawn(async move {
            // Wait a bit for the server to be ready
            sleep(Duration::from_secs(2)).await;

            let provider = TunnelProvider::SelfHosted; // Default to self-hosted
            let mut tunnel_config = TunnelConfig::new(&local_url).with_provider(provider);

            // Use custom domain if specified
            if let Some(domain) = deploy_config.custom_domain {
                tunnel_config.custom_domain = Some(domain);
            }

            // Get tunnel server URL from environment or use default
            if let Ok(server_url) = std::env::var("MOCKFORGE_TUNNEL_SERVER_URL") {
                tunnel_config.server_url = Some(server_url);
            }

            // Get auth token from environment if available
            if let Ok(auth_token) = std::env::var("MOCKFORGE_TUNNEL_AUTH_TOKEN") {
                tunnel_config.auth_token = Some(auth_token);
            }

            match TunnelManager::new(&tunnel_config) {
                Ok(manager) => {
                    println!("🌐 Starting tunnel for deceptive deploy...");
                    match manager.create_tunnel(&tunnel_config).await {
                        Ok(status) => {
                            println!("✅ Tunnel created successfully!");
                            println!("   Public URL: {}", status.public_url);
                            println!("   Tunnel ID: {}", status.tunnel_id);
                            println!(
                                "💡 Your mock API is now accessible at: {}",
                                status.public_url
                            );

                            // Update deployment metadata with tunnel URL
                            let metadata_path = Path::new(".mockforge/deployment.json");
                            if metadata_path.exists() {
                                if let Ok(metadata_content) = std::fs::read_to_string(metadata_path)
                                {
                                    if let Ok(mut metadata) =
                                        serde_json::from_str::<serde_json::Value>(&metadata_content)
                                    {
                                        metadata["tunnel_url"] =
                                            serde_json::Value::String(status.public_url.clone());
                                        if let Ok(updated_json) =
                                            serde_json::to_string_pretty(&metadata)
                                        {
                                            if let Err(e) =
                                                std::fs::write(metadata_path, updated_json)
                                            {
                                                tracing::warn!("Failed to update deployment metadata with tunnel URL: {}", e);
                                            } else {
                                                tracing::info!("Updated deployment metadata with tunnel URL: {}", status.public_url);
                                            }
                                        }
                                    }
                                }
                            }

                            // Wait for shutdown signal
                            tokio::select! {
                                _ = tunnel_shutdown.cancelled() => {
                                    println!("🛑 Stopping tunnel...");
                                    if let Err(e) = manager.stop_tunnel().await {
                                        eprintln!("⚠️  Warning: Failed to stop tunnel: {}", e);
                                    }
                                    Ok::<(), anyhow::Error>(())
                                }
                            }
                        }
                        Err(e) => {
                            eprintln!("⚠️  Warning: Failed to create tunnel: {}", e);
                            eprintln!("💡 You can start a tunnel manually with: mockforge tunnel start --local-url {}", local_url);
                            Ok(())
                        }
                    }
                }
                Err(e) => {
                    eprintln!("⚠️  Warning: Failed to initialize tunnel manager: {}", e);
                    eprintln!("💡 You can start a tunnel manually with: mockforge tunnel start --local-url {}", local_url);
                    Ok(())
                }
            }
        }))
    } else {
        None
    };

    // Start Kafka broker (if enabled). Reuses the `kafka_broker` Arc built
    // earlier so the listener and the HTTP admin API share one broker.
    #[cfg(feature = "kafka")]
    let _kafka_handle = if let Some(ref broker) = kafka_broker {
        let kafka_config = config.kafka.clone();
        let kafka_shutdown = shutdown_token.clone();
        let broker = Arc::clone(broker);

        Some(tokio::spawn(async move {
            println!("📨 Kafka broker listening on {}:{}", kafka_config.host, kafka_config.port);

            // The returned JoinHandle is never awaited, so a silent Err would
            // vanish — surface failures through tracing before returning them.
            let result: Result<(), String> = tokio::select! {
                result = broker.start() => {
                    result.map_err(|e| format!("Kafka broker error: {:?}", e))
                }
                _ = kafka_shutdown.cancelled() => {
                    println!("🛑 Shutting down Kafka broker...");
                    Ok(())
                }
            };

            if let Err(msg) = &result {
                tracing::error!("{}", msg);
            }
            result
        }))
    } else {
        None
    };
    #[cfg(not(feature = "kafka"))]
    let _kafka_handle: Option<tokio::task::JoinHandle<Result<(), String>>> = None;

    // Start AMQP broker (if enabled). Reuses the `amqp_broker` Arc built
    // earlier so the listener and the HTTP admin API share one broker.
    #[cfg(feature = "amqp")]
    let _amqp_handle = if let Some(ref broker) = amqp_broker {
        let amqp_config = config.amqp.clone();
        let amqp_shutdown = shutdown_token.clone();
        let broker = Arc::clone(broker);

        Some(tokio::spawn(async move {
            println!("🐰 AMQP broker listening on {}:{}", amqp_config.host, amqp_config.port);

            // Load fixtures if configured
            if let Some(ref fixtures_dir) = amqp_config.fixtures_dir {
                if fixtures_dir.exists() {
                    println!("   Loading AMQP fixtures from {:?}", fixtures_dir);
                }
            }

            tokio::select! {
                result = broker.start() => {
                    result.map_err(|e| format!("AMQP broker error: {:?}", e))
                }
                _ = amqp_shutdown.cancelled() => {
                    println!("🛑 Shutting down AMQP broker...");
                    Ok(())
                }
            }
        }))
    } else {
        None
    };
    #[cfg(not(feature = "amqp"))]
    let _amqp_handle: Option<tokio::task::JoinHandle<Result<(), String>>> = None;

    // Start TCP server (if enabled)
    #[cfg(feature = "tcp")]
    let _tcp_handle = if config.tcp.enabled {
        use mockforge_tcp::{TcpConfig as TcpServerConfig, TcpServer, TcpSpecRegistry};
        use std::sync::Arc;

        let tcp_config = config.tcp.clone();
        let tcp_shutdown = shutdown_token.clone();

        // Convert core TcpConfig to mockforge_tcp::TcpConfig
        let server_config = TcpServerConfig {
            port: tcp_config.port,
            host: tcp_config.host.clone(),
            max_connections: tcp_config.max_connections,
            timeout_secs: tcp_config.timeout_secs,
            fixtures_dir: tcp_config.fixtures_dir.clone(),
            echo_mode: tcp_config.echo_mode,
            enable_tls: tcp_config.enable_tls,
            tls_cert_path: tcp_config.tls_cert_path.clone(),
            tls_key_path: tcp_config.tls_key_path.clone(),
            read_buffer_size: 8192, // Default buffer sizes
            write_buffer_size: 8192,
            delimiter: None, // Stream mode by default
            // Round 36 — `mockforge-tcp::TcpConfig` gained
            // `max_message_bytes` in a separate landing; mirror the
            // 1 MiB default so this struct literal compiles. The CLI
            // doesn't expose a flag for this yet; users who want a
            // different cap can set it in YAML config.
            max_message_bytes: 1_048_576,
        };

        Some(tokio::spawn(async move {
            let mut registry = TcpSpecRegistry::new();

            // Load fixtures if configured
            if let Some(ref fixtures_dir) = server_config.fixtures_dir {
                if fixtures_dir.exists() {
                    if let Err(e) = registry.load_fixtures(fixtures_dir) {
                        eprintln!(
                            "⚠️  Warning: Failed to load TCP fixtures from {:?}: {}",
                            fixtures_dir, e
                        );
                    } else {
                        println!("   Loaded TCP fixtures from {:?}", fixtures_dir);
                    }
                }
            }

            let registry_arc = Arc::new(registry);

            println!("🔌 TCP server listening on {}:{}", server_config.host, server_config.port);

            match TcpServer::new(server_config, registry_arc) {
                Ok(server) => {
                    tokio::select! {
                        result = server.start() => {
                            result.map_err(|e| format!("TCP server error: {}", e))
                        }
                        _ = tcp_shutdown.cancelled() => {
                            println!("🛑 Shutting down TCP server...");
                            Ok(())
                        }
                    }
                }
                Err(e) => Err(format!("Failed to initialize TCP server: {}", e)),
            }
        }))
    } else {
        None
    };
    #[cfg(not(feature = "tcp"))]
    let _tcp_handle: Option<tokio::task::JoinHandle<Result<(), String>>> = None;

    #[cfg(feature = "admin")]
    let admin_handle = {
        // Create latency injector if latency is enabled (for hot-reload support)
        use mockforge_foundation::latency::{FaultConfig, LatencyInjector};
        use tokio::sync::RwLock;

        let latency_injector_for_admin = if config.core.latency_enabled {
            let latency_profile = config.core.default_latency.clone();
            // Create a basic fault config (can be enhanced later)
            let fault_config = FaultConfig::default();
            Some(Arc::new(RwLock::new(LatencyInjector::new(latency_profile, fault_config))))
        } else {
            None
        };

        // Create recorder instance if configured
        #[cfg(feature = "recorder")]
        let recorder_for_admin: Option<Arc<mockforge_recorder::Recorder>> =
            if let Some(ref recorder_config) = config.observability.recorder {
                if recorder_config.enabled {
                    match mockforge_recorder::RecorderDatabase::new(&recorder_config.database_path)
                        .await
                    {
                        Ok(db) => {
                            tracing::info!(
                                "Admin: recorder initialized from {}",
                                recorder_config.database_path
                            );
                            Some(Arc::new(mockforge_recorder::Recorder::new(db)))
                        }
                        Err(e) => {
                            tracing::warn!("Admin: failed to initialize recorder database: {}", e);
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };

        #[cfg(not(feature = "recorder"))]
        let recorder_for_admin = None;

        // Create VBR engine with in-memory backend (lightweight, no disk side-effects)
        #[cfg(feature = "vbr")]
        let vbr_engine_for_admin: Option<Arc<mockforge_vbr::VbrEngine>> = {
            let vbr_config = mockforge_vbr::VbrConfig::new()
                .with_storage_backend(mockforge_vbr::StorageBackend::Memory);
            match mockforge_vbr::VbrEngine::new(vbr_config).await {
                Ok(engine) => {
                    tracing::info!("Admin: VBR engine initialized (in-memory)");
                    Some(Arc::new(engine))
                }
                Err(e) => {
                    tracing::warn!("Admin: failed to initialize VBR engine: {}", e);
                    None
                }
            }
        };

        #[cfg(not(feature = "vbr"))]
        let vbr_engine_for_admin = None;

        // Create empty federation instance for admin dashboard
        #[cfg(feature = "federation")]
        let federation_for_admin: Option<Arc<mockforge_federation::Federation>> =
            Some(Arc::new(mockforge_federation::Federation::empty()));

        #[cfg(not(feature = "federation"))]
        let federation_for_admin = None;

        // Clone references for admin server
        let chaos_api_state_for_admin_clone = chaos_api_state_for_admin.clone();
        let latency_injector_for_admin_clone = latency_injector_for_admin.clone();
        let mockai_for_admin = mockai.clone();
        let authoring_behavior_for_admin = config.mockai.intelligent_behavior.clone();
        tracing::debug!(
            configured_endpoint =
                authoring_behavior_for_admin.behavior_model.api_endpoint.is_some(),
            runtime_mockai = mockai.is_some(),
            "Preparing admin authoring settings"
        );
        let continuum_config_for_admin = config.reality_continuum.clone();
        let time_travel_manager_for_admin = time_travel_manager.clone();

        // Start Admin UI server (if enabled)
        let admin_handle = if config.admin.enabled {
            let admin_port = config.admin.port;
            let http_port = config.http.port;
            let ws_port = config.websocket.port;
            let grpc_port = config.grpc.port;
            let prometheus_url = config.admin.prometheus_url.clone();
            let admin_shutdown = shutdown_token.clone();
            // Clone all host values before the async move closure
            let admin_host = config.admin.host.clone();
            let http_host = config.http.host.clone();
            let ws_host = config.websocket.host.clone();
            let grpc_host = config.grpc.host.clone();
            // Clone subsystem references for admin server
            let chaos_state = chaos_api_state_for_admin_clone.clone();
            let latency_injector = latency_injector_for_admin_clone.clone();
            let mockai_ref = mockai_for_admin.clone();
            let continuum_config = continuum_config_for_admin.clone();
            let time_travel_manager_clone = time_travel_manager_for_admin.clone();
            let recorder_clone = recorder_for_admin.clone();
            let federation_clone = federation_for_admin.clone();
            let vbr_engine_clone = vbr_engine_for_admin.clone();
            let (admin_bound_tx, admin_bound_rx) = tokio::sync::oneshot::channel::<u16>();
            let admin_host_for_log = admin_host.clone();
            tokio::spawn(async move {
                if let Ok(actual_port) = admin_bound_rx.await {
                    println!(
                        "🎛️ Admin UI listening on http://{}:{}",
                        admin_host_for_log, actual_port
                    );
                }
            });
            Some(tokio::spawn(async move {
                // Each server's address is worked out as the server itself works it
                // out: an IP address as it is, and `localhost` as `127.0.0.1`, which
                // stopped `serve` here before. `format_bind_address` wraps bare IPv6
                // literals (e.g. `::`) in brackets so SocketAddr parses cleanly —
                // without it, `format!("{host}:{port}")` with host=`::` produces the
                // ambiguous `":::9080"` and fails (this is what blocked Fly 6PN
                // reachability for #468 Phase 3).
                use crate::progress::{format_bind_address, parse_address};
                use mockforge_core::server_utils::{parse_bind_ip, resolve_bind_ip};
                // The admin UI binds an IP address and nothing else: `localhost` is read
                // as `127.0.0.1`, and any other name is refused by the parse below.
                let admin_host = match parse_bind_ip(&admin_host) {
                    Some(ip) => ip.to_string(),
                    None => admin_host.clone(),
                };
                let addr = match parse_address(
                    &format_bind_address(&admin_host, admin_port),
                    "admin UI",
                ) {
                    Ok(addr) => addr,
                    Err(e) => {
                        return Err(format!(
                            "Failed to bind Admin UI to {}:{}: {}",
                            admin_host, admin_port, e.message
                        ))
                    }
                };

                // The addresses the data servers bind. They were read from the host as
                // a socket address, which stopped `serve` for `localhost`.
                let http_addr =
                    Some(SocketAddr::new(resolve_bind_ip("HTTP", &http_host), http_port));
                let ws_addr =
                    Some(SocketAddr::new(resolve_bind_ip("WebSocket", &ws_host), ws_port));
                let grpc_addr =
                    Some(SocketAddr::new(resolve_bind_ip("gRPC", &grpc_host), grpc_port));

                // Initialize continuum engine from config
                let continuum_config = Some(continuum_config);
                let virtual_clock_for_continuum = Some(time_travel_manager_clone.clock());

                tokio::select! {
                    result = mockforge_ui::start_admin_server_notify_with_authoring(
                        addr,
                        http_addr,
                        ws_addr,
                        grpc_addr,
                        None, // graphql_server_addr
                        true, // api_enabled
                        prometheus_url,
                        chaos_state,
                        latency_injector,
                        mockai_ref,
                        continuum_config,
                        virtual_clock_for_continuum,
                        recorder_clone,
                        federation_clone,
                        vbr_engine_clone,
                        resilience_api_state.clone(),
                        Some(overrides.clone()),
                        Some(admin_bound_tx),
                        Some(mockforge_ui::handlers::ai_studio::AiAuthoringDefaults::new(authoring_behavior_for_admin)),
                        // The inbox, for the page of the admin UI that shows it.
                        webhooks,
                    ) => {
                        result.map_err(|e| format!("Admin UI server error: {}", e))
                    }
                    _ = admin_shutdown.cancelled() => {
                        Ok(())
                    }
                }
            }))
        } else {
            None
        };

        admin_handle
    };
    #[cfg(not(feature = "admin"))]
    let admin_handle: Option<tokio::task::JoinHandle<Result<(), String>>> = None;

    // Start Prometheus metrics server (if enabled)
    let metrics_handle = if config.observability.prometheus.enabled {
        let metrics_port = config.observability.prometheus.port;
        let metrics_registry = metrics_registry.clone();
        let metrics_shutdown = shutdown_token.clone();
        Some(tokio::spawn(async move {
            println!(
                "📊 Prometheus metrics server listening on http://0.0.0.0:{}/metrics",
                metrics_port
            );
            let app = prometheus_router(metrics_registry);
            let addr = SocketAddr::from(([0, 0, 0, 0], metrics_port));
            let listener = TcpListener::bind(addr)
                .await
                .map_err(|e| format!("Failed to bind metrics server to {}: {}", addr, e))?;
            tokio::select! {
                result = axum::serve(listener, app) => {
                    result.map_err(|e| format!("Metrics server error: {}", e))
                }
                _ = metrics_shutdown.cancelled() => {
                    Ok(())
                }
            }
        }))
    } else {
        None
    };

    // Give servers a moment to start, then mark service as ready
    tokio::time::sleep(Duration::from_millis(500)).await;
    #[cfg(feature = "http")]
    health_manager.set_ready().await;
    tracing::info!("Service marked as ready - all servers initialized");

    lifecycle::supervise(
        lifecycle::Listeners {
            http: http_handle,
            https: https_handle,
            websocket: ws_handle,
            grpc: grpc_handle,
            admin: admin_handle,
            metrics: metrics_handle,
            #[cfg(feature = "http")]
            health: health_manager,
        },
        shutdown,
        shutdown_token,
    )
    .await
}

/// Convert YAML-loaded `mockforge_core::config::FaultConfig` into the chaos
/// crate's runtime `FaultInjectionConfig`. Issue #79 follow-up: prior to this,
/// the new fields (`connection_error_kind`, `request_matcher`,
/// `partial_responses`, `payload_corruption`, `error_pattern`) were hardcoded
/// to defaults during the bridge — only the runtime REST API (`PUT
/// /api/chaos/config/faults`) could set them. They now flow from `--config`.
#[cfg(feature = "chaos")]
fn fault_config_to_chaos(
    f: &mockforge_core::config::FaultConfig,
) -> mockforge_chaos::config::FaultInjectionConfig {
    use mockforge_chaos::config::{
        ConnectionErrorKind, CorruptionType, ErrorPattern, FaultInjectionConfig,
    };
    use mockforge_chaos::request_matcher::{HeaderMatch, RequestMatcher};
    use mockforge_core::config::{
        ConnectionErrorKindConfig, CorruptionTypeConfig, ErrorPatternConfig,
    };
    FaultInjectionConfig {
        enabled: f.enabled,
        http_errors: f.http_errors.clone(),
        http_error_probability: f.http_error_probability,
        connection_errors: f.connection_errors,
        connection_error_probability: f.connection_error_probability,
        connection_error_kind: match f.connection_error_kind {
            ConnectionErrorKindConfig::Http503 => ConnectionErrorKind::Http503,
            ConnectionErrorKindConfig::TcpReset => ConnectionErrorKind::TcpReset,
            ConnectionErrorKindConfig::TcpClose => ConnectionErrorKind::TcpClose,
        },
        timeout_errors: f.timeout_errors,
        timeout_ms: f.timeout_ms,
        timeout_probability: f.timeout_probability,
        partial_responses: f.partial_responses,
        partial_response_probability: f.partial_response_probability,
        payload_corruption: f.payload_corruption,
        payload_corruption_probability: f.payload_corruption_probability,
        corruption_type: match f.corruption_type {
            CorruptionTypeConfig::None => CorruptionType::None,
            CorruptionTypeConfig::RandomBytes => CorruptionType::RandomBytes,
            CorruptionTypeConfig::Truncate => CorruptionType::Truncate,
            CorruptionTypeConfig::BitFlip => CorruptionType::BitFlip,
        },
        error_pattern: f.error_pattern.as_ref().map(|p| match p {
            ErrorPatternConfig::Burst { count, interval_ms } => ErrorPattern::Burst {
                count: *count,
                interval_ms: *interval_ms,
            },
            ErrorPatternConfig::Random { probability } => ErrorPattern::Random {
                probability: *probability,
            },
            ErrorPatternConfig::Sequential { sequence } => ErrorPattern::Sequential {
                sequence: sequence.clone(),
            },
        }),
        mockai_enabled: f.mockai_enabled,
        request_matcher: f.request_matcher.as_ref().map(|m| RequestMatcher {
            source_ips: m.source_ips.clone(),
            headers: m
                .headers
                .iter()
                .map(|h| HeaderMatch {
                    name: h.name.clone(),
                    value: h.value.clone(),
                })
                .collect(),
            min_body_size_bytes: m.min_body_size_bytes,
            max_body_size_bytes: m.max_body_size_bytes,
            chunked_only: m.chunked_only,
        }),
    }
}

#[cfg(all(test, feature = "chaos"))]
mod chaos_yaml_bridge_tests {
    use super::*;
    use mockforge_chaos::config::{ConnectionErrorKind, CorruptionType, ErrorPattern};
    use mockforge_core::config::{
        ConnectionErrorKindConfig, CorruptionTypeConfig, ErrorPatternConfig, FaultConfig,
        HeaderMatchConfig, RequestMatcherConfig,
    };

    /// Issue #79 follow-up: the bridge that runs at server startup must
    /// preserve every YAML-loadable field, not silently default new fields
    /// to their no-op values like the previous version did.
    #[test]
    fn bridge_preserves_every_new_field() {
        let yaml = FaultConfig {
            enabled: true,
            http_errors: vec![503],
            http_error_probability: 0.5,
            connection_errors: true,
            connection_error_probability: 0.05,
            connection_error_kind: ConnectionErrorKindConfig::TcpReset,
            timeout_errors: true,
            timeout_ms: 30000,
            timeout_probability: 0.1,
            partial_responses: true,
            partial_response_probability: 0.2,
            payload_corruption: true,
            payload_corruption_probability: 0.07,
            corruption_type: CorruptionTypeConfig::BitFlip,
            error_pattern: Some(ErrorPatternConfig::Burst {
                count: 5,
                interval_ms: 1000,
            }),
            mockai_enabled: false,
            request_matcher: Some(RequestMatcherConfig {
                source_ips: vec!["10.0.0.0/8".into(), "192.168.1.42".into()],
                headers: vec![HeaderMatchConfig {
                    name: "x-test".into(),
                    value: Some("yes".into()),
                }],
                min_body_size_bytes: Some(1_048_576),
                max_body_size_bytes: None,
                chunked_only: Some(true),
            }),
        };

        let bridged = fault_config_to_chaos(&yaml);

        assert!(bridged.enabled);
        assert_eq!(bridged.connection_error_kind, ConnectionErrorKind::TcpReset);
        assert!(bridged.partial_responses);
        assert_eq!(bridged.partial_response_probability, 0.2);
        assert!(bridged.payload_corruption);
        assert_eq!(bridged.corruption_type, CorruptionType::BitFlip);
        match bridged.error_pattern.as_ref().expect("error_pattern present") {
            ErrorPattern::Burst { count, interval_ms } => {
                assert_eq!(*count, 5);
                assert_eq!(*interval_ms, 1000);
            }
            other => panic!("expected Burst, got {other:?}"),
        }
        let m = bridged.request_matcher.expect("matcher present");
        assert_eq!(m.source_ips, vec!["10.0.0.0/8", "192.168.1.42"]);
        assert_eq!(m.headers.len(), 1);
        assert_eq!(m.headers[0].name, "x-test");
        assert_eq!(m.headers[0].value.as_deref(), Some("yes"));
        assert_eq!(m.min_body_size_bytes, Some(1_048_576));
        assert_eq!(m.chunked_only, Some(true));
    }

    /// Default `FaultConfig` (e.g., when the user omits new fields) must bridge
    /// to the same shape the pre-fix code produced — preserves back-compat for
    /// existing chaos.yaml files.
    #[test]
    fn bridge_default_matches_legacy_behavior() {
        let bridged = fault_config_to_chaos(&FaultConfig::default());
        assert_eq!(bridged.connection_error_kind, ConnectionErrorKind::Http503);
        assert!(!bridged.partial_responses);
        assert_eq!(bridged.partial_response_probability, 0.0);
        assert!(!bridged.payload_corruption);
        assert_eq!(bridged.corruption_type, CorruptionType::None);
        assert!(bridged.error_pattern.is_none());
        assert!(bridged.request_matcher.is_none());
    }
}

/// Default `{{fs.readFile}}` root: the user's spec directory (#1015).
///
/// `MOCKFORGE_TEMPLATE_FS_ROOT` overrides this, and hosted mocks ignore it.
fn template_fs_default_root(
    spec_from_env: bool,
    spec_dir: Option<&Path>,
    openapi_spec: Option<&str>,
) -> Option<PathBuf> {
    if spec_from_env {
        return None;
    }
    if let Some(dir) = spec_dir {
        return Some(dir.to_path_buf());
    }
    let spec = Path::new(openapi_spec?);
    match spec.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Some(parent.to_path_buf()),
        _ => Some(PathBuf::from(".")),
    }
}

fn register_template_fs_root(
    spec_from_env: bool,
    spec_dir: Option<&Path>,
    openapi_spec: Option<&str>,
) {
    let root = template_fs_default_root(spec_from_env, spec_dir, openapi_spec);
    if let Some(ref root) = root {
        tracing::debug!("fs.readFile template root: {}", root.display());
    }
    mockforge_core::template_fs::set_default_root(root);
}

#[cfg(test)]
mod template_fs_root_tests {
    use super::*;

    #[test]
    fn spec_directory_is_the_default_root() {
        assert_eq!(
            template_fs_default_root(false, None, Some("specs/api.yaml")),
            Some(PathBuf::from("specs"))
        );
        assert_eq!(
            template_fs_default_root(false, None, Some("api.yaml")),
            Some(PathBuf::from("."))
        );
        assert_eq!(
            template_fs_default_root(false, Some(Path::new("/srv/specs")), Some("x/api.yaml")),
            Some(PathBuf::from("/srv/specs"))
        );
    }

    #[test]
    fn remote_or_missing_spec_has_no_root() {
        assert_eq!(
            template_fs_default_root(true, None, Some("/tmp/mockforge-k3j9x1/spec.json")),
            None
        );
        assert_eq!(template_fs_default_root(false, None, None), None);
    }
}

#[cfg(test)]
mod spec_from_environment_tests {
    use super::spec_from_environment;
    use crate::scratch::File;
    use std::path::PathBuf;

    #[tokio::test]
    async fn a_spec_given_inline_is_a_file_of_the_run() {
        let mut written: Vec<File> = Vec::new();
        let spec = "{\"openapi\": \"3.0.0\", \"paths\": {}}";
        let first = spec_from_environment(Some(spec.to_string()), None, &mut written).await;
        let second = spec_from_environment(Some("another".to_string()), None, &mut written).await;
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_ne!(first[0], second[0], "each write is a file of its own");
        assert_eq!(std::fs::read_to_string(&first[0]).unwrap(), spec);
        assert_eq!(std::fs::read_to_string(&second[0]).unwrap(), "another");
        assert_eq!(first[0].file_name().and_then(|n| n.to_str()), Some("spec.json"));

        // They live as long as `written` does: as long as the mock runs.
        assert!(first[0].exists());
        written.clear();
        assert!(!first[0].exists());
        assert!(!second[0].exists());
    }

    #[tokio::test]
    async fn a_location_that_is_a_path_is_taken_as_it_is() {
        let mut written: Vec<File> = Vec::new();
        let spec = spec_from_environment(None, Some("./api.yaml".to_string()), &mut written).await;
        assert_eq!(spec, [PathBuf::from("./api.yaml")]);
        assert!(written.is_empty());
    }

    #[tokio::test]
    async fn nothing_given_writes_nothing() {
        let mut written: Vec<File> = Vec::new();
        let spec = spec_from_environment(None, None, &mut written).await;
        assert!(spec.is_empty());
        assert!(written.is_empty());
    }
}
