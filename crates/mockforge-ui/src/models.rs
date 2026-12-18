//! Data models for the admin UI

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Server status information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerStatus {
    /// Server type (HTTP, WebSocket, gRPC)
    pub server_type: String,
    /// Server address
    pub address: Option<String>,
    /// Whether server is running
    pub running: bool,
    /// Start time
    pub start_time: Option<chrono::DateTime<chrono::Utc>>,
    /// Uptime in seconds
    pub uptime_seconds: Option<u64>,
    /// Number of active connections
    pub active_connections: u64,
    /// Total requests served
    pub total_requests: u64,
}

/// Route information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteInfo {
    /// HTTP method
    pub method: Option<String>,
    /// Route path
    pub path: String,
    /// Route priority
    pub priority: i32,
    /// Whether route has fixtures
    pub has_fixtures: bool,
    /// Latency profile
    pub latency_ms: Option<u64>,
    /// Request count
    pub request_count: u64,
    /// Last request time
    pub last_request: Option<chrono::DateTime<chrono::Utc>>,
    /// Error count
    pub error_count: u64,
}

/// Request log entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestLog {
    /// Request ID
    pub id: String,
    /// Timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// HTTP method
    pub method: String,
    /// Request path
    pub path: String,
    /// Response status code
    pub status_code: u16,
    /// Response time in milliseconds
    pub response_time_ms: u64,
    /// Client IP address
    pub client_ip: Option<String>,
    /// User agent
    pub user_agent: Option<String>,
    /// Request headers (filtered)
    pub headers: HashMap<String, String>,
    /// Response size in bytes
    pub response_size_bytes: u64,
    /// Error message (if any)
    pub error_message: Option<String>,
    /// The server that took the request: `HTTP`, `WebSocket` or `gRPC`. A gRPC
    /// entry carries a gRPC status in `status_code`, not an HTTP one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_type: Option<String>,
    /// The request was forwarded to a real service instead of being mocked
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub proxied: bool,
    /// The real service a forwarded request was sent to
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passthrough_target: Option<String>,
}

/// System information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    /// MockForge version
    pub version: String,
    /// Uptime in seconds
    pub uptime_seconds: u64,
    /// Memory usage in MB
    pub memory_usage_mb: u64,
    /// CPU usage percentage
    pub cpu_usage_percent: f64,
    /// Number of active threads
    pub active_threads: usize,
    /// Total routes configured
    pub total_routes: usize,
    /// Total fixtures available
    pub total_fixtures: usize,
    /// Peak memory usage in MB observed since `peaks_since`
    #[serde(default)]
    pub peak_memory_usage_mb: u64,
    /// Peak CPU usage % observed since `peaks_since`
    #[serde(default)]
    pub peak_cpu_usage_percent: f64,
    /// Peak error rate (0.0–1.0) observed since `peaks_since`
    #[serde(default)]
    pub peak_error_rate: f64,
    /// Timestamp peaks were last reset; gives a window for long-running tests
    #[serde(default = "chrono::Utc::now")]
    pub peaks_since: chrono::DateTime<chrono::Utc>,
    /// Successful (status `200..=399`) HTTP responses per second over the
    /// last metrics sampling interval. "Successful API transactions/sec"
    /// in the load-testing sense.
    #[serde(default)]
    pub tps: f64,
    /// Peak `tps` observed since `peaks_since`.
    #[serde(default)]
    pub peak_tps: f64,
    /// HTTP `200 OK` responses per second over the last metrics interval.
    #[serde(default)]
    pub rps_200: f64,
    /// Peak `rps_200` observed since `peaks_since`.
    #[serde(default)]
    pub peak_rps_200: f64,
    /// Accepted TCP connections per second over the last metrics interval.
    /// Plain HTTP path only — the TLS path uses `axum-server`'s own accept
    /// loop and is not yet instrumented; reads as 0 for HTTPS-only setups.
    #[serde(default)]
    pub cps: f64,
    /// Peak `cps` observed since `peaks_since`.
    #[serde(default)]
    pub peak_cps: f64,
    /// Currently-open HTTP connections (live gauge). Issue #79 round 6 —
    /// Srikanth's "how many open at a time" ask. Tracked by the
    /// `CountingMakeService` wrapper in `mockforge-http`; reflects
    /// connections that completed accept (and, for HTTPS, the TLS
    /// handshake) and that hyper still owns.
    #[serde(default)]
    pub connections_open: u64,
    /// Lifetime accepted HTTP connections (cumulative).
    #[serde(default)]
    pub connections_total_opened: u64,
    /// Lifetime closed HTTP connections (cumulative).
    #[serde(default)]
    pub connections_total_closed: u64,
    /// Peak `connections_open` observed since `peaks_since`.
    #[serde(default)]
    pub peak_connections_open: u64,
}

/// Latency profile configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatencyProfile {
    /// Profile name
    pub name: String,
    /// Base latency in milliseconds
    pub base_ms: u64,
    /// Jitter range in milliseconds
    pub jitter_ms: u64,
    /// Tag-based overrides
    pub tag_overrides: HashMap<String, u64>,
}

/// Fault injection configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaultConfig {
    /// Whether fault injection is enabled
    pub enabled: bool,
    /// Failure rate (0.0 to 1.0)
    pub failure_rate: f64,
    /// HTTP status codes for failures
    pub status_codes: Vec<u16>,
    /// Current active failures
    pub active_failures: u64,
}

/// Proxy configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    /// Whether proxy is enabled
    pub enabled: bool,
    /// Upstream URL
    pub upstream_url: Option<String>,
    /// Request timeout seconds
    pub timeout_seconds: u64,
    /// Total requests proxied
    pub requests_proxied: u64,
}

