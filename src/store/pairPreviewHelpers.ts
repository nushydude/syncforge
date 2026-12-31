import type { PreviewSummary } from "../types";

/** Scan/preview result for a single pair — kept per pair so views stay independent. */
export interface PairPreviewState {
  plan: PreviewSummary | null;
  reviewRequired?: boolean;
  /** Waiting in the shared work queue, not scanning yet. */
  queued: boolean;
  loading: boolean;
  error: string | null;
  /** Epoch ms the scan started — kept in the store so the timer survives
   * navigating away and back, which would reset component-local state. */
  startedAt: number | null;
  /** Live heartbeat from the backend walk. */
  scannedEntries: number;
  scanSide: string | null;
  scanPath: string | null;
}

/** Stable identity so selectors comparing snapshots stay referentially equal. */
export const emptyPairPreview: PairPreviewState = {
  plan: null,
  queued: false,
  loading: false,
  error: null,
  startedAt: null,
  scannedEntries: 0,
  scanSide: null,
  scanPath: null,
};

export const MAX_RETAINED_PREVIEWS = 4;

export function isPreviewRefreshRequired(message?: string | null): boolean {
  return !!(
    message?.startsWith("Preview needs refreshing:") ||
    message?.includes("preview plan expired or not found") ||
    message?.includes("preview plan no longer matches")
  );
}

export function isCancelledScan(message: string): boolean {
  return message.includes("cancelled");
}

export function pruneIdlePreviews(
  previews: Record<string, PairPreviewState>,
  accessOrder: string[],
  selectedId: string | null,
  onEvict: (pairId: string) => void,
): { previews: Record<string, PairPreviewState>; accessOrder: string[] } {
  const retainedCount = Object.values(previews).filter(
    (entry) => entry.plan !== null,
  ).length;
  if (retainedCount <= MAX_RETAINED_PREVIEWS) {
    return { previews, accessOrder };
  }
  const next = { ...previews };
  let remaining = retainedCount;
  for (const id of accessOrder) {
    if (remaining <= MAX_RETAINED_PREVIEWS) break;
    const entry = next[id];
    if (
      !entry ||
      entry.plan === null ||
      id === selectedId ||
      entry.loading ||
      entry.queued ||
      entry.reviewRequired
    ) {
      continue;
    }
    delete next[id];
    onEvict(id);
    remaining -= 1;
  }
  return {
    previews: next,
    accessOrder: accessOrder.filter((id) => id in next),
  };
}
