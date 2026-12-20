import { logger } from '@/utils/logger';
import React, { useState, useCallback, useEffect } from 'react';
import { Upload, FileText, FileJson, Code, Globe, CheckCircle, XCircle, Eye, Download, History, Trash2, Clock, File, ClipboardPaste } from 'lucide-react';
import {
  useImportPostman,
  useImportInsomnia,
  useImportCurl,
  useImportOpenApi,
  usePreviewImport,
  useImportHistory,
  useClearImportHistory,
} from '../hooks/useApi';
import { isCloudMode } from '../utils/cloudMode';
import { useWorkspaceStore } from '../stores/useWorkspaceStore';
import { cloudServicesApi } from '../services/api/cloudServices';
import { authenticatedFetch } from '../utils/apiClient';
import {
  PageHeader,
  Section,
  Alert,
  Button,
  Card,
  Badge,
  EmptyState,
  Input,
  Label,
  Select,
  Textarea,
} from '../components/ui/DesignSystem';
import {
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
} from '../components/ui/Tabs';
import { useQuery } from '@tanstack/react-query';
import { toast } from 'sonner';
import type { ImportRequest, ImportResponse, ImportHistoryEntry } from '../services/api';
import type { ImportRoute } from '../types';

// Import format types
type ImportFormat = 'postman' | 'insomnia' | 'curl' | 'openapi';
type TabType = ImportFormat | 'history';

/** How each format is named on its tab and in the import history. */
const FORMAT_LABELS: Record<ImportFormat, string> = {
  postman: 'Postman',
  insomnia: 'Insomnia',
  curl: 'cURL',
  openapi: 'OpenAPI',
};

/** The line under the upload zone of each format. */
const UPLOAD_SUBTITLES: Record<ImportFormat, string> = {
  postman: 'Upload your postman collection or export file',
  insomnia: 'Upload your insomnia collection or export file',
  curl: 'Upload your curl collection or export file',
  openapi: 'Upload your OpenAPI 3.0, OpenAPI 3.1 or Swagger 2.0 spec (JSON or YAML)',
};

function formatLabel(format: string): React.ReactNode {
  const known = format.toLowerCase() as ImportFormat;
  return known in FORMAT_LABELS ? (
    FORMAT_LABELS[known]
  ) : (
    <span className="capitalize">{format}</span>
  );
}

/**
 * Cloud-mode preview dispatcher. Translates the local ImportRequest
 * shape into the cloud `{format, data, base_url, environment}` shape
 * and POSTs to /api/v1/import/preview. Cloud's PreviewResponse is
 * already shape-compatible with ImportResponse so no response mapping
 * needed.
 */
async function cloudPreview(
  format: ImportFormat,
  request: ImportRequest,
): Promise<ImportResponse> {
  const body = {
    format,
    data: request.content,
    base_url: request.base_url,
    environment: request.environment,
  };
  const resp = await authenticatedFetch('/api/v1/import/preview', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!resp.ok) {
    const text = await resp.text().catch(() => '');
    throw new Error(`Cloud preview failed: ${resp.status} ${text}`);
  }
  return (await resp.json()) as ImportResponse;
}

type CloudImportResult = ImportResponse & { imported: number };

/**
 * Cloud-mode import dispatcher. Cloud route is workspace-scoped, so
 * the caller must provide an active workspace id. Cloud answers with
 * the number of workspace requests it created, not per-route detail.
 */
async function cloudImport(
  workspaceId: string,
  format: ImportFormat,
  request: ImportRequest,
  selectedRoutes: number[] | undefined,
  serviceTarget: { serviceId?: string; newServiceName?: string },
): Promise<CloudImportResult> {
  const body = {
    format,
    data: request.content,
    filename: request.filename,
    base_url: request.base_url,
    environment: request.environment,
    selected_routes: selectedRoutes,
    create_folders: false,
    service_id: serviceTarget.serviceId,
    new_service_name: serviceTarget.newServiceName,
  };
  const resp = await authenticatedFetch(
    `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/import`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    },
  );
  if (!resp.ok) {
    const text = await resp.text().catch(() => '');
    throw new Error(`Cloud import failed: ${resp.status} ${text}`);
  }
  const cloud = (await resp.json()) as {
    success: boolean;
    imported: number;
    warnings: string[];
    service_id?: string;
    routes_added?: number;
    routes_skipped?: number;
  };
  return {
    success: cloud.success,
    routes: [],
    warnings: cloud.warnings,
    imported: cloud.imported,
    service_id: cloud.service_id,
    routes_added: cloud.routes_added,
    routes_skipped: cloud.routes_skipped,
  };
}