/// Bandwidth configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandwidthConfig {
    /// Whether bandwidth throttling is enabled
    pub enabled: bool,
    /// Maximum bandwidth in bytes per second
    pub max_bytes_per_sec: u64,
    /// Burst capacity in bytes
    pub burst_capacity_bytes: u64,
    /// Tag-based overrides
    pub tag_overrides: HashMap<String, u64>,
}

/// Burst loss configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurstLossConfig {
    /// Whether burst loss is enabled
    pub enabled: bool,
    /// Probability of entering burst (0.0 to 1.0)
    pub burst_probability: f64,
    /// Duration of burst in milliseconds
    pub burst_duration_ms: u64,
    /// Loss rate during burst (0.0 to 1.0)
    pub loss_rate_during_burst: f64,
    /// Recovery time between bursts in milliseconds
    pub recovery_time_ms: u64,
    /// Tag-based overrides
    pub tag_overrides: HashMap<String, BurstLossOverride>,
}

/// Burst loss override for specific tags
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurstLossOverride {
    pub burst_probability: f64,
    pub burst_duration_ms: u64,
    pub loss_rate_during_burst: f64,
    pub recovery_time_ms: u64,
}

/// Traffic shaping configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficShapingConfig {
    /// Whether traffic shaping is enabled
    pub enabled: bool,
    /// Bandwidth configuration
    pub bandwidth: BandwidthConfig,
    /// Burst loss configuration
    pub burst_loss: BurstLossConfig,
}

/// Simple metrics data for admin dashboard
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimpleMetricsData {
    /// Total requests served
    pub total_requests: u64,
    /// Active requests currently being processed
    pub active_requests: u64,
    /// Average response time in milliseconds
    pub average_response_time: f64,
    /// Error rate (0.0 to 1.0)
    pub error_rate: f64,
}

/// Dashboard system information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardSystemInfo {
    /// Operating system
    pub os: String,
    /// Architecture
    pub arch: String,
    /// Uptime in seconds
    pub uptime: u64,
    /// Memory usage in bytes
    pub memory_usage: u64,
}

/// Dashboard data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardData {
    /// Server information
    pub server_info: ServerInfo,
    /// System information
    pub system_info: DashboardSystemInfo,
    /// Metrics data
    pub metrics: SimpleMetricsData,
    /// Server status information
    pub servers: Vec<ServerStatus>,
    /// Recent logs
    pub recent_logs: Vec<RequestLog>,
    /// System information (for JS compatibility)
    pub system: SystemInfo,
}

/// API response wrapper
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    /// Whether request was successful
    pub success: bool,
    /// Response data
    pub data: Option<T>,
    /// Error message (if any)
    pub error: Option<String>,
    /// Response timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

impl<T> ApiResponse<T> {
    /// Create a successful response
    pub fn success(data: T) -> Self {
        Self {
            success: true,
            data: Some(data),
            error: None,
            timestamp: chrono::Utc::now(),
        }
    }

    /// Create an error response
    pub fn error(message: String) -> Self {
        Self {
            success: false,
            data: None,
            error: Some(message),
            timestamp: chrono::Utc::now(),
        }
    }
}

/// Configuration update request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigUpdate {
    /// Configuration type
    pub config_type: String,
    /// Configuration data
    pub data: serde_json::Value,
}

/// Protocol enable/disable state for the admin UI
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolsState {
    pub http: bool,
    pub graphql: bool,
    pub grpc: bool,
    pub websocket: bool,
    pub smtp: bool,
    pub mqtt: bool,
    pub ftp: bool,
    pub kafka: bool,
    pub rabbitmq: bool,
    pub amqp: bool,
    pub tcp: bool,
}

/// Route management request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteUpdate {
    /// Route path
    pub path: String,
    /// HTTP method (optional)
    pub method: Option<String>,
    /// Update operation
    pub operation: String,
    /// Update data
    pub data: Option<serde_json::Value>,
}

/// Log filter options
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogFilter {
    /// Filter by HTTP method
    pub method: Option<String>,
    /// Filter by path pattern
    pub path_pattern: Option<String>,
    /// Filter by status code
    pub status_code: Option<u16>,
    /// Filter by time range (hours ago)
    pub hours_ago: Option<u64>,
    /// Maximum number of results
    pub limit: Option<usize>,
}

impl Default for LogFilter {
    fn default() -> Self {
        Self {
            method: None,
            path_pattern: None,
            status_code: None,
            hours_ago: Some(24),
            limit: Some(100),
        }
    }
}

/// Performance metrics data with detailed percentile analysis
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricsData {
    /// Request count by endpoint
    pub requests_by_endpoint: HashMap<String, u64>,
    /// Response time percentiles (p50, p75, p90, p95, p99, p999)
    pub response_time_percentiles: HashMap<String, u64>,
    /// Per-endpoint percentiles for detailed analysis
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_percentiles: Option<HashMap<String, HashMap<String, u64>>>,
    /// Latency over time (time-series data)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_over_time: Option<Vec<(chrono::DateTime<chrono::Utc>, u64)>>,
    /// Error rate by endpoint
    pub error_rate_by_endpoint: HashMap<String, f64>,
    /// Memory usage over time
    pub memory_usage_over_time: Vec<(chrono::DateTime<chrono::Utc>, u64)>,
    /// CPU usage over time
    pub cpu_usage_over_time: Vec<(chrono::DateTime<chrono::Utc>, f64)>,
}

/// Validation settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationSettings {
    /// Validation mode: "enforce", "warn", or "off"
    pub mode: String,
    /// Whether to aggregate errors
    pub aggregate_errors: bool,
    /// Whether to validate responses
    pub validate_responses: bool,
    /// Per-route validation overrides
    pub overrides: HashMap<String, String>,
}

