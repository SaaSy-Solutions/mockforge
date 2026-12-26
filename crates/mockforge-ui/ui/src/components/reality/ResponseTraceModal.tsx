import { useEffect, useState } from 'react';
import { FileCode, Network, GitBranch, Zap, Code2, Sparkles, CheckCircle, AlertCircle } from 'lucide-react';
import { Badge } from '../ui/Badge';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from '../ui/Dialog';
import { isCloudMode } from '../../utils/cloudMode';

/**
 * Response Generation Trace
 */
interface ResponseGenerationTrace {
  template_path?: string;
  fixture_path?: string;
  response_selection_mode: string;
  selected_example?: string;
  persona_graph_nodes: Array<{
    persona_id: string;
    entity_type: string;
    usage_type: string;
    relationship_path?: string[];
  }>;
  rules_executed: Array<{
    name: string;
    rule_type: string;
    condition_matched: boolean;
    actions_executed: string[];
    execution_time_ms?: number;
    error?: string;
  }>;
  template_expansions: Array<{
    template: string;
    value: unknown;
    source: string;
    step: number;
  }>;
  blending_decision?: {
    blend_ratio: number;
    ratio_source: string;
    blended: boolean;
    merge_strategy?: string;
    field_decisions: Array<{
      field_path: string;
      field_ratio: number;
      value_source: string;
    }>;
  };
  final_payload?: unknown;
  schema_validation_diff?: Array<{
    path: string;
    expected: string;
    found: string;
    message?: string;
    error_type: string;
    schema_info?: {
      data_type: string;
      required?: boolean;
      format?: string;
      minimum?: number;
      maximum?: number;
      min_length?: number;
      max_length?: number;
      pattern?: string;
      enum_values?: unknown[];
      additional_properties?: boolean;
    };
  }>;
  metadata: Record<string, unknown>;
}

const asArray = <T,>(value: unknown): T[] => (Array.isArray(value) ? (value as T[]) : []);

/**
 * Read what the trace endpoint returned as a trace, or `null` when no trace
 * was recorded. The endpoint answers `data: {}` or `data: null` for a request
 * it has no trace for (the cloud app answers every `/__mockforge/` call that
 * way), and the view used to read `{}` as a trace and throw on its missing
 * fields, which took down the whole Logs page.
 */
export function normalizeTrace(data: unknown): ResponseGenerationTrace | null {
  let value = data;
  if (typeof value === 'string') {
    try {
      value = JSON.parse(value);
    } catch {
      return null;
    }
  }
  if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
  const raw = value as Record<string, unknown>;
  if (typeof raw.response_selection_mode !== 'string') return null;
  const metadata = raw.metadata;
  return {
    ...(raw as unknown as ResponseGenerationTrace),
    response_selection_mode: raw.response_selection_mode,
    persona_graph_nodes: asArray(raw.persona_graph_nodes),
    rules_executed: asArray<ResponseGenerationTrace['rules_executed'][number]>(raw.rules_executed)
      .map((rule) => ({ ...rule, actions_executed: asArray<string>(rule?.actions_executed) })),
    template_expansions: asArray(raw.template_expansions),
    blending_decision: raw.blending_decision && typeof raw.blending_decision === 'object'
      ? {
          ...(raw.blending_decision as NonNullable<ResponseGenerationTrace['blending_decision']>),
          field_decisions: asArray(
            (raw.blending_decision as Record<string, unknown>).field_decisions,
          ),
        }
      : undefined,
    schema_validation_diff: Array.isArray(raw.schema_validation_diff)
      ? raw.schema_validation_diff
      : undefined,
    metadata: metadata && typeof metadata === 'object' && !Array.isArray(metadata)
      ? (metadata as Record<string, unknown>)
      : {},
  };
}

interface ResponseTraceModalProps {
  requestId?: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

/**
 * Response Trace Modal Component
 *
 * Shows detailed explanation of how a response was generated, including:
 * - Template/fixture selection
 * - Persona graph nodes used
 * - Rules/hooks execution
 * - Template expansion steps
 */
export function ResponseTraceModal({ requestId, open, onOpenChange }: ResponseTraceModalProps) {
  const [traceData, setTraceData] = useState<ResponseGenerationTrace | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open || !requestId) {
      setTraceData(null);
      return;
    }

