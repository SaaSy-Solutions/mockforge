import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import { logsApi } from '../../services/api';
import { cloudLogsApi } from '../../services/api/cloudLogs';
import { isCloudMode } from '../../utils/cloudMode';
import { useWorkspaceStore } from '../../stores/useWorkspaceStore';
import { authenticatedFetch } from '../../utils/apiClient';
import { queryKeys } from './queryKeys';

/**
 * Logs hooks. Cloud mode dispatches to `cloudLogsApi` against the active
 * workspace; local mode hits `/__mockforge/logs` on the in-process server.
 */
export function useLogs(params?: {
  method?: string;
  path?: string;
  status?: number;
  limit?: number;
  refetchInterval?: number;
}) {
  const { refetchInterval, ...apiParams } = params || {};
  const cloudMode = isCloudMode();
  const workspaceId = useWorkspaceStore((s) => s.activeWorkspace?.id);
  return useQuery({
    queryKey: [...queryKeys.logs, cloudMode ? `cloud:${workspaceId ?? ''}` : 'local', apiParams],
    queryFn: () => {
      if (cloudMode) {
        if (!workspaceId) return Promise.resolve([]);
        return cloudLogsApi.getLogs(workspaceId, {
          method: apiParams.method,
          path: apiParams.path,
          status: apiParams.status != null ? String(apiParams.status) : undefined,
          limit: apiParams.limit,
        });
      }
      return logsApi.getLogs(apiParams);
    },
    staleTime: 5000, // Logs can change frequently
    refetchInterval: refetchInterval, // Optional auto-refetch interval
    enabled: cloudMode ? !!workspaceId : true,
  });
}

/** What the Logs page needs from the cloud subscription to explain its list. */
export interface LogWindow {
  /**
   * How many days the plan keeps request logs (`limits.log_retention_days`).
   * The registry prunes captured requests older than this.
   */
  retentionDays?: number;
  /**
   * Requests usage has counted for the org this billing period
   * (`usage.requests`), the number Dashboard and Billing show. Pruned
   * requests stay in it, so it can be well above what Logs lists.
   */
  requestsCounted?: number;
}

/**
 * The org's log retention window and its counted requests, from
 * GET /api/v1/billing/subscription, or `undefined` when unknown or in local
 * mode. Logs uses them so a short list next to a larger billed count reads
 * as a retention window, not as lost requests.
 */
export function useLogWindow(): LogWindow | undefined {
  const cloudMode = isCloudMode();
  const { data } = useQuery({
    queryKey: ['subscription', 'log-window'],
    queryFn: async (): Promise<LogWindow | null> => {
      const response = await authenticatedFetch('/api/v1/billing/subscription');
      if (!response.ok) return null;
      const body = (await response.json()) as {
        limits?: { log_retention_days?: unknown };
        usage?: { requests?: unknown };
      };
      const days = body?.limits?.log_retention_days;
      const requests = body?.usage?.requests;
      const window: LogWindow = {
        retentionDays: typeof days === 'number' && days > 0 ? days : undefined,
        requestsCounted: typeof requests === 'number' && requests >= 0 ? requests : undefined,
      };
      return window.retentionDays === undefined && window.requestsCounted === undefined
        ? null
        : window;
    },
    staleTime: 5 * 60_000,
    enabled: cloudMode,
  });
  return data ?? undefined;
}

export function useClearLogs() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: logsApi.clearLogs,
    onSuccess: () => {
      // Clear logs from cache
      queryClient.setQueryData(queryKeys.logs, []);
      queryClient.invalidateQueries({ queryKey: queryKeys.dashboard });
    },
  });
}
