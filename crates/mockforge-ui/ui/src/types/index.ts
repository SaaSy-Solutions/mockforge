// ==================== AUTH TYPES ====================

export interface User {
  id: string;
  username: string;
  email: string;
  role: 'admin' | 'user' | 'viewer';
  preferences?: UserPreferences;
  /** Cloud-only: hydrated from /api/v1/users/me; absent in local admin mode. */
  is_verified?: boolean;
  /** Cloud-only: site administrator status from /api/v1/users/me. */
  is_admin?: boolean;
  /** Cloud-only: account creation timestamp from /api/v1/users/me. */
  created_at?: string;
}

export interface AuthState {
  isAuthenticated: boolean;
  isLoading: boolean;
  user: User | null;
  token: string | null;
  refreshToken: string | null;
}

export interface AuthActions {
  login: (username: string, password: string) => Promise<void>;
  logout: () => Promise<void>;
  refreshTokenAction: () => Promise<void>;
  setAuthenticated: (user: User, token: string, refreshToken?: string) => void;
  updateProfile: (userData: User) => Promise<void>;
}

// ==================== FIXTURE TYPES ====================

export interface FixtureInfo {
  id: string;
  name: string;
  path: string;
  method?: string;
  description?: string;
  createdAt: string;
  updatedAt: string;
  tags?: string[];
  content?: string | unknown;
  version?: string;
  size_bytes?: number;
  last_modified?: string;
  route_path?: string;
  protocol?: string;
  saved_at?: string;
  fingerprint?: string;
  metadata?: Record<string, unknown>;
  file_size?: number;
  file_path?: string;
  size?: number;
  created_at?: string;
  /** Cloud-only: last update timestamp (snake_case from the registry API). */
  updated_at?: string;
  modified_at?: string;
  /** Resolved username of the creator; set by the cloud API when known. */
  created_by_username?: string;
  /** Cloud-only: workspace this fixture is assigned to (if any). */
  workspace_id?: string | null;
}

export interface DiffChange {
  type: 'add' | 'remove' | 'modify';
  path: string;
  oldValue?: unknown;
  newValue?: unknown;
  line_number?: number;
  content?: string;
  old_content?: string;
}

export interface FixtureDiff {
  id: string;
  name: string;
  changes: DiffChange[];
  timestamp: string;
  new_content?: string;
}

// ==================== LOG TYPES ====================

export interface RequestLog {
  id: string;
  timestamp: string;
  method: string;
  path: string;
  status_code: number;
  response_time_ms: number;
  client_ip?: string;
  user_agent?: string;
  headers: Record<string, string>;
  response_size_bytes: number;
  error_message?: string;
  /** `HTTP`, `WebSocket` or `gRPC`. A gRPC entry carries a gRPC status in `status_code`. */
  server_type?: string;
  /** The call was forwarded to a real service instead of being mocked */
  proxied?: boolean;
  /** The real service a forwarded call was sent to */
  passthrough_target?: string;
}

export interface LogFilter {
  status_code?: number[] | number;
  method?: string[] | string;
  path?: string;
  path_pattern?: string;
  level?: string[] | string;
  date_range?: {
    start: string;
    end: string;
  };
  hours_ago?: number;
  limit?: number;
  offset?: number;
}

// ==================== METRICS TYPES ====================

export interface MetricsData {
  requests_by_endpoint: Record<string, number>;
  response_time_percentiles: Record<string, number>;
  endpoint_percentiles?: Record<string, Record<string, number>>;
  latency_over_time?: Array<[string, number]>;
  error_rate_by_endpoint: Record<string, number>;
  memory_usage_over_time: Array<[string, number]>;
  cpu_usage_over_time: Array<[string, number]>;
}

export interface ValidationSettings {
  mode: string;
  aggregate_errors: boolean;
  validate_responses: boolean;
  overrides: Record<string, string>;
}

export interface LatencyProfile {
  name: string;
  base_ms: number;
  jitter_ms: number;
  tag_overrides: Record<string, number>;
}

export interface FaultConfig {
  enabled: boolean;
  failure_rate: number;
  status_codes: number[];
  active_failures: number;
}

export interface ProxyConfig {
  enabled: boolean;
  upstream_url?: string;
  timeout_seconds: number;
  requests_proxied: number;
}

// ==================== CHAOS ENGINEERING TYPES ====================