/// Validation update request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationUpdate {
    /// Validation mode
    pub mode: String,
    /// Whether to aggregate errors
    pub aggregate_errors: bool,
    /// Whether to validate responses
    pub validate_responses: bool,
    /// Per-route validation overrides
    pub overrides: Option<HashMap<String, String>>,
}

/// Log entry for admin UI
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    /// Request timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// HTTP status code
    pub status: u16,
    /// HTTP method
    pub method: String,
    /// Request URL/path
    pub url: String,
    /// Response time in milliseconds
    pub response_time: u64,
    /// Response size in bytes
    pub size: u64,
}

/// Health check response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheck {
    /// Overall health status
    pub status: String,
    /// Individual service health
    pub services: HashMap<String, String>,
    /// Last health check time
    pub last_check: chrono::DateTime<chrono::Utc>,
    /// Any health issues
    pub issues: Vec<String>,
}

impl HealthCheck {
    /// Create a healthy status
    pub fn healthy() -> Self {
        Self {
            status: "healthy".to_string(),
            services: HashMap::new(),
            last_check: chrono::Utc::now(),
            issues: Vec::new(),
        }
    }

    /// Create an unhealthy status
    pub fn unhealthy(issues: Vec<String>) -> Self {
        Self {
            status: "unhealthy".to_string(),
            services: HashMap::new(),
            last_check: chrono::Utc::now(),
            issues,
        }
    }

    /// Add service status
    pub fn with_service(mut self, name: String, status: String) -> Self {
        self.services.insert(name, status);
        self
    }
}

/// Workspace summary information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceSummary {
    /// Workspace ID
    pub id: String,
    /// Workspace name
    pub name: String,
    /// Description
    pub description: Option<String>,
    /// Whether this is the active workspace
    pub active: bool,
    /// Number of folders
    pub folder_count: usize,
    /// Number of requests
    pub request_count: usize,
    /// Created timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Updated timestamp
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Folder summary information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderSummary {
    /// Folder ID
    pub id: String,
    /// Folder name
    pub name: String,
    /// Description
    pub description: Option<String>,
    /// Parent folder ID (None if root)
    pub parent_id: Option<String>,
    /// Number of subfolders
    pub subfolder_count: usize,
    /// Number of requests
    pub request_count: usize,
    /// Created timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Updated timestamp
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Request summary information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestSummary {
    /// Request ID
    pub id: String,
    /// Request name
    pub name: String,
    /// Description
    pub description: Option<String>,
    /// HTTP method
    pub method: String,
    /// Request path
    pub path: String,
    /// Response status code
    pub status_code: u16,
    /// Created timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Updated timestamp
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Workspace detailed information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceDetail {
    /// Workspace summary
    pub summary: WorkspaceSummary,
    /// Root folders
    pub folders: Vec<FolderSummary>,
    /// Root requests
    pub requests: Vec<RequestSummary>,
}

/// Folder detailed information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderDetail {
    /// Folder summary
    pub summary: FolderSummary,
    /// Subfolders
    pub subfolders: Vec<FolderSummary>,
    /// Requests in this folder
    pub requests: Vec<RequestSummary>,
}

/// Create workspace request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateWorkspaceRequest {
    /// Workspace name
    pub name: String,
    /// Description (optional)
    pub description: Option<String>,
}

/// Create folder request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateFolderRequest {
    /// Folder name
    pub name: String,
    /// Description (optional)
    pub description: Option<String>,
    /// Parent folder ID (optional)
    pub parent_id: Option<String>,
}

/// Create request request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRequestRequest {
    /// Request name
    pub name: String,
    /// Description (optional)
    pub description: Option<String>,
    /// HTTP method
    pub method: String,
    /// Request path
    pub path: String,
    /// Response status code
    pub status_code: Option<u16>,
    /// Response body
    pub response_body: Option<String>,
    /// Folder ID (optional)
    pub folder_id: Option<String>,
}

/// Import to workspace request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportToWorkspaceRequest {
    /// Import format (postman, insomnia, curl)
    pub format: String,
    /// Import data (file content or URL)
    pub data: String,
    /// Folder ID to import into (optional)
    pub folder_id: Option<String>,
    /// Whether to create folders from import structure
    pub create_folders: Option<bool>,
    /// Indices of routes to import (for selective import)
    pub selected_routes: Option<Vec<usize>>,
}

/// Export workspaces request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportWorkspacesRequest {
    /// Workspace IDs to export
    pub workspace_ids: Vec<String>,
}

/// Workspace export data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceExportData {
    /// Exported workspaces
    pub workspaces: Vec<mockforge_core::Workspace>,
    /// Export version
    pub version: String,
    /// Export timestamp
    pub exported_at: chrono::DateTime<chrono::Utc>,
    /// Exporter version
    pub exporter_version: String,
}

/// Environment color information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentColor {
    /// Hex color code (e.g., "#FF5733")
    pub hex: String,
    /// Optional color name for accessibility
    pub name: Option<String>,
}

/// Environment summary information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentSummary {
    /// Environment ID
    pub id: String,
    /// Environment name
    pub name: String,
    /// Description
    pub description: Option<String>,
    /// Color for visual distinction
    pub color: Option<EnvironmentColor>,
    /// Number of variables
    pub variable_count: usize,
    /// Whether this is the active environment
    pub active: bool,
    /// Whether this is the global environment
    pub is_global: bool,
    /// Created timestamp
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Updated timestamp
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Environment variable information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentVariable {
    /// Variable name
    pub name: String,
    /// Variable value
    pub value: String,
    /// Whether this variable is from the global environment
    pub from_global: bool,
}

/// Create environment request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateEnvironmentRequest {
    /// Environment name
    pub name: String,
    /// Description
    pub description: Option<String>,
}

