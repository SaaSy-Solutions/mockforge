import { confirmAction } from '../components/ui/ConfirmationDialog';
/**
 * Hosted Mocks Deployment Page
 *
 * Manage cloud-hosted mock service deployments
 */

import React, { useState, useEffect, useCallback, useRef } from 'react';
import { Link as RouterLink, useNavigate, useSearchParams } from 'react-router-dom';
import { PageHeader, EmptyState as DSEmptyState } from '@/components/ui/DesignSystem';
import { useHostedMockStream } from '@/hooks/useHostedMockStream';
import { managementDocsUrl, useManagementToken } from '@/hooks/useManagementToken';
import { useFlyRuntimeLogs } from '@/hooks/useFlyRuntimeLogs';
import { useRuntimeRequests } from '@/hooks/useRuntimeRequests';
import {
  useDeploymentCaptures,
  fetchCaptureResponse,
  type DeploymentCapture,
  type DeploymentCaptureResponse,
} from '@/hooks/useDeploymentCaptures';
import {
  useDeploymentTraces,
  fetchTraceSpans,
  type TraceSummary,
  type TraceSpan,
} from '@/hooks/useDeploymentTraces';
import { useDeploymentStateMachines } from '@/hooks/useDeploymentStateMachines';
import { AuthNotEnforcedNotice } from '@/components/hosted/AuthNotEnforcedNotice';
import { StatefulSetting } from '@/components/hosted/StatefulSetting';
import { ManagementTokenField } from '@/components/hosted/ManagementTokenField';
import { CopyButton } from '@/components/ui/CopyButton';
import { DeploymentWorkspaceEditor, DeploymentWorkspaceSelect } from '@/components/hosted/DeploymentWorkspaceField';
import { DeployVerificationNoticeView } from '@/components/hosted/DeployVerificationNotice';
import { useDeployVerificationGate } from '@/hooks/useDeployVerificationGate';
import { getAuthToken } from '@/services/tokenStorage';
import { isVerifiedOwnerRefusal, verifiedOwnerGateCopy } from '@/services/verifiedOwnerGate';
import { useWorkspaceStore } from '@/stores/useWorkspaceStore';
import { isCloudMode } from '@/utils/cloudMode';
import { hostedMockState, type HostedMockHealth } from '@/utils/hostedMockState';
import { useI18n } from '@/i18n/I18nProvider';
import {
  Box,
  Card,
  Grid,
  Typography,
  Button,
  Checkbox,
  Chip,
  IconButton,
  Dialog,
  DialogTitle,
  DialogContent,
  DialogActions,
  TextField,
  Alert,
  LinearProgress,
  Table,
  TableBody,
  TableCell,
  TableContainer,
  TableHead,
  TableRow,
  Paper,
  Tabs,
  Tab,
  List,
  ListItem,
  ListItemText,
  Divider,
  Tooltip,
  CircularProgress,
  FormControl,
  FormControlLabel,
  InputLabel,
  Select,
  MenuItem,
} from '@mui/material';
import {
  Add as AddIcon,
  Delete as DeleteIcon,
  Refresh as RefreshIcon,
  OpenInNew as OpenInNewIcon,
  CheckCircle as CheckCircleIcon,
  Error as ErrorIcon,
  Pending as PendingIcon,
  CloudUpload as CloudUploadIcon,
  Stop as StopIcon,
  Visibility as ViewIcon,
  Code as CodeIcon,
  Assessment as AssessmentIcon,
  Replay as ReplayIcon,
  Language as LanguageIcon,
  UploadFile as UploadFileIcon,
  PlayArrow as PlayArrowIcon,
  InfoOutlined as InfoOutlinedIcon,
  Timeline as TimelineIcon,
  FiberManualRecord as FiberManualRecordIcon,
  Send as SendIcon,
  Warning as WarningIcon,
} from '@mui/icons-material';

const FLY_REGIONS: { code: string; label: string }[] = [
  { code: 'iad', label: 'Ashburn, Virginia (US East)' },
  { code: 'ord', label: 'Chicago, Illinois (US Central)' },
  { code: 'sjc', label: 'San Jose, California (US West)' },
  { code: 'sea', label: 'Seattle, Washington (US West)' },
  { code: 'lhr', label: 'London, United Kingdom' },
  { code: 'fra', label: 'Frankfurt, Germany' },
  { code: 'ams', label: 'Amsterdam, Netherlands' },
  { code: 'cdg', label: 'Paris, France' },
  { code: 'nrt', label: 'Tokyo, Japan' },
  { code: 'sin', label: 'Singapore' },
  { code: 'syd', label: 'Sydney, Australia' },
  { code: 'gru', label: 'São Paulo, Brazil' },
];

// Null-tolerant byte formatter for runtime-request rows where the shipper may
// omit byte counts. SI units (base-1000) to match formatBytes in
// UsageDashboardPage and the backend's egress accounting.
const formatBytes = (bytes?: number | null): string => {
  if (bytes === null || bytes === undefined) return '—';
  if (bytes === 0) return '0 B';
  const k = 1000;
  const sizes = ['B', 'KB', 'MB', 'GB', 'TB'];
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(k)), sizes.length - 1);
  return `${parseFloat((bytes / Math.pow(k, i)).toFixed(2))} ${sizes[i]}`;
};

type DeploymentProtocol =
  | 'http'
  | 'websocket'
  | 'graphql'
  | 'grpc'
  | 'smtp'
  | 'mqtt'
  | 'kafka'
  | 'amqp'
  | 'tcp';

interface Deployment {
  id: string;
  org_id: string;
  service_id?: string | null;
  service_name?: string | null;
  service_out_of_date?: boolean;
  project_id?: string;
  workspace_id?: string | null;
  name: string;
  slug: string;
  description?: string;
  status: 'pending' | 'deploying' | 'active' | 'stopped' | 'failed' | 'deleting';
  deployment_url?: string;
  openapi_spec_url?: string;
  region?: string;
  instance_type?: string;
  health_status: HostedMockHealth;
  error_message?: string;
  enabled_protocols?: DeploymentProtocol[];
  upstream_url?: string;
  stateful?: boolean;
  /** Whether calls must carry the credentials the spec declares. */
  enforce_auth?: boolean;
  spec_declares_security?: boolean | null;
  /**
   * Whether enforce_auth protects anything: false when the served spec
   * declares no security scheme, so the mock is publicly reachable (#1981).
   * `null` when the registry can't tell: an isolated runtime, or a spec
   * snapshot awaiting redeploy.
   */
  auth_effective?: boolean | null;
  /** With auth on, spec operations still served without credentials. */
  public_operation_count?: number | null;
  created_at: string;
  updated_at: string;
}

interface DeploymentLog {
  id: string;
  level: 'info' | 'warning' | 'error' | 'debug';
  message: string;
  metadata: Record<string, any>;
  created_at: string;
}

interface DeploymentMetrics {
  requests: number;
  requests_2xx: number;
  requests_4xx: number;
  requests_5xx: number;
  egress_bytes: number;
  avg_response_time_ms: number;
  period_start: string;
}

interface WebhookSecretMetadata {
  name: string;
  updated_at: string;
}

interface WebhookSimulationEventDraft {
  event_type: string;
  payload: string;
  delay_ms: string;
}

interface WebhookSimulationResult {
  event_type: string;
  status: number | null;
  error: string | null;
  duration_ms: number;
}

const WEBHOOK_PROVIDERS = [
  'clerk',
  'discord',
  'github',
  'lemon-squeezy',
  'paddle',
  'resend',
  'sendgrid',
  'shopify',
  'slack',
  'stripe',
  'svix',
  'twilio',
];

type ValidationOverlayScalar = string | number | boolean;

interface ValidationOverlayEntry {
  schema: string;
  property: string;
  add_enum?: ValidationOverlayScalar[];
  relax_format?: boolean;
}

const parseValidationOverlayValues = (input: string): ValidationOverlayScalar[] => {
  const scalar = (token: string): ValidationOverlayScalar => {
    if (token === 'true') return true;
    if (token === 'false') return false;
    if (token.startsWith('"') && token.endsWith('"') && token.length >= 2) {
      try {
        const parsed: unknown = JSON.parse(token);
        if (typeof parsed === 'string') return parsed;
      } catch {
        return token;
      }
    }
    if (/^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i.test(token)) {
      return Number(token);
    }
    return token;
  };
  return input.split(',').map((part) => part.trim()).filter(Boolean).map(scalar);
};

const formatValidationOverlayScalar = (value: ValidationOverlayScalar): string =>
  typeof value === 'string' ? value : JSON.stringify(value);

interface ProjectOption {
  id: string;
  name: string;
  slug: string;
}