/**
 * Payload corruption type
 */
export type CorruptionType = 'none' | 'random_bytes' | 'truncate' | 'bit_flip';

/**
 * Latency injection configuration for chaos engineering
 */
export interface ChaosLatencyConfig {
  enabled: boolean;
  fixed_delay_ms?: number | null;
  random_delay_range_ms?: [number, number] | null;
  jitter_percent: number;
  probability: number;
}

/**
 * Fault injection configuration for chaos engineering
 */
export interface ChaosFaultInjectionConfig {
  enabled: boolean;
  http_errors: number[];
  http_error_probability: number;
  connection_errors: boolean;
  connection_error_probability: number;
  timeout_errors: boolean;
  timeout_ms: number;
  timeout_probability: number;
  partial_responses: boolean;
  partial_response_probability: number;
  payload_corruption: boolean;
  payload_corruption_probability: number;
  corruption_type: CorruptionType;
  error_pattern?: ChaosErrorPattern | null;
}

/**
 * Error injection pattern (serde internally tagged by `type`; fields depend on the variant:
 * burst -> count + interval_ms, random -> probability, sequential -> sequence)
 */
export interface ChaosErrorPattern {
  type: 'burst' | 'random' | 'sequential';
  count?: number;
  interval_ms?: number;
  probability?: number;
  sequence?: number[];
}

/**
 * Traffic shaping configuration for chaos engineering
 */
export interface ChaosTrafficShapingConfig {
  enabled: boolean;
  bandwidth_limit_bps: number;
  packet_loss_percent: number;
  max_connections: number;
  connection_timeout_ms: number;
}

/**
 * Rate limiting configuration for chaos engineering
 */
export interface ChaosRateLimitConfig {
  enabled: boolean;
  requests_per_second: number;
  burst_size: number;
  per_ip: boolean;
  per_endpoint: boolean;
}

/**
 * Main chaos engineering configuration
 */
export interface ChaosConfig {
  enabled: boolean;
  latency?: ChaosLatencyConfig | null;
  fault_injection?: ChaosFaultInjectionConfig | null;
  rate_limit?: ChaosRateLimitConfig | null;
  traffic_shaping?: ChaosTrafficShapingConfig | null;
}

/**
 * Chaos engineering status response
 */
export interface ChaosStatus {
  enabled: boolean;
  active_scenarios?: string[];
  latency_enabled?: boolean;
  fault_injection_enabled?: boolean;
  rate_limit_enabled?: boolean;
  traffic_shaping_enabled?: boolean;
  current_config?: ChaosConfig;
}

export interface ServerInfo {
  version: string;
  build_time: string;
  git_sha: string;
  http_server?: string;
  ws_server?: string;
  grpc_server?: string;
  graphql_server?: string;
  api_enabled: boolean;
  admin_port: number;
}

export interface DashboardSystemInfo {
  os: string;
  arch: string;
  uptime: number;
  memory_usage: number;
}

export interface SimpleMetricsData {
  total_requests: number;
  active_requests: number;
  average_response_time: number;
  error_rate: number;
}

export interface ServerStatus {
  server_type: string;
  address?: string;
  running: boolean;
  start_time?: string;
  uptime_seconds?: number;
  active_connections: number;
  total_requests: number;
  deployment_id?: string;
  health_status?: string;
  deployment_status?: string;
}

export interface SystemInfo {
  version: string;
  uptime_seconds: number;
  memory_usage_mb: number;
  cpu_usage_percent: number;
  active_threads: number;
  total_routes: number;
  total_fixtures: number;
}

export interface DashboardData {
  server_info: ServerInfo;
  system_info: DashboardSystemInfo;
  metrics: SimpleMetricsData;
  servers: ServerStatus[];
  recent_logs: RequestLog[];
  system: SystemInfo;
  cloud_metrics?: CloudDashboardMetrics;
}

export interface CloudDashboardMetrics {
  active_deployments: number;
  total_deployments: number;
  workspaces: number;
  services: number;
  fixtures: number;
  federations: number;
  requests_2xx: number;
  requests_4xx: number;
  requests_5xx: number;
  egress_bytes: number;
  period_start: string | null;
}