/// Update environment request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateEnvironmentRequest {
    /// Environment name
    pub name: Option<String>,
    /// Description
    pub description: Option<String>,
    /// Color
    pub color: Option<EnvironmentColor>,
}

/// Set variable request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetVariableRequest {
    /// Variable name
    pub name: String,
    /// Variable value
    pub value: String,
}

/// Directory sync configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConfig {
    /// Enable directory syncing for this workspace
    pub enabled: bool,
    /// Target directory for sync (relative or absolute path)
    pub target_directory: Option<String>,
    /// Directory structure to use (flat, nested, grouped)
    pub directory_structure: SyncDirectoryStructure,
    /// Auto-sync direction (one-way workspace→directory, bidirectional, or manual)
    pub sync_direction: SyncDirection,
    /// Whether to include metadata files
    pub include_metadata: bool,
    /// Filesystem monitoring enabled for real-time sync
    pub realtime_monitoring: bool,
    /// Custom filename pattern for exported files
    pub filename_pattern: String,
    /// Regular expression for excluding workspaces/requests
    pub exclude_pattern: Option<String>,
    /// Force overwrite existing files during sync
    pub force_overwrite: bool,
}

/// Directory structure options for sync
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SyncDirectoryStructure {
    /// All workspaces in flat structure: workspace-name.yaml
    Flat,
    /// Nested by workspace: workspaces/{name}/workspace.yaml + requests/
    Nested,
    /// Grouped by type: requests/, responses/, metadata/
    Grouped,
}

/// Sync direction options
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SyncDirection {
    /// Manual sync only (one-off operations)
    Manual,
    /// One-way: workspace changes sync silently to directory
    WorkspaceToDirectory,
    /// Bidirectional: changes in either direction trigger sync
    Bidirectional,
}

impl From<mockforge_core::workspace::SyncDirection> for SyncDirection {
    fn from(core: mockforge_core::workspace::SyncDirection) -> Self {
        match core {
            mockforge_core::workspace::SyncDirection::Manual => Self::Manual,
            mockforge_core::workspace::SyncDirection::WorkspaceToDirectory => {
                Self::WorkspaceToDirectory
            }
            mockforge_core::workspace::SyncDirection::Bidirectional => Self::Bidirectional,
        }
    }
}

/// Sync status information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncStatus {
    /// Workspace ID
    pub workspace_id: String,
    /// Whether sync is enabled
    pub enabled: bool,
    /// Target directory
    pub target_directory: Option<String>,
    /// Current sync direction
    pub sync_direction: SyncDirection,
    /// Whether real-time monitoring is active
    pub realtime_monitoring: bool,
    /// Last sync timestamp
    pub last_sync: Option<chrono::DateTime<chrono::Utc>>,
    /// Sync status message
    pub status: String,
}

/// Sync change information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncChange {
    /// Change type
    pub change_type: String,
    /// File path
    pub path: String,
    /// Change description
    pub description: String,
    /// Whether this change requires confirmation
    pub requires_confirmation: bool,
}

/// Configure sync request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigureSyncRequest {
    /// Target directory
    pub target_directory: String,
    /// Sync direction
    pub sync_direction: SyncDirection,
    /// Enable real-time monitoring
    pub realtime_monitoring: bool,
    /// Directory structure
    pub directory_structure: Option<SyncDirectoryStructure>,
    /// Filename pattern
    pub filename_pattern: Option<String>,
}

/// Confirm sync changes request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfirmSyncChangesRequest {
    /// Workspace ID
    pub workspace_id: String,
    /// Changes to confirm
    pub changes: Vec<SyncChange>,
    /// Whether to apply all changes
    pub apply_all: bool,
}

/// Autocomplete suggestion
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutocompleteSuggestion {
    /// Suggestion text
    pub text: String,
    /// Suggestion type (e.g., "variable", "template")
    pub kind: String,
    /// Optional description
    pub description: Option<String>,
}

/// Autocomplete request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutocompleteRequest {
    /// Current input text
    pub input: String,
    /// Cursor position in the text
    pub cursor_position: usize,
    /// Context type (e.g., "header", "body", "url")
    pub context: Option<String>,
}

/// Autocomplete response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutocompleteResponse {
    /// List of suggestions
    pub suggestions: Vec<AutocompleteSuggestion>,
    /// Start position of the token being completed
    pub start_position: usize,
    /// End position of the token being completed
    pub end_position: usize,
}

/// Time series data point
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeSeriesPoint {
    /// Timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// Value
    pub value: f64,
}

/// Time series data
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeSeriesData {
    /// Data points
    pub points: Vec<TimeSeriesPoint>,
    /// Metric name
    pub metric: String,
}

/// Restart status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestartStatus {
    /// Whether restart is in progress
    pub restarting: bool,
    /// Restart progress (0.0 to 1.0)
    pub progress: f64,
    /// Status message
    pub message: String,
}

/// Smoke test result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmokeTestResult {
    /// Test name
    pub test_name: String,
    /// Whether test passed
    pub passed: bool,
    /// Response time in milliseconds
    pub response_time_ms: Option<u64>,
    /// Error message (if failed)
    pub error_message: Option<String>,
}

/// Smoke test context
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmokeTestContext {
    /// Test suite name
    pub suite_name: String,
    /// Total tests
    pub total_tests: usize,
    /// Passed tests
    pub passed_tests: usize,
    /// Failed tests
    pub failed_tests: usize,
    /// Start time
    pub start_time: chrono::DateTime<chrono::Utc>,
    /// End time
    pub end_time: Option<chrono::DateTime<chrono::Utc>>,
}

/// Configuration state
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigurationState {
    /// Whether configuration is valid
    pub valid: bool,
    /// Configuration errors
    pub errors: Vec<String>,
    /// Configuration warnings
    pub warnings: Vec<String>,
}