export const HostedMocksPage: React.FC = () => {
  const { t } = useI18n();
  const routerNavigate = useNavigate();
  const [searchParams, setSearchParams] = useSearchParams();
  const specUploadInput = useRef<HTMLInputElement>(null);

  const navigateToExplorer = useCallback((deployment: Deployment) => {
    if (!deployment.deployment_url) return;
    // Store deployment context for the ApiExplorerPage
    window.__mockforge_explorer_deployment = {
      id: deployment.id,
      name: deployment.name,
      deployment_url: deployment.deployment_url,
      status: deployment.status,
      openapi_spec_url: deployment.openapi_spec_url,
    };
    routerNavigate('/api-explorer');
  }, [routerNavigate]);
  const [deployments, setDeployments] = useState<Deployment[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Why the Deploy control's last request was refused. Kept apart from `error`
  // so it is shown at that control, and not in the page-wide alert (#1900).
  const [deployError, setDeployError] = useState<string | null>(null);
  const [slugEdited, setSlugEdited] = useState(false);
  const [createModalOpen, setCreateModalOpen] = useState(false);
  const [selectedDeployment, setSelectedDeployment] = useState<Deployment | null>(null);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [detailsTab, setDetailsTab] = useState(0);
  const [logs, setLogs] = useState<DeploymentLog[]>([]);
  const [metrics, setMetrics] = useState<DeploymentMetrics | null>(null);
  const [logsLoading, setLogsLoading] = useState(false);
  const [metricsLoading, setMetricsLoading] = useState(false);

  // Create deployment form state
  const [formData, setFormData] = useState({
    name: '',
    slug: '',
    description: '',
    config_json: '{}',
    openapi_spec_url: '',
    upstream_url: '',
    region: 'iad',
    project_id: '',
    stateful: false,
  });
  const [deployService, setDeployService] = useState<{ id: string; name: string } | null>(null);

  // Services links here with a service id in the query. Consume the query once
  // so cancelling the dialog does not immediately reopen it.
  const serviceIdParam = searchParams.get('service_id');
  const serviceNameParam = searchParams.get('service_name');
  useEffect(() => {
    if (!serviceIdParam) return;
    const service = { id: serviceIdParam, name: serviceNameParam || 'Selected service' };
    setDeployService(service);
    setFormData((previous) => previous.name ? previous : { ...previous, name: service.name });
    setCreateModalOpen(true);
    const next = new URLSearchParams(searchParams);
    next.delete('service_id');
    next.delete('service_name');
    setSearchParams(next, { replace: true });
  }, [serviceIdParam, serviceNameParam, searchParams, setSearchParams]);

  // The workspace a new hosted mock is deployed into (#1905). The dialog used
  // to open on "No workspace" whatever workspace was current in the app, so a
  // first mock landed outside the workspace its owner had just made. It now
  // starts in the current workspace: the one active across the app. Only a
  // workspace the registry lists counts, because the active one is remembered
  // by the browser and is not trusted until the server lists it.
  const workspaces = useWorkspaceStore((s) => s.workspaces);
  const activeWorkspaceId = useWorkspaceStore((s) => s.activeWorkspace?.id ?? '');
  const loadWorkspaces = useWorkspaceStore((s) => s.loadWorkspaces);
  const currentWorkspaceId = workspaces.some((w) => w.id === activeWorkspaceId) ? activeWorkspaceId : '';
  // What the user chose in the picker. `null` until they choose, so that a
  // current workspace which arrives late still applies. A choice is kept from
  // then on, "No workspace" (the empty string) included.
  const [pickedWorkspaceId, setPickedWorkspaceId] = useState<string | null>(null);
  const deployWorkspaceId = pickedWorkspaceId ?? currentWorkspaceId;
  useEffect(() => {
    if (createModalOpen && isCloudMode() && workspaces.length === 0) void loadWorkspaces();
  }, [createModalOpen, workspaces.length, loadWorkspaces]);

  // Hosted deployments serve HTTP only today. Non-HTTP protocols stay visible
  // as coming-soon options, but cannot be selected or sent (#1925).
  const [selectedProtocol, setSelectedProtocol] = useState<DeploymentProtocol>('http');
  const [enforceAuth, setEnforceAuth] = useState(true);

  const protocolOptions: Array<{ id: DeploymentProtocol; label: string; hint: string }> = [
    { id: 'http', label: 'HTTP', hint: 'HTTP service on port 3000' },
    { id: 'grpc', label: 'gRPC', hint: 'HTTP/2 service on port 50051' },
    { id: 'smtp', label: 'SMTP', hint: 'Mock SMTP server on port 2525' },
    { id: 'mqtt', label: 'MQTT', hint: 'MQTT broker on port 1883' },
    { id: 'kafka', label: 'Kafka', hint: 'Kafka broker on port 9092' },
    { id: 'amqp', label: 'AMQP', hint: 'AMQP broker on port 5672' },
    { id: 'tcp', label: 'Raw TCP', hint: 'Custom TCP server on port 9999' },
  ];

  const hostedProtocolAvailable = (id: DeploymentProtocol) => id === 'http';

  const selectProtocol = (id: DeploymentProtocol) => {
    if (!hostedProtocolAvailable(id)) return;
    setSelectedProtocol(id);
  };
  const [creating, setCreating] = useState(false);
  const [uploadingSpec, setUploadingSpec] = useState(false);
  const [redeployingId, setRedeployingId] = useState<string | null>(null);
  const [lifecycleId, setLifecycleId] = useState<string | null>(null);
  const [customDomain, setCustomDomain] = useState('');
  const [settingDomain, setSettingDomain] = useState(false);
  const [projects, setProjects] = useState<ProjectOption[]>([]);
  const [projectsLoadError, setProjectsLoadError] = useState<string | null>(null);
  const [capabilities, setCapabilities] = useState({ paid: true, plugins: false, protocols_beyond_http: false });
  const [capabilitiesLoaded, setCapabilitiesLoaded] = useState(false);
  const [capabilitiesFetchSucceeded, setCapabilitiesFetchSucceeded] = useState(false);

  // One read of the registry's verified-owner gate (#1900) feeds both the
  // notice on this page and the one in the deploy dialog, so the two cannot
  // disagree once the email is verified.
  const deployVerification = useDeployVerificationGate(isCloudMode());
  const { refresh: refreshDeployVerification } = deployVerification;
  useEffect(() => {
    // The user may have verified their email in another tab since this page
    // was loaded, so the gate is read again each time the dialog opens. A
    // refresh, not a re-check: only "I've verified my email" is allowed to
    // answer "still not verified".
    if (createModalOpen) void refreshDeployVerification();
  }, [createModalOpen, refreshDeployVerification]);

  useEffect(() => {
    const token = getAuthToken();
    if (!token) return;
    fetch('/api/v1/hosted-mocks/capabilities', { credentials: 'include', headers: { Authorization: `Bearer ${token}` } })
      .then((response) => response.ok ? response.json() : null)
      .then((data) => { if (data) { setCapabilities(data); setCapabilitiesFetchSucceeded(true); } })
      .finally(() => setCapabilitiesLoaded(true))
      .catch(() => {});
  }, []);

  // Real-time stream for the selected hosted mock deployment.
  // This goes direct to the deployment's `/__mockforge/ws` and gives
  // structured request log events (method/path/status/latency).
  const streamEnabled = detailsOpen && selectedDeployment?.status === 'active';
  const streamUrl = streamEnabled ? selectedDeployment?.deployment_url : undefined;
  // The stream and the docs link both need the deployment's management
  // token; without HostedMockUpdate the registry refuses it and the stream
  // is shown as unavailable instead of retrying.
  const managementToken = useManagementToken(
    selectedDeployment?.deployment_url ? selectedDeployment.id : null,
    detailsOpen,
  );
  const streamTokenUnavailable = !!streamEnabled && managementToken.status === 'unavailable';
  const {
    connected: streamConnected,
    logs: streamLogs,
    metrics: streamMetrics,
  } = useHostedMockStream(streamUrl, {
    enabled: !!streamEnabled,
    managementToken: managementToken.token,
  });

  // Fly runtime logs (container stdout/stderr) via the registry server's SSE
  // proxy. Complementary to the deployment WS stream above: works even when
  // the app's WS endpoint isn't reachable, captures startup logs, etc.
  const flyLogsEnabled = detailsOpen && !!selectedDeployment;
  const {
    entries: flyLogEntries,
    connected: flyLogsConnected,
    notConfigured: flyLogsNotConfigured,
    error: flyLogsError,
  } = useFlyRuntimeLogs(flyLogsEnabled ? selectedDeployment?.id : undefined, {
    enabled: flyLogsEnabled,
  });

  // Structured request log feed (#232). Polls the registry server's
  // /runtime-requests endpoint, which is populated by the in-container log
  // shipper. Surfaces in the new "Requests" tab below.
  const {
    rows: runtimeRequestRows,
    loading: runtimeRequestsLoading,
    error: runtimeRequestsError,
    refetch: refetchRuntimeRequests,
  } = useRuntimeRequests(detailsOpen ? selectedDeployment?.id : undefined, {
    enabled: detailsOpen && !!selectedDeployment,
  });

  // Filters for the Requests tab. Pure client-side — the rows are
  // already buffered by the hook so filtering doesn't trigger refetches.
  type RequestsStatusFilter = 'all' | '2xx' | '4xx' | '5xx';
  const [requestsStatusFilter, setRequestsStatusFilter] = useState<RequestsStatusFilter>('all');
  const [requestsPathFilter, setRequestsPathFilter] = useState('');

  const filteredRequestRows = React.useMemo(() => {
    const pathQuery = requestsPathFilter.trim().toLowerCase();
    return runtimeRequestRows.filter((row) => {
      if (requestsStatusFilter !== 'all') {
        const bucket = Math.floor(row.status / 100);
        if (requestsStatusFilter === '2xx' && bucket !== 2) return false;
        if (requestsStatusFilter === '4xx' && bucket !== 4) return false;
        if (requestsStatusFilter === '5xx' && bucket !== 5) return false;
      }
      if (pathQuery && !row.path.toLowerCase().includes(pathQuery)) {
        return false;
      }
      return true;
    });
  }, [runtimeRequestRows, requestsStatusFilter, requestsPathFilter]);

  // Recorder captures (#234) via the cloud proxy. The recorder library
  // stores full request/response pairs on the deployment's local SQLite;
  // the registry server proxies the read API so the data is reachable
  // from the admin UI without exposing the deployment URL to the browser.
  const {
    captures: recorderCaptures,
    loading: capturesLoading,
    error: capturesError,
    refetch: refetchCaptures,
  } = useDeploymentCaptures(detailsOpen ? selectedDeployment?.id : undefined, {
    enabled: detailsOpen && !!selectedDeployment,
  });

  // Filters for the Captures tab. Mirrors the Requests tab UX so a user
  // who learns one knows the other. Status filter buckets HTTP responses
  // (recorder also captures non-HTTP protocols where status is null —
  // those count as 'all' but are excluded from the 2xx/4xx/5xx buckets).
  const [capturesStatusFilter, setCapturesStatusFilter] =
    useState<RequestsStatusFilter>('all');
  const [capturesPathFilter, setCapturesPathFilter] = useState('');

  const filteredCaptures = React.useMemo(() => {
    const pathQuery = capturesPathFilter.trim().toLowerCase();
    return recorderCaptures.filter((capture) => {
      if (capturesStatusFilter !== 'all') {
        if (capture.status_code == null) return false;
        const bucket = Math.floor(capture.status_code / 100);
        if (capturesStatusFilter === '2xx' && bucket !== 2) return false;
        if (capturesStatusFilter === '4xx' && bucket !== 4) return false;
        if (capturesStatusFilter === '5xx' && bucket !== 5) return false;
      }
      if (pathQuery && !capture.path.toLowerCase().includes(pathQuery)) {
        return false;
      }
      return true;
    });
  }, [recorderCaptures, capturesStatusFilter, capturesPathFilter]);
  const [selectedCapture, setSelectedCapture] = useState<DeploymentCapture | null>(null);
  const [selectedCaptureResponse, setSelectedCaptureResponse] =
    useState<DeploymentCaptureResponse | null>(null);
  const [captureResponseLoading, setCaptureResponseLoading] = useState(false);
  const [replayResult, setReplayResult] = useState<unknown | null>(null);
  const [replayLoading, setReplayLoading] = useState(false);
  const [replayError, setReplayError] = useState<string | null>(null);

  // Currently bound custom domain (null = none). Read on Overview tab
  // open; cleared with the Remove button. Used to show the user what's
  // wired vs. let them set a new one without first looking at the URL.
  const [activeCustomDomain, setActiveCustomDomain] = useState<string | null>(null);
  const [activeCustomDomainLoading, setActiveCustomDomainLoading] = useState(false);
  const [removingDomain, setRemovingDomain] = useState(false);
  const [webhookSecrets, setWebhookSecrets] = useState<WebhookSecretMetadata[]>([]);
  const [webhookSecretsLoading, setWebhookSecretsLoading] = useState(false);
  const [webhookSecretsError, setWebhookSecretsError] = useState<string | null>(null);
  const [webhookSecretName, setWebhookSecretName] = useState('');
  const [webhookSecretValue, setWebhookSecretValue] = useState('');
  const [settingWebhookSecret, setSettingWebhookSecret] = useState(false);
  const [removingWebhookSecret, setRemovingWebhookSecret] = useState<string | null>(null);
  const emptySimulationEvent = (): WebhookSimulationEventDraft => ({ event_type: '', payload: '{}', delay_ms: '' });
  const [webhookSimulationOpen, setWebhookSimulationOpen] = useState(false);
  const [simulationTargetUrl, setSimulationTargetUrl] = useState('');
  const [simulationProvider, setSimulationProvider] = useState('github');
  const [simulationSecretName, setSimulationSecretName] = useState('');
  const [simulationEvents, setSimulationEvents] = useState<WebhookSimulationEventDraft[]>([emptySimulationEvent()]);
  const [simulationResults, setSimulationResults] = useState<WebhookSimulationResult[]>([]);
  const [simulationError, setSimulationError] = useState<string | null>(null);
  const [sendingSimulation, setSendingSimulation] = useState(false);
  const [validationOverlayEntries, setValidationOverlayEntries] = useState<ValidationOverlayEntry[]>([]);
  const [validationOverlayLoading, setValidationOverlayLoading] = useState(false);
  const [validationOverlayError, setValidationOverlayError] = useState<string | null>(null);
  const [overlaySchema, setOverlaySchema] = useState('');
  const [overlayProperty, setOverlayProperty] = useState('');
  const [overlayEnumValues, setOverlayEnumValues] = useState('');
  const [overlayAcceptAnyFormat, setOverlayAcceptAnyFormat] = useState(false);
  const [savingValidationOverlay, setSavingValidationOverlay] = useState(false);
  const [removingValidationOverlay, setRemovingValidationOverlay] = useState<number | null>(null);
  const refreshCustomDomain = useCallback(async (deploymentId: string) => {
    setActiveCustomDomainLoading(true);
    const token = getAuthToken();
    if (!token) {
      setActiveCustomDomainLoading(false);
      return;
    }
    try {
      const resp = await fetch(`/api/v1/hosted-mocks/${encodeURIComponent(deploymentId)}/custom-domain`, { credentials: 'include', headers: { Authorization: `Bearer ${token}` } });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      setActiveCustomDomain(typeof data?.hostname === 'string' ? data.hostname : null);
    } catch {
      setActiveCustomDomain(null);
    } finally {
      setActiveCustomDomainLoading(false);
    }
  }, []);
  useEffect(() => {
    if (detailsOpen && detailsTab === 0 && selectedDeployment) {
      void refreshCustomDomain(selectedDeployment.id);
    } else if (!detailsOpen) {
      setActiveCustomDomain(null);
    }
  }, [detailsOpen, detailsTab, selectedDeployment, refreshCustomDomain]);

  const refreshWebhookSecrets = useCallback(async (deploymentId: string) => {
    setWebhookSecretsLoading(true);
    setWebhookSecretsError(null);
    const token = getAuthToken();
    if (!token) {
      setWebhookSecrets([]);
      setWebhookSecretsLoading(false);
      return;
    }
    try {
      const response = await fetch(`/api/v1/hosted-mocks/${encodeURIComponent(deploymentId)}/webhook-secrets`, {
        credentials: 'include',
        headers: { Authorization: `Bearer ${token}` },
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data = await response.json();
      setWebhookSecrets(Array.isArray(data) ? data : []);
    } catch {
      setWebhookSecrets([]);
      setWebhookSecretsError('Webhook secrets could not be loaded.');
    } finally {
      setWebhookSecretsLoading(false);
    }
  }, []);

  useEffect(() => {
    if (detailsOpen && detailsTab === 0 && selectedDeployment) {
      void refreshWebhookSecrets(selectedDeployment.id);
    } else if (!detailsOpen) {
      setWebhookSecrets([]);
      setWebhookSecretsError(null);
      setWebhookSecretName('');
      setWebhookSecretValue('');
    }
  }, [detailsOpen, detailsTab, selectedDeployment, refreshWebhookSecrets]);

  const refreshValidationOverlay = useCallback(async (deploymentId: string) => {
    setValidationOverlayLoading(true);
    setValidationOverlayError(null);
    const token = getAuthToken();
    if (!token) {
      setValidationOverlayEntries([]);
      setValidationOverlayLoading(false);
      return;
    }
    try {
      const response = await fetch(`/api/v1/hosted-mocks/${encodeURIComponent(deploymentId)}/validation-overlay`, {
        credentials: 'include',
        headers: { Authorization: `Bearer ${token}` },
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data: unknown = await response.json();
      setValidationOverlayEntries(Array.isArray(data) ? data as ValidationOverlayEntry[] : []);
    } catch {
      setValidationOverlayEntries([]);
      setValidationOverlayError('Allowed extra values could not be loaded.');
    } finally {
      setValidationOverlayLoading(false);
    }
  }, []);

  useEffect(() => {
    if (detailsOpen && detailsTab === 0 && selectedDeployment) {
      void refreshValidationOverlay(selectedDeployment.id);
    } else if (!detailsOpen) {
      setValidationOverlayEntries([]);
      setValidationOverlayError(null);
      setOverlaySchema('');
      setOverlayProperty('');
      setOverlayEnumValues('');
      setOverlayAcceptAnyFormat(false);
    }
  }, [detailsOpen, detailsTab, selectedDeployment, refreshValidationOverlay]);

  const responseError = async (response: Response, fallback: string): Promise<Error> => {
    const errorData = await response.json().catch(() => ({ error: fallback }));
    const raw = errorData?.error ?? errorData?.message;
    const message = typeof raw === 'string'
      ? raw
      : raw
        ? JSON.stringify(raw)
        : `${fallback} (HTTP ${response.status})`;
    return new Error(message);
  };

  const saveValidationOverlay = async (entries: ValidationOverlayEntry[]): Promise<boolean> => {
    if (!selectedDeployment) return false;
    setSavingValidationOverlay(true);
    setValidationOverlayError(null);
    try {
      const token = getAuthToken();
      if (!token) throw new Error('Not authenticated');
      const response = await fetch(
        `/api/v1/hosted-mocks/${encodeURIComponent(selectedDeployment.id)}/validation-overlay`,
        {
          credentials: 'include',
          method: 'PUT',
          headers: {
            Authorization: `Bearer ${token}`,
            'Content-Type': 'application/json',
          },
          body: JSON.stringify(entries),
        },
      );
      if (!response.ok) throw await responseError(response, 'Allowed extra values could not be saved');
      const data: unknown = await response.json();
      setValidationOverlayEntries(Array.isArray(data) ? data as ValidationOverlayEntry[] : entries);
      return true;
    } catch (err) {
      setValidationOverlayError(err instanceof Error ? err.message : 'Allowed extra values could not be saved');
      return false;
    } finally {
      setSavingValidationOverlay(false);
    }
  };

  const handleAddValidationOverlay = async () => {
    const schema = overlaySchema.trim();
    const property = overlayProperty.trim();
    if (!schema || !property) return;
    const values = parseValidationOverlayValues(overlayEnumValues);
    if (!overlayAcceptAnyFormat && values.length === 0) return;
    const entry: ValidationOverlayEntry = overlayAcceptAnyFormat
      ? { schema, property, relax_format: true }
      : { schema, property, add_enum: values };
    if (await saveValidationOverlay([...validationOverlayEntries, entry])) {
      setOverlaySchema('');
      setOverlayProperty('');
      setOverlayEnumValues('');
      setOverlayAcceptAnyFormat(false);
    }
  };

  const handleRemoveValidationOverlay = async (index: number) => {
    setRemovingValidationOverlay(index);
    await saveValidationOverlay(validationOverlayEntries.filter((_, entryIndex) => entryIndex !== index));
    setRemovingValidationOverlay(null);
  };

  const openWebhookSimulation = () => {
    setSimulationTargetUrl('');
    setSimulationProvider('github');
    setSimulationSecretName('');
    setSimulationEvents([emptySimulationEvent()]);
    setSimulationResults([]);
    setSimulationError(null);
    setWebhookSimulationOpen(true);
  };

  const updateSimulationEvent = (index: number, patch: Partial<WebhookSimulationEventDraft>) => {
    setSimulationEvents((previous) => previous.map((event, eventIndex) =>
      eventIndex === index ? { ...event, ...patch } : event,
    ));
  };

  const handleSendWebhookSimulation = async () => {
    if (!selectedDeployment) return;
    const events = [];
    for (const [index, event] of simulationEvents.entries()) {
      let payload: unknown;
      try {
        payload = JSON.parse(event.payload);
      } catch {
        setSimulationError(`Event ${index + 1} payload is not valid JSON.`);
        return;
      }
      const delay = event.delay_ms.trim();
      const delayMs = delay ? Number(delay) : undefined;
      if (delayMs !== undefined && (!Number.isInteger(delayMs) || delayMs < 0)) {
        setSimulationError(`Event ${index + 1} delay must be a whole number of milliseconds.`);
        return;
      }
      events.push({
        event_type: event.event_type.trim(),
        payload,
        ...(delayMs !== undefined ? { delay_ms: delayMs } : {}),
      });
    }
    setSendingSimulation(true);
    setSimulationError(null);
    setSimulationResults([]);
    try {
      const token = getAuthToken();
      if (!token) throw new Error('Not authenticated');
      const response = await fetch(
        `/api/v1/hosted-mocks/${encodeURIComponent(selectedDeployment.id)}/webhook-simulations`,
        {
          credentials: 'include',
          method: 'POST',
          headers: {
            Authorization: `Bearer ${token}`,
            'Content-Type': 'application/json',
          },
          body: JSON.stringify({
            target_url: simulationTargetUrl.trim(),
            provider: simulationProvider,
            ...(simulationSecretName ? { secret_name: simulationSecretName } : {}),
            events,
          }),
        },
      );
      if (!response.ok) throw await responseError(response, 'Webhook simulation failed');
      const data: unknown = await response.json();
      const results = Array.isArray(data)
        ? data
        : data && typeof data === 'object' && Array.isArray((data as { results?: unknown[] }).results)
          ? (data as { results: unknown[] }).results
          : [];
      setSimulationResults(results as WebhookSimulationResult[]);
    } catch (err) {
      setSimulationError(err instanceof Error ? err.message : 'Webhook simulation failed');
    } finally {
      setSendingSimulation(false);
    }
  };

  const handleSetWebhookSecret = async () => {
    if (!selectedDeployment) return;
    const name = webhookSecretName.trim();
    if (!name || !webhookSecretValue) return;
    setSettingWebhookSecret(true);
    setWebhookSecretsError(null);
    try {
      const token = getAuthToken();
      if (!token) throw new Error('Not authenticated');
      const response = await fetch(
        `/api/v1/hosted-mocks/${encodeURIComponent(selectedDeployment.id)}/webhook-secrets/${encodeURIComponent(name)}`,
        {
          credentials: 'include',
          method: 'PUT',
          headers: {
            Authorization: `Bearer ${token}`,
            'Content-Type': 'application/json',
          },
          body: JSON.stringify({ secret: webhookSecretValue }),
        },
      );
      if (!response.ok) throw await responseError(response, 'Webhook secret could not be stored');
      setWebhookSecretValue('');
      await refreshWebhookSecrets(selectedDeployment.id);
    } catch (err) {
      setWebhookSecretsError(err instanceof Error ? err.message : 'Webhook secret could not be stored');
    } finally {
      setSettingWebhookSecret(false);
    }
  };

  const handleRemoveWebhookSecret = async (name: string) => {
    if (!selectedDeployment) return;
    if (!await confirmAction(`Remove webhook secret "${name}"? Signed deliveries that use it will be refused.`)) {
      return;
    }
    setRemovingWebhookSecret(name);
    setWebhookSecretsError(null);
    try {
      const token = getAuthToken();
      if (!token) throw new Error('Not authenticated');
      const response = await fetch(
        `/api/v1/hosted-mocks/${encodeURIComponent(selectedDeployment.id)}/webhook-secrets/${encodeURIComponent(name)}`,
        {
          credentials: 'include',
          method: 'DELETE',
          headers: { Authorization: `Bearer ${token}` },
        },
      );
      if (!response.ok) throw await responseError(response, 'Webhook secret could not be removed');
      if (webhookSecretName === name) setWebhookSecretName('');
      await refreshWebhookSecrets(selectedDeployment.id);
    } catch (err) {
      setWebhookSecretsError(err instanceof Error ? err.message : 'Webhook secret could not be removed');
    } finally {
      setRemovingWebhookSecret(null);
    }
  };

  // Recorder enable state (null = unknown, true/false = known). Lets the
  // Captures tab render the Enable/Disable buttons as a real read+write
  // toggle instead of fire-and-forget POSTs the user can't verify.
  const [recorderEnabled, setRecorderEnabled] = useState<boolean | null>(null);
  const [recorderStatusError, setRecorderStatusError] = useState<string | null>(null);
  const refreshRecorderStatus = useCallback(async (deploymentId: string) => {
    setRecorderStatusError(null);
    const token = getAuthToken();
    if (!token) return;
    try {
      const resp = await fetch(`/api/v1/hosted-mocks/${encodeURIComponent(deploymentId)}/captures/status`, { credentials: 'include', headers: { Authorization: `Bearer ${token}` } });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const data = await resp.json();
      setRecorderEnabled(typeof data?.enabled === 'boolean' ? data.enabled : null);
    } catch (err) {
      setRecorderEnabled(null);
      setRecorderStatusError(err instanceof Error ? err.message : 'status fetch failed');
    }
  }, []);
  useEffect(() => {
    if (detailsOpen && detailsTab === 4 && selectedDeployment) {
      void refreshRecorderStatus(selectedDeployment.id);
    } else if (!detailsOpen) {
      setRecorderEnabled(null);
      setRecorderStatusError(null);
    }
  }, [detailsOpen, detailsTab, selectedDeployment, refreshRecorderStatus]);

  // OTLP traces (#233). Same proxy-pattern as captures: the deployment's
  // mockforge-cli sends spans via OTLP/HTTP-JSON to the registry; we
  // surface them here so the user can drill into a single request's
  // span tree without leaving the admin UI.
  const {
    traces: deploymentTraces,
    loading: tracesLoading,
    error: tracesError,
    refetch: refetchTraces,
  } = useDeploymentTraces(detailsOpen ? selectedDeployment?.id : undefined, {
    enabled: detailsOpen && !!selectedDeployment,
  });
  const [selectedTrace, setSelectedTrace] = useState<TraceSummary | null>(null);
  const [selectedTraceSpans, setSelectedTraceSpans] = useState<TraceSpan[]>([]);
  const [traceSpansLoading, setTraceSpansLoading] = useState(false);

  // State-machine definitions + instances on the deployment, via the
  // cloud-side proxy. Polled because the data is small and changes are
  // user-driven (no SSE needed).
  const {
    machines: deploymentStateMachines,
    instances: deploymentStateMachineInstances,
    loading: stateMachinesLoading,
    error: stateMachinesError,
    refetch: refetchStateMachines,
  } = useDeploymentStateMachines(detailsOpen ? selectedDeployment?.id : undefined, {
    enabled: detailsOpen && !!selectedDeployment,
  });

  const openTrace = useCallback(
    async (trace: TraceSummary) => {
      setSelectedTrace(trace);
      setSelectedTraceSpans([]);
      if (!selectedDeployment) return;
      setTraceSpansLoading(true);
      try {
        const spans = await fetchTraceSpans(selectedDeployment.id, trace.trace_id);
        setSelectedTraceSpans(spans);
      } finally {
        setTraceSpansLoading(false);
      }
    },
    [selectedDeployment],
  );

  // Open a trace by id when only the id is known (e.g. deep-link from a
  // recorder capture's trace_id). Switches the deployment dialog to the
  // Traces tab so the user has context, prefers a TraceSummary already in
  // the polled list, and synthesises a minimal one as a placeholder
  // otherwise — `openTrace` only reads `trace_id` for the span fetch.
  const openTraceById = useCallback(
    async (traceId: string) => {
      setDetailsTab(5);
      const existing = deploymentTraces.find((t) => t.trace_id === traceId);
      const trace: TraceSummary = existing ?? {
        trace_id: traceId,
        span_count: 0,
        start: new Date().toISOString(),
        duration_ms: 0,
        root_name: 'Trace',
        service_name: null,
        has_error: false,
      };
      await openTrace(trace);
    },
    [deploymentTraces, openTrace],
  );

  const openCapture = useCallback(
    async (capture: DeploymentCapture) => {
      setSelectedCapture(capture);
      setSelectedCaptureResponse(null);
      setReplayResult(null);
      setReplayError(null);
      if (!selectedDeployment) return;
      setCaptureResponseLoading(true);
      try {
        const resp = await fetchCaptureResponse(selectedDeployment.id, capture.id);
        setSelectedCaptureResponse(resp);
      } finally {
        setCaptureResponseLoading(false);
      }
    },
    [selectedDeployment],
  );

  const replaySelectedCapture = useCallback(async () => {
    if (!selectedDeployment || !selectedCapture) return;
    setReplayLoading(true);
    setReplayError(null);
    setReplayResult(null);
    try {
      const token = getAuthToken();
      const url = `/api/v1/hosted-mocks/${encodeURIComponent(selectedDeployment.id)}/captures/${encodeURIComponent(selectedCapture.id)}/replay`;
      const resp = await fetch(url, { credentials: 'include', method: 'POST',
      headers: { Authorization: `Bearer ${token ?? ''}` }, });
      if (!resp.ok) {
        throw new Error(`HTTP ${resp.status}`);
      }
      const contentType = resp.headers.get('content-type') ?? '';
      const data = contentType.includes('application/json') ? await resp.json() : await resp.text();
      setReplayResult(data);
    } catch (err) {
      setReplayError(err instanceof Error ? err.message : 'Replay failed');
    } finally {
      setReplayLoading(false);
    }
  }, [selectedDeployment, selectedCapture]);

  useEffect(() => {
    loadDeployments();
    loadProjects();
  }, []);

  const loadProjects = async () => {
    setProjectsLoadError(null);
    try {
      const token = getAuthToken();
      if (!token) return;

      const response = await fetch('/api/v1/projects', { credentials: 'include', headers: {
        Authorization: `Bearer ${token}`,
      }, });

      if (!response.ok) {
        // Non-fatal: project_id is optional
        setProjectsLoadError(`Failed to load projects (HTTP ${response.status})`);
        return;
      }

      const data = await response.json();
      setProjects(
        Array.isArray(data)
          ? data.map((p: { id: string; name: string; slug: string }) => ({
              id: p.id,
              name: p.name,
              slug: p.slug,
            }))
          : [],
      );
    } catch {
      setProjectsLoadError('Failed to load projects');
    }
  };

  // Auto-refresh deployments while any are pending/deploying.
  useEffect(() => {
    const hasInFlight = Array.isArray(deployments) && deployments.some(
      d => d.status === 'pending' || d.status === 'deploying'
    );
    if (!hasInFlight) return;
    const id = setInterval(() => {
      loadDeployments();
    }, 5000);
    return () => clearInterval(id);
  }, [deployments]);

  const loadDeployments = async () => {
    setLoading(true);
    setError(null);
    try {
      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      const response = await fetch('/api/v1/hosted-mocks', { credentials: 'include', headers: {
        Authorization: `Bearer ${token}`,
      }, });

      if (!response.ok) {
        throw new Error('Failed to load deployments');
      }

      const data = await response.json();
      const loaded = Array.isArray(data) ? data : [];
      setDeployments(loaded);
      const requestedDeployment = searchParams.get('deployment');
      const requested = requestedDeployment ? loaded.find((deployment: Deployment) => deployment.id === requestedDeployment) : undefined;
      if (requested && selectedDeployment?.id !== requested.id) {
        void handleViewDetails(requested);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load deployments');
    } finally {
      setLoading(false);
    }
  };

  const closeCreateDialog = () => {
    setCreateModalOpen(false);
    setDeployError(null);
    setDeployService(null);
  };

  // A refusal makes the Deploy control's area taller. The user pressed Deploy
  // at the bottom of a scrolling form, so that growth would push the buttons
  // out of view: bring the whole area, explanation and buttons, back in reach.
  const deployActionsRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (deployError) deployActionsRef.current?.scrollIntoView?.({ block: 'nearest' });
  }, [deployError]);

  const handleCreateDeployment = async () => {
    setCreating(true);
    setDeployError(null);

    try {
      // Validate form
      if (!formData.name || !formData.config_json) {
        throw new Error('Name and config are required');
      }

      // Validate JSON
      let configJson;
      try {
        configJson = JSON.parse(formData.config_json);
      } catch {
        throw new Error('Invalid JSON in config field');
      }

      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      // The picker cannot select a protocol the hosted runtime does not serve,
      // so this is HTTP until those backends exist.
      const enabledProtocols = [selectedProtocol];

      const request = {
        name: formData.name,
        slug: formData.slug || undefined,
        description: formData.description || undefined,
        config_json: configJson,
        openapi_spec_url: formData.openapi_spec_url || undefined,
        upstream_url: formData.upstream_url.trim() || undefined,
        region: formData.region || undefined,
        project_id: formData.project_id || undefined,
        workspace_id: deployWorkspaceId || undefined,
        enabled_protocols: enabledProtocols,
        enforce_auth: enforceAuth,
        stateful: formData.stateful,
        service_id: deployService?.id,
      };

      const response = await fetch('/api/v1/hosted-mocks', { credentials: 'include', method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${token}`,
      },
      body: JSON.stringify(request), });

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({ error: 'Unknown error' }));
        // `errorData.error` may be a string, an object (e.g. validation
        // details), or missing entirely. Normalize to a human-readable
        // string so the toast doesn't render "[object Object]".
        const raw = errorData?.error ?? errorData?.message;
        const message =
          typeof raw === 'string'
            ? raw
            : raw
              ? JSON.stringify(raw)
              : `Failed to create deployment (HTTP ${response.status})`;
        throw new Error(message);
      }

      // Success
      closeCreateDialog();
      setFormData({
        name: '',
        slug: '',
        description: '',
        config_json: '{}',
        openapi_spec_url: '',
        upstream_url: '',
        region: 'iad',
        project_id: '',
        stateful: false,
      });
      // The next deploy starts in the current workspace again.
      setPickedWorkspaceId(null);
      setSelectedProtocol('http');
      loadDeployments();
    } catch (err) {
      // The registry names its verified-owner gate in one line. Say it in
      // full, from the source the notice above the form uses, for whoever
      // pressed Deploy: a member cannot verify the owner's email (#1900).
      const reason = err instanceof Error ? err.message : 'Failed to create deployment';
      setDeployError(isVerifiedOwnerRefusal(reason) ? verifiedOwnerGateCopy.refusal : reason);
    } finally {
      setCreating(false);
    }
  };

  const handleDeleteDeployment = async (id: string) => {
    if (!await confirmAction('Are you sure you want to delete this deployment?')) {
      return;
    }

    try {
      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      const response = await fetch(`/api/v1/hosted-mocks/${id}`, { credentials: 'include', method: 'DELETE',
      headers: {
        Authorization: `Bearer ${token}`,
      }, });

      if (!response.ok) {
        throw new Error('Failed to delete deployment');
      }

      loadDeployments();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to delete deployment');
    }
  };

  const handleResetState = async (id: string) => {
    if (!await confirmAction('Clear all saved CRUD state for this deployment?')) return;
    try {
      const token = getAuthToken();
      if (!token) throw new Error('Not authenticated');
      const response = await fetch(`/api/v1/hosted-mocks/${encodeURIComponent(id)}/state/reset`, {
        credentials: 'include', method: 'POST', headers: { Authorization: `Bearer ${token}` },
      });
      if (!response.ok) throw new Error(`Failed to reset state (HTTP ${response.status})`);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to reset state');
    }
  };

  const handleUploadSpec = async (file: File) => {
    setUploadingSpec(true);
    setError(null);
    try {
      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      const body = new FormData();
      body.append('file', file);

      const response = await fetch('/api/v1/hosted-mocks/specs/upload', { credentials: 'include', method: 'POST',
      headers: {
        Authorization: `Bearer ${token}`,
      },
      body, });

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({ error: 'Upload failed' }));
        const raw = errorData?.error ?? errorData?.message;
        const message =
          typeof raw === 'string'
            ? raw
            : raw
              ? JSON.stringify(raw)
              : `Spec upload failed (HTTP ${response.status})`;
        throw new Error(message);
      }

      const data = await response.json();
      if (typeof data?.url === 'string') {
        setFormData((prev) => ({ ...prev, openapi_spec_url: data.url }));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to upload spec');
    } finally {
      setUploadingSpec(false);
    }
  };

  const handleLifecycleAction = async (
    id: string,
    action: 'stop' | 'start',
  ) => {
    const label = action === 'stop' ? 'Stop' : 'Start';
    const confirmMsg =
      action === 'stop'
        ? 'Stop this mock service? Requests will be refused until it is started again.'
        : 'Start this mock service?';
    if (!await confirmAction(confirmMsg)) return;

    setLifecycleId(id);
    setError(null);
    try {
      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      const response = await fetch(`/api/v1/hosted-mocks/${id}/${action}`, { credentials: 'include', method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${token}`,
      }, });

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({ error: `${label} failed` }));
        const raw = errorData?.error ?? errorData?.message;
        const message =
          typeof raw === 'string'
            ? raw
            : raw
              ? JSON.stringify(raw)
              : `${label} failed (HTTP ${response.status})`;
        throw new Error(message);
      }

      loadDeployments();
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to ${action} deployment`);
    } finally {
      setLifecycleId(null);
    }
  };

  const handleRedeployDeployment = async (id: string) => {
    if (!await confirmAction('Redeploy this mock service? Active traffic may be briefly interrupted.')) {
      return;
    }
    setRedeployingId(id);
    setError(null);
    try {
      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      const response = await fetch(`/api/v1/hosted-mocks/${id}/redeploy`, { credentials: 'include', method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${token}`,
      },
      body: JSON.stringify({}), });

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({ error: 'Redeploy failed' }));
        const raw = errorData?.error ?? errorData?.message;
        const message =
          typeof raw === 'string'
            ? raw
            : raw
              ? JSON.stringify(raw)
              : `Redeploy failed (HTTP ${response.status})`;
        throw new Error(message);
      }

      loadDeployments();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to redeploy');
    } finally {
      setRedeployingId(null);
    }
  };

  const handleRedeployFromService = async (id: string) => {
    if (!await confirmAction('Rebuild this mock from its service and redeploy it? Active traffic may be briefly interrupted.')) {
      return;
    }
    setRedeployingId(id);
    setError(null);
    try {
      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      const response = await fetch(`/api/v1/hosted-mocks/${id}/redeploy-from-service`, { credentials: 'include', method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${token}`,
      },
      body: JSON.stringify({}), });

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({ error: 'Redeploy from service failed' }));
        const raw = errorData?.error ?? errorData?.message;
        const message =
          typeof raw === 'string'
            ? raw
            : raw
              ? JSON.stringify(raw)
              : `Redeploy from service failed (HTTP ${response.status})`;
        throw new Error(message);
      }

      loadDeployments();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to redeploy from service');
    } finally {
      setRedeployingId(null);
    }
  };

  const handleSetDomain = async () => {
    if (!selectedDeployment || !customDomain.trim()) return;
    setSettingDomain(true);
    setError(null);
    try {
      const token = getAuthToken();
      if (!token) {
        throw new Error('Not authenticated');
      }

      const response = await fetch(`/api/v1/hosted-mocks/${selectedDeployment.id}/set-domain`, { credentials: 'include', method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${token}`,
      },
      body: JSON.stringify({ domain: customDomain.trim() }), });

      if (!response.ok) {
        const errorData = await response.json().catch(() => ({ error: 'Set domain failed' }));
        const raw = errorData?.error ?? errorData?.message;
        const message =
          typeof raw === 'string'
            ? raw
            : raw
              ? JSON.stringify(raw)
              : `Set domain failed (HTTP ${response.status})`;
        throw new Error(message);
      }

      const data = await response.json();
      if (typeof data?.deployment_url === 'string') {
        setSelectedDeployment({ ...selectedDeployment, deployment_url: data.deployment_url });
      }
      setCustomDomain('');
      await refreshCustomDomain(selectedDeployment.id);
      loadDeployments();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to set custom domain');
    } finally {
      setSettingDomain(false);
    }
  };

  const handleRemoveDomain = async () => {
    if (!selectedDeployment) return;
    if (!await confirmAction(`Remove custom domain "${activeCustomDomain}" and revert to the default deployment URL?`)) {
      return;
    }
    setRemovingDomain(true);
    setError(null);
    try {
      const token = getAuthToken();
      if (!token) throw new Error('Not authenticated');
      const response = await fetch(`/api/v1/hosted-mocks/${selectedDeployment.id}/custom-domain`, { credentials: 'include', method: 'DELETE',
      headers: { Authorization: `Bearer ${token}` }, });
      if (!response.ok) {
        const errorData = await response.json().catch(() => ({ error: 'Remove domain failed' }));
        const raw = errorData?.error ?? errorData?.message;
        const message =
          typeof raw === 'string'
            ? raw
            : raw
              ? JSON.stringify(raw)
              : `Remove domain failed (HTTP ${response.status})`;
        throw new Error(message);
      }
      const data = await response.json();
      if (typeof data?.deployment_url === 'string') {
        setSelectedDeployment({ ...selectedDeployment, deployment_url: data.deployment_url });
      }
      setActiveCustomDomain(null);
      loadDeployments();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to remove custom domain');
    } finally {
      setRemovingDomain(false);
    }
  };

  const handleViewDetails = async (deployment: Deployment) => {
    setSelectedDeployment(deployment);
    setDetailsOpen(true);
    setDetailsTab(0);
    setLogs([]);
    setMetrics(null);
    setCustomDomain('');
    setWebhookSecretName('');
    setWebhookSecretValue('');
    setWebhookSecretsError(null);

    // Load logs and metrics
    await Promise.all([
      loadDeploymentLogs(deployment.id),
      loadDeploymentMetrics(deployment.id),
    ]);
  };

  const loadDeploymentLogs = async (id: string) => {
    setLogsLoading(true);
    try {
      const token = getAuthToken();
      if (!token) {
        return;
      }

      const response = await fetch(`/api/v1/hosted-mocks/${id}/logs`, { credentials: 'include', headers: {
        Authorization: `Bearer ${token}`,
      }, });

      if (response.ok) {
        const data = await response.json();
        setLogs(data || []);
      }
    } catch (err) {
      console.error('Failed to load logs:', err);
    } finally {
      setLogsLoading(false);
    }
  };

  const loadDeploymentMetrics = async (id: string) => {
    setMetricsLoading(true);
    try {
      const token = getAuthToken();
      if (!token) {
        return;
      }

      const response = await fetch(`/api/v1/hosted-mocks/${id}/metrics`, { credentials: 'include', headers: {
        Authorization: `Bearer ${token}`,
      }, });

      if (response.ok) {
        const data = await response.json();
        setMetrics(data);
      }
    } catch (err) {
      console.error('Failed to load metrics:', err);
    } finally {
      setMetricsLoading(false);
    }
  };

  // Which of a mock's two recorded states to believe (#1941). A running mock
  // that fails its health check reads "unhealthy", not "active". One whose
  // organization is out of request allowance reads "quota exhausted": the mock
  // itself works, and its calls are refused with HTTP 429. Each of those says
  // so under the chip.
  const stateOf = (deployment: Deployment) =>
    hostedMockState(deployment.status, deployment.health_status, deployment.error_message);

  const getStateIcon = (label: string) => {
    switch (label) {
      case 'active':
        return <CheckCircleIcon />;
      case 'failed':
      case 'unhealthy':
        return <ErrorIcon />;
      case 'deploying':
      case 'pending':
        return <PendingIcon />;
      case 'quota exhausted':
        return <WarningIcon />;
      default:
        return <StopIcon />;
    }
  };

  // The Status cell: the state that wins, and why when it is not the obvious one.
  const stateCell = (deployment: Deployment) => {
    const state = stateOf(deployment);
    return (
      <TableCell>
        <Chip
          icon={getStateIcon(state.status.label)}
          label={state.status.label}
          color={state.status.tone}
          size="small"
        />
        {state.explanation && (
          <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mt: 0.5, maxWidth: 360 }}>
            {state.explanation}
          </Typography>
        )}
      </TableCell>
    );
  };

  // A deployment's two chips in its details: the state that wins, then its health.
  const stateChips = (deployment: Deployment) => {
    const state = stateOf(deployment);
    return (
      <>
        <Chip
          icon={getStateIcon(state.status.label)}
          label={state.status.label}
          color={state.status.tone}
        />
        <Chip label={state.health.label} color={state.health.tone} />
      </>
    );
  };

  return (
    <Box>
      <PageHeader
        title="Hosted Mocks"
        subtitle="Deploy mock APIs to the cloud and monitor their health, traffic and logs."
        action={
          <>
            <Button
              variant="outlined"
              startIcon={<RefreshIcon />}
              onClick={loadDeployments}
              disabled={loading}
            >
              Refresh
            </Button>
            <Button
              variant="contained"
              startIcon={<AddIcon />}
              onClick={() => { setSlugEdited(false); setEnforceAuth(true); setCreateModalOpen(true); }}
            >
              Deploy Mock
            </Button>
          </>
        }
      />

      {error && (
        <Alert severity="error" sx={{ mb: 3 }} onClose={() => setError(null)}>
          {error}
        </Alert>
      )}

      {/* Said here, before the deploy form is filled in, when the registry's
          verified-owner gate is going to refuse the deploy (#1900). */}
      <DeployVerificationNoticeView verification={deployVerification} className="mb-3" />

      {loading && <LinearProgress sx={{ mb: 3 }} />}

      {/* Deployments Table */}
      <Card>
        <TableContainer>
          <Table>
            <TableHead>
              <TableRow>
                <TableCell component="th" scope="col">Name</TableCell>
                <TableCell component="th" scope="col">Status</TableCell>
                <TableCell component="th" scope="col">Health</TableCell>
                <TableCell component="th" scope="col">URL</TableCell>
                <TableCell component="th" scope="col">Created</TableCell>
                <TableCell component="th" scope="col" align="right">Actions</TableCell>
              </TableRow>
            </TableHead>
            <TableBody>
              {deployments.length === 0 ? (
                <TableRow>
                  <TableCell colSpan={6} padding="none">
                    {loading ? (
                      <p className="py-10 text-center text-sm text-muted-foreground">Loading deployments…</p>
                    ) : (
                      <DSEmptyState
                        icon={<AddIcon />}
                        title="No deployments yet"
                        description="Deploy an OpenAPI spec or workspace to get a public URL with health checks, logs and traffic metrics."
                        action={
                          <Button variant="contained" startIcon={<AddIcon />} onClick={() => { setEnforceAuth(true); setCreateModalOpen(true); }}>
                            Deploy your first mock
                          </Button>
                        }
                      />
                    )}
                  </TableCell>
                </TableRow>
              ) : (
                deployments.map((deployment) => (
                  <TableRow key={deployment.id}>
                    <TableCell>
                      <Box>
                        <Typography variant="subtitle2">{deployment.name}</Typography>
                        {deployment.description && (
                          <Typography variant="caption" color="text.secondary">
                            {deployment.description}
                          </Typography>
                        )}
                        <AuthNotEnforcedNotice deployment={deployment} coverage="compact" onEnforced={loadDeployments} />
                        {deployment.service_id && deployment.service_name && (
                          <Box sx={{ mt: 0.75, display: 'flex', flexDirection: 'column', alignItems: 'flex-start', gap: 0.75 }}>
                            <RouterLink
                              to={`/services#service-${deployment.service_id}`}
                              className="text-xs text-primary hover:underline"
                            >
                              From service {deployment.service_name}
                            </RouterLink>
                            <Box sx={{ display: 'flex', alignItems: 'center', gap: 0.75, flexWrap: 'wrap' }}>
                              {deployment.service_out_of_date && (
                                <Chip label="Out of date" color="warning" size="small" />
                              )}
                              {(deployment.status === 'active' || deployment.status === 'failed') && (
                                <Button
                                  size="small"
                                  variant="outlined"
                                  onClick={() => handleRedeployFromService(deployment.id)}
                                  disabled={redeployingId === deployment.id}
                                >
                                  Redeploy from service
                                </Button>
                              )}
                            </Box>
                          </Box>
                        )}
                      </Box>
                    </TableCell>
                    {stateCell(deployment)}
                    <TableCell>
                      <Chip
                        label={stateOf(deployment).health.label}
                        color={stateOf(deployment).health.tone}
                        size="small"
                      />
                    </TableCell>
                    <TableCell>
                      {deployment.status === 'active' && deployment.deployment_url ? (
                        // The mock's address, to copy into a client (#1906). It is
                        // shown for a running mock: until then the address can
                        // still change.
                        <div className="flex min-w-0 flex-col items-start gap-0.5">
                          {/* The address wraps rather than being cut: its end is
                              the part that tells one mock from another. It wraps
                              at a slash or hyphen first, so the table stays as
                              wide as it was. */}
                          <div className="flex min-w-0 max-w-[32rem] items-start gap-1">
                            <code className="min-w-0 break-words py-2 font-mono text-xs" title={deployment.deployment_url}>
                              {deployment.deployment_url}
                            </code>
                            <CopyButton value={deployment.deployment_url} label={`Copy mock URL for ${deployment.name}`} />
                          </div>
                          <Button
                            size="small"
                            startIcon={<CodeIcon />}
                            onClick={() => navigateToExplorer(deployment)}
                          >
                            Explore
                          </Button>
                        </div>
                      ) : deployment.deployment_url ? (
                        <Button
                          size="small"
                          startIcon={<CodeIcon />}
                          onClick={() => navigateToExplorer(deployment)}
                        >
                          Explore
                        </Button>
                      ) : (
                        <Typography variant="caption" color="text.secondary">
                          Not available
                        </Typography>
                      )}
                    </TableCell>
                    <TableCell>
                      <Typography variant="caption">
                        {new Date(deployment.created_at).toLocaleDateString()}
                      </Typography>
                    </TableCell>
                    <TableCell align="right">
                      <Tooltip title="View Details">
                        <IconButton
                          size="small"
                          aria-label={`View details for ${deployment.name}`}
                          onClick={() => handleViewDetails(deployment)}
                        >
                          <ViewIcon />
                        </IconButton>
                      </Tooltip>
                      {(deployment.status === 'active' || deployment.status === 'failed') && (
                        <Tooltip title="Redeploy">
                          <span>
                            <IconButton
                              size="small"
                              aria-label={`Redeploy ${deployment.name}`}
                              onClick={() => handleRedeployDeployment(deployment.id)}
                              disabled={redeployingId === deployment.id}
                            >
                              {redeployingId === deployment.id ? (
                                <CircularProgress size={18} />
                              ) : (
                                <ReplayIcon />
                              )}
                            </IconButton>
                          </span>
                        </Tooltip>
                      )}
                      {deployment.status === 'active' && (
                        <Tooltip title="Stop">
                          <span>
                            <IconButton
                              size="small"
                              aria-label={`Stop deployment ${deployment.name}`}
                              onClick={() => handleLifecycleAction(deployment.id, 'stop')}
                              disabled={lifecycleId === deployment.id}
                            >
                              {lifecycleId === deployment.id ? (
                                <CircularProgress size={18} />
                              ) : (
                                <StopIcon />
                              )}
                            </IconButton>
                          </span>
                        </Tooltip>
                      )}
                      {deployment.status === 'stopped' && (
                        <Tooltip title="Start">
                          <span>
                            <IconButton
                              size="small"
                              color="success"
                              aria-label={`Start deployment ${deployment.name}`}
                              onClick={() => handleLifecycleAction(deployment.id, 'start')}
                              disabled={lifecycleId === deployment.id}
                            >
                              {lifecycleId === deployment.id ? (
                                <CircularProgress size={18} />
                              ) : (
                                <PlayArrowIcon />
                              )}
                            </IconButton>
                          </span>
                        </Tooltip>
                      )}
                      {deployment.stateful && (
                        <Tooltip title="Reset state">
                          <IconButton size="small" aria-label={`Reset state for ${deployment.name}`} onClick={() => handleResetState(deployment.id)}>
                            <RefreshIcon />
                          </IconButton>
                        </Tooltip>
                      )}
                      <Tooltip title="Delete">
                        <IconButton
                          size="small"
                          color="error"
                          aria-label={`Delete deployment ${deployment.name}`}
                          onClick={() => handleDeleteDeployment(deployment.id)}
                        >
                          <DeleteIcon />
                        </IconButton>
                      </Tooltip>
                    </TableCell>
                  </TableRow>
                ))
              )}
            </TableBody>
          </Table>
        </TableContainer>
      </Card>

      {/* Create Deployment Modal */}
      <Dialog open={createModalOpen} onClose={closeCreateDialog} maxWidth="md" fullWidth>
        <DialogTitle>Deploy New Mock Service</DialogTitle>
        <DialogContent>
          {/* The form is long, so the warning is repeated where the user starts
              filling it in. Same state as the one on the page behind. */}
          <DeployVerificationNoticeView verification={deployVerification} className="mb-2" />
          {deployService && (
            <Alert severity="info" sx={{ mb: 2 }}>
              Routes for this hosted mock will be built from service {deployService.name}.
            </Alert>
          )}
          {error && (
            <Alert severity="error" sx={{ mb: 2 }}>
              {error}
            </Alert>
          )}
          {creating && <LinearProgress sx={{ mb: 2 }} />}

          <Box sx={{ display: 'flex', flexDirection: 'column', gap: 2, mt: 1 }}>
            <TextField
              label="Name"
              required
              fullWidth
              value={formData.name}
              onChange={(e) => {
                setFormData({ ...formData, name: e.target.value });
                // Auto-generate slug
                if (!slugEdited) {
                  const slug = e.target.value
                    .toLowerCase()
                    .replace(/[^a-z0-9]+/g, '-')
                    .replace(/^-+|-+$/g, '');
                  setFormData((prev) => ({ ...prev, slug }));
                }
              }}
              placeholder="My Mock Service"
            />

            <TextField
              label="Slug"
              fullWidth
              value={formData.slug}
              onChange={(e) => { setSlugEdited(true); setFormData({ ...formData, slug: e.target.value }); }}
              placeholder="my-mock-service"
              helperText="URL-friendly identifier (auto-generated from name)"
            />

            <TextField
              label="Description"
              fullWidth
              multiline
              rows={2}
              value={formData.description}
              onChange={(e) => setFormData({ ...formData, description: e.target.value })}
              placeholder="Description of the mock service"
            />

            <FormControl fullWidth>
              <InputLabel id="hosted-mock-project-label">Project (optional)</InputLabel>
              <Select
                aria-labelledby="hosted-mock-project-label"
                label="Project (optional)"
                value={formData.project_id}
                onChange={(e) =>
                  setFormData({ ...formData, project_id: e.target.value as string })
                }
                displayEmpty
              >
                <MenuItem value="">
                  <em>No project</em>
                </MenuItem>
                {projects.map((p) => (
                  <MenuItem key={p.id} value={p.id}>
                    {p.name}
                    {p.slug ? ` (${p.slug})` : ''}
                  </MenuItem>
                ))}
              </Select>
              {projectsLoadError && (
                <Typography variant="caption" color="warning.main" sx={{ mt: 0.5 }}>
                  {projectsLoadError}
                </Typography>
              )}
            </FormControl>

            <DeploymentWorkspaceSelect value={deployWorkspaceId} disabled={creating}
              onChange={setPickedWorkspaceId} />

            <FormControlLabel
              control={<Checkbox checked={enforceAuth} onChange={(event) => setEnforceAuth(event.target.checked)}
                aria-describedby="hosted-mock-auth-help" />}
              label="Require the API credentials declared in the spec"
            />
            <Typography id="hosted-mock-auth-help" variant="caption" color="text.secondary" component="p" sx={{ mt: -1 }}>
              {t('hostedMocks.auth.toggleHelp')}
            </Typography>
            {/* Without a spec nothing is declared, so auth would protect nothing. */}
            <AuthNotEnforcedNotice coverage="full" deployment={{
              id: '',
              name: formData.name,
              status: 'pending',
              enforce_auth: enforceAuth,
              auth_effective: formData.openapi_spec_url.trim() ? undefined : false,
            }} />

            <FormControl fullWidth>
              <InputLabel id="hosted-mock-region-label">Region</InputLabel>
              <Select
                aria-labelledby="hosted-mock-region-label"
                label="Region"
                value={formData.region}
                onChange={(e) => setFormData({ ...formData, region: e.target.value as string })}
              >
                {FLY_REGIONS.map((r) => (
                  <MenuItem key={r.code} value={r.code}>
                    {r.label} ({r.code})
                  </MenuItem>
                ))}
              </Select>
            </FormControl>

            <Box sx={{ display: 'flex', gap: 1, alignItems: 'flex-start' }}>
              <TextField
                label="OpenAPI Spec URL (optional)"
                fullWidth
                value={formData.openapi_spec_url}
                onChange={(e) => setFormData({ ...formData, openapi_spec_url: e.target.value })}
                placeholder="https://example.com/openapi.json"
                helperText="Paste a URL or upload a JSON/YAML spec"
              />
              <Button
                variant="outlined"
                type="button"
                onClick={() => specUploadInput.current?.click()}
                startIcon={uploadingSpec ? <CircularProgress size={16} /> : <UploadFileIcon />}
                disabled={uploadingSpec}
                sx={{ whiteSpace: 'nowrap', mt: 1 }}
              >
                {uploadingSpec ? 'Uploading…' : 'Upload'}
              </Button>
              <input
                ref={specUploadInput}
                type="file"
                accept=".json,.yaml,.yml,application/json,application/yaml,text/yaml"
                hidden
                onChange={(e) => {
                  const file = e.target.files?.[0];
                  if (file) {
                    handleUploadSpec(file);
                  }
                  // Reset so selecting the same file again still fires onChange
                  e.target.value = '';
                }}
              />
            </Box>

            <TextField
              label="Upstream URL (optional)"
              fullWidth
              value={formData.upstream_url}
              onChange={(e) => setFormData({ ...formData, upstream_url: e.target.value })}
              placeholder="https://api.production.example.com"
              helperText="When set, the reality slider on the deployment will probabilistically forward requests to this URL. Leave blank for always-mock behavior."
              sx={{ mb: 2 }}
            />

            <FormControlLabel
              control={<Checkbox checked={formData.stateful} onChange={(event) => setFormData({ ...formData, stateful: event.target.checked })} />}
              label="Keep state between requests (CRUD)"
            />

            <Box sx={{ mb: 2 }}>
              {capabilitiesLoaded && capabilitiesFetchSucceeded && (!capabilities.plugins || !capabilities.protocols_beyond_http) && (
                <Alert severity="info" sx={{ mb: 1 }}>
                  {!capabilities.plugins ? t('hostedMocks.capabilities.pluginsUnavailable') + ' ' : ''}
                  {!capabilities.protocols_beyond_http ? t('hostedMocks.capabilities.protocolsUnavailable') : ''}
                </Alert>
              )}
              <Typography variant="subtitle2" sx={{ mb: 0.5 }}>
                Protocols
              </Typography>
              <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 1 }}>
                HTTP is available on port 3000. Additional protocols are not served by hosted
                mocks yet.
              </Typography>
              <Box sx={{ display: 'flex', flexWrap: 'wrap', gap: 1 }}>
                {protocolOptions.map((opt) => {
                  const available = hostedProtocolAvailable(opt.id);
                  const checked = selectedProtocol === opt.id;
                  return (
                    <Chip
                      key={opt.id}
                      label={
                        <Box sx={{ display: 'flex', alignItems: 'center', gap: 0.5 }}>
                          <span>{opt.label}</span>
                          {!available && (
                            <Box
                              component="span"
                              sx={{
                                fontSize: 10,
                                px: 0.75,
                                py: 0.1,
                                borderRadius: 1,
                                bgcolor: 'secondary.main',
                                color: 'background.default',
                                textTransform: 'uppercase',
                              }}
                            >
                              {t('hostedMocks.protocols.comingSoon')}
                            </Box>
                          )}
                        </Box>
                      }
                      onClick={() => selectProtocol(opt.id)}
                      disabled={!available}
                      aria-pressed={checked}
                      color={checked ? 'primary' : 'default'}
                      variant={checked ? 'filled' : 'outlined'}
                      title={opt.hint}
                    />
                  );
                })}
              </Box>
            </Box>

            <TextField
              label="Configuration (JSON)"
              required
              fullWidth
              multiline
              rows={8}
              value={formData.config_json}
              onChange={(e) => setFormData({ ...formData, config_json: e.target.value })}
              placeholder='{"services": [], "plugins": []}'
              helperText="MockForge configuration in JSON format"
            />
          </Box>
        </DialogContent>
        {/* A refused deploy is explained here, next to the button that was
            pressed. The form above scrolls, so an alert at its top could be
            out of view when the answer arrives (#1900). */}
        <DialogActions role="group" aria-label="Deploy actions" sx={{ flexDirection: 'column', alignItems: 'stretch' }}>
          <div ref={deployActionsRef} className="flex flex-col">
            {deployError && (
              <Alert severity="error" sx={{ mb: 1 }}>
                {deployError}
              </Alert>
            )}
            <Box sx={{ display: 'flex', gap: 1, justifyContent: 'flex-end' }}>
              <Button onClick={closeCreateDialog} disabled={creating}>
                Cancel
              </Button>
              <Button
                variant="contained"
                onClick={handleCreateDeployment}
                disabled={creating || !formData.name || !formData.config_json}
                startIcon={<CloudUploadIcon />}
              >
                {creating ? 'Deploying...' : 'Deploy'}
              </Button>
            </Box>
          </div>
        </DialogActions>
      </Dialog>

      {/* Deployment Details Dialog */}
      <Dialog
        open={detailsOpen}
        onClose={() => setDetailsOpen(false)}
        maxWidth="lg"
        fullWidth
      >
        {selectedDeployment && (
          <>
            <DialogTitle>
              <Box sx={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <Box>
                  <Typography variant="h6">{selectedDeployment.name}</Typography>
                  <Typography variant="caption" color="text.secondary">
                    {selectedDeployment.slug}
                  </Typography>
                </Box>
                {/* The same reading of the two states as the list gives. */}
                <Box sx={{ display: 'flex', gap: 1 }}>{stateChips(selectedDeployment)}</Box>
              </Box>
            </DialogTitle>

            <DialogContent>
              <Tabs value={detailsTab} onChange={(_, v) => setDetailsTab(v)} sx={{ mb: 3 }}>
                <Tab icon={<CodeIcon />} label="Overview" />
                <Tab icon={<ViewIcon />} label="Events" />
                <Tab icon={<ViewIcon />} label="Logs" />
                <Tab icon={<ViewIcon />} label="Requests" />
                <Tab icon={<ViewIcon />} label="Captures" />
                <Tab icon={<ViewIcon />} label="Traces" />
                <Tab icon={<AssessmentIcon />} label="Metrics" />
                <Tab icon={<ViewIcon />} label="State Machines" />
              </Tabs>

              {detailsTab === 0 && (
                <Box>
                  <DeploymentWorkspaceEditor key={selectedDeployment.id}
                    deploymentId={selectedDeployment.id} orgId={selectedDeployment.org_id}
                    workspaceId={selectedDeployment.workspace_id}
                    onSaved={workspace_id => {
                      const id = selectedDeployment.id;
                      setSelectedDeployment(previous => previous?.id === id
                        ? { ...previous, workspace_id } : previous);
                      setDeployments(previous => previous.map(deployment => deployment.id === id
                        ? { ...deployment, workspace_id } : deployment));
                    }} />
                  {selectedDeployment.description && (
                    <Typography variant="body1" paragraph>
                      {selectedDeployment.description}
                    </Typography>
                  )}

                  <AuthNotEnforcedNotice deployment={selectedDeployment} includeUnknown coverage="full"
                    onEnforced={(status) => {
                      const id = selectedDeployment.id;
                      setSelectedDeployment(previous => previous?.id === id
                        ? { ...previous, enforce_auth: true, status } : previous);
                      void loadDeployments();
                    }} />

                  <StatefulSetting deployment={selectedDeployment}
                    onChanged={(stateful, status) => {
                      const id = selectedDeployment.id;
                      setSelectedDeployment(previous => previous?.id === id
                        ? { ...previous, stateful, status } : previous);
                      void loadDeployments();
                    }} />

                  {/* A running mock that is failing its health check, or whose
                      organization is out of request allowance, says so here as
                      it does in the list. A failed one has its reason below. */}
                  {selectedDeployment.status === 'active' && stateOf(selectedDeployment).explanation && (
                    <Alert
                      severity={selectedDeployment.health_status === 'unhealthy' ? 'error' : 'warning'}
                      sx={{ mb: 2 }}
                    >
                      {stateOf(selectedDeployment).explanation}
                    </Alert>
                  )}

                  {selectedDeployment.error_message && (
                    <Alert severity="error" sx={{ mb: 2 }}>
                      {selectedDeployment.error_message}
                    </Alert>
                  )}

                  <Grid container spacing={2}>
                    <Grid item xs={6}>
                      <Typography variant="caption" color="text.secondary">
                        Deployment URL
                      </Typography>
                      <Typography variant="body2">
                        {selectedDeployment.deployment_url ? (
                          <Button
                            size="small"
                            startIcon={<OpenInNewIcon />}
                            href={selectedDeployment.deployment_url}
                            target="_blank"
                            rel="noopener noreferrer"
                          >
                            {selectedDeployment.deployment_url}
                          </Button>
                        ) : (
                          'Not available'
                        )}
                      </Typography>
                    </Grid>
                    <Grid item xs={6}>
                      <Typography variant="caption" color="text.secondary">
                        OpenAPI Spec
                      </Typography>
                      <Typography variant="body2">
                        {selectedDeployment.openapi_spec_url ? (
                          <Button
                            size="small"
                            startIcon={<OpenInNewIcon />}
                            href={selectedDeployment.openapi_spec_url}
                            target="_blank"
                            rel="noopener noreferrer"
                          >
                            View spec
                          </Button>
                        ) : (
                          'Not provided'
                        )}
                      </Typography>
                    </Grid>
                    <Grid item xs={12}>
                      <ManagementTokenField deploymentId={selectedDeployment.id} />
                    </Grid>
                    <Grid item xs={6}>
                      <Typography variant="caption" color="text.secondary">
                        Region
                      </Typography>
                      <Typography variant="body2">
                        {selectedDeployment.region || 'Unknown'}
                      </Typography>
                    </Grid>
                    <Grid item xs={6}>
                      <Typography variant="caption" color="text.secondary">
                        Created
                      </Typography>
                      <Typography variant="body2">
                        {new Date(selectedDeployment.created_at).toLocaleString()}
                      </Typography>
                    </Grid>
                    <Grid item xs={6}>
                      <Typography variant="caption" color="text.secondary">
                        Last Updated
                      </Typography>
                      <Typography variant="body2">
                        {new Date(selectedDeployment.updated_at).toLocaleString()}
                      </Typography>
                    </Grid>
                    <Grid item xs={6}>
                      <Typography variant="caption" color="text.secondary">
                        Instance Type
                      </Typography>
                      <Typography variant="body2">
                        {selectedDeployment.instance_type || 'Default'}
                      </Typography>
                    </Grid>
                    <Grid item xs={6}>
                      <Typography variant="caption" color="text.secondary">
                        Upstream URL{' '}
                        <Tooltip title="Real backend the deployment proxies to when the reality slider is > 0. Configured at create time inside config_json.">
                          <InfoOutlinedIcon size={12} className="align-middle" />
                        </Tooltip>
                      </Typography>
                      <Typography variant="body2">
                        {selectedDeployment.upstream_url ? (
                          <Button
                            size="small"
                            startIcon={<OpenInNewIcon />}
                            href={selectedDeployment.upstream_url}
                            target="_blank"
                            rel="noopener noreferrer"
                          >
                            {selectedDeployment.upstream_url}
                          </Button>
                        ) : (
                          'None (mock-only)'
                        )}
                      </Typography>
                    </Grid>
                    <Grid item xs={12}>
                      <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 0.5 }}>
                        Enabled Protocols
                      </Typography>
                      <Box sx={{ display: 'flex', gap: 0.5, flexWrap: 'wrap' }}>
                        {(selectedDeployment.enabled_protocols && selectedDeployment.enabled_protocols.length > 0
                          ? selectedDeployment.enabled_protocols
                          : (['http'] as DeploymentProtocol[])
                        ).map((proto) => (
                          <Chip
                            key={proto}
                            label={proto.toUpperCase()}
                            size="small"
                            color={proto === 'http' ? 'primary' : 'default'}
                            variant={proto === 'http' ? 'filled' : 'outlined'}
                          />
                        ))}
                      </Box>
                    </Grid>
                    <Grid item xs={12}>
                      <Typography variant="caption" color="text.secondary">
                        ID
                      </Typography>
                      <Typography variant="body2" sx={{ fontFamily: 'monospace', fontSize: '0.75rem' }}>
                        {selectedDeployment.id}
                      </Typography>
                    </Grid>
                  </Grid>

                  <Divider sx={{ my: 3 }} />

                  <Box>
                    <Typography variant="subtitle2" gutterBottom>
                      Custom Domain
                    </Typography>
                    <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 1 }}>
                      Map this deployment to <strong>{selectedDeployment.slug}.&lt;your-domain&gt;</strong>.
                      The registry wildcard TLS cert terminates traffic and proxies to the deployment.
                    </Typography>
                    {activeCustomDomainLoading ? (
                      <Box sx={{ display: 'flex', alignItems: 'center', gap: 1, mb: 1 }}>
                        <CircularProgress size={14} />
                        <Typography variant="caption" color="text.secondary">
                          Checking current domain…
                        </Typography>
                      </Box>
                    ) : activeCustomDomain ? (
                      <Alert
                        severity="success"
                        sx={{ mb: 1 }}
                        action={
                          <Button
                            color="inherit"
                            size="small"
                            startIcon={removingDomain ? <CircularProgress size={14} /> : <DeleteIcon />}
                            onClick={handleRemoveDomain}
                            disabled={removingDomain}
                          >
                            {removingDomain ? 'Removing…' : 'Remove'}
                          </Button>
                        }
                      >
                        Custom domain bound: <strong>{activeCustomDomain}</strong>
                      </Alert>
                    ) : null}
                    <Box sx={{ display: 'flex', gap: 1, alignItems: 'flex-start' }}>
                      <TextField
                        size="small"
                        fullWidth
                        placeholder="mocks.example.com"
                        value={customDomain}
                        onChange={(e) => setCustomDomain(e.target.value)}
                        disabled={settingDomain}
                        helperText={
                          activeCustomDomain
                            ? 'Setting a new domain replaces the current one.'
                            : undefined
                        }
                      />
                      <Button
                        variant="contained"
                        startIcon={settingDomain ? <CircularProgress size={16} /> : <LanguageIcon />}
                        onClick={handleSetDomain}
                        disabled={settingDomain || !customDomain.trim()}
                        sx={{ whiteSpace: 'nowrap' }}
                      >
                        {settingDomain ? 'Applying…' : 'Set Domain'}
                      </Button>
                    </Box>
                  </Box>

                  <Divider sx={{ my: 3 }} />

                  <Box>
                    <Typography variant="subtitle2" gutterBottom>
                      Webhook secrets
                    </Typography>
                    <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 1 }}>
                      Names match the secret reference in the spec's webhook verification extension.
                      Secret values are write-only and are never shown again.
                    </Typography>
                    {webhookSecretsError && (
                      <Alert severity="error" sx={{ mb: 1 }}>{webhookSecretsError}</Alert>
                    )}
                    {webhookSecretsLoading ? (
                      <Box sx={{ display: 'flex', alignItems: 'center', gap: 1, mb: 1 }}>
                        <CircularProgress size={14} />
                        <Typography variant="caption" color="text.secondary">
                          Loading webhook secrets…
                        </Typography>
                      </Box>
                    ) : webhookSecrets.length > 0 ? (
                      <List dense sx={{ py: 0, mb: 1 }}>
                        {webhookSecrets.map((secret) => (
                          <ListItem
                            key={secret.name}
                            secondaryAction={
                              <IconButton
                                edge="end"
                                size="small"
                                aria-label={`Remove webhook secret ${secret.name}`}
                                onClick={() => void handleRemoveWebhookSecret(secret.name)}
                                disabled={removingWebhookSecret === secret.name}
                              >
                                {removingWebhookSecret === secret.name
                                  ? <CircularProgress size={14} />
                                  : <DeleteIcon />}
                              </IconButton>
                            }
                          >
                            <ListItemText
                              primary={secret.name}
                              secondary={`Updated ${new Date(secret.updated_at).toLocaleString()}`}
                            />
                          </ListItem>
                        ))}
                      </List>
                    ) : (
                      <Typography variant="body2" color="text.secondary" sx={{ mb: 1 }}>
                        No webhook secrets set.
                      </Typography>
                    )}
                    <Box sx={{ display: 'flex', gap: 1, alignItems: 'flex-start', flexWrap: 'wrap' }}>
                      <TextField
                        size="small"
                        label="Secret name"
                        value={webhookSecretName}
                        onChange={(event) => setWebhookSecretName(event.target.value)}
                        disabled={settingWebhookSecret}
                        sx={{ minWidth: 180 }}
                      />
                      <TextField
                        size="small"
                        label="Secret value"
                        type="password"
                        value={webhookSecretValue}
                        onChange={(event) => setWebhookSecretValue(event.target.value)}
                        disabled={settingWebhookSecret}
                        sx={{ minWidth: 240, flexGrow: 1 }}
                        autoComplete="new-password"
                      />
                      <Button
                        variant="contained"
                        onClick={() => void handleSetWebhookSecret()}
                        disabled={settingWebhookSecret || !webhookSecretName.trim() || !webhookSecretValue}
                        startIcon={settingWebhookSecret ? <CircularProgress size={16} /> : undefined}
                        sx={{ whiteSpace: 'nowrap' }}
                      >
                        {settingWebhookSecret ? 'Setting…' : 'Set'}
                      </Button>
                    </Box>
                    <Box sx={{ mt: 1.5 }}>
                      <Button
                        variant="outlined"
                        startIcon={<SendIcon />}
                        onClick={openWebhookSimulation}
                      >
                        Send test webhooks
                      </Button>
                    </Box>
                  </Box>

                  <Divider sx={{ my: 3 }} />

                  <Box>
                    <Typography variant="subtitle2" gutterBottom>
                      Allowed extra values
                    </Typography>
                    <Typography variant="caption" color="text.secondary" sx={{ display: 'block', mb: 1 }}>
                      Permit specific vendor errata on one schema property without turning request validation off.
                    </Typography>
                    {validationOverlayError && (
                      <Alert severity="error" sx={{ mb: 1 }}>{validationOverlayError}</Alert>
                    )}
                    {validationOverlayLoading ? (
                      <Box sx={{ display: 'flex', alignItems: 'center', gap: 1, mb: 1 }}>
                        <CircularProgress size={14} />
                        <Typography variant="caption" color="text.secondary">
                          Loading allowed extra values…
                        </Typography>
                      </Box>
                    ) : validationOverlayEntries.length > 0 ? (
                      <List dense sx={{ py: 0, mb: 1 }}>
                        {validationOverlayEntries.map((entry, index) => (
                          <ListItem
                            key={`${entry.schema}.${entry.property}.${index}`}
                            secondaryAction={
                              <IconButton
                                edge="end"
                                size="small"
                                aria-label={`Remove allowed extra values for ${entry.schema}.${entry.property}`}
                                onClick={() => void handleRemoveValidationOverlay(index)}
                                disabled={savingValidationOverlay}
                              >
                                {removingValidationOverlay === index && savingValidationOverlay
                                  ? <CircularProgress size={14} />
                                  : <DeleteIcon />}
                              </IconButton>
                            }
                          >
                            <ListItemText
                              primary={`${entry.schema}.${entry.property}`}
                              secondary={entry.add_enum
                                ? `Extra enum values: ${entry.add_enum.map(formatValidationOverlayScalar).join(', ')}`
                                : 'Accept any format'}
                            />
                          </ListItem>
                        ))}
                      </List>
                    ) : (
                      <Typography variant="body2" color="text.secondary" sx={{ mb: 1 }}>
                        No extra values allowed.
                      </Typography>
                    )}
                    <Box sx={{ display: 'flex', gap: 1, alignItems: 'flex-start', flexWrap: 'wrap' }}>
                      <TextField
                        size="small"
                        label="Schema"
                        value={overlaySchema}
                        onChange={(event) => setOverlaySchema(event.target.value)}
                        disabled={savingValidationOverlay}
                        sx={{ minWidth: 150 }}
                      />
                      <TextField
                        size="small"
                        label="Property"
                        value={overlayProperty}
                        onChange={(event) => setOverlayProperty(event.target.value)}
                        disabled={savingValidationOverlay}
                        sx={{ minWidth: 150 }}
                      />
                      <TextField
                        size="small"
                        label="Extra enum values"
                        value={overlayEnumValues}
                        onChange={(event) => setOverlayEnumValues(event.target.value)}
                        disabled={savingValidationOverlay || overlayAcceptAnyFormat}
                        helperText="Comma-separated. true, false and numbers keep their JSON type."
                        sx={{ minWidth: 260, flexGrow: 1 }}
                      />
                      <FormControlLabel
                        control={
                          <Checkbox
                            checked={overlayAcceptAnyFormat}
                            onChange={(event) => setOverlayAcceptAnyFormat(event.target.checked)}
                            disabled={savingValidationOverlay}
                          />
                        }
                        label="Accept any format"
                      />
                      <Button
                        variant="contained"
                        onClick={() => void handleAddValidationOverlay()}
                        disabled={
                          savingValidationOverlay
                          || !overlaySchema.trim()
                          || !overlayProperty.trim()
                          || (!overlayAcceptAnyFormat && parseValidationOverlayValues(overlayEnumValues).length === 0)
                        }
                        startIcon={savingValidationOverlay ? <CircularProgress size={16} /> : undefined}
                        sx={{ whiteSpace: 'nowrap' }}
                      >
                        {savingValidationOverlay ? 'Saving…' : 'Add'}
                      </Button>
                    </Box>
                  </Box>
                </Box>
              )}

              {/* Events tab: deployment lifecycle history (created → deploying → active / failed). */}
              {detailsTab === 1 && (
                <Box>
                  <Typography variant="body2" color="text.secondary" sx={{ mb: 2 }}>
                    Deployment lifecycle events. For runtime container output, see the Logs tab.
                  </Typography>
                  {logsLoading ? (
                    <Box sx={{ display: 'flex', justifyContent: 'center', p: 3 }}>
                      <CircularProgress />
                    </Box>
                  ) : logs.length === 0 ? (
                    <Alert severity="info">No lifecycle events recorded yet.</Alert>
                  ) : (
                    <List>
                      {logs.map((log, index) => (
                        <React.Fragment key={log.id}>
                          <ListItem>
                            <ListItemText
                              primary={
                                <Box sx={{ display: 'flex', gap: 1, alignItems: 'center' }}>
                                  <Chip
                                    label={log.level}
                                    size="small"
                                    color={
                                      log.level === 'error'
                                        ? 'error'
                                        : log.level === 'warning'
                                        ? 'warning'
                                        : 'default'
                                    }
                                  />
                                  <Typography variant="body2">{log.message}</Typography>
                                </Box>
                              }
                              secondary={new Date(log.created_at).toLocaleString()}
                            />
                          </ListItem>
                          {index < logs.length - 1 && <Divider />}
                        </React.Fragment>
                      ))}
                    </List>
                  )}
                </Box>
              )}

              {/* Logs tab: runtime container logs (Fly SSE) + live request stream from the deployment WS. */}
              {detailsTab === 2 && (
                <Box>
                  {flyLogsNotConfigured && (
                    <Alert severity="warning" sx={{ mb: 2 }}>
                      Fly runtime log streaming isn't configured on this MockForge Cloud instance
                      (FLYIO_API_TOKEN unset). Container stdout/stderr won't appear here, but live
                      request events from the deployment WebSocket will.
                    </Alert>
                  )}
                  {flyLogsError && (
                    <Alert severity="error" sx={{ mb: 2 }}>
                      Fly logs error: {flyLogsError}
                    </Alert>
                  )}
                  {flyLogsConnected && !flyLogsNotConfigured && (
                    <Alert severity="success" sx={{ mb: 2 }}>
                      Streaming runtime logs from Fly
                    </Alert>
                  )}

                  {flyLogEntries.length > 0 && (
                    <Box sx={{ mb: 3 }}>
                      <Typography variant="subtitle2" sx={{ mb: 1 }}>
                        Container logs ({flyLogEntries.length})
                      </Typography>
                      <Box
                        sx={{
                          maxHeight: 320,
                          overflow: 'auto',
                          fontFamily: 'monospace',
                          fontSize: 12,
                          bgcolor: 'background.default',
                          border: 1,
                          borderColor: 'divider',
                          borderRadius: 1,
                          p: 1.5,
                        }}
                      >
                        {flyLogEntries.map((entry, index) => (
                          <Box
                            key={`fly-${index}-${entry.timestamp}`}
                            sx={{ display: 'flex', gap: 1, py: 0.25 }}
                          >
                            <Typography
                              component="span"
                              variant="caption"
                              color="text.secondary"
                              sx={{ minWidth: 160 }}
                            >
                              {new Date(entry.timestamp).toLocaleTimeString()}
                            </Typography>
                            <Typography
                              component="span"
                              variant="caption"
                              sx={{
                                minWidth: 50,
                                color:
                                  entry.level === 'error'
                                    ? 'error.main'
                                    : entry.level === 'warning'
                                    ? 'warning.main'
                                    : 'text.secondary',
                              }}
                            >
                              {entry.level}
                            </Typography>
                            <Typography
                              component="span"
                              variant="body2"
                              sx={{ flex: 1, whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}
                            >
                              {entry.message}
                            </Typography>
                          </Box>
                        ))}
                      </Box>
                    </Box>
                  )}

                  {streamConnected && (
                    <Alert severity="success" sx={{ mb: 2 }}>
                      Live streaming connected — new requests will appear automatically
                    </Alert>
                  )}
                  {streamTokenUnavailable && (
                    <Alert severity="info" sx={{ mb: 2 }}>
                      Live streaming unavailable: the management token is required.
                    </Alert>
                  )}
                  {streamLogs.length > 0 && (
                    <Box>
                      <Typography variant="subtitle2" sx={{ mb: 1 }}>
                        Live requests
                      </Typography>
                      <List dense>
                        {streamLogs.slice(0, 50).map((entry, index) => (
                          <React.Fragment key={`stream-${entry.request_id || index}`}>
                            <ListItem>
                              <ListItemText
                                primary={
                                  <Box sx={{ display: 'flex', gap: 1, alignItems: 'center' }}>
                                    <Chip
                                      label={entry.method}
                                      size="small"
                                      color="primary"
                                      variant="outlined"
                                    />
                                    <Typography variant="body2" sx={{ fontFamily: 'monospace' }}>
                                      {entry.path}
                                    </Typography>
                                    <Chip
                                      label={entry.status}
                                      size="small"
                                      color={entry.status >= 500 ? 'error' : entry.status >= 400 ? 'warning' : 'success'}
                                    />
                                    <Typography variant="caption" color="text.secondary">
                                      {entry.latency_ms}ms
                                    </Typography>
                                  </Box>
                                }
                                secondary={new Date(entry.timestamp).toLocaleString()}
                              />
                            </ListItem>
                            {index < Math.min(streamLogs.length, 50) - 1 && <Divider />}
                          </React.Fragment>
                        ))}
                      </List>
                    </Box>
                  )}

                  {flyLogEntries.length === 0 && streamLogs.length === 0 && (
                    <Alert severity="info">
                      Waiting for log output. Container logs appear here as Fly emits them; request
                      logs appear when the deployment is reachable and traffic arrives.
                    </Alert>
                  )}
                </Box>
              )}

              {/* Requests tab: structured request log feed from the in-container shipper (#232). */}
              {detailsTab === 3 && (
                <Box>
                  <Box sx={{ display: 'flex', alignItems: 'center', mb: 2, gap: 1 }}>
                    <Typography variant="body2" color="text.secondary" sx={{ flex: 1 }}>
                      Live request feed shipped from the deployed container. Polls every 4
                      seconds.
                    </Typography>
                    <Button
                      size="small"
                      variant="outlined"
                      onClick={refetchRuntimeRequests}
                      disabled={runtimeRequestsLoading}
                    >
                      Refresh
                    </Button>
                  </Box>

                  {/* Filter toolbar: status bucket chips + path substring search. */}
                  <Box
                    sx={{
                      display: 'flex',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: 1,
                      mb: 2,
                    }}
                  >
                    {(['all', '2xx', '4xx', '5xx'] as const).map((bucket) => (
                      <Chip
                        key={bucket}
                        label={bucket === 'all' ? 'All' : bucket}
                        size="small"
                        clickable
                        onClick={() => setRequestsStatusFilter(bucket)}
                        color={
                          requestsStatusFilter !== bucket
                            ? 'default'
                            : bucket === '5xx'
                              ? 'error'
                              : bucket === '4xx'
                                ? 'warning'
                                : bucket === '2xx'
                                  ? 'success'
                                  : 'primary'
                        }
                        variant={requestsStatusFilter === bucket ? 'filled' : 'outlined'}
                      />
                    ))}
                    <TextField
                      size="small"
                      placeholder="Filter by path…"
                      value={requestsPathFilter}
                      onChange={(e) => setRequestsPathFilter(e.target.value)}
                      sx={{ minWidth: 240, ml: 'auto' }}
                    />
                  </Box>

                  {runtimeRequestsError && (
                    <Alert severity="warning" sx={{ mb: 2 }}>
                      Request feed error: {runtimeRequestsError}. The cloud may not have
                      MOCKFORGE_LOG_INGEST_BASE_URL configured, or the container hasn't
                      shipped any batches yet.
                    </Alert>
                  )}

                  {(requestsStatusFilter !== 'all' || requestsPathFilter.trim()) &&
                    runtimeRequestRows.length > 0 && (
                      <Typography
                        variant="caption"
                        color="text.secondary"
                        sx={{ display: 'block', mb: 1 }}
                      >
                        Showing {filteredRequestRows.length} of {runtimeRequestRows.length}{' '}
                        captured requests.
                      </Typography>
                    )}

                  {runtimeRequestRows.length === 0 ? (
                    <Alert severity="info">
                      Waiting for requests. Send traffic to the deployment URL — captured
                      pairs will appear here within a few seconds.
                    </Alert>
                  ) : filteredRequestRows.length === 0 ? (
                    <Alert severity="info">
                      No requests match the active filter. Try widening the status bucket or
                      clearing the path filter.
                    </Alert>
                  ) : (
                    <TableContainer
                      component={Box}
                      sx={{
                        border: 1,
                        borderColor: 'divider',
                        borderRadius: 1,
                        maxHeight: 480,
                      }}
                    >
                      <Table size="small" stickyHeader>
                        <TableHead>
                          <TableRow>
                            <TableCell>Time</TableCell>
                            <TableCell>Method</TableCell>
                            <TableCell>Path</TableCell>
                            <TableCell>Route</TableCell>
                            <TableCell>Status</TableCell>
                            <TableCell align="right">Latency</TableCell>
                            <TableCell align="right">In</TableCell>
                            <TableCell align="right">Out</TableCell>
                            <TableCell>IP</TableCell>
                            <TableCell>User-Agent</TableCell>
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {filteredRequestRows.map((row, idx) => (
                            <TableRow
                              key={`req-${row.request_id || idx}-${row.timestamp}`}
                              hover
                            >
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {new Date(row.timestamp).toLocaleTimeString()}
                              </TableCell>
                              <TableCell>
                                <Chip
                                  label={row.method}
                                  size="small"
                                  color="primary"
                                  variant="outlined"
                                />
                              </TableCell>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {row.path}
                              </TableCell>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12, color: 'text.secondary' }}>
                                {row.matched_route ?? '—'}
                              </TableCell>
                              <TableCell>
                                <Chip
                                  label={row.status}
                                  size="small"
                                  color={
                                    row.status >= 500
                                      ? 'error'
                                      : row.status >= 400
                                        ? 'warning'
                                        : 'success'
                                  }
                                />
                              </TableCell>
                              <TableCell align="right" sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {row.latency_ms}ms
                              </TableCell>
                              <TableCell align="right" sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {formatBytes(row.bytes_in)}
                              </TableCell>
                              <TableCell align="right" sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {formatBytes(row.bytes_out)}
                              </TableCell>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {row.client_ip ?? '—'}
                              </TableCell>
                              <TableCell
                                sx={{
                                  fontSize: 12,
                                  maxWidth: 220,
                                  overflow: 'hidden',
                                  textOverflow: 'ellipsis',
                                  whiteSpace: 'nowrap',
                                }}
                              >
                                <Tooltip title={row.user_agent ?? ''}>
                                  <span>{row.user_agent ?? '—'}</span>
                                </Tooltip>
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </TableContainer>
                  )}
                </Box>
              )}

              {/* Captures tab: full request/response pairs from mockforge-recorder via the cloud proxy (#234). */}
              {detailsTab === 4 && (
                <Box>
                  <Box sx={{ display: 'flex', alignItems: 'center', mb: 2, gap: 1, flexWrap: 'wrap' }}>
                    <Typography variant="body2" color="text.secondary" sx={{ flex: 1 }}>
                      Full request/response pairs from the deployment's recorder. Captures live on
                      the deployment's local storage and are wiped on machine restart.
                    </Typography>
                    <Tooltip
                      title={
                        recorderStatusError
                          ? `Recorder status unavailable: ${recorderStatusError}`
                          : recorderEnabled === null
                            ? 'Loading recorder status…'
                            : recorderEnabled
                              ? 'Recorder is currently capturing requests'
                              : 'Recorder is currently paused'
                      }
                    >
                      <Chip
                        size="small"
                        icon={<FiberManualRecordIcon size={12} />}
                        label={
                          recorderEnabled === null
                            ? 'Recorder: …'
                            : recorderEnabled
                              ? 'Recorder: ON'
                              : 'Recorder: OFF'
                        }
                        color={recorderEnabled ? 'success' : 'default'}
                        variant={recorderEnabled === null ? 'outlined' : 'filled'}
                      />
                    </Tooltip>
                    <Button
                      size="small"
                      variant="outlined"
                      disabled={!selectedDeployment || recorderEnabled === true}
                      onClick={async () => {
                        if (!selectedDeployment) return;
                        await toggleRecorder(selectedDeployment.id, 'enable');
                        await refreshRecorderStatus(selectedDeployment.id);
                        refetchCaptures();
                      }}
                    >
                      Enable
                    </Button>
                    <Button
                      size="small"
                      variant="outlined"
                      disabled={!selectedDeployment || recorderEnabled === false}
                      onClick={async () => {
                        if (!selectedDeployment) return;
                        await toggleRecorder(selectedDeployment.id, 'disable');
                        await refreshRecorderStatus(selectedDeployment.id);
                        refetchCaptures();
                      }}
                    >
                      Disable
                    </Button>
                    <Button
                      size="small"
                      variant="outlined"
                      color="warning"
                      disabled={!selectedDeployment || recorderCaptures.length === 0}
                      onClick={async () => {
                        if (!selectedDeployment) return;
                        if (!await confirmAction('Clear all captures on this deployment?')) return;
                        await toggleRecorder(selectedDeployment.id, 'clear');
                        refetchCaptures();
                      }}
                    >
                      Clear
                    </Button>
                    <Button
                      size="small"
                      variant="outlined"
                      disabled={capturesLoading || recorderCaptures.length === 0 || !selectedDeployment}
                      onClick={async () => {
                        if (!selectedDeployment) return;
                        await downloadCapturesHar(selectedDeployment.id, selectedDeployment.slug);
                      }}
                    >
                      Export HAR
                    </Button>
                    <Button
                      size="small"
                      variant="outlined"
                      disabled={capturesLoading || recorderCaptures.length === 0 || !selectedDeployment}
                      onClick={async () => {
                        if (!selectedDeployment) return;
                        await downloadCapturesJsonl(selectedDeployment.id, selectedDeployment.slug);
                      }}
                    >
                      Export JSONL
                    </Button>
                    <Button
                      size="small"
                      variant="outlined"
                      onClick={refetchCaptures}
                      disabled={capturesLoading}
                    >
                      Refresh
                    </Button>
                  </Box>

                  {/* Filter toolbar — mirrors the Requests tab. */}
                  <Box
                    sx={{
                      display: 'flex',
                      alignItems: 'center',
                      flexWrap: 'wrap',
                      gap: 1,
                      mb: 2,
                    }}
                  >
                    {(['all', '2xx', '4xx', '5xx'] as const).map((bucket) => (
                      <Chip
                        key={bucket}
                        label={bucket === 'all' ? 'All' : bucket}
                        size="small"
                        clickable
                        onClick={() => setCapturesStatusFilter(bucket)}
                        color={
                          capturesStatusFilter !== bucket
                            ? 'default'
                            : bucket === '5xx'
                              ? 'error'
                              : bucket === '4xx'
                                ? 'warning'
                                : bucket === '2xx'
                                  ? 'success'
                                  : 'primary'
                        }
                        variant={capturesStatusFilter === bucket ? 'filled' : 'outlined'}
                      />
                    ))}
                    <TextField
                      size="small"
                      placeholder="Filter by path…"
                      value={capturesPathFilter}
                      onChange={(e) => setCapturesPathFilter(e.target.value)}
                      sx={{ minWidth: 240, ml: 'auto' }}
                    />
                  </Box>

                  {capturesError && (
                    <Alert severity="warning" sx={{ mb: 2 }}>
                      {capturesError}. The recorder may not be enabled on this deployment —
                      configure <code>observability.recorder.enabled = true</code> in its config
                      and redeploy.
                    </Alert>
                  )}

                  {(capturesStatusFilter !== 'all' || capturesPathFilter.trim()) &&
                    recorderCaptures.length > 0 && (
                      <Typography
                        variant="caption"
                        color="text.secondary"
                        sx={{ display: 'block', mb: 1 }}
                      >
                        Showing {filteredCaptures.length} of {recorderCaptures.length} captures.
                      </Typography>
                    )}

                  {recorderCaptures.length === 0 ? (
                    <Alert severity="info">
                      No captures yet. Enable the recorder on the deployment, send traffic, and
                      the captures will appear here within a few seconds.
                    </Alert>
                  ) : filteredCaptures.length === 0 ? (
                    <Alert severity="info">
                      No captures match the active filter. Try widening the status bucket or
                      clearing the path filter.
                    </Alert>
                  ) : (
                    <TableContainer
                      component={Box}
                      sx={{
                        border: 1,
                        borderColor: 'divider',
                        borderRadius: 1,
                        maxHeight: 480,
                      }}
                    >
                      <Table size="small" stickyHeader>
                        <TableHead>
                          <TableRow>
                            <TableCell>Time</TableCell>
                            <TableCell>Protocol</TableCell>
                            <TableCell>Method</TableCell>
                            <TableCell>Path</TableCell>
                            <TableCell>Status</TableCell>
                            <TableCell align="right">Duration</TableCell>
                            <TableCell />
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {filteredCaptures.map((capture) => (
                            <TableRow key={capture.id} hover>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {new Date(capture.timestamp).toLocaleTimeString()}
                              </TableCell>
                              <TableCell>
                                <Chip
                                  label={String(capture.protocol).toLowerCase()}
                                  size="small"
                                  variant="outlined"
                                />
                              </TableCell>
                              <TableCell>{capture.method}</TableCell>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {capture.path}
                              </TableCell>
                              <TableCell>
                                {capture.status_code != null ? (
                                  <Chip
                                    label={capture.status_code}
                                    size="small"
                                    color={
                                      capture.status_code >= 500
                                        ? 'error'
                                        : capture.status_code >= 400
                                          ? 'warning'
                                          : 'success'
                                    }
                                  />
                                ) : (
                                  <Typography variant="caption" color="text.secondary">
                                    —
                                  </Typography>
                                )}
                              </TableCell>
                              <TableCell align="right" sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {capture.duration_ms != null ? `${capture.duration_ms}ms` : '—'}
                              </TableCell>
                              <TableCell>
                                <Button size="small" onClick={() => openCapture(capture)}>
                                  View
                                </Button>
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </TableContainer>
                  )}
                </Box>
              )}

              {detailsTab === 5 && (
                <Box>
                  <Box sx={{ display: 'flex', alignItems: 'center', mb: 2, gap: 1, flexWrap: 'wrap' }}>
                    <Typography variant="body2" color="text.secondary" sx={{ flex: 1 }}>
                      Distributed traces from this deployment, ingested via OTLP. Spans are kept
                      in the registry's Postgres store and pruned by the retention worker.
                    </Typography>
                    <Button
                      size="small"
                      variant="outlined"
                      onClick={refetchTraces}
                      disabled={tracesLoading}
                    >
                      Refresh
                    </Button>
                  </Box>

                  {tracesError && (
                    <Alert severity="warning" sx={{ mb: 2 }}>
                      {tracesError}. The deployment may not have an OTLP exporter configured —
                      enable <code>observability.tracing.enabled = true</code> with the registry as
                      the OTLP endpoint and redeploy.
                    </Alert>
                  )}

                  {deploymentTraces.length === 0 ? (
                    <Alert severity="info">
                      No traces yet. Once the deployment exports OTLP spans, they'll appear here
                      within a few seconds.
                    </Alert>
                  ) : (
                    <TableContainer
                      component={Box}
                      sx={{
                        border: 1,
                        borderColor: 'divider',
                        borderRadius: 1,
                        maxHeight: 480,
                      }}
                    >
                      <Table size="small" stickyHeader>
                        <TableHead>
                          <TableRow>
                            <TableCell>Time</TableCell>
                            <TableCell>Service</TableCell>
                            <TableCell>Root span</TableCell>
                            <TableCell align="right">Spans</TableCell>
                            <TableCell align="right">Duration</TableCell>
                            <TableCell>Status</TableCell>
                            <TableCell />
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {deploymentTraces.map((trace) => (
                            <TableRow key={trace.trace_id} hover>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {new Date(trace.start).toLocaleTimeString()}
                              </TableCell>
                              <TableCell>{trace.service_name ?? '—'}</TableCell>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {trace.root_name}
                              </TableCell>
                              <TableCell align="right">{trace.span_count}</TableCell>
                              <TableCell
                                align="right"
                                sx={{ fontFamily: 'monospace', fontSize: 12 }}
                              >
                                {trace.duration_ms.toFixed(1)}ms
                              </TableCell>
                              <TableCell>
                                {trace.has_error ? (
                                  <Chip label="error" size="small" color="error" />
                                ) : (
                                  <Chip label="ok" size="small" color="success" />
                                )}
                              </TableCell>
                              <TableCell>
                                <Button size="small" onClick={() => openTrace(trace)}>
                                  View
                                </Button>
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </TableContainer>
                  )}
                </Box>
              )}

              {detailsTab === 6 && (
                <Box>
                  {streamTokenUnavailable && (
                    <Alert severity="info" sx={{ mb: 2 }}>
                      Live metrics unavailable: the management token is required.
                    </Alert>
                  )}
                  {streamConnected && streamMetrics && (
                    <Box sx={{ mb: 3 }}>
                      <Alert severity="success" sx={{ mb: 2 }}>
                        Live metrics — updating in real time
                      </Alert>
                      <Grid container spacing={2}>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Requests / sec
                            </Typography>
                            <Typography variant="h6">{streamMetrics.requests_per_second.toFixed(1)}</Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Avg Latency
                            </Typography>
                            <Typography variant="h6">{streamMetrics.avg_latency_ms.toFixed(0)} ms</Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              P95 Latency
                            </Typography>
                            <Typography variant="h6">{streamMetrics.p95_latency_ms.toFixed(0)} ms</Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Error Rate
                            </Typography>
                            <Typography variant="h6" color={streamMetrics.error_rate > 0.05 ? 'error.main' : 'success.main'}>
                              {(streamMetrics.error_rate * 100).toFixed(1)}%
                            </Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Active Connections
                            </Typography>
                            <Typography variant="h6">{streamMetrics.active_connections}</Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Total Requests
                            </Typography>
                            <Typography variant="h6">{streamMetrics.total_requests.toLocaleString()}</Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Total Errors
                            </Typography>
                            <Typography variant="h6" color="error.main">{streamMetrics.total_errors.toLocaleString()}</Typography>
                          </Paper>
                        </Grid>
                      </Grid>
                    </Box>
                  )}
                  {metricsLoading ? (
                    <Box sx={{ display: 'flex', justifyContent: 'center', p: 3 }}>
                      <CircularProgress />
                    </Box>
                  ) : !metrics && !streamMetrics ? (
                    <Alert severity="info">
                      <Typography variant="body2" sx={{ fontWeight: 500, mb: 0.5 }}>
                        No metrics yet
                      </Typography>
                      <Typography variant="caption" sx={{ display: 'block' }}>
                        Live metrics need a Fly Prometheus token configured on the registry
                        (FLY_PROMETHEUS_TOKEN). Aggregated metrics roll up from the request
                        log shipper as soon as the deployment serves traffic — send a request
                        to the deployment URL and the cards will populate within ~1 minute.
                      </Typography>
                    </Alert>
                  ) : metrics ? (
                    <Box>
                      <Typography variant="subtitle2" sx={{ mb: 1 }}>
                        Aggregated Metrics
                      </Typography>
                      {metrics.requests === 0 && (
                        <Alert severity="info" sx={{ mb: 2 }}>
                          The shipper is reporting in but no requests have been served yet
                          for the current period.
                        </Alert>
                      )}
                      <Grid container spacing={2}>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Total Requests
                            </Typography>
                            <Typography variant="h6">{metrics.requests.toLocaleString()}</Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              2xx Responses
                            </Typography>
                            <Typography variant="h6" color="success.main">
                              {metrics.requests_2xx.toLocaleString()}
                            </Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              4xx Responses
                            </Typography>
                            <Typography variant="h6" color="warning.main">
                              {metrics.requests_4xx.toLocaleString()}
                            </Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              5xx Responses
                            </Typography>
                            <Typography variant="h6" color="error.main">
                              {metrics.requests_5xx.toLocaleString()}
                            </Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Egress (bytes)
                            </Typography>
                            <Typography variant="h6">
                              {(metrics.egress_bytes / 1024 / 1024).toFixed(2)} MB
                            </Typography>
                          </Paper>
                        </Grid>
                        <Grid item xs={6} md={3}>
                          <Paper variant="outlined" sx={{ p: 2, textAlign: 'center' }}>
                            <Typography variant="caption" color="text.secondary">
                              Avg Response Time
                            </Typography>
                            <Typography variant="h6">{metrics.avg_response_time_ms} ms</Typography>
                          </Paper>
                        </Grid>
                      </Grid>
                    </Box>
                  ) : null}
                </Box>
              )}

              {detailsTab === 7 && (
                <Box>
                  <Box sx={{ display: 'flex', alignItems: 'center', mb: 2, gap: 1, flexWrap: 'wrap' }}>
                    <Typography variant="body2" color="text.secondary" sx={{ flex: 1 }}>
                      State machines configured on this deployment via the management API.
                      Live instances reflect requests that have driven state transitions.
                    </Typography>
                    <Button
                      size="small"
                      variant="outlined"
                      onClick={refetchStateMachines}
                      disabled={stateMachinesLoading}
                    >
                      Refresh
                    </Button>
                  </Box>

                  {stateMachinesError && (
                    <Alert severity="warning" sx={{ mb: 2 }}>
                      {stateMachinesError}. The state-machine API may not be available on
                      this deployment image yet.
                    </Alert>
                  )}

                  <Typography variant="subtitle2" sx={{ mb: 1 }}>
                    Definitions ({deploymentStateMachines.length})
                  </Typography>
                  {deploymentStateMachines.length === 0 ? (
                    <Alert severity="info" sx={{ mb: 3 }}>
                      No state machines defined on this deployment. Define one by POSTing
                      to <code>/__mockforge/api/state-machines</code> against the deployment URL.
                    </Alert>
                  ) : (
                    <TableContainer
                      component={Box}
                      sx={{ border: 1, borderColor: 'divider', borderRadius: 1, mb: 3 }}
                    >
                      <Table size="small">
                        <TableHead>
                          <TableRow>
                            <TableCell>Resource type</TableCell>
                            <TableCell align="right">States</TableCell>
                            <TableCell align="right">Transitions</TableCell>
                            <TableCell align="right">Sub-scenarios</TableCell>
                            <TableCell>Visual layout</TableCell>
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {deploymentStateMachines.map((m) => (
                            <TableRow key={m.resource_type} hover>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {m.resource_type}
                              </TableCell>
                              <TableCell align="right">{m.state_count}</TableCell>
                              <TableCell align="right">{m.transition_count}</TableCell>
                              <TableCell align="right">{m.sub_scenario_count}</TableCell>
                              <TableCell>
                                {m.has_visual_layout ? (
                                  <Chip label="yes" size="small" color="success" />
                                ) : (
                                  <Chip label="no" size="small" />
                                )}
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </TableContainer>
                  )}

                  <Typography variant="subtitle2" sx={{ mb: 1 }}>
                    Live instances ({deploymentStateMachineInstances.length})
                  </Typography>
                  {deploymentStateMachineInstances.length === 0 ? (
                    <Alert severity="info">
                      No instances yet. They appear once requests drive state transitions.
                    </Alert>
                  ) : (
                    <TableContainer
                      component={Box}
                      sx={{ border: 1, borderColor: 'divider', borderRadius: 1 }}
                    >
                      <Table size="small">
                        <TableHead>
                          <TableRow>
                            <TableCell>Resource ID</TableCell>
                            <TableCell>Resource type</TableCell>
                            <TableCell>Current state</TableCell>
                            <TableCell align="right">History</TableCell>
                          </TableRow>
                        </TableHead>
                        <TableBody>
                          {deploymentStateMachineInstances.map((inst) => (
                            <TableRow key={inst.resource_id} hover>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {inst.resource_id}
                              </TableCell>
                              <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                                {inst.resource_type}
                              </TableCell>
                              <TableCell>
                                <Chip label={inst.current_state} size="small" color="primary" />
                              </TableCell>
                              <TableCell align="right">{inst.history_count}</TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </TableContainer>
                  )}
                </Box>
              )}
            </DialogContent>

            <DialogActions>
              <Button onClick={() => setDetailsOpen(false)}>Close</Button>
              {selectedDeployment.deployment_url && (
                <>
                  <Button
                    variant="contained"
                    startIcon={<CodeIcon />}
                    onClick={() => {
                      setDetailsOpen(false);
                      navigateToExplorer(selectedDeployment);
                    }}
                  >
                    Explore API
                  </Button>
                  <Button
                    startIcon={<OpenInNewIcon />}
                    href={managementDocsUrl(
                      selectedDeployment.deployment_url,
                      managementToken.token,
                    )}
                    target="_blank"
                    rel="noopener noreferrer"
                  >
                    Open in new tab
                  </Button>
                </>
              )}
            </DialogActions>
          </>
        )}
      </Dialog>

      {/* Webhook simulation dialog. It is a sibling of the details dialog so
          focus handling stays simple. */}
      <Dialog
        open={webhookSimulationOpen}
        onClose={() => !sendingSimulation && setWebhookSimulationOpen(false)}
        maxWidth="md"
        fullWidth
      >
        <DialogTitle>Send test webhooks</DialogTitle>
        <DialogContent>
          <Box sx={{ display: 'flex', flexDirection: 'column', gap: 2, mt: 1 }}>
            <Typography variant="body2" color="text.secondary">
              Send up to 10 signed events from this hosted mock to a public HTTP or HTTPS endpoint.
            </Typography>
            {simulationError && <Alert severity="error">{simulationError}</Alert>}
            <TextField
              label="Target URL"
              required
              fullWidth
              value={simulationTargetUrl}
              onChange={(event) => setSimulationTargetUrl(event.target.value)}
              placeholder="https://example.com/webhooks/provider"
              disabled={sendingSimulation}
            />
            <Box sx={{ display: 'flex', gap: 1, flexWrap: 'wrap' }}>
              <FormControl sx={{ minWidth: 180 }}>
                <InputLabel id="webhook-simulation-provider-label">Provider</InputLabel>
                <Select
                  aria-labelledby="webhook-simulation-provider-label"
                  label="Provider"
                  value={simulationProvider}
                  onChange={(event) => setSimulationProvider(event.target.value as string)}
                  disabled={sendingSimulation}
                >
                  {WEBHOOK_PROVIDERS.map((provider) => (
                    <MenuItem key={provider} value={provider}>{provider}</MenuItem>
                  ))}
                </Select>
              </FormControl>
              <FormControl sx={{ minWidth: 220 }}>
                <InputLabel id="webhook-simulation-secret-label">Secret (optional)</InputLabel>
                <Select
                  aria-labelledby="webhook-simulation-secret-label"
                  label="Secret (optional)"
                  value={simulationSecretName}
                  onChange={(event) => setSimulationSecretName(event.target.value as string)}
                  disabled={sendingSimulation}
                  displayEmpty
                >
                  <MenuItem value=""><em>Unsigned</em></MenuItem>
                  {webhookSecrets.map((secret) => (
                    <MenuItem key={secret.name} value={secret.name}>{secret.name}</MenuItem>
                  ))}
                </Select>
              </FormControl>
            </Box>

            <Box>
              <Box sx={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', mb: 1 }}>
                <Typography variant="subtitle2">Events</Typography>
                <Button
                  size="small"
                  onClick={() => setSimulationEvents((previous) => [...previous, emptySimulationEvent()])}
                  disabled={sendingSimulation || simulationEvents.length >= 10}
                >
                  Add event
                </Button>
              </Box>
              {simulationEvents.map((event, index) => (
                <Paper key={index} variant="outlined" sx={{ p: 1.5, mb: 1 }}>
                  <Box sx={{ display: 'flex', gap: 1, alignItems: 'flex-start', flexWrap: 'wrap' }}>
                    <TextField
                      size="small"
                      label="Event type"
                      value={event.event_type}
                      onChange={(change) => updateSimulationEvent(index, { event_type: change.target.value })}
                      disabled={sendingSimulation}
                      sx={{ minWidth: 180 }}
                    />
                    <TextField
                      size="small"
                      label="Delay (ms)"
                      type="number"
                      value={event.delay_ms}
                      onChange={(change) => updateSimulationEvent(index, { delay_ms: change.target.value })}
                      disabled={sendingSimulation}
                      inputProps={{ min: 0 }}
                      sx={{ width: 120 }}
                    />
                    <IconButton
                      size="small"
                      aria-label={`Remove event ${index + 1}`}
                      onClick={() => setSimulationEvents((previous) => previous.filter((_, eventIndex) => eventIndex !== index))}
                      disabled={sendingSimulation || simulationEvents.length === 1}
                    >
                      <DeleteIcon />
                    </IconButton>
                  </Box>
                  <TextField
                    label="Payload (JSON)"
                    fullWidth
                    multiline
                    minRows={3}
                    value={event.payload}
                    onChange={(change) => updateSimulationEvent(index, { payload: change.target.value })}
                    disabled={sendingSimulation}
                    sx={{ mt: 1, fontFamily: 'monospace' }}
                  />
                </Paper>
              ))}
            </Box>

            {simulationResults.length > 0 && (
              <TableContainer component={Paper}>
                <Table size="small" aria-label="Webhook simulation results">
                  <TableHead>
                    <TableRow>
                      <TableCell>Event</TableCell>
                      <TableCell align="right">Status</TableCell>
                      <TableCell>Error</TableCell>
                      <TableCell align="right">Duration</TableCell>
                    </TableRow>
                  </TableHead>
                  <TableBody>
                    {simulationResults.map((result, index) => (
                      <TableRow key={`${result.event_type}-${index}`}>
                        <TableCell>{result.event_type}</TableCell>
                        <TableCell align="right" sx={{ fontFamily: 'monospace' }}>{result.status ?? '-'}</TableCell>
                        <TableCell>{result.error ?? 'Delivered'}</TableCell>
                        <TableCell align="right" sx={{ fontFamily: 'monospace' }}>{result.duration_ms} ms</TableCell>
                      </TableRow>
                    ))}
                  </TableBody>
                </Table>
              </TableContainer>
            )}
          </Box>
        </DialogContent>
        <DialogActions>
          <Button onClick={() => setWebhookSimulationOpen(false)} disabled={sendingSimulation}>
            Close
          </Button>
          <Button
            variant="contained"
            startIcon={sendingSimulation ? <CircularProgress size={16} /> : <SendIcon />}
            onClick={() => void handleSendWebhookSimulation()}
            disabled={
              sendingSimulation
              || !simulationTargetUrl.trim()
              || simulationEvents.some((event) => !event.event_type.trim() || !event.payload.trim())
            }
          >
            {sendingSimulation ? 'Sending…' : 'Send'}
          </Button>
        </DialogActions>
      </Dialog>

      {/* Capture detail dialog. Sibling to the deployment details dialog so
          we don't have to nest dialogs (which MUI handles but produces
          confusing focus behaviour). */}
      <Dialog
        open={!!selectedCapture}
        onClose={() => {
          setSelectedCapture(null);
          setSelectedCaptureResponse(null);
        }}
        maxWidth="lg"
        fullWidth
      >
        {selectedCapture && (
          <>
            <DialogTitle>
              <Box sx={{ display: 'flex', alignItems: 'center', gap: 1 }}>
                <Chip label={selectedCapture.method} size="small" variant="outlined" />
                <Typography variant="body1" sx={{ fontFamily: 'monospace' }}>
                  {selectedCapture.path}
                </Typography>
                {selectedCapture.status_code != null && (
                  <Chip
                    label={selectedCapture.status_code}
                    size="small"
                    color={
                      selectedCapture.status_code >= 500
                        ? 'error'
                        : selectedCapture.status_code >= 400
                          ? 'warning'
                          : 'success'
                    }
                  />
                )}
              </Box>
            </DialogTitle>
            <DialogContent dividers>
              {(selectedCapture.trace_id || selectedCapture.span_id) && (
                <Box sx={{ display: 'flex', gap: 2, mb: 2, fontSize: 12, color: 'text.secondary', flexWrap: 'wrap' }}>
                  {selectedCapture.trace_id && (
                    <Box>
                      Trace:{' '}
                      <Box component="span" sx={{ fontFamily: 'monospace' }}>
                        {selectedCapture.trace_id}
                      </Box>
                    </Box>
                  )}
                  {selectedCapture.span_id && (
                    <Box>
                      Span:{' '}
                      <Box component="span" sx={{ fontFamily: 'monospace' }}>
                        {selectedCapture.span_id}
                      </Box>
                    </Box>
                  )}
                </Box>
              )}
              <Typography variant="subtitle2" gutterBottom>
                Request
              </Typography>
              <Box
                component="pre"
                sx={{
                  fontFamily: 'monospace',
                  fontSize: 12,
                  bgcolor: 'background.default',
                  border: 1,
                  borderColor: 'divider',
                  borderRadius: 1,
                  p: 1.5,
                  maxHeight: 240,
                  overflow: 'auto',
                  whiteSpace: 'pre-wrap',
                  wordBreak: 'break-word',
                  m: 0,
                }}
              >
                {`Headers:\n${formatJsonString(selectedCapture.headers)}\n\nBody (${selectedCapture.body_encoding}):\n${selectedCapture.body ?? '(empty)'}`}
              </Box>

              <Typography variant="subtitle2" sx={{ mt: 2 }} gutterBottom>
                Response
              </Typography>
              {captureResponseLoading ? (
                <Box sx={{ display: 'flex', justifyContent: 'center', p: 2 }}>
                  <CircularProgress size={20} />
                </Box>
              ) : selectedCaptureResponse ? (
                <Box
                  component="pre"
                  sx={{
                    fontFamily: 'monospace',
                    fontSize: 12,
                    bgcolor: 'background.default',
                    border: 1,
                    borderColor: 'divider',
                    borderRadius: 1,
                    p: 1.5,
                    maxHeight: 240,
                    overflow: 'auto',
                    whiteSpace: 'pre-wrap',
                    wordBreak: 'break-word',
                    m: 0,
                  }}
                >
                  {`Status: ${selectedCaptureResponse.status_code}\n\nHeaders:\n${formatJsonString(selectedCaptureResponse.headers)}\n\nBody (${selectedCaptureResponse.body_encoding}):\n${selectedCaptureResponse.body ?? '(empty)'}`}
                </Box>
              ) : (
                <Alert severity="info">
                  No response body recorded. The deployment may have shut down before the
                  response was committed, or the recorder may not capture response bodies for
                  this protocol.
                </Alert>
              )}

              {(replayResult !== null || replayError || replayLoading) && (
                <Box sx={{ mt: 2 }}>
                  <Typography variant="subtitle2" gutterBottom>
                    Replay result
                  </Typography>
                  {replayLoading ? (
                    <Box sx={{ display: 'flex', justifyContent: 'center', p: 2 }}>
                      <CircularProgress size={20} />
                    </Box>
                  ) : replayError ? (
                    <Alert severity="error">{replayError}</Alert>
                  ) : (
                    <Box
                      component="pre"
                      sx={{
                        fontFamily: 'monospace',
                        fontSize: 12,
                        bgcolor: 'background.default',
                        border: 1,
                        borderColor: 'divider',
                        borderRadius: 1,
                        p: 1.5,
                        maxHeight: 240,
                        overflow: 'auto',
                        whiteSpace: 'pre-wrap',
                        wordBreak: 'break-word',
                        m: 0,
                      }}
                    >
                      {typeof replayResult === 'string'
                        ? replayResult
                        : JSON.stringify(replayResult, null, 2)}
                    </Box>
                  )}
                </Box>
              )}
            </DialogContent>
            <DialogActions>
              <Button
                onClick={replaySelectedCapture}
                disabled={replayLoading || !selectedDeployment}
              >
                Replay
              </Button>
              {selectedCapture.trace_id && (
                <Button
                  startIcon={<TimelineIcon />}
                  onClick={() => {
                    const traceId = selectedCapture.trace_id;
                    if (!traceId) return;
                    setSelectedCapture(null);
                    setSelectedCaptureResponse(null);
                    setReplayResult(null);
                    setReplayError(null);
                    void openTraceById(traceId);
                  }}
                >
                  View trace
                </Button>
              )}
              <Box sx={{ flex: 1 }} />
              <Button
                onClick={() => {
                  setSelectedCapture(null);
                  setSelectedCaptureResponse(null);
                  setReplayResult(null);
                  setReplayError(null);
                }}
              >
                Close
              </Button>
            </DialogActions>
          </>
        )}
      </Dialog>

      {/* Trace detail dialog — renders the full span list as an indented
          waterfall. Sibling to the capture and deployment dialogs to keep
          focus management simple. */}
      <Dialog
        open={!!selectedTrace}
        onClose={() => {
          setSelectedTrace(null);
          setSelectedTraceSpans([]);
        }}
        maxWidth="lg"
        fullWidth
      >
        {selectedTrace && (
          <>
            <DialogTitle>
              <Box sx={{ display: 'flex', alignItems: 'center', gap: 1, flexWrap: 'wrap' }}>
                <Typography variant="body1">{selectedTrace.root_name}</Typography>
                <Typography
                  variant="caption"
                  color="text.secondary"
                  sx={{ fontFamily: 'monospace' }}
                >
                  {selectedTrace.trace_id}
                </Typography>
                {selectedTrace.has_error && <Chip label="error" size="small" color="error" />}
              </Box>
            </DialogTitle>
            <DialogContent>
              {traceSpansLoading ? (
                <Box sx={{ display: 'flex', justifyContent: 'center', p: 3 }}>
                  <CircularProgress />
                </Box>
              ) : selectedTraceSpans.length === 0 ? (
                <Alert severity="info">No spans found for this trace.</Alert>
              ) : (
                <SpanWaterfall spans={selectedTraceSpans} />
              )}
            </DialogContent>
            <DialogActions>
              <Button
                onClick={() => {
                  setSelectedTrace(null);
                  setSelectedTraceSpans([]);
                }}
              >
                Close
              </Button>
            </DialogActions>
          </>
        )}
      </Dialog>
    </Box>
  );
};

/**
 * Pretty-print a JSON string. Recorder stores headers and query_params as
 * JSON-encoded strings; if the parse fails we surface the raw text so a
 * malformed entry is still readable.
 */
function formatJsonString(raw: string): string {
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return raw;
  }
}

/**
 * Renders the spans of a single trace as a waterfall: each row sized and
 * offset relative to the trace's wall-clock window. The visual encoding —
 * colored bar proportional to duration, indented by parent depth — is
 * the standard tracing-UI idiom; we don't try to compete with Jaeger here,
 * just give the user a glanceable shape.
 */
function SpanWaterfall({ spans }: { spans: TraceSpan[] }): React.ReactElement {
  const traceStart = Math.min(...spans.map((s) => s.start_unix_nano));
  const traceEnd = Math.max(...spans.map((s) => s.end_unix_nano));
  const traceDuration = Math.max(1, traceEnd - traceStart);

  // Build parent → children index, then walk it depth-first so the table
  // shows spans in causal order rather than wall-clock order. Falls back
  // to the original list if no parent is identified (e.g. partial trace).
  const childrenOf = new Map<string | null, TraceSpan[]>();
  for (const span of spans) {
    const key = span.parent_span_id ?? null;
    const list = childrenOf.get(key) ?? [];
    list.push(span);
    childrenOf.set(key, list);
  }
  for (const list of childrenOf.values()) {
    list.sort((a, b) => a.start_unix_nano - b.start_unix_nano);
  }

  const ordered: { span: TraceSpan; depth: number }[] = [];
  const visited = new Set<string>();
  const walk = (parentId: string | null, depth: number) => {
    const kids = childrenOf.get(parentId) ?? [];
    for (const span of kids) {
      if (visited.has(span.span_id)) continue;
      visited.add(span.span_id);
      ordered.push({ span, depth });
      walk(span.span_id, depth + 1);
    }
  };
  walk(null, 0);
  // Pick up any orphans whose parent isn't in the result set.
  for (const span of spans) {
    if (!visited.has(span.span_id)) {
      ordered.push({ span, depth: 0 });
      visited.add(span.span_id);
    }
  }

  return (
    <TableContainer component={Box} sx={{ border: 1, borderColor: 'divider', borderRadius: 1 }}>
      <Table size="small">
        <TableHead>
          <TableRow>
            <TableCell>Name</TableCell>
            <TableCell align="right">Start</TableCell>
            <TableCell align="right">Duration</TableCell>
            <TableCell sx={{ width: '40%' }}>Timeline</TableCell>
          </TableRow>
        </TableHead>
        <TableBody>
          {ordered.map(({ span, depth }) => {
            const startOffset = span.start_unix_nano - traceStart;
            const duration = span.end_unix_nano - span.start_unix_nano;
            const startPct = (startOffset / traceDuration) * 100;
            const widthPct = Math.max(0.5, (duration / traceDuration) * 100);
            const isError = span.status_code === 2;
            return (
              <TableRow key={span.span_id} hover>
                <TableCell sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                  <Box sx={{ pl: depth * 2 }}>
                    {span.name}
                    {isError && (
                      <Chip
                        label="error"
                        size="small"
                        color="error"
                        sx={{ ml: 1, height: 16, fontSize: 10 }}
                      />
                    )}
                  </Box>
                </TableCell>
                <TableCell align="right" sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                  {(startOffset / 1e6).toFixed(2)}ms
                </TableCell>
                <TableCell align="right" sx={{ fontFamily: 'monospace', fontSize: 12 }}>
                  {(duration / 1e6).toFixed(2)}ms
                </TableCell>
                <TableCell>
                  <Box
                    sx={{
                      position: 'relative',
                      height: 14,
                      bgcolor: 'action.hover',
                      borderRadius: 0.5,
                    }}
                  >
                    <Box
                      sx={{
                        position: 'absolute',
                        left: `${startPct}%`,
                        width: `${widthPct}%`,
                        height: '100%',
                        bgcolor: isError ? 'error.main' : 'primary.main',
                        borderRadius: 0.5,
                      }}
                    />
                  </Box>
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </TableContainer>
  );
}

/**
 * Trigger a HAR download for a deployment's captures. Goes through the
 * cloud proxy so the auth_token JWT is the only thing the browser needs;
 * the deployment URL stays server-side.
 *
 * Filename embeds slug + ISO date so the user can stash multiple exports
 * without overwriting. Errors are surfaced as alerts because this is a
 * one-shot user action — silent failure would leave them wondering why
 * nothing downloaded.
 */
/**
 * Flip the deployment's recorder enable/disable/clear state via the
 * cloud proxy. We surface server-side errors as alerts because each
 * action is a deliberate user click — silent failure is worse than
 * mildly noisy success.
 */
async function toggleRecorder(
  deploymentId: string,
  action: 'enable' | 'disable' | 'clear',
): Promise<void> {
  const token = getAuthToken();
  if (!token) {
    alert('Not authenticated');
    return;
  }
  const url = `/api/v1/hosted-mocks/${encodeURIComponent(deploymentId)}/captures/${action}`;
  try {
    const resp = await fetch(url, { credentials: 'include', method: 'POST',
    headers: { Authorization: `Bearer ${token}` }, });
    if (!resp.ok) {
      throw new Error(`HTTP ${resp.status}`);
    }
  } catch (err) {
    const msg = err instanceof Error ? err.message : 'Recorder action failed';
    alert(`Recorder ${action} failed: ${msg}`);
  }
}

async function downloadCapturesHar(deploymentId: string, slug: string): Promise<void> {
  return downloadCaptures(deploymentId, slug, 'har');
}

async function downloadCapturesJsonl(deploymentId: string, slug: string): Promise<void> {
  return downloadCaptures(deploymentId, slug, 'jsonl');
}

async function downloadCaptures(
  deploymentId: string,
  slug: string,
  format: 'har' | 'jsonl',
): Promise<void> {
  const token = getAuthToken();
  if (!token) {
    alert('Not authenticated');
    return;
  }
  const url = `/api/v1/hosted-mocks/${encodeURIComponent(deploymentId)}/captures/export/${format}`;
  try {
    const resp = await fetch(url, { credentials: 'include', headers: { Authorization: `Bearer ${token}` }, });
    if (!resp.ok) {
      throw new Error(`HTTP ${resp.status}`);
    }
    const blob = await resp.blob();
    const objectUrl = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = objectUrl;
    const date = new Date().toISOString().split('T')[0];
    a.download = `${slug}-captures-${date}.${format}`;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(objectUrl);
  } catch (err) {
    const msg = err instanceof Error ? err.message : 'Download failed';
    alert(`${format.toUpperCase()} export failed: ${msg}`);
  }
}