interface FileUploadProps {
  onFileSelect: (content: string, filename: string) => void;
  format: ImportFormat;
}

function FileUpload({ onFileSelect, format }: FileUploadProps) {
  const [isDragOver, setIsDragOver] = useState(false);
  const [selectedFile, setSelectedFile] = useState<string | null>(null);

  const handleDragOver = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    setIsDragOver(true);
  }, []);

  const handleDragLeave = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    setIsDragOver(false);
  }, []);

  const handleFile = useCallback((file: File) => {
    if (file.size > 10 * 1024 * 1024) {
      toast.error('File too large (max 10 MB)');
      return;
    }
    const reader = new FileReader();
    reader.onload = (e) => {
      const content = e.target?.result as string;
      onFileSelect(content, file.name);
      setSelectedFile(file.name);
    };
    reader.readAsText(file);
  }, [onFileSelect]);

  const handleDrop = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    setIsDragOver(false);

    const files = Array.from(e.dataTransfer.files);
    if (files.length > 0) {
      handleFile(files[0]);
    }
  }, [handleFile]);

  const handleFileInput = useCallback((e: React.ChangeEvent<HTMLInputElement>) => {
    const files = e.target.files;
    if (files && files.length > 0) {
      handleFile(files[0]);
    }
  }, [handleFile]);


  const getFormatIcon = () => {
    switch (format) {
      case 'postman':
        return <FileText className="h-8 w-8 text-orange-500" />;
      case 'insomnia':
        return <Globe className="h-8 w-8 text-purple-500" />;
      case 'curl':
        return <Code className="h-8 w-8 text-success-500" />;
      case 'openapi':
        return <FileJson className="h-8 w-8 text-info-500" />;
      default:
        return <Upload className="h-8 w-8 text-muted-foreground" />;
    }
  };

  const getFormatName = () => {
    switch (format) {
      case 'postman':
        return 'Postman Collection';
      case 'insomnia':
        return 'Insomnia Export';
      case 'curl':
        return 'cURL Commands';
      case 'openapi':
        return 'OpenAPI or Swagger Spec';
      default:
        return 'File';
    }
  };

  const getAcceptedTypes = () => {
    switch (format) {
      case 'postman':
        return '.json,.postman_collection';
      case 'insomnia':
        return '.json,.insomnia';
      case 'curl':
        return '.txt,.sh,.curl';
      case 'openapi':
        return '.json,.yaml,.yml';
      default:
        return '*';
    }
  };

  return (
    <div
      className={`border-2 border-dashed rounded-lg p-8 text-center transition-colors ${
        isDragOver
          ? 'border-primary bg-primary/5'
          : 'border-border hover:border-primary/50'
      }`}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      <div className="flex flex-col items-center space-y-4">
        {getFormatIcon()}
        <div>
          <p className="text-lg font-medium text-foreground">
            {selectedFile ? `Selected: ${selectedFile}` : `Drop ${getFormatName()} here`}
          </p>
          <p className="text-sm text-muted-foreground mt-1">
            or click to browse files
          </p>
        </div>
        <input
          type="file"
          accept={getAcceptedTypes()}
          onChange={handleFileInput}
          className="hidden"
          id={`file-upload-${format}`}
        />
        <label htmlFor={`file-upload-${format}`} style={{ cursor: 'pointer' }}>
          <Button variant="outline" type="button">
            Choose File
          </Button>
        </label>
      </div>
    </div>
  );
}

interface RoutePreviewProps {
  routes: ImportRoute[];
  onToggleRoute: (index: number) => void;
  selectedRoutes: Set<number>;
}