export interface LatencyMetrics {
  avg_response_time: number;
  min_response_time: number;
  max_response_time: number;
  p50_response_time: number;
  p95_response_time: number;
  p99_response_time: number;
  total_requests: number;
  service?: string;
  route?: string;
  histogram?: HistogramBucket[];
  p50?: number;
  p95?: number;
  p99?: number;
}

export interface FailureMetrics {
  total_errors: number;
  error_rate_percentage: number;
  error_by_status_code: Record<number, number>;
  service?: string;
  total_requests?: number;
  success_count?: number;
  failure_count?: number;
  status_codes?: Record<number, number>;
  error_rate?: number;
}

export interface HistogramBucket {
  le: number; // Less than or equal
  count: number;
  range?: string;
}

// ==================== PREFERENCES TYPES ====================

export interface UserPreferences {
  theme: UIThemePreferences;
  logs: LogPreferences;
  notifications: NotificationPreferences;
  search: SearchPreferences;
  ui: UIBehaviorPreferences;
}

export interface PreferencesState {
  preferences: UserPreferences;
  loading: boolean;
  error: string | null;
}

export interface PreferencesActions {
  updatePreferences: (preferences: Partial<UserPreferences>) => void;
  updateTheme: (themeUpdates: Partial<UIThemePreferences>) => void;
  updateLogs: (logsUpdates: Partial<LogPreferences>) => void;
  updateNotifications: (notificationsUpdates: Partial<NotificationPreferences>) => void;
  updateSearch: (searchUpdates: Partial<SearchPreferences>) => void;
  updateUI: (uiUpdates: Partial<UIBehaviorPreferences>) => void;
  loadPreferences: () => Promise<void>;
  savePreferences: () => Promise<void>;
  resetToDefaults: () => void;
}

export interface PreferencesStore extends PreferencesState, PreferencesActions {}

export interface UIThemePreferences {
  theme: 'light' | 'dark' | 'system';
  accentColor: string;
  fontSize: 'small' | 'medium' | 'large';
  highContrast: boolean;
}

export interface LogPreferences {
  autoScroll: boolean;
  pauseOnError: boolean;
  showTimestamps: boolean;
  compactView: boolean;
  defaultTimeRange: number;
  itemsPerPage: number;
}

export interface NotificationPreferences {
  enableSounds: boolean;
  showToasts: boolean;
  toastDuration: number;
  notifyOnErrors: boolean;
  notifyOnSuccess: boolean;
}

export interface SearchPreferences {
  defaultScope: 'all' | 'current' | 'logs' | 'services';
  searchHistory: string[];
  maxHistoryItems: number;
  caseSensitive: boolean;
  regexEnabled: boolean;
}

export interface UIBehaviorPreferences {
  sidebarCollapsed: boolean;
  defaultPage: string;
  confirmDelete: boolean;
  autoSave: boolean;
  keyboardShortcuts: boolean;
  serverTableDensity: 'compact' | 'normal' | 'comfortable';
}

// ==================== SERVICE TYPES ====================

export interface ServiceDeploymentInfo {
  id: string;
  name: string;
  url?: string | null;
  out_of_date: boolean;
}

export interface ServiceInfo {
  id: string;
  name: string;
  description?: string;
  baseUrl: string;
  enabled: boolean;
  routes: RouteInfo[];
  tags?: string[];
  createdAt: string;
  updatedAt: string;
  workspace_id?: string | null;
  deployments?: ServiceDeploymentInfo[];
}

export interface RouteInfo {
  id: string;
  path: string;
  method: string;
  description?: string;
  statusCode: number;
  responseBody?: unknown;
  /**
   * The nested `response` object an imported route was stored with. Written
   * back on every save, with `statusCode` and `responseBody` applied to it.
   */
  storedResponse?: Record<string, unknown>;
  responseHeaders?: Record<string, string>;
  delay?: number;
  tags?: string[];
  enabled?: boolean;
  request_count?: number;
  latency_ms?: number;
  error_count?: number;
  priority?: number;
  has_fixtures?: boolean;
  service_id?: string;
}

// ==================== API SERVICE TYPES ====================

export interface EnvironmentListResponse {
  environments: EnvironmentSummary[];
  total: number;
}

export interface EnvironmentVariablesResponse {
  variables: EnvironmentVariable[];
}

export interface CreateEnvironmentResponse {
  id: string;
  message: string;
}

