import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';

const fetchMock = vi.hoisted(() => vi.fn());
vi.mock('../../../utils/apiClient', () => ({ authenticatedFetch: fetchMock }));
vi.mock('../../../utils/cloudMode', () => ({ isCloudMode: () => true }));

import { useLogRetentionDays } from '../useLogsApi';

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

function subscription(limits: Record<string, unknown>, status = 200) {
  fetchMock.mockResolvedValueOnce(new Response(JSON.stringify({ plan: 'free', limits }), { status }));
}

describe('useLogRetentionDays', () => {
  it("reads the plan's log retention window from the subscription", async () => {
    subscription({ log_retention_days: 7 });
    const { result } = renderHook(() => useLogRetentionDays(), { wrapper });
    await waitFor(() => expect(result.current).toBe(7));
    expect(fetchMock).toHaveBeenCalledWith('/api/v1/billing/subscription');
  });

  it.each([
    ['the plan has no window', {}, 200],
    ['the subscription request fails', { log_retention_days: 1 }, 500],
  ])('is unknown when %s', async (_case, limits, status) => {
    fetchMock.mockReset();
    subscription(limits, status);
    const { result } = renderHook(() => useLogRetentionDays(), { wrapper });
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(result.current).toBeUndefined();
  });
});
