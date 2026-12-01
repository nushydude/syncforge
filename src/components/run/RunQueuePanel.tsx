import { useRunStore } from "../../hooks/useRunStore";
import {
  cancelPairPreview,
  cancelPairRun,
  clearRunQueue,
  getPairRun,
  isQueueActive,
  type RunStoreState,
} from "../../store/runStore";
import { useCallback } from "react";
import { usePairsStore } from "../../hooks/usePairsStore";
import {
  emptyPairPreview,
  selectPair,
  type PairPreviewState,
  type PairsStoreState,
} from "../../store/pairsStore";

const selectQueue = (s: RunStoreState) => {
  const active = getPairRun(s, s.activePairId);
  return {
    activePairId: s.activePairId,
    activePairName: s.activePairName ?? active?.pairName ?? s.activePairId,
    activeKind: s.activeKind,
    queue: s.queue,
    activeStatus: active?.status,
    activePhase: active?.progress?.phase,
    activeCurrent: active?.progress?.current ?? 0,
    activeTotal: active?.progress?.total ?? 0,
    pendingConflictPlanId: s.pendingConflicts?.planId ?? null,
    isActive: isQueueActive(s),
  };
};

type QueueSlice = ReturnType<typeof selectQueue>;

const SCAN_PHASE_LABEL: Record<string, string> = {
  left: "Scanning left",
  right: "Scanning right",
  comparing: "Comparing contents",
  "hashing left": "Hashing left",
  "hashing right": "Hashing right",
};

function scanLabel(preview: PairPreviewState): string {
  const phase = SCAN_PHASE_LABEL[preview.scanSide ?? ""] ?? "Scanning";
  return preview.scannedEntries > 0
    ? `${phase} · ${preview.scannedEntries.toLocaleString()}`
    : `${phase}…`;
}

function activeLabel(slice: QueueSlice, preview: PairPreviewState): string {
  if (slice.activeKind === "preview") {
    return scanLabel(preview);
  }
  if (slice.activeStatus === "awaitingInput") {
    return "Needs conflict choices";
  }
  if (slice.activePhase === "scanning") {
    return "Scanning…";
  }
  if (slice.activeTotal > 0) {
    const percent = Math.min(
      100,
      Math.round((slice.activeCurrent / slice.activeTotal) * 100),
    );
    return `Syncing ${percent}%`;
  }
  return "Syncing…";
}

/**
 * The shared work queue. Scans and syncs both walk the disk, so they run one at
 * a time in the order they were requested.
 */
export function RunQueuePanel({
  onResolveConflict,
}: {
  onResolveConflict: (planId: string) => void;
}) {
  const runState = useRunStore(selectQueue);
  const activePreview = usePairsStore(
    useCallback(
      (s: PairsStoreState) =>
        (runState.activeKind === "preview" && runState.activePairId
          ? s.previews[runState.activePairId]
          : undefined) ?? emptyPairPreview,
      [runState.activeKind, runState.activePairId],
    ),
  );
  const activePairName = runState.activePairName;
  const queued = runState.queue;

  if (!runState.isActive) {
    return null;
  }

  return (
    <section className="run-queue" aria-label="Work queue">
      <header className="run-queue-header">
        <h2>
          Work queue
          <span className="run-queue-count">
            {queued.length === 0
              ? "1 running"
              : `1 running · ${queued.length} waiting`}
          </span>
        </h2>
        {queued.length > 0 && (
          <button type="button" onClick={clearRunQueue}>
            Clear waiting
          </button>
        )}
      </header>

      <ol className="run-queue-items">
        {runState.activePairId && (
          <li className="run-queue-item run-queue-item-active">
            <span className={`run-queue-kind kind-${runState.activeKind}`}>
              {runState.activeKind === "preview" ? "Scan" : "Sync"}
            </span>
            <button
              type="button"
              className="run-queue-name"
              onClick={() => selectPair(runState.activePairId!)}
            >
              {activePairName}
            </button>
            <span className="run-queue-status">
              {activeLabel(runState, activePreview)}
            </span>
            {runState.pendingConflictPlanId && (
              <button
                type="button"
                className="btn-primary"
                onClick={() => {
                  if (runState.pendingConflictPlanId) {
                    onResolveConflict(runState.pendingConflictPlanId);
                  }
                }}
              >
                Resolve
              </button>
            )}
            <button
              type="button"
              className="btn-danger"
              onClick={() =>
                runState.activeKind === "preview"
                  ? void cancelPairPreview(runState.activePairId!)
                  : void cancelPairRun(runState.activePairId!)
              }
            >
              Cancel
            </button>
          </li>
        )}
        {queued.map((job, index) => (
          <li key={`${job.kind}:${job.pairId}`} className="run-queue-item">
            <span className={`run-queue-kind kind-${job.kind}`}>
              {job.kind === "preview" ? "Scan" : "Sync"}
            </span>
            <button
              type="button"
              className="run-queue-name"
              onClick={() => selectPair(job.pairId)}
            >
              {job.pairName}
            </button>
            <span className="run-queue-status">Waiting ({index + 1})</span>
            <button
              type="button"
              onClick={() =>
                job.kind === "preview"
                  ? void cancelPairPreview(job.pairId)
                  : void cancelPairRun(job.pairId)
              }
            >
              Cancel
            </button>
          </li>
        ))}
      </ol>
    </section>
  );
}