// Legacy autocomplete response (use AutocompleteResponse below instead)
export interface LegacyAutocompleteResponse {
  suggestions: string[];
  total: number;
}

// Request types
export interface CreateEnvironmentRequest {
  name: string;
  description?: string;
  variables?: EnvironmentVariable[];
}

export interface UpdateEnvironmentRequest {
  name?: string;
  description?: string;
  variables?: EnvironmentVariable[];
}

export interface SetVariableRequest {
  key: string;
  value: string;
  encrypted?: boolean;
}

export interface AutocompleteSuggestion {
  text: string;
  display_text?: string;
  kind?: string;
  documentation?: string;
}

export interface AutocompleteResponse {
  suggestions: AutocompleteSuggestion[];
  start_position: number;
  end_position: number;
}

export interface AutocompleteRequest {
  input: string;
  cursor_position: number;
  context?: string;
}

export interface EnvironmentColor {
  hex: string;
  name: string;
}

export interface Environment {
  id: string;
  name: string;
  description?: string;
  color?: EnvironmentColor;
  createdAt: string;
  updatedAt: string;
  variables: EnvironmentVariable[];
}

export interface EnvironmentSummary {
  id: string;
  name: string;
  description?: string;
  variable_count: number;
  is_global?: boolean;
  active?: boolean;
  color?: EnvironmentColor;
  order?: number;
}

export interface EnvironmentVariable {
  id: string;
  key: string;
  value: string;
  encrypted: boolean;
  createdAt: string;
}

// ==================== UI COMPONENT TYPES ====================


export interface AlertProps {
  type: 'success' | 'error' | 'warning' | 'info';
  title?: string;
  children?: React.ReactNode;
}

export interface CardProps {
  title?: string;
  children: React.ReactNode;
  className?: string;
}

export interface ButtonProps {
  onClick?: () => void;
  disabled?: boolean;
  variant?: 'primary' | 'secondary' | 'danger';
  size?: 'sm' | 'md' | 'lg';
  children: React.ReactNode;
  className?: string;
}

export interface BadgeProps {
  variant?: 'success' | 'warning' | 'error' | 'info';
  children: React.ReactNode;
  className?: string;
}

export interface TableProps {
  columns: TableColumn[];
  data: unknown[];
  className?: string;
}

export interface TableColumn {
  key: string;
  label: string;
  render?: (value: unknown, row: unknown) => React.ReactNode;
}

export interface ModalProps {
  open: boolean;
  onClose: () => void;
  title?: string;
  children: React.ReactNode;
}

export interface InputProps {
  type?: 'text' | 'number' | 'email' | 'password';
  value: string;
  onChange: (e: React.ChangeEvent<HTMLInputElement>) => void;
  placeholder?: string;
  disabled?: boolean;
  className?: string;
}

export interface TextareaProps {
  value: string;
  onChange: (e: React.ChangeEvent<HTMLTextAreaElement>) => void;
  placeholder?: string;
  disabled?: boolean;
  rows?: number;
  className?: string;
}

export interface LabelProps {
  children: React.ReactNode;
  className?: string;
  required?: boolean;
}

export interface SelectProps {
  value: string;
  onValueChange: (value: string) => void;
  children: React.ReactNode;
  disabled?: boolean;
  className?: string;
}

export interface DialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  children: React.ReactNode;
}

export interface DialogContentProps {
  className?: string;
  children: React.ReactNode;
}

export interface DialogDescriptionProps {
  children: React.ReactNode;
}

export interface DialogFooterProps {
  children: React.ReactNode;
}

export interface DialogHeaderProps {
  children: React.ReactNode;
}

export interface DialogTitleProps {
  children: React.ReactNode;
}

export interface DialogTriggerProps {
  children: React.ReactNode;
  className?: string;
}

export interface TabsProps {
  value: string;
  onValueChange: (value: string) => void;
  children: React.ReactNode;
  className?: string;
}

export interface TabsContentProps {
  value: string;
  children: React.ReactNode;
}

export interface TabsListProps {
  children: React.ReactNode;
  className?: string;
}

export interface TabsTriggerProps {
  value: string;
  children: React.ReactNode;
  className?: string;
}

// ==================== RESPONSE HISTORY TYPES ====================

