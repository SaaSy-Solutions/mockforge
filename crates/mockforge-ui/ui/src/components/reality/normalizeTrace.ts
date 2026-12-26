/** What GET /__mockforge/api/reality/response-trace/{id} answers, read safely. */

/**
 * Response Generation Trace
 */
export interface ResponseGenerationTrace {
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
