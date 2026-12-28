import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';

const fetchMock = vi.hoisted(() => vi.fn());
vi.mock('../../../utils/apiClient', () => ({ authenticatedFetch: fetchMock }));
vi.mock('../../../utils/cloudMode', () => ({ isCloudMode: () => true }));

import { useLogWindow } from '../useLogsApi';

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

function subscription(body: Record<string, unknown>, status = 200) {
  fetchMock.mockResolvedValueOnce(new Response(JSON.stringify({ plan: 'free', ...body }), { status }));
}

describe('useLogWindow', () => {
  it("reads the plan's log retention window and the counted requests from the subscription", async () => {
    subscription({
      usage: { requests: 37, requests_limit: 10000, storage_bytes: 0 },
      limits: { log_retention_days: 1 },
    });
    const { result } = renderHook(() => useLogWindow(), { wrapper });
    await waitFor(() => expect(result.current).toEqual({ retentionDays: 1, requestsCounted: 37 }));
    expect(fetchMock).toHaveBeenCalledWith('/api/v1/billing/subscription');
  });

  it('keeps the window when usage is missing', async () => {
    subscription({ limits: { log_retention_days: 7 } });
    const { result } = renderHook(() => useLogWindow(), { wrapper });
    await waitFor(() => expect(result.current).toEqual({ retentionDays: 7, requestsCounted: undefined }));
  });

  it.each([
    ['the plan has no window and no usage', { limits: {} }, 200],
    ['the subscription request fails', { limits: { log_retention_days: 1 }, usage: { requests: 3 } }, 500],
  ])('is unknown when %s', async (_case, body, status) => {
    fetchMock.mockReset();
    subscription(body, status);
    const { result } = renderHook(() => useLogWindow(), { wrapper });
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(result.current).toBeUndefined();
  });
});