export interface ResponseHistoryEntry {
  executed_at: string;
  request_method: string;
  request_path: string;
  request_headers: Record<string, string>;
  request_body?: string;
  response_status_code: number;
  response_headers: Record<string, string>;
  response_body?: string;
  response_time_ms: number;
  response_size_bytes: number;
  error_message?: string;
}

export interface RequestHistoryResponse {
  history: ResponseHistoryEntry[];
  total: number;
}

// ==================== SPECIFIC PAGE TYPES ====================

// ImportPage types
export type ImportFormat = 'json' | 'yaml' | 'postman' | 'history';

export interface FileUploadProps {
  onFileSelect: (file: File, format: ImportFormat) => void;
  format: ImportFormat;
}

export interface PageHeaderProps {
  title: string;
  description?: string;
  icon?: React.ReactNode;
  actions?: React.ReactNode;
}

// MetricsPage types
export interface MetricData {
  label: string;
  value: number;
  color: string;
}

export interface SimpleBarChartProps {
  data: MetricData[];
  title: string;
}

// LogsPage types
export interface FilteredLog extends RequestLog {
  index: number;
}

export interface LogEntry {
  timestamp: string;
  status: number;
  method: string;
  url: string;
  responseTime: number;
  size: number;
  status_code?: number;
  response_time_ms?: number;
}

export interface ColumnType {
  key: string;
  label: string;
  sortable?: boolean;
  render?: (value: unknown, row: LogEntry) => React.ReactNode;
}

// PluginsPage types
export type PluginType = 'authentication' | 'template' | 'response' | 'datasource';
export type PluginStatus = 'active' | 'inactive' | 'error' | 'loading';

export interface PluginInfo {
  id: string;
  name: string;
  type: PluginType;
  enabled: boolean;
  status: PluginStatus;
  description?: string;
  version?: string;
  author?: string;
  created_at?: string;
  updated_at?: string;
  config?: Record<string, unknown>;
  error_message?: string;
}

export interface PluginListResponse {
  plugins: PluginInfo[];
  total: number;
}

export interface PluginMarketplaceItem {
  id: string;
  name: string;
  description: string;
  type: PluginType;
  version: string;
  author: string;
  downloads: number;
  rating: number;
  installed: boolean;
}

export interface InstallPluginRequest {
  source: 'marketplace' | 'file' | 'url';
  identifier: string; // marketplace ID, file path, or URL
  config?: Record<string, unknown>;
}

// WorkspacePage types
export interface Workspace {
  id: string;
  name: string;
  description?: string;
  createdAt: string;
  updatedAt: string;
  folders: Folder[];
  requests: Request[];
}

export interface WorkspaceSummary {
  id: string;
  name: string;
  description?: string;
  created_at: string;
  updated_at: string;
  is_active: boolean;
  config_count: number;
  service_count: number;
  request_count?: number;
  folder_count?: number;
}

export interface Folder {
  id: string;
  name: string;
  description?: string;
  requests: Request[];
  subfolders: Folder[];
}

export interface Request {
  id: string;
  name: string;
  method: 'GET' | 'POST' | 'PUT' | 'DELETE' | 'PATCH';
  path: string;
  status_code: number;
  response_body?: string;
}

export interface ImportData {
  format: ImportFormat;
  data: string;
  workspaceId?: string;
}

export interface ChainValidationResponse {
  valid: boolean;
  errors: string[];
  warnings: string[];
}

// ==================== CHAIN TYPES ====================

// Chain Summary
export interface ChainSummary {
  id: string;
  name: string;
  description?: string;
  tags: string[];
  enabled: boolean;
  linkCount: number;
}

// Chain List Response
export interface ChainListResponse {
  chains: ChainSummary[];
  total: number;
}

// Chain Execution Response
export interface ChainExecutionResponse {
  chainId: string;
  status: string;
  totalDurationMs: number;
  requestResults?: unknown;
  errorMessage?: string;
}

// Chain Creation Response
export interface ChainCreationResponse {
  id: string;
  message: string;
}

// Chain Configuration
export interface ChainConfig {
  enabled: boolean;
  maxChainLength: number;
  globalTimeoutSecs: number;
  enableParallelExecution: boolean;
}

// Chain Request
export interface ChainRequest {
  id: string;
  method: string;
  url: string;
  headers: Record<string, string>;
  body?: unknown;
  dependsOn: string[];
  timeoutSecs?: number;
  expectedStatus?: number[];
}

