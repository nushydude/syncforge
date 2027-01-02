import { createStore } from "../../lib/createStore";
import type { ConflictPolicy, FolderPair, SyncMode } from "../../types";
import { defaultFilters } from "../../types";
import {
  emptyPairPreview,
  pruneIdlePreviews,
  type PairPreviewState,
} from "../pairPreviewHelpers";
import { getAppSettings } from "../settingsStore";

export interface PairsStoreState {
  pairs: FolderPair[];
  /** Most recent completed sync timestamp per pair, loaded from history. */
  lastSyncedAtByPair: Record<string, number>;
  selectedId: string | null;
  editing: FolderPair | null;
  editorOpen: boolean;
  loading: boolean;
  saving: boolean;
  loadError: string | null;
  error: string | null;
  validationErrors: string[];
  /** Keyed by pair id; a pair's preview survives switching to another pair. */
  previews: Record<string, PairPreviewState>;
  watchWarning: string | null;
  scheduleError: string | null;
  scheduleDescription: string | null;
}

const defaultConflictPolicy: ConflictPolicy = "newerWins";
const defaultMode: SyncMode = "synchronize";

export function emptyPair(): FolderPair {
  const settings = getAppSettings();
  return {
    id: "",
    name: "",
    leftPath: "",
    rightPath: "",
    mode: defaultMode,
    filters: defaultFilters(),
    conflictPolicy: settings.defaultConflictPolicy ?? defaultConflictPolicy,
    enabled: true,
    watchEnabled: false,
    continueOnError: true,
    scheduleEnabled: false,
    scheduleCron: null,
    createdAt: 0,
    updatedAt: 0,
  };
}

export function emptyPairsState(): PairsStoreState {
  return {
    pairs: [],
    lastSyncedAtByPair: {},
    selectedId: null,
    editing: null,
    editorOpen: false,
    loading: false,
    saving: false,
    loadError: null,
    error: null,
    validationErrors: [],
    previews: {},
    watchWarning: null,
    scheduleError: null,
    scheduleDescription: null,
  };
}

export const pairsStore = createStore<PairsStoreState>(emptyPairsState());

/** Monotonic token per pair — stale preview responses are ignored when it changes. */
export const previewRequestIds = new Map<string, number>();
export const pairEditRevisions = new Map<string, number>();
let previewAccessOrder: string[] = [];

export function touchPreviewOrder(pairId: string): void {
  previewAccessOrder = [
    ...previewAccessOrder.filter((id) => id !== pairId),
    pairId,
  ];
}

export function removePreviewOrder(pairId: string): void {
  previewAccessOrder = previewAccessOrder.filter((id) => id !== pairId);
}

export function resetPreviewAccessOrder(): void {
  previewAccessOrder = [];
}

export function getPairEditRevision(pairId: string): number {
  return pairEditRevisions.get(pairId) ?? 0;
}

export function bumpPreviewRequest(pairId: string): number {
  const next = (previewRequestIds.get(pairId) ?? 0) + 1;
  previewRequestIds.set(pairId, next);
  return next;
}

export function setPreview(
  pairId: string,
  patch: Partial<PairPreviewState>,
): void {
  const state = pairsStore.getState();
  const current = state.previews[pairId] ?? emptyPairPreview;
  let previews: Record<string, PairPreviewState> = {
    ...state.previews,
    [pairId]: { ...current, ...patch },
  };
  if (patch.plan !== undefined && patch.plan !== null) {
    touchPreviewOrder(pairId);
    const pruned = pruneIdlePreviews(
      previews,
      previewAccessOrder,
      state.selectedId,
      (evictedId) => bumpPreviewRequest(evictedId),
    );
    previews = pruned.previews;
    previewAccessOrder = pruned.accessOrder;
  }
  pairsStore.patchState({ previews });
}
