import { create } from 'zustand';
import type { ContextOutput, RecallOutput, TraceData } from '../api/types';
import type { LabParams } from '../lib/labCore';

export interface LabFrame {
  id: string;
  label: string;
  createdAt: number;
  durationMs: number;
  mode: 'context' | 'recall';
  params: LabParams;
  context?: ContextOutput;
  recall?: RecallOutput;
  trace?: TraceData | null;
  traceError?: string | null;
  error?: string;
}

interface LabStoreState {
  framesBySpace: Record<string, LabFrame[]>;
  activeBySpace: Record<string, string | undefined>;
  seq: number;
  addFrame: (spaceId: string, frame: Omit<LabFrame, 'label'>) => LabFrame;
  clearFrames: (spaceId: string) => void;
  setActive: (spaceId: string, frameId: string) => void;
}

export const useLabStore = create<LabStoreState>((set) => ({
  framesBySpace: {},
  activeBySpace: {},
  seq: 0,
  addFrame: (spaceId, frame) => {
    let created!: LabFrame;
    set((s) => {
      const nextSeq = s.seq + 1;
      created = { ...frame, label: `F${nextSeq}` };
      const prev = s.framesBySpace[spaceId] ?? [];
      const nextList = [...prev, created].slice(-12);
      return {
        seq: nextSeq,
        framesBySpace: { ...s.framesBySpace, [spaceId]: nextList },
        activeBySpace: { ...s.activeBySpace, [spaceId]: created.id },
      };
    });
    return created;
  },
  clearFrames: (spaceId) =>
    set((s) => ({
      framesBySpace: { ...s.framesBySpace, [spaceId]: [] },
      activeBySpace: { ...s.activeBySpace, [spaceId]: undefined },
    })),
  setActive: (spaceId, frameId) => set((s) => ({ activeBySpace: { ...s.activeBySpace, [spaceId]: frameId } })),
}));