function RoutePreview({ routes, onToggleRoute, selectedRoutes }: RoutePreviewProps) {
  // Defensive: upstream API/parsers may hand us a non-array under
  // degraded conditions — don't crash the whole page.
  if (!Array.isArray(routes) || routes.length === 0) return null;
  if (routes.length === 0) {
    return (
      <div className="text-center py-8">
        <p className="text-muted-foreground">No routes found to preview</p>
      </div>
    );
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <h3 className="text-lg font-medium">Generated Routes ({routes.length})</h3>
        <div className="flex space-x-2">
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              // Select all routes that aren't already selected
              routes.forEach((_, index) => {
                if (!selectedRoutes.has(index)) {
                  onToggleRoute(index);
                }
              });
            }}
          >
            Select All
          </Button>
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              // Deselect all
              selectedRoutes.forEach(index => onToggleRoute(index));
            }}
          >
            Deselect All
          </Button>
        </div>
      </div>

      <div className="space-y-3 max-h-96 overflow-y-auto">
        {routes.map((route, index) => (
          <Card key={index} className="p-4">
            <div className="flex items-start space-x-4">
              <input
                type="checkbox"
                checked={selectedRoutes.has(index)}
                onChange={() => onToggleRoute(index)}
                className="mt-1"
              />
              <div className="flex-1">
                <div className="flex items-center space-x-2 mb-2">
                  <Badge variant={
                    route.method === 'GET' ? 'success' :
                    route.method === 'POST' ? 'info' :
                    route.method === 'PUT' ? 'warning' :
                    route.method === 'DELETE' ? 'error' : 'default'
                  }>
                    {route.method}
                  </Badge>
                  <code className="text-sm bg-muted px-2 py-1 rounded">
                    {route.path}
                  </code>
                </div>

                {route.response && (
                  <div className="text-sm text-muted-foreground">
                    Response: {route.response.status} {
                      route.response.status >= 200 && route.response.status < 300 ? '✅' :
                      route.response.status >= 400 ? '❌' : '⚠️'
                    }
                  </div>
                )}

                {route.body && (
                  <div className="mt-2">
                    <details className="text-sm">
                      <summary className="cursor-pointer text-muted-foreground">
                        Request Body ({route.body.length} chars)
                      </summary>
                      <pre className="mt-2 bg-muted p-2 rounded text-xs overflow-x-auto">
                        {route.body}
                      </pre>
                    </details>
                  </div>
                )}
              </div>
            </div>
          </Card>
        ))}
      </div>
    </div>
  );
}