/// Import history entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportHistoryEntry {
    /// Entry ID
    pub id: String,
    /// Import format
    pub format: String,
    /// Import timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// Number of routes imported
    pub routes_count: usize,
    /// Number of variables imported
    pub variables_count: usize,
    /// Number of warnings
    pub warnings_count: usize,
    /// Whether import was successful
    pub success: bool,
    /// Filename (if applicable)
    pub filename: Option<String>,
    /// Environment name
    pub environment: Option<String>,
    /// Base URL
    pub base_url: Option<String>,
    /// Error message (if failed)
    pub error_message: Option<String>,
}

/// Fixture information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureInfo {
    /// Fixture ID
    pub id: String,
    /// Fixture name
    pub name: String,
    /// Fixture path
    pub path: String,
    /// File size in bytes
    pub size_bytes: u64,
    /// Last modified timestamp
    pub last_modified: chrono::DateTime<chrono::Utc>,
    /// Content type
    pub content_type: Option<String>,
}

/// Fixture delete request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureDeleteRequest {
    /// Fixture ID to delete
    pub fixture_id: String,
}

/// Fixture bulk delete request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureBulkDeleteRequest {
    /// Fixture IDs to delete
    pub fixture_ids: Vec<String>,
}

/// Fixture bulk delete result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureBulkDeleteResult {
    /// Successfully deleted fixture IDs
    pub deleted: Vec<String>,
    /// Failed deletions with error messages
    pub failed: HashMap<String, String>,
}

/// Import route
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRoute {
    /// HTTP method
    pub method: String,
    /// Route path
    pub path: String,
    /// Request headers
    pub headers: HashMap<String, String>,
    /// Request body
    pub body: Option<String>,
    /// Expected response
    pub response: ImportResponse,
}

/// Import response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResponse {
    /// HTTP status code
    pub status: u16,
    /// Response headers
    pub headers: HashMap<String, String>,
    /// Response body
    pub body: serde_json::Value,
}

/// Import result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    /// Imported routes
    pub routes: Vec<ImportRoute>,
    /// Import warnings
    pub warnings: Vec<String>,
    /// Import errors
    pub errors: Vec<String>,
}

/// Insomnia import result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InsomniaImportResult {
    /// Imported routes
    pub routes: Vec<ImportRoute>,
    /// Environment variables
    pub variables: HashMap<String, String>,
    /// Import warnings
    pub warnings: Vec<String>,
}

/// Server information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Server version
    pub version: String,
    /// Build timestamp
    pub build_time: String,
    /// Git SHA
    pub git_sha: String,
    /// HTTP server address (optional)
    pub http_server: Option<String>,
    /// WebSocket server address (optional)
    pub ws_server: Option<String>,
    /// gRPC server address (optional)
    pub grpc_server: Option<String>,
    /// GraphQL server address (optional)
    pub graphql_server: Option<String>,
    /// Whether API endpoints are enabled
    pub api_enabled: bool,
    /// Admin server port
    pub admin_port: u16,
}

#[cfg(test)]
mod tests {
    use super::*;

    // ==================== ApiResponse Tests ====================

    #[test]
    fn test_api_response_success() {
        let data = "test data".to_string();
        let response = ApiResponse::success(data.clone());

        assert!(response.success);
        assert_eq!(response.data, Some(data));
        assert!(response.error.is_none());
    }

    #[test]
    fn test_api_response_error() {
        let error_msg = "Something went wrong".to_string();
        let response: ApiResponse<String> = ApiResponse::error(error_msg.clone());

        assert!(!response.success);
        assert!(response.data.is_none());
        assert_eq!(response.error, Some(error_msg));
    }

    #[test]
    fn test_api_response_success_with_int() {
        let response = ApiResponse::success(42);
        assert!(response.success);
        assert_eq!(response.data, Some(42));
    }

    // ==================== HealthCheck Tests ====================

    #[test]
    fn test_health_check_healthy() {
        let health = HealthCheck::healthy();

        assert_eq!(health.status, "healthy");
        assert!(health.issues.is_empty());
        assert!(health.services.is_empty());
    }

    #[test]
    fn test_health_check_unhealthy() {
        let issues = vec!["Database down".to_string(), "Cache error".to_string()];
        let health = HealthCheck::unhealthy(issues.clone());

        assert_eq!(health.status, "unhealthy");
        assert_eq!(health.issues, issues);
    }

    #[test]
    fn test_health_check_with_service() {
        let health = HealthCheck::healthy()
            .with_service("http".to_string(), "running".to_string())
            .with_service("grpc".to_string(), "running".to_string());

        assert_eq!(health.services.len(), 2);
        assert_eq!(health.services.get("http"), Some(&"running".to_string()));
    }

    // ==================== LogFilter Tests ====================

    #[test]
    fn test_log_filter_default() {
        let filter = LogFilter::default();

        assert!(filter.method.is_none());
        assert!(filter.path_pattern.is_none());
        assert_eq!(filter.hours_ago, Some(24));
        assert_eq!(filter.limit, Some(100));
    }

    #[test]
    fn test_log_filter_custom() {
        let filter = LogFilter {
            method: Some("POST".to_string()),
            path_pattern: Some("/api/.*".to_string()),
            status_code: Some(200),
            hours_ago: Some(48),
            limit: Some(500),
        };

        assert_eq!(filter.method.as_deref(), Some("POST"));
        assert_eq!(filter.status_code, Some(200));
    }

    // ==================== ServerStatus Tests ====================

