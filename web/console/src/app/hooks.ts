import { useQuery } from '@tanstack/react-query';
import { apiFetch, callTool } from '../api/client';
import type { EffectiveAccess, SpaceItem, SpaceSummary, BranchesResponse } from '../api/types';
import { useAuthStore } from '../auth/store';

export function useSpaces() {
  const token = useAuthStore((s) => s.token);
  return useQuery({
    queryKey: ['spaces', token],
    enabled: Boolean(token),
    queryFn: ({ signal }) => apiFetch<{ spaces: SpaceItem[] }>('/v1/spaces', { signal }),
  });
}

export function useSpaceInfo(spaceId?: string): SpaceItem | undefined {
  const spaces = useSpaces();
  return spaces.data?.spaces.find((s) => s.space_id === spaceId);
}

export function useSpaceAccess(spaceId?: string) {
  const token = useAuthStore((s) => s.token);
  return useQuery({
    queryKey: ['space-effective-access', token, spaceId],
    enabled: Boolean(token && spaceId),
    staleTime: 30_000,
    queryFn: ({ signal }) =>
      callTool<{ kind: string; records: EffectiveAccess[] }>(
        'memtrace_inspect',
        { kind: 'effective_access', space_id: spaceId },
        { signal },
      ),
    select: (res) => res.records?.[0],
  });
}

export function useSpaceSummary(spaceId?: string, branchId?: string) {
  const token = useAuthStore((s) => s.token);
  return useQuery({
    queryKey: ['space-summary', token, spaceId, branchId ?? 'default'],
    enabled: Boolean(token && spaceId),
    staleTime: 10_000,
    queryFn: ({ signal }) =>
      apiFetch<SpaceSummary>(`/v1/spaces/${spaceId}/summary${branchId ? `?branch_id=${encodeURIComponent(branchId)}` : ''}`, { signal }),
  });
}

export function useBranches(spaceId?: string) {
  const token = useAuthStore((s) => s.token);
  return useQuery({
    queryKey: ['space-branches', token, spaceId],
    enabled: Boolean(token && spaceId),
    staleTime: 15_000,
    queryFn: ({ signal }) => apiFetch<BranchesResponse>(`/v1/spaces/${spaceId}/branches`, { signal }),
  });
}