function ImportHistory({
  cloud,
  workspaceId,
  onHistoryEntryClick,
}: {
  cloud: boolean;
  workspaceId?: string;
  onHistoryEntryClick?: (entry: ImportHistoryEntry) => void;
}) {
  const { data: history, isLoading, error } = useImportHistory(workspaceId);
  const clearHistory = useClearImportHistory();

  const formatTimestamp = (timestamp: string) => {
    const date = new Date(timestamp);
    return date.toLocaleString();
  };

  const getFormatIcon = (format: string) => {
    switch (format.toLowerCase()) {
      case 'postman':
        return <FileText className="h-4 w-4 text-orange-500" />;
      case 'insomnia':
        return <Globe className="h-4 w-4 text-purple-500" />;
      case 'curl':
        return <Code className="h-4 w-4 text-success-500" />;
      case 'openapi':
        return <FileJson className="h-4 w-4 text-info-500" />;
      default:
        return <File className="h-4 w-4 text-muted-foreground" />;
    }
  };

  if (cloud && !workspaceId) {
    return (
      <EmptyState
        icon={<History className="h-8 w-8" />}
        title="Select a Workspace"
        description="Choose an active workspace to read its cloud import history."
      />
    );
  }

  if (isLoading) {
    return (
      <div className="text-center py-8">
        <div className="animate-spin rounded-full h-8 w-8 border-b-2 border-primary mx-auto"></div>
        <p className="mt-2 text-muted-foreground">Loading import history...</p>
      </div>
    );
  }

  if (error) {
    return (
      <Alert type="error">
        <XCircle className="h-4 w-4" />
        Failed to load import history: {error.message}
      </Alert>
    );
  }

  // The history endpoint can return a degraded payload (e.g. `{}` or
  // `{ imports: null }`) under rate limiting, so normalize defensively
  // before rendering — otherwise `.length` / `.map` crash the page and
  // trip the global ErrorBoundary.
  const imports = Array.isArray(history?.imports) ? history!.imports : [];
  const total = typeof history?.total === 'number' ? history!.total : imports.length;

  if (!history || imports.length === 0) {
    return (
      <EmptyState
        icon={<History className="h-8 w-8" />}
        title="No Import History"
        description="Your import history will appear here after you import collections."
      />
    );
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <h3 className="text-lg font-medium">Import History ({total})</h3>
        {!cloud && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => clearHistory.mutate()}
            loading={clearHistory.isPending}
          >
            <Trash2 className="h-4 w-4 mr-2" />
            Clear History
          </Button>
        )}
      </div>

      <div className="space-y-3 max-h-96 overflow-y-auto">
        {imports.map((entry) => (
          <Card key={entry.id} className="p-4">
            <div className="flex items-start justify-between">
              <div className="flex items-start space-x-3 flex-1">
                <div className="mt-1">
                  {entry.success ? (
                    <CheckCircle className="h-5 w-5 text-success-500" />
                  ) : (
                    <XCircle className="h-5 w-5 text-danger-500" />
                  )}
                </div>

                <div className="flex-1 min-w-0">
                  <div className="flex items-center space-x-2 mb-2">
                    {getFormatIcon(entry.format)}
                    <span className="font-medium">{formatLabel(entry.format)}</span>
                    <Badge variant={entry.success ? 'success' : 'error'}>
                      {entry.success ? 'Success' : 'Failed'}
                    </Badge>
                  </div>

                  <div className="flex items-center space-x-2 text-sm text-muted-foreground mb-2">
                    <File className="h-3 w-3" />
                    <span className="truncate">{entry.filename}</span>
                    <Clock className="h-3 w-3 ml-2" />
                    <span>{formatTimestamp(entry.timestamp)}</span>
                  </div>

                  <div className="flex items-center space-x-4 text-sm">
                    <span>Routes: {entry.routes_count ?? entry.routeCount ?? 0}</span>
                    {(entry.routes_skipped ?? 0) > 0 && (
                      <span>Skipped: {entry.routes_skipped}</span>
                    )}
                    {(entry.variables_count ?? 0) > 0 && (
                      <span>Variables: {entry.variables_count}</span>
                    )}
                    {(entry.warnings_count ?? 0) > 0 && (
                      <span className="text-warning-600 dark:text-warning-400">
                        Warnings: {entry.warnings_count}
                      </span>
                    )}
                  </div>

                  {entry.environment && (
                    <div className="text-sm text-muted-foreground mt-1">
                      Environment: {entry.environment}
                    </div>
                  )}

                  {entry.base_url && (
                    <div className="text-sm text-muted-foreground mt-1">
                      Base URL: {entry.base_url}
                    </div>
                  )}

                  {entry.error_message && (
                    <div className="text-sm text-danger-600 dark:text-danger-400 mt-2 bg-danger-50 dark:bg-danger-900/20 p-2 rounded">
                      Error: {entry.error_message}
                    </div>
                  )}
                </div>
              </div>

              {onHistoryEntryClick && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => onHistoryEntryClick(entry)}
                >
                  View Details
                </Button>
              )}
            </div>
          </Card>
        ))}
      </div>
    </div>
  );
}

/** How a spec reaches the OpenAPI tab. */
type SpecSource = 'upload' | 'paste';

/** What the last import came to, said beside the Import button. */
interface ImportNotice {
  type: 'success' | 'error';
  text: string;
  serviceLink?: {
    href: string;
    label: string;
    before: string;
    after: string;
  };
}

function cloudImportSuccessMessage(
  imported: number,
  workspace: { id: string; name?: string } | null,
): string {
  const workspaceLabel = workspace?.name?.trim() || workspace?.id;
  const destination = workspaceLabel ? `workspace ${workspaceLabel}` : 'the active workspace';
  const noun = imported === 1 ? 'request' : 'requests';
  return `Imported ${imported} ${noun} into ${destination}.`;
}

function cloudServiceImportMessage(
  added: number,
  serviceName: string,
  skipped: number,
): { before: string; after: string; text: string } {
  const noun = added === 1 ? 'route' : 'routes';
  const skippedText = skipped > 0 ? ` (${skipped} skipped)` : '';
  const before = `${added} ${noun} added to service `;
  const after = `${skippedText}.`;
  return { before, after, text: `${before}${serviceName}${after}` };
}

const NEW_SERVICE_TARGET = 'new-service';

interface SpecPasteProps {
  value: string;
  onChange: (content: string) => void;
}