    #[test]
    fn test_server_status() {
        let status = ServerStatus {
            server_type: "HTTP".to_string(),
            address: Some("127.0.0.1:3000".to_string()),
            running: true,
            start_time: Some(chrono::Utc::now()),
            uptime_seconds: Some(3600),
            active_connections: 10,
            total_requests: 1000,
        };

        assert_eq!(status.server_type, "HTTP");
        assert!(status.running);
        assert_eq!(status.active_connections, 10);
    }

    #[test]
    fn test_server_status_serialization() {
        let status = ServerStatus {
            server_type: "gRPC".to_string(),
            address: None,
            running: false,
            start_time: None,
            uptime_seconds: None,
            active_connections: 0,
            total_requests: 0,
        };

        let json = serde_json::to_string(&status).unwrap();
        let deserialized: ServerStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.server_type, "gRPC");
    }

    // ==================== RouteInfo Tests ====================

    #[test]
    fn test_route_info() {
        let route = RouteInfo {
            method: Some("GET".to_string()),
            path: "/api/users".to_string(),
            priority: 100,
            has_fixtures: true,
            latency_ms: Some(50),
            request_count: 500,
            last_request: None,
            error_count: 5,
        };

        assert_eq!(route.method, Some("GET".to_string()));
        assert_eq!(route.path, "/api/users");
        assert!(route.has_fixtures);
    }

    #[test]
    fn test_route_info_clone() {
        let route = RouteInfo {
            method: Some("POST".to_string()),
            path: "/api/items".to_string(),
            priority: 50,
            has_fixtures: false,
            latency_ms: None,
            request_count: 0,
            last_request: None,
            error_count: 0,
        };

        let cloned = route.clone();
        assert_eq!(cloned.path, route.path);
        assert_eq!(cloned.priority, route.priority);
    }

    // ==================== RequestLog Tests ====================

    #[test]
    fn test_request_log() {
        let log = RequestLog {
            id: "req-123".to_string(),
            timestamp: chrono::Utc::now(),
            method: "GET".to_string(),
            path: "/api/data".to_string(),
            status_code: 200,
            response_time_ms: 45,
            client_ip: Some("192.168.1.1".to_string()),
            user_agent: Some("curl/7.64.0".to_string()),
            headers: HashMap::new(),
            response_size_bytes: 1024,
            error_message: None,
            server_type: None,
            proxied: false,
            passthrough_target: None,
        };

        assert_eq!(log.id, "req-123");
        assert_eq!(log.status_code, 200);
    }

    #[test]
    fn a_request_log_carries_the_server_that_took_it_and_the_mark_of_a_forwarded_call() {
        let mut log = RequestLog {
            id: "req-5".to_string(),
            timestamp: chrono::Utc::now(),
            method: "real.Greeter/SayHello".to_string(),
            path: "/real.Greeter/SayHello".to_string(),
            status_code: 5,
            response_time_ms: 3,
            client_ip: None,
            user_agent: None,
            headers: HashMap::new(),
            response_size_bytes: 23,
            error_message: Some("no one is called missing".to_string()),
            server_type: Some("gRPC".to_string()),
            proxied: true,
            passthrough_target: Some("http://localhost:50052".to_string()),
        };

        let json = serde_json::to_value(&log).expect("the entry serializes");
        assert_eq!(json["server_type"], "gRPC");
        assert_eq!(json["proxied"], true);
        assert_eq!(json["passthrough_target"], "http://localhost:50052");
        let read: RequestLog = serde_json::from_value(json).expect("the entry reads back");
        assert!(read.proxied);
        assert_eq!(read.passthrough_target.as_deref(), Some("http://localhost:50052"));

        // An entry written before these fields existed still reads, as one of the HTTP server that was not forwarded.
        log.server_type = None;
        log.proxied = false;
        log.passthrough_target = None;
        let json = serde_json::to_value(&log).expect("the entry serializes");
        assert!(json.get("server_type").is_none());
        assert!(json.get("proxied").is_none());
        let read: RequestLog = serde_json::from_value(json).expect("the entry reads back");
        assert_eq!(read.server_type, None);
        assert!(!read.proxied);
    }

    // ==================== SystemInfo Tests ====================

    #[test]
    fn test_system_info() {
        let info = SystemInfo {
            version: "0.3.8".to_string(),
            uptime_seconds: 86400,
            memory_usage_mb: 256,
            cpu_usage_percent: 25.5,
            active_threads: 8,
            total_routes: 50,
            total_fixtures: 100,
            peak_memory_usage_mb: 256,
            peak_cpu_usage_percent: 25.5,
            peak_error_rate: 0.0,
            peaks_since: chrono::Utc::now(),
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

        assert_eq!(info.version, "0.3.8");
        assert_eq!(info.total_routes, 50);
    }

    // ==================== LatencyProfile Tests ====================

    #[test]
    fn test_latency_profile() {
        let profile = LatencyProfile {
            name: "slow_network".to_string(),
            base_ms: 200,
            jitter_ms: 50,
            tag_overrides: HashMap::from([("critical".to_string(), 50)]),
        };

        assert_eq!(profile.name, "slow_network");
        assert_eq!(profile.base_ms, 200);
    }

    // ==================== FaultConfig Tests ====================

    #[test]
    fn test_fault_config() {
        let config = FaultConfig {
            enabled: true,
            failure_rate: 0.1,
            status_codes: vec![500, 503],
            active_failures: 5,
        };

        assert!(config.enabled);
        assert!(config.failure_rate > 0.0);
        assert_eq!(config.status_codes.len(), 2);
    }

    // ==================== ProxyConfig Tests ====================

    #[test]
    fn test_proxy_config() {
        let config = ProxyConfig {
            enabled: true,
            upstream_url: Some("https://api.example.com".to_string()),
            timeout_seconds: 30,
            requests_proxied: 1000,
        };

        assert!(config.enabled);
        assert!(config.upstream_url.is_some());
    }

    // ==================== BandwidthConfig Tests ====================

    #[test]
    fn test_bandwidth_config() {
        let config = BandwidthConfig {
            enabled: true,
            max_bytes_per_sec: 1_000_000,
            burst_capacity_bytes: 10_000,
            tag_overrides: HashMap::new(),
        };

        assert!(config.enabled);
        assert_eq!(config.max_bytes_per_sec, 1_000_000);
    }

    // ==================== BurstLossConfig Tests ====================

    #[test]
    fn test_burst_loss_config() {
        let config = BurstLossConfig {
            enabled: false,
            burst_probability: 0.05,
            burst_duration_ms: 1000,
            loss_rate_during_burst: 0.3,
            recovery_time_ms: 5000,
            tag_overrides: HashMap::new(),
        };

        assert!(!config.enabled);
        assert_eq!(config.burst_duration_ms, 1000);
    }

    // ==================== SimpleMetricsData Tests ====================

    #[test]
    fn test_simple_metrics_data() {
        let metrics = SimpleMetricsData {
            total_requests: 10000,
            active_requests: 5,
            average_response_time: 45.5,
            error_rate: 0.02,
        };

        assert_eq!(metrics.total_requests, 10000);
        assert!(metrics.error_rate < 0.05);
    }

    // ==================== ConfigUpdate Tests ====================

    #[test]
    fn test_config_update() {
        let update = ConfigUpdate {
            config_type: "latency".to_string(),
            data: serde_json::json!({"base_ms": 100}),
        };

        assert_eq!(update.config_type, "latency");
    }

    // ==================== RouteUpdate Tests ====================

    #[test]
    fn test_route_update() {
        let update = RouteUpdate {
            path: "/api/users".to_string(),
            method: Some("POST".to_string()),
            operation: "create".to_string(),
            data: Some(serde_json::json!({"fixture": "user.json"})),
        };

        assert_eq!(update.path, "/api/users");
        assert_eq!(update.operation, "create");
    }

    // ==================== ValidationSettings Tests ====================

    #[test]
    fn test_validation_settings() {
        let settings = ValidationSettings {
            mode: "enforce".to_string(),
            aggregate_errors: true,
            validate_responses: true,
            overrides: HashMap::new(),
        };

        assert_eq!(settings.mode, "enforce");
        assert!(settings.validate_responses);
    }

    // ==================== LogEntry Tests ====================

    #[test]
    fn test_log_entry() {
        let entry = LogEntry {
            timestamp: chrono::Utc::now(),
            status: 200,
            method: "GET".to_string(),
            url: "/api/test".to_string(),
            response_time: 50,
            size: 1024,
        };

        assert_eq!(entry.status, 200);
        assert_eq!(entry.method, "GET");
    }

    // ==================== WorkspaceSummary Tests ====================

    #[test]
    fn test_workspace_summary() {
        let summary = WorkspaceSummary {
            id: "ws-123".to_string(),
            name: "My Workspace".to_string(),
            description: Some("Test workspace".to_string()),
            active: true,
            folder_count: 5,
            request_count: 20,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        assert_eq!(summary.name, "My Workspace");
        assert!(summary.active);
    }

    // ==================== FolderSummary Tests ====================

    #[test]
    fn test_folder_summary() {
        let folder = FolderSummary {
            id: "folder-123".to_string(),
            name: "API Tests".to_string(),
            description: None,
            parent_id: None,
            subfolder_count: 3,
            request_count: 10,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        assert_eq!(folder.name, "API Tests");
        assert!(folder.parent_id.is_none());
    }

    // ==================== RequestSummary Tests ====================

    #[test]
    fn test_request_summary() {
        let request = RequestSummary {
            id: "req-123".to_string(),
            name: "Get Users".to_string(),
            description: Some("Fetch all users".to_string()),
            method: "GET".to_string(),
            path: "/api/users".to_string(),
            status_code: 200,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        assert_eq!(request.method, "GET");
        assert_eq!(request.status_code, 200);
    }

    // ==================== CreateWorkspaceRequest Tests ====================

    #[test]
    fn test_create_workspace_request() {
        let request = CreateWorkspaceRequest {
            name: "New Workspace".to_string(),
            description: Some("A new workspace".to_string()),
        };

        assert_eq!(request.name, "New Workspace");
    }

    // ==================== CreateFolderRequest Tests ====================

    #[test]
    fn test_create_folder_request() {
        let request = CreateFolderRequest {
            name: "New Folder".to_string(),
            description: None,
            parent_id: Some("parent-123".to_string()),
        };

        assert_eq!(request.name, "New Folder");
        assert!(request.parent_id.is_some());
    }

    // ==================== SyncConfig Tests ====================

    #[test]
    fn test_sync_direction_conversion() {
        let manual = mockforge_core::workspace::SyncDirection::Manual;
        let ui_manual: SyncDirection = manual.into();
        assert!(matches!(ui_manual, SyncDirection::Manual));
    }

    #[test]
    fn test_sync_direction_workspace_to_directory() {
        let dir = mockforge_core::workspace::SyncDirection::WorkspaceToDirectory;
        let ui_dir: SyncDirection = dir.into();
        assert!(matches!(ui_dir, SyncDirection::WorkspaceToDirectory));
    }

    #[test]
    fn test_sync_direction_bidirectional() {
        let bidir = mockforge_core::workspace::SyncDirection::Bidirectional;
        let ui_bidir: SyncDirection = bidir.into();
        assert!(matches!(ui_bidir, SyncDirection::Bidirectional));
    }

    // ==================== EnvironmentColor Tests ====================

    #[test]
    fn test_environment_color() {
        let color = EnvironmentColor {
            hex: "#FF5733".to_string(),
            name: Some("Orange".to_string()),
        };

        assert_eq!(color.hex, "#FF5733");
        assert_eq!(color.name, Some("Orange".to_string()));
    }

    #[test]
    fn test_environment_color_without_name() {
        let color = EnvironmentColor {
            hex: "#00FF00".to_string(),
            name: None,
        };

        assert_eq!(color.hex, "#00FF00");
        assert!(color.name.is_none());
    }

    // ==================== EnvironmentSummary Tests ====================

    #[test]
    fn test_environment_summary() {
        let env = EnvironmentSummary {
            id: "env-123".to_string(),
            name: "Production".to_string(),
            description: Some("Production environment".to_string()),
            color: Some(EnvironmentColor {
                hex: "#FF0000".to_string(),
                name: Some("Red".to_string()),
            }),
            variable_count: 10,
            active: true,
            is_global: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        assert_eq!(env.name, "Production");
        assert!(env.active);
        assert!(!env.is_global);
    }

    // ==================== AutocompleteSuggestion Tests ====================

    #[test]
    fn test_autocomplete_suggestion() {
        let suggestion = AutocompleteSuggestion {
            text: "{{base_url}}".to_string(),
            kind: "variable".to_string(),
            description: Some("Base URL variable".to_string()),
        };

        assert_eq!(suggestion.kind, "variable");
    }

    // ==================== TimeSeriesPoint Tests ====================

    #[test]
    fn test_time_series_point() {
        let point = TimeSeriesPoint {
            timestamp: chrono::Utc::now(),
            value: 123.45,
        };

        assert!((point.value - 123.45).abs() < f64::EPSILON);
    }

    // ==================== RestartStatus Tests ====================

    #[test]
    fn test_restart_status() {
        let status = RestartStatus {
            restarting: true,
            progress: 0.5,
            message: "Restarting services...".to_string(),
        };

        assert!(status.restarting);
        assert!((status.progress - 0.5).abs() < f64::EPSILON);
    }

    // ==================== SmokeTestResult Tests ====================

    #[test]
    fn test_smoke_test_result_passed() {
        let result = SmokeTestResult {
            test_name: "Health Check".to_string(),
            passed: true,
            response_time_ms: Some(50),
            error_message: None,
        };

        assert!(result.passed);
        assert!(result.error_message.is_none());
    }

    #[test]
    fn test_smoke_test_result_failed() {
        let result = SmokeTestResult {
            test_name: "Database Connection".to_string(),
            passed: false,
            response_time_ms: None,
            error_message: Some("Connection timeout".to_string()),
        };

        assert!(!result.passed);
        assert!(result.error_message.is_some());
    }

    // ==================== ConfigurationState Tests ====================

    #[test]
    fn test_configuration_state_valid() {
        let state = ConfigurationState {
            valid: true,
            errors: vec![],
            warnings: vec!["Deprecated setting used".to_string()],
        };

        assert!(state.valid);
        assert!(state.errors.is_empty());
        assert!(!state.warnings.is_empty());
    }

    // ==================== ImportHistoryEntry Tests ====================

    #[test]
    fn test_import_history_entry() {
        let entry = ImportHistoryEntry {
            id: "import-123".to_string(),
            format: "postman".to_string(),
            timestamp: chrono::Utc::now(),
            routes_count: 25,
            variables_count: 5,
            warnings_count: 2,
            success: true,
            filename: Some("collection.json".to_string()),
            environment: Some("development".to_string()),
            base_url: Some("https://api.example.com".to_string()),
            error_message: None,
        };

        assert!(entry.success);
        assert_eq!(entry.routes_count, 25);
    }

    // ==================== FixtureInfo Tests ====================

    #[test]
    fn test_fixture_info() {
        let fixture = FixtureInfo {
            id: "fixture-123".to_string(),
            name: "users.json".to_string(),
            path: "/fixtures/users.json".to_string(),
            size_bytes: 2048,
            last_modified: chrono::Utc::now(),
            content_type: Some("application/json".to_string()),
        };

        assert_eq!(fixture.name, "users.json");
        assert_eq!(fixture.size_bytes, 2048);
    }

    // ==================== ImportRoute Tests ====================

    #[test]
    fn test_import_route() {
        let route = ImportRoute {
            method: "POST".to_string(),
            path: "/api/users".to_string(),
            headers: HashMap::from([("Content-Type".to_string(), "application/json".to_string())]),
            body: Some(r#"{"name": "test"}"#.to_string()),
            response: ImportResponse {
                status: 201,
                headers: HashMap::new(),
                body: serde_json::json!({"id": 1}),
            },
        };

        assert_eq!(route.method, "POST");
        assert_eq!(route.response.status, 201);
    }

    // ==================== ServerInfo Tests ====================

    #[test]
    fn test_server_info() {
        let info = ServerInfo {
            version: "0.3.8".to_string(),
            build_time: "2024-01-01T00:00:00Z".to_string(),
            git_sha: "abc123".to_string(),
            http_server: Some("0.0.0.0:3000".to_string()),
            ws_server: Some("0.0.0.0:3001".to_string()),
            grpc_server: None,
            graphql_server: None,
            api_enabled: true,
            admin_port: 8080,
        };

        assert_eq!(info.version, "0.3.8");
        assert!(info.api_enabled);
    }

    // ==================== Serialization Tests ====================

    #[test]
    fn test_log_filter_serialization() {
        let filter = LogFilter::default();
        let json = serde_json::to_string(&filter).unwrap();
        let deserialized: LogFilter = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.hours_ago, filter.hours_ago);
    }

    #[test]
    fn test_health_check_serialization() {
        let health = HealthCheck::healthy().with_service("api".to_string(), "ok".to_string());
        let json = serde_json::to_string(&health).unwrap();
        let deserialized: HealthCheck = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.status, "healthy");
    }
}
