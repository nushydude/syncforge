import * as previewApi from "../../api/preview";
import { getErrorMessage } from "../../lib/errorMessage";
import { createEventSubscription } from "../../lib/tauriEvents";
import type { FolderPair } from "../../types";
import {
  emptyPairPreview,
  isCancelledScan,
  type PairPreviewState,
} from "../pairPreviewHelpers";
import {
  bumpPreviewRequest,
  pairsStore,
  previewRequestIds,
  removePreviewOrder,
  setPreview,
} from "./state";

export function getPairPreview(
  pairId: string | null | undefined,
): PairPreviewState {
  if (!pairId) return emptyPairPreview;
  return pairsStore.getState().previews[pairId] ?? emptyPairPreview;
}

export function isPreviewLoadingForPair(
  pairId: string | null | undefined,
): boolean {
  return getPairPreview(pairId).loading;
}

/** Surfaces a preview-related failure against the pair it belongs to. */
export function setPreviewError(pairId: string, message: string): void {
  setPreview(pairId, { error: message });
  pairsStore.emit();
}

export function requireFreshPreview(pairId: string, message: string): void {
  bumpPreviewRequest(pairId);
  setPreview(pairId, {
    ...emptyPairPreview,
    reviewRequired: true,
    error: message,
  });
  pairsStore.emit();
}

export function markPreviewReviewed(pairId: string, planId: string): void {
  const current = getPairPreview(pairId);
  if (!current.reviewRequired || current.plan?.planId !== planId) return;
  setPreview(pairId, { reviewRequired: false });
  pairsStore.emit();
}

/** Drops a pair's cached plan — used once a run consumes the backend plan. */
export function clearPairPreview(pairId: string): void {
  const state = pairsStore.getState();
  if (!state.previews[pairId]) {
    return;
  }
  bumpPreviewRequest(pairId);
  const previews = { ...state.previews };
  delete previews[pairId];
  removePreviewOrder(pairId);
  pairsStore.patchState({ previews });
  pairsStore.emit();
}

/** Marks a pair as waiting in the shared work queue for its turn to scan. */
export function markPreviewQueued(pairId: string): void {
  bumpPreviewRequest(pairId);
  setPreview(pairId, {
    ...emptyPairPreview,
    queued: true,
    reviewRequired: getPairPreview(pairId).reviewRequired,
  });
  pairsStore.emit();
}

const scanProgressSub = createEventSubscription<{
  pairId: string;
  side: string;
  entries: number;
  path: string;
}>({
  event: "preview://scan-progress",
  rethrow: true,
  onEvent: ({ pairId, side, entries, path }) => {
    if (!pairsStore.getState().previews[pairId]?.loading) {
      return;
    }
    setPreview(pairId, {
      scannedEntries: entries,
      scanSide: side,
      scanPath: path || null,
    });
    pairsStore.emit();
  },
});

export function resetScanProgressSubscription(): void {
  scanProgressSub.reset();
}

/**
 * Scans one pair; the result is stored against that pair id only. Callers go
 * through the shared work queue rather than invoking this directly, so that only
 * one scan walks the disk at a time.
 */
export async function previewPairById(pair: FolderPair): Promise<void> {
  if (!pair.id) {
    return;
  }
  const pairId = pair.id;
  const requestId = bumpPreviewRequest(pairId);
  const reviewRequired = getPairPreview(pairId).reviewRequired;
  setPreview(pairId, {
    ...emptyPairPreview,
    reviewRequired,
    loading: true,
    startedAt: Date.now(),
  });
  pairsStore.emit();

  try {
    await scanProgressSub.ensure();
    const plan = await previewApi.previewPair(pair);
    if (requestId !== previewRequestIds.get(pairId)) {
      return;
    }
    setPreview(pairId, {
      plan,
      reviewRequired:
        reviewRequired &&
        ((plan.actionCount ?? plan.actions.length) > 0 ||
          (plan.scanWarnings?.length ?? 0) > 0),
      loading: false,
      scanPath: null,
    });
  } catch (e) {
    if (requestId !== previewRequestIds.get(pairId)) {
      return;
    }
    const message = getErrorMessage(e);
    // A cancelled scan is a user action, not a failure to report.
    setPreview(pairId, {
      loading: false,
      error: isCancelledScan(message) ? null : message,
    });
  }
  pairsStore.emit();
}
