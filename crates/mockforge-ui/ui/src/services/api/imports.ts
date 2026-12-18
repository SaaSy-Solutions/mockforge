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

  async clearImportHistory(): Promise<void> {
    return fetchJson('/__mockforge/import/history/clear', {
      method: 'POST',
    }) as Promise<void>;
  }
}

export { ImportApiService };
