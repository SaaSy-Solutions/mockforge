import { beforeEach, describe, expect, it, vi } from 'vitest';
import { ImportApiService } from '../imports';
import type { ImportRequest } from '../../../types';
import { fetchJson } from '../client';

vi.mock('../client', () => ({ fetchJson: vi.fn() }));

const request: ImportRequest = {
  content: 'openapi: 3.0.3',
  filename: 'claims-api.yaml',
  format: 'openapi',
  selected_routes: [0, 2],
};

type ImportMethod = 'importPostman' | 'importInsomnia' | 'importCurl' | 'importOpenApi';

const IMPORTS: [ImportMethod, string][] = [
  ['importPostman', '/__mockforge/import/postman'],
  ['importInsomnia', '/__mockforge/import/insomnia'],
  ['importCurl', '/__mockforge/import/curl'],
  ['importOpenApi', '/__mockforge/import/openapi'],
];

describe('Import API service', () => {
  beforeEach(() => {
    vi.mocked(fetchJson).mockReset();
  });

  // The admin server wraps a handler's answer as `{success, data, error}`. An import
  // that worked answers with its message, which the client unwraps to a string, and
  // the page takes anything without `success` for a failure.
  it('reads the admin server success message as a successful import', async () => {
    const message = "Successfully imported 2 routes into workspace 'claims-api'";
    vi.mocked(fetchJson).mockResolvedValue(message);

    const result = await new ImportApiService().importOpenApi(request);

    expect(result).toEqual({ success: true, warnings: [], message });
  });

  it('reads it so for the Postman, Insomnia and cURL imports too', async () => {
    vi.mocked(fetchJson).mockResolvedValue('Successfully imported 5 routes');

    for (const [method] of IMPORTS) {
      const result = await new ImportApiService()[method](request);
      expect(result.success, method).toBe(true);
    }
  });

  it('keeps a rejected import as the server reports it', async () => {
    const rejection = {
      success: false,
      error: 'OpenAPI import failed: Invalid YAML: did not find expected key at line 6 column 3',
    };
    vi.mocked(fetchJson).mockResolvedValue(rejection);

    const result = await new ImportApiService().importOpenApi(request);

    expect(result).toEqual(rejection);
  });

  it('posts the document to the route of its format', async () => {
    vi.mocked(fetchJson).mockResolvedValue('ok');

    for (const [method, route] of IMPORTS) {
      await new ImportApiService()[method](request);
      expect(fetchJson, method).toHaveBeenCalledWith(
        route,
        expect.objectContaining({ method: 'POST', body: JSON.stringify(request) }),
      );
    }
  });

  it('reads cloud import history from the workspace registry endpoint', async () => {
    vi.mocked(fetchJson).mockResolvedValue({
      total: 1,
      imports: [
        {
          id: 'hist-1',
          org_id: 'org-1',
          workspace_id: 'ws-1',
          service_id: 'svc-1',
          source_format: 'openapi',
          filename: 'claims-api.yaml',
          routes_imported: 2,
          routes_skipped: 1,
          created_by: 'user-1',
          created_at: '2024-01-03T10:00:00Z',
        },
      ],
    });

    const result = await new ImportApiService().getCloudImportHistory('ws-1');

    expect(fetchJson).toHaveBeenCalledWith('/api/v1/workspaces/ws-1/import-history');
    expect(result).toEqual({
      total: 1,
      imports: [
        expect.objectContaining({
          id: 'hist-1',
          format: 'openapi',
          filename: 'claims-api.yaml',
          timestamp: '2024-01-03T10:00:00Z',
          success: true,
          routeCount: 2,
          routes_count: 2,
          routes_skipped: 1,
          service_id: 'svc-1',
        }),
      ],
    });
  });

  it('names the format of the document when previewing', async () => {
    vi.mocked(fetchJson).mockResolvedValue({ success: true, routes: [], warnings: [] });

    const preview = await new ImportApiService().previewImport(request);

    expect(fetchJson).toHaveBeenCalledWith(
      '/__mockforge/import/preview',
      expect.objectContaining({ method: 'POST', body: JSON.stringify(request) }),
    );
    expect(preview.success).toBe(true);
  });
});
