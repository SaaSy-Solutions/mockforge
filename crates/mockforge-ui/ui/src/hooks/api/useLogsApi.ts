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

/**
 * How many days the cloud keeps request logs for the org's plan
 * (`limits.log_retention_days` on GET /api/v1/billing/subscription), or
 * `undefined` when it is unknown or in local mode. The registry prunes
 * captured requests older than this, while billing keeps counting them, so
 * the Logs page has to say the list stops there.
 */
export function useLogRetentionDays(): number | undefined {
  const cloudMode = isCloudMode();
  const { data } = useQuery({
    queryKey: ['subscription', 'log-retention-days'],
    queryFn: async (): Promise<number | null> => {
      const response = await authenticatedFetch('/api/v1/billing/subscription');
      if (!response.ok) return null;
      const body = (await response.json()) as { limits?: { log_retention_days?: unknown } };
      const days = body?.limits?.log_retention_days;
      return typeof days === 'number' && days > 0 ? days : null;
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