// Chain Link
export interface ChainLink {
  request: ChainRequest;
  extract: Record<string, string>;
  storeAs?: string;
  dependsOn?: string[];
}

// Chain Definition
export interface ChainDefinition {
  id: string;
  name: string;
  description?: string;
  config: ChainConfig;
  links: ChainLink[];
  variables: Record<string, unknown>;
  tags: string[];
}

// ==================== SYNC TYPES ====================

export interface SyncConfig {
  enabled: boolean;
  target_directory?: string;
  directory_structure: SyncDirectoryStructure;
  sync_direction: SyncDirection;
  include_metadata: boolean;
  realtime_monitoring: boolean;
  filename_pattern: string;
  exclude_pattern?: string;
  force_overwrite: boolean;
}

export type SyncDirectoryStructure = 'Flat' | 'Nested' | 'Grouped';

export type SyncDirection = 'Manual' | 'WorkspaceToDirectory' | 'Bidirectional';

export interface SyncStatus {
  workspace_id: string;
  enabled: boolean;
  target_directory?: string;
  sync_direction: SyncDirection;
  directory_structure?: SyncDirectoryStructure;
  realtime_monitoring: boolean;
  include_metadata?: boolean;
  filename_pattern?: string;
  exclude_pattern?: string;
  force_overwrite?: boolean;
  last_sync?: string;
  status: string;
}

export interface SyncChange {
  change_type: string;
  path: string;
  description: string;
  requires_confirmation: boolean;
}

export interface ConfigureSyncRequest {
  target_directory: string;
  sync_direction: SyncDirection;
  realtime_monitoring: boolean;
  directory_structure?: SyncDirectoryStructure;
  filename_pattern?: string;
  include_metadata?: boolean;
  exclude_pattern?: string;
  force_overwrite?: boolean;
}

export interface ConfirmSyncChangesRequest {
  workspace_id: string;
  changes: SyncChange[];
  apply_all: boolean;
}

// ==================== IMPORT TYPES ====================

export interface ImportRequest {
  content: string;
  filename?: string;
  environment?: string;
  base_url?: string;
  /** The format the document is imported as. Names the tab, so the server need not guess from the file name. */
  format?: 'postman' | 'insomnia' | 'curl' | 'openapi';
  /** Indexes into the preview's `routes` that are still ticked. Absent imports every route. */
  selected_routes?: number[];
}

export interface ImportRoute {
  method: string;
  path: string;
  name?: string;
  description?: string;
  headers?: Record<string, string>;
  body?: string;
  status_code?: number;
  response?: {
    status: number;
    headers: Record<string, string>;
    body: string;
  };
}

// Export for use in other files
export type { ImportRoute as ImportedRoute };

/** What an OpenAPI or Swagger preview read off the document. */
export interface ImportSpecInfo {
  title: string;
  version: string;
  /** The dialect and version as written, such as "OpenAPI 3.0.3" or "Swagger 2.0". */
  spec_type: string;
}

export interface ImportResponse {
  success: boolean;
  routes?: ImportRoute[];
  variables?: Record<string, string>;
  warnings: string[];
  error?: string;
  /** How many workspace requests the server created. */
  imported?: number;
  /** Service that received routes in cloud mode. */
  service_id?: string;
  /** How many service routes the server added in cloud mode. */
  routes_added?: number;
  /** How many service routes were already present in cloud mode. */
  routes_skipped?: number;
  /** What the server says about an import that worked. */
  message?: string;
  spec?: ImportSpecInfo;
}

export interface ImportToWorkspaceRequest {
  format: string;
  data: string;
  filename?: string;
  folder_id?: string;
  create_folders?: boolean;
  selected_routes?: number[];
  service_id?: string;
  new_service_name?: string;
}

export interface ImportHistoryEntry {
  id: string;
  format: string;
  timestamp: string;
  routeCount: number;
  routes_count?: number; // Alias for routeCount
  success: boolean;
  filename?: string;
  variables_count?: number;
  warnings_count?: number;
  environment?: string;
  base_url?: string;
  error_message?: string;
  /** Cloud-only: service that received the imported routes. */
  service_id?: string;
  /** Cloud-only: routes already present on the target service. */
  routes_skipped?: number;
}

export interface ImportHistoryResponse {
  imports: ImportHistoryEntry[];
  total: number;
}