    const fetchTrace = async () => {
      setLoading(true);
      setError(null);
      try {
        const response = await fetch(`/__mockforge/api/reality/response-trace/${requestId}`, {
          credentials: 'include',
        });
        if (!response.ok) {
          throw new Error('Failed to fetch response trace');
        }
        const data = await response.json();
        setTraceData(data?.success ? normalizeTrace(data.data) : null);
      } catch (err) {
        setError(err instanceof Error ? err.message : 'Failed to load response trace');
        setTraceData(null);
      } finally {
        setLoading(false);
      }
    };

    fetchTrace();
  }, [open, requestId]);

  const getSelectionModeLabel = (mode: string) => {
    switch (mode.toLowerCase()) {
      case 'first':
        return 'First Available';
      case 'scenario':
        return 'Scenario-Based';
      case 'sequential':
        return 'Round-Robin';
      case 'random':
        return 'Random';
      case 'weightedrandom':
      case 'weighted_random':
      case 'weighted':
        return 'Weighted Random';
      default:
        return mode;
    }
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-4xl max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Sparkles className="h-5 w-5" />
            Why Did I Get This Response?
          </DialogTitle>
        </DialogHeader>

        {loading && (
          <div className="flex items-center justify-center py-12">
            <div className="animate-spin rounded-full h-8 w-8 border-b-2 border-primary"></div>
            <span className="ml-3 text-sm text-muted-foreground">Loading trace data...</span>
          </div>
        )}

        {error && (
          <div className="p-4 bg-destructive/10 border border-destructive rounded-md">
            <p className="text-sm text-destructive">{error}</p>
          </div>
        )}

        {!loading && !error && traceData && (
          <div className="space-y-6">
            {/* Template/Fixture Selection */}
            <div>
              <h3 className="text-sm font-semibold mb-3 flex items-center gap-2">
                <FileCode className="h-4 w-4" />
                Template & Fixture Selection
              </h3>
              <div className="bg-muted/30 rounded-md p-4 space-y-2">
                {traceData.template_path && (
                  <div className="flex items-center justify-between">
                    <span className="text-sm text-muted-foreground">Template Path:</span>
                    <code className="text-xs bg-background px-2 py-1 rounded">{traceData.template_path}</code>
                  </div>
                )}
                {traceData.fixture_path && (
                  <div className="flex items-center justify-between">
                    <span className="text-sm text-muted-foreground">Fixture Path:</span>
                    <code className="text-xs bg-background px-2 py-1 rounded">{traceData.fixture_path}</code>
                  </div>
                )}
                <div className="flex items-center justify-between">
                  <span className="text-sm text-muted-foreground">Selection Mode:</span>
                  <Badge variant="outline">{getSelectionModeLabel(traceData.response_selection_mode)}</Badge>
                </div>
                {traceData.selected_example && (
                  <div className="flex items-center justify-between">
                    <span className="text-sm text-muted-foreground">Selected Example:</span>
                    <Badge variant="secondary">{traceData.selected_example}</Badge>
                  </div>
                )}
              </div>
            </div>

            {/* Persona Graph Nodes */}
            {traceData.persona_graph_nodes.length > 0 && (
              <div>
                <h3 className="text-sm font-semibold mb-3 flex items-center gap-2">
                  <GitBranch className="h-4 w-4" />
                  Persona Graph Nodes Used
                </h3>
                <div className="bg-muted/30 rounded-md p-4 space-y-3">
                  {traceData.persona_graph_nodes.map((node, idx) => (
                    <div key={idx} className="border-l-2 border-primary pl-3">
                      <div className="flex items-center gap-2 mb-1">
                        <Badge variant="outline" className="font-mono text-xs">
                          {node.persona_id}
                        </Badge>
                        <Badge variant="secondary" className="text-xs">
                          {node.entity_type}
                        </Badge>
                      </div>
                      <div className="text-xs text-muted-foreground">
                        Usage: <span className="font-medium">{node.usage_type}</span>
                      </div>
                      {node.relationship_path && node.relationship_path.length > 0 && (
                        <div className="text-xs text-muted-foreground mt-1">
                          Path: {node.relationship_path.join(' → ')}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Rules Executed */}
            {traceData.rules_executed.length > 0 && (
              <div>
                <h3 className="text-sm font-semibold mb-3 flex items-center gap-2">
                  <Zap className="h-4 w-4" />
                  Rules & Hooks Executed
                </h3>
                <div className="bg-muted/30 rounded-md p-4 space-y-3">
                  {traceData.rules_executed.map((rule, idx) => (
                    <div key={idx} className="border-l-2 border-warning pl-3">
                      <div className="flex items-center gap-2 mb-1">
                        <span className="text-sm font-medium">{rule.name}</span>
                        <Badge variant={rule.condition_matched ? 'default' : 'secondary'} className="text-xs">
                          {rule.rule_type}
                        </Badge>
                        {rule.condition_matched && (
                          <Badge variant="outline" className="text-xs bg-success-500/10">
                            Matched
                          </Badge>
                        )}
                      </div>
                      {rule.actions_executed.length > 0 && (
                        <div className="text-xs text-muted-foreground mt-1">
                          Actions: {rule.actions_executed.join(', ')}
                        </div>
                      )}
                      {rule.execution_time_ms && (
                        <div className="text-xs text-muted-foreground">
                          Execution time: {rule.execution_time_ms}ms
                        </div>
                      )}
                      {rule.error && (
                        <div className="text-xs text-destructive mt-1">
                          Error: {rule.error}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Template Expansions */}
            {traceData.template_expansions.length > 0 && (
              <div>
                <h3 className="text-sm font-semibold mb-3 flex items-center gap-2">
                  <Code2 className="h-4 w-4" />
                  Template Expansion Steps
                </h3>
                <div className="bg-muted/30 rounded-md p-4 space-y-3">
                  {traceData.template_expansions.map((expansion, idx) => (
                    <div key={idx} className="border-l-2 border-info pl-3">
                      <div className="flex items-center gap-2 mb-1">
                        <span className="text-xs text-muted-foreground">Step {expansion.step}</span>
                        <Badge variant="outline" className="text-xs">
                          {expansion.source}
                        </Badge>
                      </div>
                      <div className="text-xs font-mono bg-background p-2 rounded mt-1">
                        {expansion.template}
                      </div>
                      <div className="text-xs text-muted-foreground mt-1">
                        → {typeof expansion.value === 'string' ? expansion.value : JSON.stringify(expansion.value)}
                      </div>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Blending Decision */}
            {traceData.blending_decision && (
              <div>
                <h3 className="text-sm font-semibold mb-3 flex items-center gap-2">
                  <Network className="h-4 w-4" />
                  Reality Blending Decision
                </h3>
                <div className="bg-muted/30 rounded-md p-4 space-y-3">
                  <div className="flex items-center justify-between">
                    <span className="text-sm text-muted-foreground">Blend Ratio:</span>
                    <span className="text-sm font-mono">{(traceData.blending_decision.blend_ratio * 100).toFixed(1)}%</span>
                  </div>
                  <div className="flex items-center justify-between">
                    <span className="text-sm text-muted-foreground">Ratio Source:</span>
                    <Badge variant="outline">{traceData.blending_decision.ratio_source}</Badge>
                  </div>
                  <div className="flex items-center justify-between">
                    <span className="text-sm text-muted-foreground">Blended:</span>
                    <Badge variant={traceData.blending_decision.blended ? 'default' : 'secondary'}>
                      {traceData.blending_decision.blended ? 'Yes' : 'No'}
                    </Badge>
                  </div>
                  {traceData.blending_decision.merge_strategy && (
                    <div className="flex items-center justify-between">
                      <span className="text-sm text-muted-foreground">Merge Strategy:</span>
                      <Badge variant="outline">{traceData.blending_decision.merge_strategy}</Badge>
                    </div>
                  )}
                  {traceData.blending_decision.field_decisions.length > 0 && (
                    <div className="mt-3">
                      <div className="text-xs text-muted-foreground mb-2">Field-Level Decisions:</div>
                      <div className="space-y-1">
                        {traceData.blending_decision.field_decisions.map((field, idx) => (
                          <div key={idx} className="flex items-center justify-between text-xs">
                            <code className="bg-background px-2 py-0.5 rounded">{field.field_path}</code>
                            <div className="flex items-center gap-2">
                              <span className="text-muted-foreground">{(field.field_ratio * 100).toFixed(0)}%</span>
                              <Badge variant="outline" className="text-xs">{field.value_source}</Badge>
                            </div>
                          </div>
                        ))}
                      </div>
                    </div>
                  )}
                </div>
              </div>
            )}

            {/* Final Resolved Payload */}
            {!!traceData.final_payload && (
              <div>
                <h3 className="text-sm font-semibold mb-3 flex items-center gap-2">
                  <FileCode className="h-4 w-4" />
                  Final Resolved Payload
                </h3>
                <div className="bg-muted/30 rounded-md p-4">
                  <pre className="text-xs font-mono overflow-x-auto max-h-96 overflow-y-auto">
                    {typeof traceData.final_payload === 'string'
                      ? traceData.final_payload
                      : JSON.stringify(traceData.final_payload, null, 2)}
                  </pre>
                </div>
              </div>
            )}

            {/* Schema Validation Diff */}
            {traceData.schema_validation_diff && (
              <div>
                <h3 className="text-sm font-semibold mb-3 flex items-center gap-2">
                  <Code2 className="h-4 w-4" />
                  Schema Validation Diff
                </h3>
                <div className="bg-muted/30 rounded-md p-4 space-y-3">
                  {traceData.schema_validation_diff.length === 0 ? (
                    <div className="flex items-center gap-2 text-sm text-success-600 dark:text-success-400">
                      <CheckCircle className="h-4 w-4" />
                      <span>Payload is valid according to the contract schema</span>
                    </div>
                  ) : (
                    <>
                      <div className="flex items-center gap-2 text-sm text-warning-600 dark:text-warning-400 mb-3">
                        <AlertCircle className="h-4 w-4" />
                        <span>
                          Found {traceData.schema_validation_diff.length} validation
                          {traceData.schema_validation_diff.length === 1 ? ' issue' : ' issues'}
                        </span>
                      </div>
                      <div className="space-y-3">
                        {traceData.schema_validation_diff.map((error, idx) => (
                          <div
                            key={idx}
                            className="border-l-2 border-warning pl-3 py-2 bg-warning-500/10 rounded-r"
                          >
                            <div className="flex items-center gap-2 mb-1">
                              <code className="text-xs font-mono bg-background px-2 py-0.5 rounded">
                                {error.path || '<root>'}
                              </code>
                              <Badge
                                variant={
                                  String(error.error_type ?? '').includes('required') ||
                                  String(error.error_type ?? '').includes('type_mismatch')
                                    ? 'destructive'
                                    : 'secondary'
                                }
                                className="text-xs"
                              >
                                {error.error_type}
                              </Badge>
                            </div>
                            <div className="text-xs space-y-1 mt-2">
                              <div>
                                <span className="text-muted-foreground">Expected: </span>
                                <span className="font-medium text-success-600 dark:text-success-400">
                                  {error.expected}
                                </span>
                              </div>
                              <div>
                                <span className="text-muted-foreground">Found: </span>
                                <span className="font-medium text-danger-600 dark:text-danger-400">
                                  {error.found}
                                </span>
                              </div>
                              {error.message && (
                                <div className="text-muted-foreground italic mt-1">
                                  {error.message}
                                </div>
                              )}
                              {error.schema_info && (
                                <div className="mt-2 pt-2 border-t border-warning/30">
                                  <div className="text-xs text-muted-foreground">
                                    Schema Info:
                                  </div>
                                  <div className="mt-1 space-y-0.5 text-xs">
                                    {error.schema_info.data_type && (
                                      <div>
                                        Type: <code className="bg-background px-1 rounded">
                                          {error.schema_info.data_type}
                                        </code>
                                      </div>
                                    )}
                                    {error.schema_info.format && (
                                      <div>
                                        Format: <code className="bg-background px-1 rounded">
                                          {error.schema_info.format}
                                        </code>
                                      </div>
                                    )}
                                    {error.schema_info.minimum !== undefined && (
                                      <div>Min: {error.schema_info.minimum}</div>
                                    )}
                                    {error.schema_info.maximum !== undefined && (
                                      <div>Max: {error.schema_info.maximum}</div>
                                    )}
                                    {error.schema_info.min_length !== undefined && (
                                      <div>Min Length: {error.schema_info.min_length}</div>
                                    )}
                                    {error.schema_info.max_length !== undefined && (
                                      <div>Max Length: {error.schema_info.max_length}</div>
                                    )}
                                  </div>
                                </div>
                              )}
                            </div>
                          </div>
                        ))}
                      </div>
                    </>
                  )}
                </div>
              </div>
            )}

            {/* Metadata */}
            {Object.keys(traceData.metadata).length > 0 && (
              <div>
                <h3 className="text-sm font-semibold mb-3">Additional Metadata</h3>
                <div className="bg-muted/30 rounded-md p-4">
                  <pre className="text-xs font-mono overflow-x-auto">
                    {JSON.stringify(traceData.metadata, null, 2)}
                  </pre>
                </div>
              </div>
            )}
          </div>
        )}

        {!loading && !error && !traceData && (
          <div className="p-4 text-center text-sm text-muted-foreground">
            <p className="font-medium text-foreground">No trace recorded for this request.</p>
            <p className="mt-1">
              {isCloudMode()
                ? 'Hosted mocks log each request but do not record how its response was generated.'
                : 'Response generation tracing may not be enabled on this server.'}
            </p>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}
