import * as dialogApi from "../api/dialog";
import * as pairsApi from "../api/pairs";
import { getErrorMessage } from "../lib/errorMessage";
import { validatePairForm } from "../lib/pairValidation";
import {
  describeCronExpression,
  validateCronExpression,
} from "../lib/scheduleParsing";
import type { FolderPair } from "../types";
import {
  emptyPairPreview,
  isPreviewRefreshRequired,
  type PairPreviewState,
} from "./pairPreviewHelpers";
import {
  clearPairPreview,
  getPairPreview,
  isPreviewLoadingForPair,
  markPreviewQueued,
  markPreviewReviewed,
  previewPairById,
  requireFreshPreview,
  resetScanProgressSubscription,
  setPreviewError,
} from "./pairs/previews";
import {
  emptyPair,
  emptyPairsState,
  getPairEditRevision,
  pairEditRevisions,
  pairsStore,
  previewRequestIds,
  removePreviewOrder,
  resetPreviewAccessOrder,
  touchPreviewOrder,
  type PairsStoreState,
} from "./pairs/state";

export {
  clearPairPreview,
  emptyPairPreview,
  getPairEditRevision,
  getPairPreview,
  isPreviewLoadingForPair,
  isPreviewRefreshRequired,
  markPreviewQueued,
  markPreviewReviewed,
  previewPairById,
  requireFreshPreview,
  setPreviewError,
  type PairPreviewState,
  type PairsStoreState,
};

const WATCH_INACTIVE_MSG =
  "Auto-sync watch is saved but inactive until both folder paths exist on disk.";
const PATH_EXISTS_DEBOUNCE_MS = 300;
let watchWarningTimer: ReturnType<typeof setTimeout> | null = null;
let watchWarningRequestId = 0;

export const getPairsState = pairsStore.getState;
export const subscribePairs = pairsStore.subscribe;

function refreshScheduleDescription(pair: FolderPair | null): void {
  if (!pair?.scheduleEnabled || !pair.scheduleCron?.trim()) {
    pairsStore.patchState({ scheduleDescription: null, scheduleError: null });
    pairsStore.emit();
    return;
  }

  const validation = validateCronExpression(pair.scheduleCron);
  pairsStore.patchState({
    scheduleError: validation.valid
      ? null
      : (validation.error ?? "Invalid cron expression"),
    scheduleDescription: validation.valid
      ? describeCronExpression(pair.scheduleCron)
      : null,
  });
  pairsStore.emit();
}

function refreshWatchWarning(pair: FolderPair | null): void {
  if (watchWarningTimer) {
    clearTimeout(watchWarningTimer);
    watchWarningTimer = null;
  }

  if (!pair?.watchEnabled || !pair.enabled) {
    watchWarningRequestId++;
    pairsStore.patchState({ watchWarning: null });
    pairsStore.emit();
    return;
  }

  const left = pair.leftPath.trim();
  const right = pair.rightPath.trim();
  if (!left || !right) {
    watchWarningRequestId++;
    pairsStore.patchState({ watchWarning: WATCH_INACTIVE_MSG });
    pairsStore.emit();
    return;
  }

  const requestId = ++watchWarningRequestId;
  watchWarningTimer = setTimeout(() => {
    watchWarningTimer = null;
    void (async () => {
      try {
        if (requestId !== watchWarningRequestId) {
          return;
        }
        const [leftExists, rightExists] = await Promise.all([
          dialogApi.pathExists(left),
          dialogApi.pathExists(right),
        ]);
        if (requestId !== watchWarningRequestId) {
          return;
        }
        pairsStore.patchState({
          watchWarning: leftExists && rightExists ? null : WATCH_INACTIVE_MSG,
        });
        pairsStore.emit();
      } catch {
        // Ignore transient path-check errors while typing in the editor.
      }
    })();
  }, PATH_EXISTS_DEBOUNCE_MS);
}

