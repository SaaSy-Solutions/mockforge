/**
 * Import API service — Postman, Insomnia, cURL, and OpenAPI import operations.
 */
import type {
  ImportRequest,
  ImportResponse,
  ImportHistoryResponse,
} from '../../types';
import { fetchJson } from './client';

/**
 * Read an import answer as the Import page expects it.
 *
 * The admin server wraps what a handler returns as `{success, data, error}`. An
 * import that worked answers with its message, which `fetchJson` unwraps to a
 * string; a rejected one comes back as `{success: false, error}`.
 */
function asImportResponse(result: unknown): ImportResponse {
  if (typeof result === 'string') {
    return { success: true, warnings: [], message: result };
  }
  return result as ImportResponse;
}

interface CloudImportHistoryRow {
  id: string;
  org_id: string;
  workspace_id?: string | null;
  service_id?: string | null;
  source_format: string;
  filename?: string | null;
  routes_imported: number;
  routes_skipped: number;
  created_by?: string | null;
  created_at: string;
}

interface CloudImportHistoryPayload {
  imports?: CloudImportHistoryRow[];
  total?: number;
}

class ImportApiService {
  async importPostman(request: ImportRequest): Promise<ImportResponse> {
    return asImportResponse(
      await fetchJson('/__mockforge/import/postman', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(request),
      }),
    );
  }

  async importInsomnia(request: ImportRequest): Promise<ImportResponse> {
    return asImportResponse(
      await fetchJson('/__mockforge/import/insomnia', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(request),
      }),
    );
  }

  async importCurl(request: ImportRequest): Promise<ImportResponse> {
    return asImportResponse(
      await fetchJson('/__mockforge/import/curl', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(request),
      }),
    );
  }

  async importOpenApi(request: ImportRequest): Promise<ImportResponse> {
    return asImportResponse(
      await fetchJson('/__mockforge/import/openapi', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(request),
      }),
    );
  }

  async previewImport(request: ImportRequest): Promise<ImportResponse> {
    return fetchJson('/__mockforge/import/preview', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(request),
    }) as Promise<ImportResponse>;
  }

  async getImportHistory(): Promise<ImportHistoryResponse> {
    return fetchJson('/__mockforge/import/history') as Promise<ImportHistoryResponse>;
  }

  async getCloudImportHistory(workspaceId: string): Promise<ImportHistoryResponse> {
    const payload = (await fetchJson(
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/import-history`,
    )) as CloudImportHistoryPayload;
    const rows = Array.isArray(payload?.imports) ? payload.imports : [];
    return {
      total: typeof payload?.total === 'number' ? payload.total : rows.length,
      imports: rows.map((row) => ({
        id: row.id,
        format: row.source_format,
        filename: row.filename ?? undefined,
        timestamp: row.created_at,
        success: true,
        routeCount: row.routes_imported,
        routes_count: row.routes_imported,
        routes_skipped: row.routes_skipped,
        service_id: row.service_id ?? undefined,
      })),
    };
  }

  async clearImportHistory(): Promise<void> {
    return fetchJson('/__mockforge/import/history/clear', {
      method: 'POST',
    }) as Promise<void>;
  }
}

export { ImportApiService };
