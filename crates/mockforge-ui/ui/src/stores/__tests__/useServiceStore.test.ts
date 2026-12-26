/**
 * @jest-environment jsdom
 *
 * Covers the cloud-mode branch of useServiceStore. The test harness sets
 * `VITE_API_BASE_URL` in test/setup.ts, so `isCloud` is true throughout.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';

vi.mock('../../services/api/cloudServices', () => {
  const list = vi.fn();
  const get = vi.fn();
  const create = vi.fn();
  const update = vi.fn();
  const remove = vi.fn();
  return {
    cloudServicesApi: { list, get, create, update, remove },
    CLOUD_SERVICES_BASE: '/api/v1/services',
  };
});

import { useServiceStore } from '../useServiceStore';
import { cloudServicesApi } from '../../services/api/cloudServices';
import type { ServiceInfo } from '../../types';

const listMock = vi.mocked(cloudServicesApi.list);
const createMock = vi.mocked(cloudServicesApi.create);
const updateMock = vi.mocked(cloudServicesApi.update);
const removeMock = vi.mocked(cloudServicesApi.remove);

const ORG_ID = '00000000-0000-0000-0000-000000000001';
const USER_ID = '00000000-0000-0000-0000-000000000002';

const cloudService = (overrides: Partial<{
  id: string;
  name: string;
  workspace_id: string | null;
  enabled: boolean;
  routes: unknown;
  tags: unknown;
}> = {}) => ({
  id: overrides.id ?? 'svc-1',
  org_id: ORG_ID,
  workspace_id: overrides.workspace_id ?? null,
  name: overrides.name ?? 'User Service',
  description: 'desc',
  base_url: 'https://api.example.com',
  enabled: overrides.enabled ?? true,
  tags: overrides.tags ?? ['api'],
  routes: overrides.routes ?? [
    { method: 'GET', path: '/api/users', enabled: true, tags: [] },
  ],
  created_by: USER_ID,
  created_at: '2026-04-21T00:00:00Z',
  updated_at: '2026-04-21T00:00:00Z',
});

const resetStore = async () => {
  const { result } = renderHook(() => useServiceStore());
  await act(async () => {
    result.current.setServices([]);
    result.current.clearError();
    result.current.clearMutationError();
    // `workspaceFilter` persists across tests because Zustand stores are
    // module-scoped. Reset it directly so each test starts with no filter.
    useServiceStore.setState({ workspaceFilter: null });
  });
};

describe('useServiceStore (cloud)', () => {
  beforeEach(async () => {
    listMock.mockReset();
    createMock.mockReset();
    updateMock.mockReset();
    removeMock.mockReset();
    await resetStore();
  });

  it('reports cloud mode in state', () => {
    const { result } = renderHook(() => useServiceStore());
    expect(result.current.isCloud).toBe(true);
  });

  it('fetchServices maps cloud services into UI shape', async () => {
    listMock.mockResolvedValue([
      cloudService({
        routes: [
          { method: 'GET', path: '/api/users', enabled: true, tags: ['users'] },
          { method: 'POST', path: '/api/users', enabled: false, tags: ['users'] },
        ],
      }),
    ]);

    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    expect(listMock).toHaveBeenCalledWith(undefined);
    expect(result.current.isLoading).toBe(false);
    expect(result.current.services).toHaveLength(1);
    expect(result.current.services[0].name).toBe('User Service');
    expect(result.current.services[0].routes).toHaveLength(2);
    expect(result.current.filteredRoutes).toHaveLength(2);
  });

  it('fetchServices passes workspaceId when set via setWorkspaceFilter', async () => {
    listMock.mockResolvedValue([]);
    const { result } = renderHook(() => useServiceStore());

    await act(async () => {
      await result.current.setWorkspaceFilter('ws-123');
    });

    expect(result.current.workspaceFilter).toBe('ws-123');
    expect(listMock).toHaveBeenLastCalledWith({ workspaceId: 'ws-123' });
  });

  it('createService appends to state and passes workspace_id through', async () => {
    const created = cloudService({ id: 'svc-new', name: 'Orders', workspace_id: 'ws-1' });
    createMock.mockResolvedValue(created);

    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.createService({
        name: 'Orders',
        description: '',
        base_url: '',
        workspace_id: 'ws-1',
      });
    });

    expect(createMock).toHaveBeenCalledWith(
      expect.objectContaining({ name: 'Orders', workspace_id: 'ws-1' })
    );
    expect(result.current.services.map((s) => s.id)).toEqual(['svc-new']);
    expect(result.current.services[0].workspace_id).toBe('ws-1');
  });

  it('removeService optimistically removes then calls delete', async () => {
    listMock.mockResolvedValue([cloudService({ id: 'svc-a' }), cloudService({ id: 'svc-b' })]);
    removeMock.mockResolvedValue(undefined);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });
    expect(result.current.services).toHaveLength(2);

    await act(async () => {
      await result.current.removeService('svc-a');
    });

    expect(removeMock).toHaveBeenCalledWith('svc-a');
    expect(result.current.services.map((s) => s.id)).toEqual(['svc-b']);
  });

  it('removeService rolls back state when delete fails', async () => {
    listMock.mockResolvedValue([cloudService({ id: 'svc-a' })]);
    removeMock.mockRejectedValue(new Error('boom'));
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    await act(async () => {
      await expect(result.current.removeService('svc-a')).rejects.toThrow('boom');
    });

    expect(result.current.services).toHaveLength(1);
    expect(result.current.services[0].id).toBe('svc-a');
    expect(result.current.mutationError).toBe('boom');
  });

  it('toggleRoute persists via PATCH and rolls back on failure', async () => {
    listMock.mockResolvedValue([
      cloudService({
        id: 'svc-a',
        routes: [{ method: 'GET', path: '/api/users', enabled: true, tags: [] }],
      }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    // Success path first.
    updateMock.mockResolvedValueOnce(
      cloudService({
        id: 'svc-a',
        routes: [{ method: 'GET', path: '/api/users', enabled: false, tags: [] }],
      })
    );
    await act(async () => {
      await result.current.toggleRoute('svc-a', 'GET-/api/users', false);
    });
    expect(updateMock).toHaveBeenCalledWith(
      'svc-a',
      expect.objectContaining({
        routes: expect.arrayContaining([
          expect.objectContaining({ path: '/api/users', enabled: false }),
        ]),
      })
    );
    expect(result.current.services[0].routes[0].enabled).toBe(false);

    // Failure path rolls back.
    updateMock.mockRejectedValueOnce(new Error('network'));
    await act(async () => {
      await result.current.toggleRoute('svc-a', 'GET-/api/users', true);
    });
    await waitFor(() => {
      expect(result.current.mutationError).toBe('network');
    });
    expect(result.current.services[0].routes[0].enabled).toBe(false);
  });

  it('toggleRoute saves back the response body of every route it sends', async () => {
    // Regression: the payload used to be rebuilt from a fixed list of fields,
    // so switching one route off stripped the body off all of them (#1901).
    listMock.mockResolvedValue([
      cloudService({
        id: 'svc-a',
        routes: [
          { id: 'r1', method: 'GET', path: '/api/users', enabled: true, status_code: 200, response_body: '[]', tags: [] },
          { id: 'r2', method: 'POST', path: '/api/users', enabled: true, status_code: 201, response_body: '{"created":true}', tags: [] },
        ],
      }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });
    expect(result.current.services[0].routes.map((r) => r.responseBody)).toEqual(['[]', '{"created":true}']);

    updateMock.mockResolvedValueOnce(cloudService({ id: 'svc-a' }));
    await act(async () => {
      await result.current.toggleRoute('svc-a', 'GET-/api/users', false);
    });

    const [, patch] = updateMock.mock.calls[0];
    expect(patch).toStrictEqual({
      routes: [
        { id: 'r1', method: 'GET', path: '/api/users', enabled: false, status_code: 200, priority: 1, has_fixtures: false, tags: [], response_body: '[]' },
        { id: 'r2', method: 'POST', path: '/api/users', enabled: true, status_code: 201, priority: 1, has_fixtures: false, tags: [], response_body: '{"created":true}' },
      ],
    });
  });

  // What `POST /workspaces/{id}/import` stores for an OpenAPI POST that
  // declares only a 201 response: the status and body are nested under
  // `response`, not at the top level.
  const importedPost = {
    id: 'imp-1',
    method: 'POST',
    path: '/claims',
    enabled: true,
    response: {
      status: 201,
      headers: { 'Content-Type': 'application/json' },
      body: '{"id":"c-1"}',
    },
  };

  it('shows an imported POST with the 201 its spec declares, not 200', async () => {
    listMock.mockResolvedValue([
      cloudService({
        id: 'svc-a',
        routes: [
          importedPost,
          { id: 'imp-2', method: 'GET', path: '/claims', enabled: true, response: { status: 200, headers: {}, body: '[]' } },
        ],
      }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    const routes = result.current.services[0].routes;
    expect(routes.map((r) => [r.method, r.statusCode, r.responseBody])).toEqual([
      ['POST', 201, '{"id":"c-1"}'],
      ['GET', 200, '[]'],
    ]);
  });

  it('saving another route keeps the imported POST at 201 with its nested response', async () => {
    listMock.mockResolvedValue([
      cloudService({
        id: 'svc-a',
        routes: [
          importedPost,
          { id: 'r2', method: 'GET', path: '/claims', enabled: true, status_code: 200, tags: [] },
        ],
      }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    updateMock.mockResolvedValueOnce(cloudService({ id: 'svc-a' }));
    await act(async () => {
      await result.current.toggleRoute('svc-a', 'GET-/claims', false);
    });

    const [, patch] = updateMock.mock.calls[0];
    const [post, get] = (patch as { routes: Record<string, unknown>[] }).routes;
    expect(post).toMatchObject({
      method: 'POST',
      path: '/claims',
      status_code: 201,
      response_body: '{"id":"c-1"}',
      response: {
        status: 201,
        headers: { 'Content-Type': 'application/json' },
        body: '{"id":"c-1"}',
      },
    });
    // A hand-added route stays in the flat shape it was stored in.
    expect(get).not.toHaveProperty('response');
    expect(get).toMatchObject({ status_code: 200, enabled: false });
  });

  it('addRoute saves the new route next to the existing ones', async () => {
    listMock.mockResolvedValue([
      cloudService({
        id: 'svc-a',
        routes: [
          { id: 'r1', method: 'GET', path: '/api/users', enabled: true, status_code: 200, response_body: '[]', tags: [] },
        ],
      }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });
    const stored = { id: 'r2', method: 'POST', path: '/api/users', enabled: true, status_code: 201, priority: 1, has_fixtures: false, response_body: '{"created":true}', tags: [] };
    updateMock.mockResolvedValueOnce(cloudService({ id: 'svc-a', routes: [
      { id: 'r1', method: 'GET', path: '/api/users', enabled: true, status_code: 200, response_body: '[]', tags: [] },
      stored,
    ] }));

    let saved!: ServiceInfo['routes'][number];
    await act(async () => {
      saved = await result.current.addRoute('svc-a', {
        method: 'POST', path: '/api/users', statusCode: 201, responseBody: '{"created":true}',
      });
    });

    // One write, through the service update the routes are stored under, and
    // the route that was already there is sent back untouched.
    expect(updateMock).toHaveBeenCalledTimes(1);
    const [id, patch] = updateMock.mock.calls[0];
    expect(id).toBe('svc-a');
    expect(patch).toStrictEqual({
      routes: [
        { id: 'r1', method: 'GET', path: '/api/users', enabled: true, status_code: 200, priority: 1, has_fixtures: false, tags: [], response_body: '[]' },
        expect.objectContaining({ method: 'POST', path: '/api/users', enabled: true, status_code: 201, response_body: '{"created":true}' }),
      ],
    });
    // The list shows what the server stored, not what was typed.
    expect(result.current.services[0].routes.map((r) => [r.id, r.statusCode, r.responseBody])).toEqual([
      ['r1', 200, '[]'],
      ['r2', 201, '{"created":true}'],
    ]);
    expect(saved).toMatchObject({ id: 'r2', method: 'POST', statusCode: 201, responseBody: '{"created":true}' });
    expect(result.current.filteredRoutes).toHaveLength(2);
  });

  it('addRoute saves a route without a body as one without a body', async () => {
    listMock.mockResolvedValue([cloudService({ id: 'svc-a', routes: [] })]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });
    updateMock.mockResolvedValueOnce(cloudService({ id: 'svc-a', routes: [{ id: 'r1', method: 'GET', path: '/health', status_code: 204 }] }));

    await act(async () => {
      await result.current.addRoute('svc-a', { method: 'GET', path: '/health', statusCode: 204 });
    });

    const [, patch] = updateMock.mock.calls[0];
    const [route] = (patch as { routes: unknown[] }).routes;
    expect(route).toStrictEqual({
      method: 'GET', path: '/health', enabled: true, status_code: 204, priority: 1, has_fixtures: false, tags: [],
      id: expect.any(String),
    });
  });

  it('addRoute leaves the routes as they were and reports why when the save fails', async () => {
    listMock.mockResolvedValue([
      cloudService({ id: 'svc-a', routes: [{ id: 'r1', method: 'GET', path: '/api/users', enabled: true, tags: [] }] }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });
    updateMock.mockRejectedValueOnce(new Error('network'));

    await act(async () => {
      await expect(
        result.current.addRoute('svc-a', { method: 'POST', path: '/api/users', statusCode: 201, responseBody: '{}' }),
      ).rejects.toThrow('network');
    });

    expect(result.current.services[0].routes.map((r) => r.path)).toEqual(['/api/users']);
    expect(result.current.filteredRoutes).toHaveLength(1);
    expect(result.current.mutationError).toBe('network');
  });

  it('addRoute writes nothing for a service that is not on screen', async () => {
    listMock.mockResolvedValue([cloudService({ id: 'svc-a', routes: [] })]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    await act(async () => {
      await expect(
        result.current.addRoute('svc-other', { method: 'GET', path: '/health', statusCode: 200 }),
      ).rejects.toThrow('Service not found');
    });

    expect(updateMock).not.toHaveBeenCalled();
  });

  it('updateServiceDetails forwards explicit null to unassign workspace', async () => {
    listMock.mockResolvedValue([
      cloudService({ id: 'svc-a', workspace_id: 'ws-1' }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    updateMock.mockResolvedValueOnce(
      cloudService({ id: 'svc-a', workspace_id: null })
    );
    await act(async () => {
      await result.current.updateServiceDetails('svc-a', { workspace_id: null });
    });

    expect(updateMock).toHaveBeenCalledWith(
      'svc-a',
      expect.objectContaining({ workspace_id: null })
    );
    expect(result.current.services[0].workspace_id).toBeNull();
  });

  it('updateServiceDetails omits workspace_id when undefined', async () => {
    listMock.mockResolvedValue([
      cloudService({ id: 'svc-a', workspace_id: 'ws-1' }),
    ]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    updateMock.mockResolvedValueOnce(
      cloudService({ id: 'svc-a', workspace_id: 'ws-1', name: 'Renamed' })
    );
    await act(async () => {
      await result.current.updateServiceDetails('svc-a', { name: 'Renamed' });
    });

    const [, patch] = updateMock.mock.calls[0];
    expect(patch).not.toHaveProperty('workspace_id');
  });

  it('refetches after workspace reassign so filtered view is not stale', async () => {
    // Regression: before the fix, updateServiceDetails patched the in-memory
    // service but never refetched. The UI kept showing a service that the
    // server had already moved to a different workspace.
    const initial = cloudService({ id: 'svc-a', workspace_id: 'ws-1' });
    const afterUnassign = cloudService({ id: 'svc-a', workspace_id: null });

    // First fetch (from setWorkspaceFilter): scoped to ws-1, returns the svc.
    // Second fetch (triggered by updateServiceDetails): scoped to ws-1, empty.
    listMock
      .mockResolvedValueOnce([initial])
      .mockResolvedValueOnce([]);

    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.setWorkspaceFilter('ws-1');
    });
    expect(result.current.services).toHaveLength(1);

    updateMock.mockResolvedValueOnce(afterUnassign);
    await act(async () => {
      await result.current.updateServiceDetails('svc-a', { workspace_id: null });
    });

    // Two list() calls total — one from setWorkspaceFilter, one from the
    // refetch triggered by the workspace reassign.
    expect(listMock).toHaveBeenCalledTimes(2);
    expect(listMock).toHaveBeenLastCalledWith({ workspaceId: 'ws-1' });
    // And the filtered view reflects the server's post-move state.
    expect(result.current.services).toHaveLength(0);
  });

  it('updateService optimistically applies then reconciles with server response', async () => {
    listMock.mockResolvedValue([cloudService({ id: 'svc-a', enabled: true })]);
    const { result } = renderHook(() => useServiceStore());
    await act(async () => {
      await result.current.fetchServices();
    });

    updateMock.mockResolvedValueOnce(
      cloudService({ id: 'svc-a', enabled: false })
    );
    await act(async () => {
      await result.current.updateService('svc-a', { enabled: false });
    });

    expect(updateMock).toHaveBeenCalledWith(
      'svc-a',
      expect.objectContaining({ enabled: false })
    );
    expect(result.current.services[0].enabled).toBe(false);
  });
});
