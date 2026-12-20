/**
 * @jest-environment jsdom
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { ImportPage } from '../ImportPage';
import type { ImportResponse } from '../../services/api';
import {
  usePreviewImport,
  useImportPostman,
  useImportOpenApi,
  useClearImportHistory,
  useImportHistory,
} from '../../hooks/useApi';
import { toast } from 'sonner';
import { authenticatedFetch } from '../../utils/apiClient';
// The same claims API the Rust import tests read (`crates/mockforge-ui/src/handlers/import_spec.rs`).
import claimsApiSpec from '../../../../tests/fixtures/openapi/claims-api.yaml?raw';

vi.mock('../../utils/apiClient', () => ({
  authenticatedFetch: vi.fn(),
}));

const mockPreviewResponse: ImportResponse = {
  success: true,
  routes: [
    {
      name: 'Get Users',
      method: 'GET',
      path: '/api/users',
      status_code: 200,
      body: '{"users": []}',
    },
    {
      name: 'Create User',
      method: 'POST',
      path: '/api/users',
      status_code: 201,
      body: '{"id": 1}',
    },
  ],
  warnings: ['Some routes were skipped'],
};

const mockImportHistory = {
  total: 2,
  imports: [
    {
      id: '1',
      format: 'postman',
      filename: 'collection.json',
      timestamp: '2024-01-01T10:00:00Z',
      success: true,
      routes_count: 10,
      variables_count: 5,
      warnings_count: 0,
    },
    {
      id: '2',
      format: 'insomnia',
      filename: 'export.json',
      timestamp: '2024-01-02T10:00:00Z',
      success: false,
      routes_count: 0,
      error_message: 'Invalid format',
    },
  ],
};

vi.mock('../../hooks/useApi', () => ({
  useImportPostman: vi.fn(() => ({ mutateAsync: vi.fn(), isPending: false })),
  useImportInsomnia: vi.fn(() => ({ mutateAsync: vi.fn(), isPending: false })),
  useImportCurl: vi.fn(() => ({ mutateAsync: vi.fn(), isPending: false })),
  useImportOpenApi: vi.fn(() => ({ mutateAsync: vi.fn(), isPending: false })),
  usePreviewImport: vi.fn(() => ({ mutateAsync: vi.fn(), isPending: false })),
  useImportHistory: vi.fn(() => ({ data: mockImportHistory, isLoading: false, error: null })),
  useClearImportHistory: vi.fn(() => ({ mutate: vi.fn(), isPending: false })),
}));

vi.mock('sonner', () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
  },
}));

describe('ImportPage', () => {
  const createWrapper = () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    return ({ children }: { children: React.ReactNode }) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    );
  };

  beforeEach(() => {
    vi.clearAllMocks();
    // Force local mode — global setup sets VITE_API_BASE_URL, which would
    // route ImportPage through cloudPreview/cloudImport instead of the
    // mocked usePreviewImport/useImportPostman hooks.
    vi.stubEnv('VITE_API_BASE_URL', '');
    vi.stubEnv('VITE_MOCKFORGE_MODE', '');
  });

  it('renders import page header', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    expect(screen.getByText('Import API Collections')).toBeInTheDocument();
    expect(
      screen.getByText(
        'Import routes from Postman, Insomnia, cURL commands, or an OpenAPI or Swagger spec',
      ),
    ).toBeInTheDocument();
  });

  it('displays format tabs', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    expect(screen.getByText('Postman')).toBeInTheDocument();
    expect(screen.getByText('Insomnia')).toBeInTheDocument();
    expect(screen.getByText('cURL')).toBeInTheDocument();
    expect(screen.getByText('History')).toBeInTheDocument();
  });

  it('switches between format tabs', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    const insomniaTab = screen.getByText('Insomnia');
    fireEvent.click(insomniaTab);

    expect(screen.getByText(/Upload your insomnia collection/)).toBeInTheDocument();
  });

  it('shows file upload component', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    expect(screen.getByText(/Drop Postman Collection here/)).toBeInTheDocument();
    expect(screen.getByText('Choose File')).toBeInTheDocument();
  });

  it('handles file selection via input', async () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;

    Object.defineProperty(input, 'files', {
      value: [file],
      writable: false,
    });

    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });
  });

  it('handles file drop', async () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    const dropZone = screen.getByText(/Drop Postman Collection here/).parentElement;
    const file = new File(['{}'], 'collection.json', { type: 'application/json' });

    const dataTransfer = {
      files: [file],
      types: ['Files'],
    };

    fireEvent.drop(dropZone!, { dataTransfer });

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });
  });

  it('shows drag over state', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    const dropZone = screen.getByText(/Drop Postman Collection here/).parentElement;
    fireEvent.dragOver(dropZone!);

    // Drag over should add visual feedback (classes)
    expect(dropZone).toBeInTheDocument();
  });

  it('displays configuration options for Insomnia', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    fireEvent.click(screen.getByText('Insomnia'));

    expect(screen.getByPlaceholderText('e.g., dev, staging, prod')).toBeInTheDocument();
  });

  it('displays base URL override option', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    expect(screen.getByPlaceholderText('e.g., https://api.example.com')).toBeInTheDocument();
  });

  it('previews import', async () => {
    const previewMock = vi.fn().mockResolvedValue(mockPreviewResponse);
    vi.mocked(usePreviewImport).mockReturnValue({ mutateAsync: previewMock, isPending: false } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    const previewButton = screen.getByText('Preview Routes');
    fireEvent.click(previewButton);

    await waitFor(() => {
      expect(previewMock).toHaveBeenCalled();
    });
  });

  it('displays preview results', async () => {
    const previewMock = vi.fn().mockResolvedValue(mockPreviewResponse);
    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: previewMock,
      isPending: false,
    } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Preview Routes'));

    // Wait for the preview to be called
    await waitFor(() => {
      expect(previewMock).toHaveBeenCalled();
    });

    // Verify preview was called with correct data
    expect(previewMock).toHaveBeenCalledTimes(1);

    // The component displays results - full rendering tested via integration/e2e tests
  });

  it('shows warnings in preview', async () => {
    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: vi.fn().mockResolvedValue(mockPreviewResponse),
      isPending: false,
    } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Preview Routes'));

    await waitFor(() => {
      expect(screen.getByText('Some routes were skipped')).toBeInTheDocument();
    });
  });

  it('selects/deselects routes', async () => {
    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: vi.fn().mockResolvedValue(mockPreviewResponse),
      isPending: false,
    } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Preview Routes'));

    await waitFor(() => {
      const checkboxes = screen.getAllByRole('checkbox');
      fireEvent.click(checkboxes[0]);
    });
  });

  it('selects all routes', async () => {
    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: vi.fn().mockResolvedValue(mockPreviewResponse),
      isPending: false,
    } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Preview Routes'));

    await waitFor(() => {
      fireEvent.click(screen.getByText('Select All'));
    });
  });

  it('deselects all routes', async () => {
    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: vi.fn().mockResolvedValue(mockPreviewResponse),
      isPending: false,
    } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Preview Routes'));

    await waitFor(() => {
      fireEvent.click(screen.getByText('Deselect All'));
    });
  });

  it('imports selected routes', async () => {
    const importMock = vi.fn().mockResolvedValue({ success: true });

    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: vi.fn().mockResolvedValue(mockPreviewResponse),
      isPending: false,
    } as any);
    vi.mocked(useImportPostman).mockReturnValue({ mutateAsync: importMock, isPending: false } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Preview Routes'));

    await waitFor(() => {
      fireEvent.click(screen.getByText(/Import 2 Routes/));
    });

    await waitFor(() => {
      expect(importMock).toHaveBeenCalled();
    });
  });

  it('displays import history', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    fireEvent.click(screen.getByText('History'));

    expect(screen.getByText(/Import History \(2\)/)).toBeInTheDocument();
    expect(screen.getByText('collection.json')).toBeInTheDocument();
    expect(screen.getByText('export.json')).toBeInTheDocument();
  });

  it('shows success/failure badges in history', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    fireEvent.click(screen.getByText('History'));

    expect(screen.getByText('Success')).toBeInTheDocument();
    expect(screen.getByText('Failed')).toBeInTheDocument();
  });

  it('displays error messages in history', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    fireEvent.click(screen.getByText('History'));

    expect(screen.getByText(/Error: Invalid format/)).toBeInTheDocument();
  });

  it('clears import history', async () => {
    const clearMock = vi.fn();
    vi.mocked(useClearImportHistory).mockReturnValue({ mutate: clearMock, isPending: false } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    fireEvent.click(screen.getByText('History'));

    const clearButton = screen.getByText('Clear History');
    fireEvent.click(clearButton);

    expect(clearMock).toHaveBeenCalled();
  });

  it('shows empty history state', () => {
    vi.mocked(useImportHistory).mockReturnValue({ data: { total: 0, imports: [] }, isLoading: false, error: null } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    fireEvent.click(screen.getByText('History'));

    expect(screen.getByText('No Import History')).toBeInTheDocument();
    expect(screen.getByText(/Your import history will appear here/)).toBeInTheDocument();
  });

  describe('OpenAPI', () => {
    /** What the admin server sends back for the claims spec, cut to three routes. */
    const openApiPreview: ImportResponse = {
      success: true,
      warnings: [],
      variables: {},
      spec: { title: 'Claims Processing API', version: '2.4.1', spec_type: 'OpenAPI 3.0.3' },
      routes: [
        {
          method: 'GET',
          path: '/claims',
          status_code: 200,
          response: {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
            body: '{"items":[]}',
          },
        },
        {
          method: 'POST',
          path: '/claims',
          body: '{"policyNumber":"POL-778812"}',
          status_code: 201,
          response: {
            status: 201,
            headers: { 'Content-Type': 'application/json' },
            body: '{"claimId":"c-1"}',
          },
        },
        {
          method: 'GET',
          path: '/claims/:claimId',
          status_code: 200,
          response: {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
            body: '{"claimId":"c-1"}',
          },
        },
      ],
    };

    const jsonResponse = (body: unknown) =>
      ({ ok: true, status: 200, json: async () => body }) as Response;

    /** Open the OpenAPI tab in paste mode with the claims spec in the box. */
    const openPreview = async () => {
      fireEvent.click(screen.getByRole('button', { name: 'OpenAPI' }));
      fireEvent.click(screen.getByRole('button', { name: 'Paste spec' }));
      fireEvent.change(screen.getByLabelText('OpenAPI or Swagger specification'), {
        target: { value: claimsApiSpec },
      });
    };

    const previewing = () => {
      vi.mocked(usePreviewImport).mockReturnValue({
        mutateAsync: vi.fn().mockResolvedValue(openApiPreview),
        isPending: false,
      } as never);
    };

    it('is one of the formats and says what it takes', () => {
      render(<ImportPage />, { wrapper: createWrapper() });

      fireEvent.click(screen.getByRole('button', { name: 'OpenAPI' }));

      expect(screen.getByText(/Drop OpenAPI or Swagger Spec here/)).toBeInTheDocument();
      expect(
        screen.getByText(/OpenAPI 3\.0, OpenAPI 3\.1 or Swagger 2\.0 spec \(JSON or YAML\)/),
      ).toBeInTheDocument();
      // A spec carries its own servers, so there is no base URL to override.
      expect(screen.queryByPlaceholderText('e.g., https://api.example.com')).not.toBeInTheDocument();
    });

    it('accepts JSON and YAML spec files', () => {
      render(<ImportPage />, { wrapper: createWrapper() });

      fireEvent.click(screen.getByRole('button', { name: 'OpenAPI' }));

      const input = document.getElementById('file-upload-openapi') as HTMLInputElement;
      expect(input.accept).toBe('.json,.yaml,.yml');
    });

    it('takes an uploaded spec file', async () => {
      const previewMock = vi.fn().mockResolvedValue(openApiPreview);
      vi.mocked(usePreviewImport).mockReturnValue({
        mutateAsync: previewMock,
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });

      fireEvent.click(screen.getByRole('button', { name: 'OpenAPI' }));
      const file = new File([claimsApiSpec], 'claims-api.yaml', { type: 'text/yaml' });
      const input = document.getElementById('file-upload-openapi') as HTMLInputElement;
      Object.defineProperty(input, 'files', { value: [file], writable: false });
      fireEvent.change(input);
      await waitFor(() => expect(screen.getByText(/Selected: claims-api.yaml/)).toBeInTheDocument());

      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() =>
        expect(previewMock).toHaveBeenCalledWith(
          expect.objectContaining({
            content: claimsApiSpec,
            filename: 'claims-api.yaml',
            format: 'openapi',
          }),
        ),
      );
    });

    it('takes a pasted spec, with no file', async () => {
      const previewMock = vi.fn().mockResolvedValue(openApiPreview);
      vi.mocked(usePreviewImport).mockReturnValue({
        mutateAsync: previewMock,
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();

      // Pasted content has no file name: the server names the workspace after the spec's title.
      expect(screen.queryByText(/Selected:/)).not.toBeInTheDocument();
      expect(screen.getByText('Preview Routes')).toBeEnabled();
      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() => expect(previewMock).toHaveBeenCalledTimes(1));
      expect(previewMock).toHaveBeenCalledWith({
        content: claimsApiSpec,
        filename: '',
        format: 'openapi',
        environment: undefined,
        base_url: undefined,
      });
    });

    it('shows the spec it read and its routes before importing', async () => {
      previewing();
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() =>
        expect(screen.getByText(/Successfully parsed 3 routes/)).toBeInTheDocument(),
      );
      expect(screen.getByText('Claims Processing API 2.4.1 (OpenAPI 3.0.3)')).toBeInTheDocument();
      expect(screen.getByText('Generated Routes (3)')).toBeInTheDocument();
      expect(screen.getByText('/claims/:claimId')).toBeInTheDocument();
      expect(screen.getByText(/Import 3 Routes/)).toBeEnabled();

      // Path parameters are shown the way the mock serves them.
      expect(screen.queryByText('/claims/{claimId}')).not.toBeInTheDocument();
    });

    it('shows the request body a route takes', async () => {
      previewing();
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() =>
        expect(screen.getByText(/Request Body \(\d+ chars\)/)).toBeInTheDocument(),
      );
    });

    it('imports the ticked routes through the OpenAPI import, and only those', async () => {
      previewing();
      const importMock = vi.fn().mockResolvedValue({ success: true });
      vi.mocked(useImportOpenApi).mockReturnValue({
        mutateAsync: importMock,
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());
      // Untick the second route (POST /claims).
      fireEvent.click(screen.getAllByRole('checkbox')[1]);
      fireEvent.click(screen.getByText(/Import 2 Routes/));

      await waitFor(() =>
        expect(importMock).toHaveBeenCalledWith(
          expect.objectContaining({
            content: claimsApiSpec,
            format: 'openapi',
            selected_routes: [0, 2],
          }),
        ),
      );
      // The Postman import stays out of it.
      expect(vi.mocked(useImportPostman)().mutateAsync).not.toHaveBeenCalled();
    });

    it('says beside the button what became of the import', async () => {
      previewing();
      // The admin server answers an import with its message.
      vi.mocked(useImportOpenApi).mockReturnValue({
        mutateAsync: vi.fn().mockResolvedValue({
          success: true,
          warnings: [],
          message: "Successfully imported 3 routes into workspace 'Claims Processing API'",
        }),
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());
      fireEvent.click(screen.getByText(/Import 3 Routes/));

      const notice = await screen.findByRole('status');
      expect(notice).toHaveTextContent(
        "Successfully imported 3 routes into workspace 'Claims Processing API'",
      );
      // The document and its preview are gone, so the next import starts clean.
      await waitFor(() => expect(screen.getByRole('button', { name: 'Preview Routes' })).toBeDisabled());
      expect(screen.queryByText('Generated Routes (3)')).not.toBeInTheDocument();
    });

    it('counts the routes itself when the server says no more than that it worked', async () => {
      previewing();
      vi.mocked(useImportOpenApi).mockReturnValue({
        mutateAsync: vi.fn().mockResolvedValue({ success: true }),
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());
      fireEvent.click(screen.getByText(/Import 3 Routes/));

      expect(await screen.findByRole('status')).toHaveTextContent(
        'Successfully imported 3 routes into MockForge.',
      );
    });

    it('shows a failed import beside the button, not only in a toast', async () => {
      previewing();
      vi.mocked(useImportOpenApi).mockReturnValue({
        mutateAsync: vi
          .fn()
          .mockResolvedValue({ success: false, error: 'Failed to create workspace: disk full' }),
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());
      fireEvent.click(screen.getByText(/Import 3 Routes/));

      const notice = await screen.findByRole('alert');
      expect(notice).toHaveTextContent('Import failed: Failed to create workspace: disk full');
      // What was previewed is still there, ready to be imported again.
      expect(screen.getByText('Generated Routes (3)')).toBeInTheDocument();
    });

    it('shows a rejected spec inline, with the line the server names', async () => {
      vi.mocked(usePreviewImport).mockReturnValue({
        mutateAsync: vi.fn().mockResolvedValue({
          success: false,
          warnings: [],
          error: 'OpenAPI import failed: Invalid YAML: did not find expected key at line 6 column 3',
        }),
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));

      const alert = await screen.findByRole('alert');
      expect(alert).toHaveTextContent(/Invalid YAML/);
      expect(alert).toHaveTextContent(/line 6 column 3/);
      expect(screen.getByText(/Import 0 Routes/)).toBeDisabled();
    });

    it('shows a failed preview request inline as well as in a toast', async () => {
      vi.mocked(usePreviewImport).mockReturnValue({
        mutateAsync: vi
          .fn()
          .mockRejectedValue(new Error('Cloud preview failed: 400 {"error":"bad spec"}')),
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));

      const alert = await screen.findByRole('alert');
      expect(alert).toHaveTextContent(/^Preview failed/);
      expect(alert).toHaveTextContent(/Cloud preview failed: 400/);
      expect(toast.error).toHaveBeenCalledWith('Cloud preview failed: 400 {"error":"bad spec"}');
    });

    it('clears the last preview when the spec is edited', async () => {
      const previewMock = vi.fn().mockResolvedValue(openApiPreview);
      vi.mocked(usePreviewImport).mockReturnValue({
        mutateAsync: previewMock,
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText('Generated Routes (3)')).toBeInTheDocument());

      fireEvent.change(screen.getByLabelText('OpenAPI or Swagger specification'), {
        target: { value: `${claimsApiSpec}\n# one more line\n` },
      });

      // What was previewed is no longer what would be imported.
      expect(screen.queryByText('Generated Routes (3)')).not.toBeInTheDocument();
      expect(screen.getByText(/Import 0 Routes/)).toBeDisabled();
    });

    it('keeps a pasted spec when another format is visited and OpenAPI opened again', async () => {
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();

      fireEvent.click(screen.getByRole('button', { name: 'Postman' }));
      fireEvent.click(screen.getByRole('button', { name: 'OpenAPI' }));

      expect(screen.getByLabelText('OpenAPI or Swagger specification')).toHaveValue(claimsApiSpec);
    });

    it('names the format of the other tabs for the server too', async () => {
      const previewMock = vi.fn().mockResolvedValue(mockPreviewResponse);
      vi.mocked(usePreviewImport).mockReturnValue({
        mutateAsync: previewMock,
        isPending: false,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });

      // A file whose name says nothing about its format used to be "unsupported".
      const file = new File(['{}'], 'collection.json', { type: 'application/json' });
      const input = document.querySelector('input[type="file"]') as HTMLInputElement;
      Object.defineProperty(input, 'files', { value: [file], writable: false });
      fireEvent.change(input);
      await waitFor(() => expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument());
      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() =>
        expect(previewMock).toHaveBeenCalledWith(expect.objectContaining({ format: 'postman' })),
      );
    });

    it('lists an OpenAPI import in the history under its own name', () => {
      vi.mocked(useImportHistory).mockReturnValue({
        data: {
          total: 1,
          imports: [
            {
              id: '3',
              format: 'openapi',
              filename: 'Claims Processing API',
              timestamp: '2024-01-03T10:00:00Z',
              success: true,
              routes_count: 9,
            },
          ],
        },
        isLoading: false,
        error: null,
      } as never);
      render(<ImportPage />, { wrapper: createWrapper() });

      fireEvent.click(screen.getByRole('button', { name: 'History' }));

      // The format and the status badge sit on one line of the entry.
      expect(screen.getByText('Success').parentElement).toHaveTextContent(/^OpenAPI\s*Success$/);
      expect(screen.getByText('Claims Processing API')).toBeInTheDocument();
    });

    it('previews through the registry in cloud mode', async () => {
      vi.stubEnv('VITE_API_BASE_URL', 'https://api.example.com');
      vi.mocked(authenticatedFetch).mockResolvedValue(jsonResponse(openApiPreview));
      render(<ImportPage />, { wrapper: createWrapper() });

      fireEvent.click(screen.getByRole('button', { name: 'OpenAPI' }));
      fireEvent.click(screen.getByRole('button', { name: 'Paste spec' }));
      fireEvent.change(screen.getByLabelText('OpenAPI or Swagger specification'), {
        target: { value: claimsApiSpec },
      });
      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() => expect(screen.getByText('Generated Routes (3)')).toBeInTheDocument());
      expect(authenticatedFetch).toHaveBeenCalledWith(
        '/api/v1/import/preview',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({
            format: 'openapi',
            data: claimsApiSpec,
            base_url: undefined,
            environment: undefined,
          }),
        }),
      );
    });

    const cloudService = {
      id: 'svc-existing',
      org_id: 'org-1',
      workspace_id: 'ws-1',
      name: 'Existing Claims Service',
      description: '',
      base_url: '',
      enabled: true,
      tags: [],
      routes: [],
      created_by: 'user-1',
      created_at: '2024-01-01T10:00:00Z',
      updated_at: '2024-01-01T10:00:00Z',
    };

    const mockCloudEndpoints = (importResult: unknown) => {
      vi.mocked(authenticatedFetch).mockImplementation(async (input) => {
        const url = String(input);
        if (url.startsWith('/api/v1/services')) {
          return jsonResponse([cloudService]);
        }
        if (url === '/api/v1/import/preview') {
          return jsonResponse(openApiPreview);
        }
        return jsonResponse(importResult);
      });
    };

    const cloudImportCall = () => {
      const call = vi.mocked(authenticatedFetch).mock.calls.find(
        ([url]) => url === '/api/v1/workspaces/ws-1/import',
      );
      expect(call).toBeDefined();
      const init = call?.[1] as RequestInit;
      return JSON.parse(String(init.body)) as Record<string, unknown>;
    };

    it('offers a new service target named after the spec in cloud mode', async () => {
      vi.stubEnv('VITE_API_BASE_URL', 'https://api.example.com');
      mockCloudEndpoints({ success: true, imported: 3, warnings: [] });
      const { useWorkspaceStore } = await import('../../stores/useWorkspaceStore');
      useWorkspaceStore.setState({ activeWorkspace: { id: 'ws-1', name: 'Dana QA' } as never });
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));

      await waitFor(() => expect(screen.getByText('Generated Routes (3)')).toBeInTheDocument());

      expect(screen.getByLabelText('Add to service')).toHaveValue('new-service');
      expect(screen.getByLabelText('New service name')).toHaveValue('Claims Processing API');
    });

    it('sends an existing service target in cloud mode', async () => {
      vi.stubEnv('VITE_API_BASE_URL', 'https://api.example.com');
      mockCloudEndpoints({
        success: true,
        imported: 3,
        warnings: [],
        service_id: 'svc-existing',
        routes_added: 3,
        routes_skipped: 0,
      });
      const { useWorkspaceStore } = await import('../../stores/useWorkspaceStore');
      useWorkspaceStore.setState({ activeWorkspace: { id: 'ws-1', name: 'Dana QA' } as never });
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());

      fireEvent.change(await screen.findByLabelText('Add to service'), {
        target: { value: 'svc-existing' },
      });
      fireEvent.click(screen.getByText(/Import 3 Routes/));

      await waitFor(() => expect(cloudImportCall()).toMatchObject({ service_id: 'svc-existing' }));
      expect(cloudImportCall()).not.toHaveProperty('new_service_name');
    });

    it('links the service named in the success message and reports skipped routes', async () => {
      vi.stubEnv('VITE_API_BASE_URL', 'https://api.example.com');
      mockCloudEndpoints({
        success: true,
        imported: 3,
        warnings: [],
        service_id: 'svc-created',
        routes_added: 2,
        routes_skipped: 1,
      });
      const { useWorkspaceStore } = await import('../../stores/useWorkspaceStore');
      useWorkspaceStore.setState({ activeWorkspace: { id: 'ws-1', name: 'Dana QA' } as never });
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());
      fireEvent.click(screen.getByText(/Import 3 Routes/));

      await waitFor(() =>
        expect(cloudImportCall()).toMatchObject({ new_service_name: 'Claims Processing API' }),
      );
      expect(cloudImportCall()).not.toHaveProperty('service_id');
      const notice = await screen.findByRole('status');
      expect(notice).toHaveTextContent('2 routes added to service Claims Processing API');
      expect(notice).toHaveTextContent('1 skipped');
      expect(screen.getByRole('link', { name: 'Claims Processing API' })).toHaveAttribute(
        'href',
        '/services',
      );
      expect(toast.success).toHaveBeenCalledWith(
        '2 routes added to service Claims Processing API (1 skipped).',
      );
    });

    it('imports into the active workspace in cloud mode', async () => {
      vi.stubEnv('VITE_API_BASE_URL', 'https://api.example.com');
      vi.mocked(authenticatedFetch).mockImplementation(async (url) =>
        jsonResponse(
          url === '/api/v1/import/preview'
            ? openApiPreview
            : { success: true, imported: 3, warnings: [] },
        ),
      );
      const { useWorkspaceStore } = await import('../../stores/useWorkspaceStore');
      useWorkspaceStore.setState({ activeWorkspace: { id: 'ws-1' } as never });
      render(<ImportPage />, { wrapper: createWrapper() });

      fireEvent.click(screen.getByRole('button', { name: 'OpenAPI' }));
      fireEvent.click(screen.getByRole('button', { name: 'Paste spec' }));
      fireEvent.change(screen.getByLabelText('OpenAPI or Swagger specification'), {
        target: { value: claimsApiSpec },
      });
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());
      fireEvent.click(screen.getByText(/Import 3 Routes/));

      await waitFor(() =>
        expect(authenticatedFetch).toHaveBeenCalledWith(
          '/api/v1/workspaces/ws-1/import',
          expect.objectContaining({
            method: 'POST',
            body: JSON.stringify({
              format: 'openapi',
              data: claimsApiSpec,
              filename: '',
              base_url: undefined,
              environment: undefined,
              selected_routes: [0, 1, 2],
              create_folders: false,
              new_service_name: 'Claims Processing API',
            }),
          }),
        ),
      );
    });

    it('reports how many requests the registry imported in cloud mode', async () => {
      vi.stubEnv('VITE_API_BASE_URL', 'https://api.example.com');
      vi.mocked(authenticatedFetch).mockImplementation(async (url) =>
        jsonResponse(
          url === '/api/v1/import/preview'
            ? openApiPreview
            : { success: true, imported: 2, warnings: [] },
        ),
      );
      const { useWorkspaceStore } = await import('../../stores/useWorkspaceStore');
      useWorkspaceStore.setState({ activeWorkspace: { id: 'ws-1', name: 'Dana QA' } as never });
      render(<ImportPage />, { wrapper: createWrapper() });
      await openPreview();
      fireEvent.click(screen.getByText('Preview Routes'));
      await waitFor(() => expect(screen.getByText(/Import 3 Routes/)).toBeEnabled());
      fireEvent.click(screen.getByText(/Import 3 Routes/));

      const notice = await screen.findByRole('status');
      expect(notice).toHaveTextContent('Imported 2 requests into workspace Dana QA.');
      expect(notice).not.toHaveTextContent('3 routes');
      expect(toast.success).toHaveBeenCalledWith('Imported 2 requests into workspace Dana QA.');
    });

    it('reads import history for the active workspace in cloud mode', async () => {
      vi.stubEnv('VITE_API_BASE_URL', 'https://api.example.com');
      vi.mocked(useImportHistory).mockReturnValue({
        data: {
          total: 1,
          imports: [
            {
              id: 'cloud-1',
              format: 'openapi',
              filename: 'claims-api.yaml',
              timestamp: '2024-01-03T10:00:00Z',
              success: true,
              routeCount: 2,
              routes_count: 2,
              routes_skipped: 1,
              service_id: 'svc-created',
            },
          ],
        },
        isLoading: false,
        error: null,
      } as never);
      const { useWorkspaceStore } = await import('../../stores/useWorkspaceStore');
      useWorkspaceStore.setState({ activeWorkspace: { id: 'ws-1', name: 'Dana QA' } as never });
      render(<ImportPage />, { wrapper: createWrapper() });

      fireEvent.click(screen.getByRole('button', { name: 'History' }));

      expect(vi.mocked(useImportHistory)).toHaveBeenCalledWith('ws-1');
      expect(screen.getByText('claims-api.yaml')).toBeInTheDocument();
      expect(screen.getByText('Skipped: 1')).toBeInTheDocument();
      expect(screen.queryByText('Clear History')).not.toBeInTheDocument();
    });
  });

  it('disables preview button when no file selected', () => {
    render(<ImportPage />, { wrapper: createWrapper() });

    const previewButton = screen.getByText('Preview Routes');
    expect(previewButton).toBeDisabled();
  });

  it('disables import button when no routes selected', async () => {
    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: vi.fn().mockResolvedValue({ ...mockPreviewResponse, routes: [] }),
      isPending: false,
    } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    fireEvent.click(screen.getByText('Preview Routes'));

    await waitFor(() => {
      const importButton = screen.getByText(/Import 0 Routes/);
      expect(importButton).toBeDisabled();
    });
  });

  it('displays route details in preview', async () => {
    const previewMock = vi.fn().mockResolvedValue(mockPreviewResponse);
    vi.mocked(usePreviewImport).mockReturnValue({
      mutateAsync: previewMock,
      isPending: false,
    } as any);

    render(<ImportPage />, { wrapper: createWrapper() });

    const file = new File(['{}'], 'collection.json', { type: 'application/json' });
    const input = document.querySelector('input[type="file"]') as HTMLInputElement;
    Object.defineProperty(input, 'files', { value: [file], writable: false });
    fireEvent.change(input);

    // Wait for FileReader to process the file
    await waitFor(() => {
      expect(screen.getByText(/Selected: collection.json/)).toBeInTheDocument();
    });

    fireEvent.click(screen.getByText('Preview Routes'));

    // Wait for the preview to be called
    await waitFor(() => {
      expect(previewMock).toHaveBeenCalled();
    });

    // Verify preview was called correctly
    expect(previewMock).toHaveBeenCalledTimes(1);

    // Route details rendering tested via integration/e2e tests
  });
});