// ==================== ENCRYPTION TYPES ====================

export interface EncryptionStatus {
  enabled: boolean;
  algorithm?: string;
  key_id?: string;
  last_rotated?: string;
  backupKey?: string;
  masterKeySet?: boolean;
  workspaceKeySet?: boolean;
}

export interface AutoEncryptionConfig {
  enabled: boolean;
  patterns?: string[];
  algorithm?: string;
  sensitiveHeaders?: string[];
  sensitiveFields?: string[];
  sensitiveEnvVars?: string[];
  customPatterns?: string[];
}

export interface SecurityCheckResult {
  passed: boolean;
  checks: Array<{
    name: string;
    passed: boolean;
    message?: string;
  }>;
  isSecure?: boolean;
  warnings?: string[];
  errors?: string[];
  recommendations?: string[];
}

export interface SecurityWarning {
  severity: 'low' | 'medium' | 'high';
  message: string;
  details?: string;
}

// ==================== WORKSPACE API TYPES ====================

export interface CreateWorkspaceRequest {
  name: string;
  description?: string;
}

export interface UpdateWorkspaceRequest {
  name?: string;
  description?: string;
}

export interface WorkspaceStats {
  total_requests: number;
  active_routes: number;
  last_request_at?: string;
  created_at: string;
  avg_response_time_ms: number;
}

export interface MockEnvironmentResponse {
  name: string;
  id: string;
  workspace_id: string;
  reality_config?: Record<string, unknown> | null;
  chaos_config?: Record<string, unknown> | null;
  drift_budget_config?: Record<string, unknown> | null;
}

export interface MockEnvironmentManagerResponse {
  workspace_id: string;
  active_environment?: string;
  environments: MockEnvironmentResponse[];
}

export interface UpdateMockEnvironmentRequest {
  reality_config?: Record<string, unknown> | null;
  chaos_config?: Record<string, unknown> | null;
  drift_budget_config?: Record<string, unknown> | null;
}


export interface CreateFolderRequest {
  name: string;
  description?: string;
  parent_id?: string;
}

export interface CreateRequestRequest {
  name: string;
  description?: string;
  method: string;
  path: string;
  status_code?: number;
  response_body?: string;
  folder_id?: string;
}

export interface FolderSummary {
  id: string;
  name: string;
  description?: string;
  parent_id?: string;
  subfolder_count: number;
  request_count: number;
  created_at: string;
  updated_at: string;
}

export interface RequestSummary {
  id: string;
  name: string;
  description?: string;
  method: string;
  path: string;
  status_code: number;
  created_at: string;
  updated_at: string;
}

export interface WorkspaceListResponse {
  workspaces: WorkspaceSummary[];
}

export interface WorkspaceDetail {
  summary: WorkspaceSummary;
  folders: FolderSummary[];
  requests: RequestSummary[];
}

export interface FolderDetail {
  summary: FolderSummary;
  requests: RequestSummary[];
}

export interface WorkspaceResponse {
  workspace: WorkspaceDetail;
}

export interface CreateWorkspaceResponse {
  data: {
    id: string;
    message: string;
  };
}

export interface FolderResponse {
  folder: FolderDetail;
}

export interface CreateFolderResponse {
  id: string;
  message: string;
}

export interface CreateRequestResponse {
  id: string;
  message: string;
}

export interface ExecuteRequestRequest {
  variables?: Record<string, unknown>;
}

export interface ExecuteRequestResponse {
  executed_at: string;
  request_method: string;
  request_path: string;
  request_headers: Record<string, string>;
  request_body?: string;
  response_status_code: number;
  response_headers: Record<string, string>;
  response_body?: string;
  response_time_ms: number;
  response_size_bytes: number;
  error_message?: string;
}

// ==================== ADMIN API TYPES ====================

export interface HealthCheck {
  status: string;
  services: Record<string, string>;
  last_check: string;
  issues: string[];
}

export interface RestartStatus {
  restarting: boolean;
  progress: number;
  message: string;
}

export interface ConfigurationState {
  valid: boolean;
  errors: string[];
  warnings: string[];
}

// Configuration data interfaces
export interface LatencyConfig {
  enabled: boolean;
  base_ms: number;
  jitter_ms: number;
  tag_overrides: Record<string, number>;
}

export interface FaultConfig {
  enabled: boolean;
  failure_rate: number;
  status_codes: number[];
}