/** The OpenAPI tab's alternative to the upload zone: paste the document itself. */
function SpecPaste({ value, onChange }: SpecPasteProps) {
  return (
    <div>
      <Label htmlFor="openapi-spec" className="text-sm">
        OpenAPI or Swagger specification
      </Label>
      <Textarea
        id="openapi-spec"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        rows={16}
        spellCheck={false}
        aria-describedby="openapi-spec-hint"
        placeholder={'openapi: 3.0.3\ninfo:\n  title: My API\n  version: "1.0.0"\npaths: {}'}
        className="min-h-64 resize-y font-mono text-xs"
      />
      <p id="openapi-spec-hint" className="text-sm text-muted-foreground mt-2">
        Paste an OpenAPI 3.0, OpenAPI 3.1 or Swagger 2.0 spec in JSON or YAML.
      </p>
    </div>
  );
}

export function ImportPage() {
  const [activeTab, setActiveTab] = useState<TabType>('postman');
  const [fileContent, setFileContent] = useState<string>('');
  const [filename, setFilename] = useState<string>('');
  const [environment, setEnvironment] = useState<string>('');
  const [baseUrl, setBaseUrl] = useState<string>('');
  const [previewResult, setPreviewResult] = useState<ImportResponse | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [selectedRoutes, setSelectedRoutes] = useState<Set<number>>(new Set());
  const [specSource, setSpecSource] = useState<SpecSource>('upload');
  const [importNotice, setImportNotice] = useState<ImportNotice | null>(null);
  const [serviceTarget, setServiceTarget] = useState<string>(NEW_SERVICE_TARGET);
  const [newServiceName, setNewServiceName] = useState('');

  const previewImport = usePreviewImport();
  const importPostman = useImportPostman();
  const importInsomnia = useImportInsomnia();
  const importCurl = useImportCurl();
  const importOpenApi = useImportOpenApi();
  const activeWorkspace = useWorkspaceStore(state => state.activeWorkspace);
  const cloud = isCloudMode();
  const servicesQuery = useQuery({
    queryKey: ['cloud-services', 'import-targets'],
    queryFn: () => cloudServicesApi.list(),
    enabled: cloud,
    staleTime: 30000,
  });
  const serviceOptions = Array.isArray(servicesQuery.data) ? servicesQuery.data : [];
  const specTitle = previewResult?.spec?.title?.trim() ?? '';

  useEffect(() => {
    if (specTitle) {
      setNewServiceName(specTitle);
    }
  }, [specTitle]);

  // The History tab holds no document, so there is nothing to preview or import on it.
  const activeFormat = activeTab === 'history' ? null : activeTab;
  const pasting = activeFormat === 'openapi' && specSource === 'paste';

  /** What is previewed and imported for the open format. */
  const buildRequest = (format: ImportFormat): ImportRequest => ({
    content: fileContent,
    filename,
    environment: environment || undefined,
    base_url: baseUrl || undefined,
    // Names the tab, so the server does not have to guess the format from the file name.
    format,
  });

  const resetPreview = useCallback(() => {
    setPreviewResult(null);
    setPreviewError(null);
    setSelectedRoutes(new Set());
    setImportNotice(null);
    setNewServiceName('');
  }, []);

  const handleFileSelect = useCallback((content: string, fileName: string) => {
    setFileContent(content);
    setFilename(fileName);
    resetPreview();
  }, [resetPreview]);

  // Text that was typed or pasted is no longer the file it may have started as.
  const handleContentChange = useCallback((content: string) => {
    setFileContent(content);
    setFilename('');
    resetPreview();
  }, [resetPreview]);

  const handlePreview = async () => {
    if (!fileContent || !activeFormat) return;

    const request = buildRequest(activeFormat);
    setPreviewError(null);

    try {
      const result = cloud
        ? await cloudPreview(activeFormat, request)
        : await previewImport.mutateAsync(request);
      setPreviewResult(result);

      // Auto-select all routes by default
      if (result.routes) {
        setSelectedRoutes(new Set(result.routes.map((_, index) => index)));
      }
    } catch (error) {
      logger.error('Preview failed', error);
      const message = error instanceof Error ? error.message : 'Preview failed';
      setPreviewResult(null);
      setPreviewError(message);
      toast.error(message);
    }
  };

  const handleImport = async () => {
    if (!fileContent || !previewResult?.routes || !activeFormat) return;

    const request = buildRequest(activeFormat);
    if (activeFormat === 'openapi') {
      // The OpenAPI import takes the routes still ticked in the preview, as the cloud
      // import does for every format.
      request.selected_routes = Array.from(selectedRoutes).sort((a, b) => a - b);
    }

    try {
      let result: ImportResponse;
      let cloudResult: CloudImportResult | null = null;
      let targetServiceName: string | null = null;

      if (cloud) {
        if (!activeWorkspace) {
          toast.error('Select an active workspace before importing in cloud mode');
          return;
        }
        let serviceTargetPayload: { serviceId?: string; newServiceName?: string };
        if (serviceTarget === NEW_SERVICE_TARGET) {
          const name = newServiceName.trim();
          if (!name) {
            toast.error('Name the new service before importing');
            return;
          }
          serviceTargetPayload = { newServiceName: name };
          targetServiceName = name;
        } else {
          const service = serviceOptions.find((candidate) => candidate.id === serviceTarget);
          if (!service) {
            toast.error('Select the service these routes belong to');
            return;
          }
          serviceTargetPayload = { serviceId: service.id };
          targetServiceName = service.name;
        }
        cloudResult = await cloudImport(
          activeWorkspace.id,
          activeFormat,
          request,
          Array.from(selectedRoutes),
          serviceTargetPayload,
        );
        result = cloudResult;
      } else {
        switch (activeFormat) {
          case 'postman':
            result = await importPostman.mutateAsync(request);
            break;
          case 'insomnia':
            result = await importInsomnia.mutateAsync(request);
            break;
          case 'curl':
            result = await importCurl.mutateAsync(request);
            break;
          case 'openapi':
            result = await importOpenApi.mutateAsync(request);
            break;
          default:
            return;
        }
      }

      if (result.success) {
        let cloudSuccessText: string | null = null;
        let serviceLink: ImportNotice['serviceLink'];
        if (cloudResult) {
          if (cloudResult.service_id && targetServiceName) {
            const message = cloudServiceImportMessage(
              cloudResult.routes_added ?? 0,
              targetServiceName,
              cloudResult.routes_skipped ?? 0,
            );
            cloudSuccessText = message.text;
            serviceLink = {
              href: '/services',
              label: targetServiceName,
              before: message.before,
              after: message.after,
            };
          } else {
            cloudSuccessText = cloudImportSuccessMessage(cloudResult.imported, activeWorkspace);
          }
        }
        toast?.success(
          cloudSuccessText ?? `Successfully imported ${selectedRoutes.size} routes!`,
        );
        // Reset form
        setFileContent('');
        setFilename('');
        resetPreview();
        setImportNotice({
          type: 'success',
          text:
            cloudSuccessText ??
            result.message ??
            `Successfully imported ${selectedRoutes.size} routes into MockForge.`,
          serviceLink,
        });
      } else {
        toast?.error(`Import failed: ${result.error}`);
        setImportNotice({ type: 'error', text: `Import failed: ${result.error}` });
      }
    } catch (error) {
      logger.error('Import failed',error);
      const message = error instanceof Error ? error.message : 'Import failed.';
      toast?.error(message);
      setImportNotice({ type: 'error', text: `Import failed: ${message}` });
    }
  };

  const handleToggleRoute = (index: number) => {
    const newSelected = new Set(selectedRoutes);
    if (newSelected.has(index)) {
      newSelected.delete(index);
    } else {
      newSelected.add(index);
    }
    setSelectedRoutes(newSelected);
  };

  const isPreviewDisabled = !fileContent || previewImport.isPending;
  const serviceTargetIncomplete = cloud && (
    serviceTarget === NEW_SERVICE_TARGET
      ? newServiceName.trim().length === 0
      : !serviceOptions.some((service) => service.id === serviceTarget)
  );
  const isImportDisabled = !previewResult?.success || selectedRoutes.size === 0 ||
    serviceTargetIncomplete ||
    importPostman.isPending || importInsomnia.isPending || importCurl.isPending ||
    importOpenApi.isPending;
  const isImporting = importPostman.isPending || importInsomnia.isPending ||
    importCurl.isPending || importOpenApi.isPending;

  return (
    <div className="space-y-8">
      <PageHeader
        title="Import API Collections"
        subtitle="Import routes from Postman, Insomnia, cURL commands, or an OpenAPI or Swagger spec"
      />

      <Tabs value={activeTab} onValueChange={(value) => setActiveTab(value as TabType)}>
        <TabsList className="grid w-full grid-cols-5">
          <TabsTrigger value="postman" className="flex items-center space-x-2">
            <FileText className="h-4 w-4" />
            <span>Postman</span>
          </TabsTrigger>
          <TabsTrigger value="insomnia" className="flex items-center space-x-2">
            <Globe className="h-4 w-4" />
            <span>Insomnia</span>
          </TabsTrigger>
          <TabsTrigger value="curl" className="flex items-center space-x-2">
            <Code className="h-4 w-4" />
            <span>cURL</span>
          </TabsTrigger>
          <TabsTrigger value="openapi" className="flex items-center space-x-2">
            <FileJson className="h-4 w-4" />
            <span>OpenAPI</span>
          </TabsTrigger>
          <TabsTrigger value="history" className="flex items-center space-x-2">
            <History className="h-4 w-4" />
            <span>History</span>
          </TabsTrigger>
        </TabsList>

        {activeFormat && (
          <TabsContent value={activeFormat} className="space-y-6">
            {/* File Upload Section */}
            <Section
              title={pasting ? 'Paste Specification' : 'Upload File'}
              subtitle={
                pasting
                  ? 'Paste an OpenAPI 3.0, OpenAPI 3.1 or Swagger 2.0 spec (JSON or YAML)'
                  : UPLOAD_SUBTITLES[activeFormat]
              }
            >
              {activeFormat === 'openapi' && (
                <div
                  role="group"
                  aria-label="How to provide the spec"
                  className="mb-4 flex gap-2"
                >
                  <Button
                    type="button"
                    size="sm"
                    variant={specSource === 'upload' ? 'primary' : 'outline'}
                    aria-pressed={specSource === 'upload'}
                    onClick={() => setSpecSource('upload')}
                  >
                    <Upload className="h-4 w-4 mr-2" />
                    Upload file
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant={specSource === 'paste' ? 'primary' : 'outline'}
                    aria-pressed={specSource === 'paste'}
                    onClick={() => setSpecSource('paste')}
                  >
                    <ClipboardPaste className="h-4 w-4 mr-2" />
                    Paste spec
                  </Button>
                </div>
              )}
              {pasting ? (
                <SpecPaste value={fileContent} onChange={handleContentChange} />
              ) : (
                <FileUpload onFileSelect={handleFileSelect} format={activeFormat} />
              )}
            </Section>

            {/* Configuration Section */}
            {(activeFormat === 'insomnia' || activeFormat === 'postman') && (
            <Section
              title="Configuration"
              subtitle="Optional settings for import processing"
            >
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                {activeTab === 'insomnia' && (
                  <div>
                    <label className="block text-sm font-medium mb-2">
                      Environment (optional)
                    </label>
                    <input
                      type="text"
                      value={environment}
                      onChange={(e) => setEnvironment(e.target.value)}
                      placeholder="e.g., dev, staging, prod"
                      className="w-full px-3 py-2 border border-border rounded-md bg-card"
                    />
                  </div>
                )}
                <div>
                  <label className="block text-sm font-medium mb-2">
                    Base URL Override (optional)
                  </label>
                  <input
                    type="text"
                    value={baseUrl}
                    onChange={(e) => setBaseUrl(e.target.value)}
                    placeholder="e.g., https://api.example.com"
                    className="w-full px-3 py-2 border border-border rounded-md bg-card"
                  />
                </div>
              </div>
            </Section>
          )}

          {/* Preview Section */}
          <Section
            title="Preview Import"
            subtitle="Review the routes that will be generated before importing"
          >
            <div className="space-y-4">
              <Button
                onClick={handlePreview}
                disabled={isPreviewDisabled}
                loading={previewImport.isPending}
              >
                <Eye className="h-4 w-4 mr-2" />
                Preview Routes
              </Button>

              {(previewResult || previewError) && (
                <div className="space-y-4">
                  {previewResult && previewResult.success ? (
                    <Alert type="success">
                      <span>
                        Successfully parsed {previewResult.routes?.length || 0} routes
                        {previewResult.spec && (
                          <span className="block mt-1">
                            {previewResult.spec.title} {previewResult.spec.version} (
                            {previewResult.spec.spec_type})
                          </span>
                        )}
                      </span>
                    </Alert>
                  ) : (
                    <div role="alert">
                      <Alert type="error">
                        <div>
                          <p className="font-medium">Preview failed</p>
                          {/* The server names the line or the field at fault, often over several lines. */}
                          <p className="text-sm opacity-90 mt-1 whitespace-pre-wrap break-words">
                            {previewResult?.error || previewError}
                          </p>
                        </div>
                      </Alert>
                    </div>
                  )}

                  {previewResult?.warnings && previewResult.warnings.length > 0 && (
                    <Alert type="warning">
                      <div>
                        <p className="font-medium">Warnings:</p>
                        <ul className="list-disc list-inside mt-1">
                          {previewResult.warnings.map((warning, index) => (
                            <li key={index} className="text-sm">{warning}</li>
                          ))}
                        </ul>
                      </div>
                    </Alert>
                  )}

                  {previewResult?.routes && (
                    <RoutePreview
                      routes={previewResult.routes}
                      onToggleRoute={handleToggleRoute}
                      selectedRoutes={selectedRoutes}
                    />
                  )}
                </div>
              )}
            </div>
          </Section>

          {/* Import Section */}
          <Section
            title="Import Routes"
            subtitle="Import the selected routes into MockForge"
          >
            {cloud && (
              <div className="mb-4 grid grid-cols-1 gap-4 md:grid-cols-2">
                <div>
                  <Label htmlFor="import-service-target" className="text-sm">
                    Add to service
                  </Label>
                  <Select
                    id="import-service-target"
                    value={serviceTarget}
                    onChange={(event) => setServiceTarget(event.target.value)}
                    aria-describedby="import-service-target-hint"
                  >
                    <option value={NEW_SERVICE_TARGET}>New service</option>
                    {serviceOptions.map((service) => (
                      <option key={service.id} value={service.id}>{service.name}</option>
                    ))}
                  </Select>
                  <div id="import-service-target-hint" className="mt-1 text-xs text-muted-foreground">
                    {servicesQuery.isLoading ? (
                      'Loading services…'
                    ) : servicesQuery.isError ? (
                      <span>
                        Existing services could not be loaded. You can still create a new service.{' '}
                        <button
                          type="button"
                          className="underline underline-offset-2"
                          onClick={() => void servicesQuery.refetch()}
                        >
                          Retry
                        </button>
                      </span>
                    ) : (
                      'Routes are also saved as workspace requests.'
                    )}
                  </div>
                </div>

                {serviceTarget === NEW_SERVICE_TARGET && (
                  <div>
                    <Label htmlFor="new-service-name" className="text-sm">
                      New service name
                    </Label>
                    <Input
                      id="new-service-name"
                      value={newServiceName}
                      onChange={(event) => setNewServiceName(event.target.value)}
                      aria-describedby="new-service-name-hint"
                    />
                    <p id="new-service-name-hint" className="mt-1 text-xs text-muted-foreground">
                      {newServiceName.trim()
                        ? 'Created in the active workspace.'
                        : 'Service name is required.'}
                    </p>
                  </div>
                )}
              </div>
            )}

            <div className="flex items-center space-x-4">
              <Button
                onClick={handleImport}
                disabled={isImportDisabled}
                loading={isImporting}
              >
                <Download className="h-4 w-4 mr-2" />
                Import {selectedRoutes.size} Route{selectedRoutes.size !== 1 ? 's' : ''}
              </Button>

              {selectedRoutes.size > 0 && (
                <p className="text-sm text-muted-foreground">
                  {selectedRoutes.size} of {previewResult?.routes?.length || 0} routes selected
                </p>
              )}
            </div>

            {importNotice && (
              <div role={importNotice.type === 'error' ? 'alert' : 'status'} className="mt-4">
                <Alert type={importNotice.type}>
                  <p className="whitespace-pre-wrap break-words">
                    {importNotice.serviceLink ? (
                      <>
                        {importNotice.serviceLink.before}
                        <a href={importNotice.serviceLink.href} className="underline underline-offset-2">
                          {importNotice.serviceLink.label}
                        </a>
                        {importNotice.serviceLink.after}
                      </>
                    ) : (
                      importNotice.text
                    )}
                  </p>
                </Alert>
              </div>
            )}
          </Section>
        </TabsContent>
        )}

        <TabsContent value="history" className="space-y-6">
          <Section
            title="Import History"
            subtitle="View and manage your previous import activities"
          >
            <ImportHistory cloud={cloud} workspaceId={cloud ? activeWorkspace?.id : undefined} />
          </Section>
        </TabsContent>
      </Tabs>
    </div>
  );
}