export async function loadPairs(): Promise<void> {
  pairsStore.patchState({ loading: true, loadError: null, error: null });
  pairsStore.emit();
  try {
    const [pairsResult, lastSyncedResult] = await Promise.allSettled([
      pairsApi.listPairs(),
      pairsApi.getLastSyncedAtByPair(),
    ]);
    if (pairsResult.status === "rejected") {
      throw pairsResult.reason;
    }
    const pairs = pairsResult.value;
    const currentSelected = pairsStore.getState().selectedId;
    pairsStore.patchState({
      pairs,
      lastSyncedAtByPair:
        lastSyncedResult.status === "fulfilled" ? lastSyncedResult.value : {},
      loading: false,
      loadError: null,
      selectedId:
        currentSelected && pairs.some((p) => p.id === currentSelected)
          ? currentSelected
          : null,
    });
  } catch (e) {
    const message = getErrorMessage(e);
    pairsStore.patchState({
      loading: false,
      loadError: message,
      error: message,
    });
  }
  pairsStore.emit();
}

export function setLastSyncedAt(pairId: string, timestamp: number): void {
  const state = pairsStore.getState();
  if (state.lastSyncedAtByPair[pairId] === timestamp) {
    return;
  }
  pairsStore.patchState({
    lastSyncedAtByPair: {
      ...state.lastSyncedAtByPair,
      [pairId]: timestamp,
    },
  });
  pairsStore.emit();
}

export function selectPair(id: string): void {
  const state = pairsStore.getState();
  const pair = state.pairs.find((p) => p.id === id);
  if (!pair) {
    return;
  }
  if (state.previews[id]?.plan) {
    touchPreviewOrder(id);
  }
  const editing = { ...pair, filters: { ...pair.filters } };
  pairsStore.patchState({
    selectedId: id,
    editing,
    editorOpen: false,
    validationErrors: [],
    error: null,
    watchWarning: null,
    scheduleError: null,
    scheduleDescription: null,
  });
  pairsStore.emit();
  refreshWatchWarning(editing);
  refreshScheduleDescription(editing);
}

export function startNewPair(): void {
  pairsStore.patchState({
    selectedId: null,
    editing: emptyPair(),
    editorOpen: true,
    validationErrors: [],
    error: null,
    watchWarning: null,
    scheduleError: null,
    scheduleDescription: null,
  });
  pairsStore.emit();
}

export function beginEdit(): void {
  const state = pairsStore.getState();
  const pair = state.pairs.find((p) => p.id === state.selectedId);
  if (!pair) {
    return;
  }
  const editing = { ...pair, filters: { ...pair.filters } };
  pairsStore.patchState({
    editing,
    editorOpen: true,
    validationErrors: [],
    error: null,
  });
  pairsStore.emit();
  refreshWatchWarning(editing);
  refreshScheduleDescription(editing);
}

export function cancelEdit(): void {
  pairsStore.patchState({
    editing: null,
    editorOpen: false,
    validationErrors: [],
    error: null,
    watchWarning: null,
    scheduleError: null,
    scheduleDescription: null,
  });
  pairsStore.emit();
}

export function updateEditing(patch: Partial<FolderPair>): void {
  const previous = pairsStore.getState().editing;
  if (!previous) {
    return;
  }
  const editing = { ...previous, ...patch };
  pairsStore.patchState({ editing, validationErrors: [] });
  const preview = getPairPreview(editing.id);
  const editChanged = Object.keys(patch).some(
    (key) =>
      previous[key as keyof FolderPair] !== editing[key as keyof FolderPair],
  );
  if (editing.id && editChanged) {
    pairEditRevisions.set(editing.id, getPairEditRevision(editing.id) + 1);
  }
  if (
    editing.id &&
    editChanged &&
    (preview.plan || preview.loading || preview.queued)
  ) {
    requireFreshPreview(
      editing.id,
      "Preview needs refreshing: the pair changed. Review a new preview before syncing.",
    );
  } else {
    pairsStore.emit();
  }
  if (
    "watchEnabled" in patch ||
    "enabled" in patch ||
    "leftPath" in patch ||
    "rightPath" in patch
  ) {
    refreshWatchWarning(editing);
  }
  if ("scheduleEnabled" in patch || "scheduleCron" in patch) {
    refreshScheduleDescription(editing);
  }
}

export async function pickFolderForSide(
  side: "leftPath" | "rightPath",
): Promise<void> {
  if (!pairsStore.getState().editing) {
    return;
  }
  try {
    const path = await dialogApi.pickFolder();
    if (path) {
      updateEditing({ [side]: path });
    }
  } catch (e) {
    pairsStore.patchState({ error: getErrorMessage(e) });
    pairsStore.emit();
  }
}