export interface ServerProxyConfig {
  enabled: boolean;
  upstream_url: string | null;
  timeout_seconds: number;
}

export interface ValidationConfig {
  mode: string;
  aggregate_errors: boolean;
  validate_responses: boolean;
  overrides: Record<string, string>;
}

export interface ProtocolsConfig {
  http: boolean;
  graphql: boolean;
  grpc: boolean;
  websocket: boolean;
  smtp: boolean;
  mqtt: boolean;
  ftp: boolean;
  kafka: boolean;
  rabbitmq: boolean;
  amqp: boolean;
  tcp: boolean;
}

export interface BandwidthConfig {
  enabled: boolean;
  max_bytes_per_sec: number;
  burst_capacity_bytes: number;
}

export interface BurstLossConfig {
  enabled: boolean;
  burst_probability: number;
  burst_duration_ms: number;
  loss_rate_during_burst: number;
  recovery_time_ms: number;
}

export interface TrafficShapingConfig {
  enabled: boolean;
  bandwidth: BandwidthConfig;
  burst_loss: BurstLossConfig;
}

export type AiMode = 'live' | 'generate_once_freeze';

export interface ServerConfiguration {
  latency: LatencyConfig;
  faults: FaultConfig;
  proxy: ServerProxyConfig;
  validation: ValidationConfig;
  protocols?: ProtocolsConfig;
  traffic_shaping?: TrafficShapingConfig;
  ai_mode?: AiMode | null;
}

export interface SmokeTestResult {
  test_name: string;
  passed: boolean;
  response_time_ms?: number;
  error_message?: string;
}

export interface SmokeTestContext {
  suite_name: string;
  total_tests: number;
  passed_tests: number;
  failed_tests: number;
  start_time: string;
  end_time?: string;
}

export interface FileContentRequest {
  file_path: string;
  file_type: string;
}

export interface FileContentResponse {
  content: string;
  encoding: string;
  size: number;
}

export interface SaveFileRequest {
  file_path: string;
  content: string;
}

// ==================== VERIFICATION TYPES ====================

export interface VerificationRequest {
  method?: string;
  path?: string;
  query_params?: Record<string, string>;
  headers?: Record<string, string>;
  body_pattern?: string;
}

export type VerificationCount =
  | { type: 'exactly'; value: number }
  | { type: 'at_least'; value: number }
  | { type: 'at_most'; value: number }
  | { type: 'never' }
  | { type: 'at_least_once' };

export interface VerificationResult {
  matched: boolean;
  count: number;
  expected: VerificationCount;
  matches: RequestLog[];
  error_message?: string;
}

// Re-export graph types
export type {
  GraphData,
  GraphNode,
  GraphEdge,
  GraphCluster,
} from './graph';

// ==================== BEHAVIORAL CLONING TYPES ====================

export interface FlowStep {
  index: number;
  request_id: string;
  step_label?: string;
  timing_ms?: number;
}

export interface Flow {
  id: string;
  name?: string;
  description?: string;
  created_at: string;
  tags: string[];
  step_count: number;
  steps?: FlowStep[];
}

export interface FlowListResponse {
  flows: Flow[];
  total: number;
}

export interface TagFlowRequest {
  name?: string;
  description?: string;
  tags?: string[];
}

export interface CompileFlowRequest {
  scenario_name: string;
  flex_mode?: boolean;
}

export interface CompileFlowResponse {
  scenario_id: string;
  scenario_name: string;
  version: string;
  message: string;
}

export interface Scenario {
  id: string;
  name: string;
  version: string;
  description?: string;
  created_at: string;
  updated_at: string;
  tags: string[];
  /// Metadata indicating if this scenario was AI-generated
  ai_generated?: boolean;
  /// Metadata indicating if this scenario is frozen (deterministic mode)
  frozen?: boolean;
  /// Path to frozen artifact file if frozen
  frozen_path?: string;
}

export interface ScenarioStep {
  step_id: string;
  label?: string;
  method: string;
  path: string;
  status_code: number;
  timing_ms?: number;
}

export interface ScenarioDetail extends Scenario {
  strict_mode: boolean;
  steps: ScenarioStep[];
  step_count: number;
  state_variables: number;
}

export interface ScenarioListResponse {
  scenarios: Scenario[];
  total: number;
}
