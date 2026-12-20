import { logger } from '@/utils/logger';
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query';
import { fixturesApi, smokeTestsApi, importApi, filesApi } from '../../services/api';
import { queryKeys } from './queryKeys';
import { isCloudMode } from '../../utils/cloudMode';

/**
 * Files hooks
 */
export function useFileContent() {
  return useMutation({
    mutationFn: ({ path, type }: { path: string; type: string }) =>
      filesApi.getFileContent({ file_path: path, file_type: type }),
  });
}

export function useSaveFileContent() {
  return useMutation({
    mutationFn: ({ path, content }: { path: string; content: string }) =>
      filesApi.saveFileContent({ file_path: path, content }),
    onSuccess: () => {
      // Could invalidate file-related queries here if we had them
    },
  });
}

/**
 * Fixtures hooks
 */
export function useFixtures() {
  return useQuery({
    queryKey: queryKeys.fixtures,
    queryFn: async () => {
      try {
        const fixtures = await fixturesApi.getFixtures();
        return Array.isArray(fixtures) ? fixtures : [];
      } catch (error) {
        logger.error('[FIXTURES ERROR] Failed to fetch fixtures', error);
        throw error;
      }
    },
    retry: false,
    staleTime: 30000,
  });
}

export function useDeleteFixture() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: fixturesApi.deleteFixture,
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.fixtures });
      queryClient.invalidateQueries({ queryKey: queryKeys.dashboard });
    },
  });
}

export function useDeleteFixturesBulk() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: fixturesApi.deleteFixturesBulk,
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.fixtures });
      queryClient.invalidateQueries({ queryKey: queryKeys.dashboard });
    },
  });
}

export function useDownloadFixture() {
  return useMutation({
    mutationFn: fixturesApi.downloadFixture,
  });
}

export function useRenameFixture() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: ({ fixtureId, newName }: { fixtureId: string; newName: string }) =>
      fixturesApi.renameFixture(fixtureId, newName),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.fixtures });
      queryClient.invalidateQueries({ queryKey: ['fixtures-v2'] });
    },
  });
}

export function useMoveFixture() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: ({ fixtureId, newPath }: { fixtureId: string; newPath: string }) =>
      fixturesApi.moveFixture(fixtureId, newPath),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.fixtures });
      queryClient.invalidateQueries({ queryKey: ['fixtures-v2'] });
    },
  });
}

export function useCreateFixture() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: fixturesApi.createFixture,
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.fixtures });
      queryClient.invalidateQueries({ queryKey: ['fixtures-v2'] });
      queryClient.invalidateQueries({ queryKey: queryKeys.dashboard });
    },
  });
}

export function useUpdateFixture() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: ({
      fixtureId,
      payload,
    }: {
      fixtureId: string;
      payload: Parameters<typeof fixturesApi.updateFixture>[1];
    }) => fixturesApi.updateFixture(fixtureId, payload),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.fixtures });
      queryClient.invalidateQueries({ queryKey: ['fixtures-v2'] });
    },
  });
}

/**
 * Smoke tests hooks
 */
export function useSmokeTests() {
  return useQuery({
    queryKey: queryKeys.smokeTests,
    queryFn: smokeTestsApi.getSmokeTests,
    staleTime: 10000,
  });
}

export function useRunSmokeTests() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: smokeTestsApi.runSmokeTests,
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.smokeTests });
    },
  });
}

/**
 * Import hooks
 */
export function useImportPostman() {
  return useMutation({
    mutationFn: importApi.importPostman,
  });
}

export function useImportInsomnia() {
  return useMutation({
    mutationFn: importApi.importInsomnia,
  });
}

export function useImportCurl() {
  return useMutation({
    mutationFn: importApi.importCurl,
  });
}

export function useImportOpenApi() {
  return useMutation({
    mutationFn: importApi.importOpenApi,
  });
}

export function usePreviewImport() {
  return useMutation({
    mutationFn: importApi.previewImport,
  });
}

export function useImportHistory(workspaceId?: string) {
  const cloud = isCloudMode();
  return useQuery({
    queryKey: [...queryKeys.importHistory, cloud ? workspaceId ?? 'none' : 'local'],
    queryFn: () => {
      if (cloud) {
        if (!workspaceId) {
          throw new Error('Select an active workspace before reading cloud import history');
        }
        return importApi.getCloudImportHistory(workspaceId);
      }
      return importApi.getImportHistory();
    },
    enabled: !cloud || !!workspaceId,
    staleTime: 30000, // Import history doesn't change often
  });
}

export function useClearImportHistory() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: importApi.clearImportHistory,
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: queryKeys.importHistory });
    },
  });
}