async function validateEditing(editing: FolderPair): Promise<boolean> {
  const { name, leftPath, rightPath } = editing;
  const [leftExists, rightExists, pathsEqual] = await Promise.all([
    leftPath.trim() ? dialogApi.pathExists(leftPath) : Promise.resolve(false),
    rightPath.trim() ? dialogApi.pathExists(rightPath) : Promise.resolve(false),
    leftPath.trim() && rightPath.trim()
      ? dialogApi.pathsEqual(leftPath, rightPath)
      : Promise.resolve(false),
  ]);
  const validationErrors = validatePairForm(
    { name, leftPath, rightPath },
    { leftExists, rightExists, pathsEqual },
  );

  if (editing.scheduleEnabled) {
    const cron = editing.scheduleCron?.trim() ?? "";
    const cronValidation = validateCronExpression(cron);
    if (!cronValidation.valid) {
      validationErrors.push(
        cronValidation.error ?? "Invalid schedule cron expression",
      );
    }
  }

  pairsStore.patchState({ validationErrors });
  pairsStore.emit();
  return validationErrors.length === 0;
}

export async function saveEditing(): Promise<boolean> {
  const editing = pairsStore.getState().editing;
  if (!editing) {
    return false;
  }
  pairsStore.patchState({ saving: true, error: null });
  pairsStore.emit();

  try {
    const valid = await validateEditing(editing);
    if (!valid || pairsStore.getState().editing !== editing) {
      pairsStore.patchState({ saving: false });
      pairsStore.emit();
      return false;
    }

    const payload: FolderPair = {
      ...editing,
      scheduleCron: editing.scheduleEnabled
        ? (editing.scheduleCron?.trim() ?? null)
        : null,
    };
    const saved = await pairsApi.savePair(payload);
    const currentPairs = pairsStore.getState().pairs;
    const exists = currentPairs.some((p) => p.id === saved.id);
    const pairs = exists
      ? currentPairs.map((p) => (p.id === saved.id ? saved : p))
      : [...currentPairs, saved];
    const nextEditing = { ...saved, filters: { ...saved.filters } };
    pairsStore.patchState({
      pairs,
      selectedId: saved.id,
      editing: nextEditing,
      editorOpen: false,
      saving: false,
      validationErrors: [],
    });
    // Config changes invalidate the stored plan's fingerprint on the backend.
    clearPairPreview(saved.id);
    pairsStore.emit();
    refreshWatchWarning(nextEditing);
    refreshScheduleDescription(nextEditing);
    return true;
  } catch (e) {
    pairsStore.patchState({ saving: false, error: getErrorMessage(e) });
    pairsStore.emit();
    return false;
  }
}

export async function deleteSelected(): Promise<boolean> {
  const state = pairsStore.getState();
  const id = state.selectedId ?? state.editing?.id;
  if (!id) {
    return false;
  }
  pairsStore.patchState({ saving: true, error: null });
  pairsStore.emit();
  try {
    await pairsApi.deletePair(id);
    const latest = pairsStore.getState();
    const pairs = latest.pairs.filter((p) => p.id !== id);
    const previews = { ...latest.previews };
    delete previews[id];
    removePreviewOrder(id);
    previewRequestIds.delete(id);
    pairEditRevisions.delete(id);
    const lastSyncedAtByPair = { ...latest.lastSyncedAtByPair };
    delete lastSyncedAtByPair[id];
    pairsStore.patchState({
      pairs,
      previews,
      lastSyncedAtByPair,
      selectedId: null,
      editing: null,
      editorOpen: false,
      saving: false,
      validationErrors: [],
    });
    pairsStore.emit();
    return true;
  } catch (e) {
    pairsStore.patchState({ saving: false, error: getErrorMessage(e) });
    pairsStore.emit();
    return false;
  }
}

/** Test helper — reset module state between Vitest cases. */
export function resetPairsStoreForTests(): void {
  resetScanProgressSubscription();
  previewRequestIds.clear();
  pairEditRevisions.clear();
  resetPreviewAccessOrder();
  watchWarningRequestId = 0;
  if (watchWarningTimer) {
    clearTimeout(watchWarningTimer);
    watchWarningTimer = null;
  }
  pairsStore.setState(emptyPairsState());
  pairsStore.emit();
}
