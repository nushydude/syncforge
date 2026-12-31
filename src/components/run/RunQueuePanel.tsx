import { useCallback, useMemo } from "react";
import { selectPairsList, usePairsStore } from "../../hooks/usePairsStore";
import { useRunStore } from "../../hooks/useRunStore";
import {
  emptyPairPreview,
  selectPair,
  type PairPreviewState,
  type PairsStoreState,
} from "../../store/pairsStore";
import {
  cancelBackgroundRun,
  cancelPairPreview,
  cancelPairRun,
  clearRunQueue,
  getPairRun,
  isQueueActive,
  type RunStoreState,
} from "../../store/runStore";
import type { SyncProgress } from "../../types";

const selectQueue = (s: RunStoreState) => {
  const active = getPairRun(s, s.activePairId);
  return {
    activePairId: s.activePairId,
    activePairName: s.activePairName ?? active?.pairName ?? s.activePairId,
    activeKind: s.activeKind,
    queue: s.queue,
    activeStatus: active?.status,
    activePhase: active?.progress?.phase,
    activeMessage: active?.progress?.message ?? null,
    activeCurrent: active?.progress?.current ?? 0,
    activeTotal: active?.progress?.total ?? 0,
    pendingConflictPlanId: s.pendingConflicts?.planId ?? null,
    isActive: isQueueActive(s),
    backendActivePairIds: s.backendActivePairIds,
    backendProgressByPair: s.backendProgressByPair,
  };
};

type QueueSlice = ReturnType<typeof selectQueue>;

const SCAN_PHASE_LABEL: Record<string, string> = {
  left: "Scanning left",
  right: "Scanning right",
  reconciling: "Checking folder names",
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

function scanningStatusLabel(message: string | null | undefined): string {
  return message && message !== "Scanning folders" ? message : "Scanning…";
}

function formatSyncProgressLabel(current: number, total: number): string {
  if (total > 0) {
    const percent = Math.min(100, Math.round((current / total) * 100));
    return `Syncing ${percent}%`;
  }
  return "Syncing…";
}

function activeLabel(slice: QueueSlice, preview: PairPreviewState): string {
  if (slice.activeKind === "preview") {
    return scanLabel(preview);
  }
  if (slice.activeStatus === "awaitingInput") {
    return "Needs conflict choices";
  }
  if (slice.activeStatus === "queued") {
    return "Waiting to retry…";
  }
  if (slice.activePhase === "scanning") {
    return scanningStatusLabel(slice.activeMessage);
  }
  return formatSyncProgressLabel(slice.activeCurrent, slice.activeTotal);
}

function backgroundLabel(progress: SyncProgress | null | undefined): string {
  if (progress?.phase === "scanning") {
    return scanningStatusLabel(progress.message);
  }
  return formatSyncProgressLabel(progress?.current ?? 0, progress?.total ?? 0);
}

/**
 * The shared work queue. Scans and syncs both walk the disk, so they run one at
 * a time in the order they were requested.
 */
export function RunQueuePanel({
  onResolveConflict,
  onSelectPair,
}: {
  onResolveConflict: (planId: string) => void;
  onSelectPair?: (pairId: string) => void;
}) {
  const handleSelectPair = onSelectPair ?? selectPair;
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
  const pairs = usePairsStore(selectPairsList);
  const pairNameById = useMemo(
    () => new Map(pairs.map((p) => [p.id, p.name])),
    [pairs],
  );
  const activePairName = runState.activePairName;
  const queued = runState.queue;
  const uiRunningPairId =
    runState.activeKind === "sync" &&
    runState.activePairId &&
    runState.activeStatus === "running"
      ? runState.activePairId
      : null;
  const backgroundActiveIds = useMemo(
    () =>
      uiRunningPairId
        ? runState.backendActivePairIds.filter((id) => id !== uiRunningPairId)
        : runState.backendActivePairIds,
    [runState.backendActivePairIds, uiRunningPairId],
  );
  const uiRunning =
    runState.activePairId !== null &&
    (runState.activeKind === "preview" || runState.activeStatus === "running");
  const runningCount = (uiRunning ? 1 : 0) + backgroundActiveIds.length;

  if (!runState.isActive && backgroundActiveIds.length === 0) {
    return null;
  }

  return (
    <section className="run-queue" aria-label="Work queue">
      <header className="run-queue-header">
        <h2>
          Work queue
          <span className="run-queue-count">
            {queued.length === 0
              ? `${runningCount} running`
              : `${runningCount} running · ${queued.length} waiting`}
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
              onClick={() => handleSelectPair(runState.activePairId!)}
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
        {backgroundActiveIds.map((pairId) => {
          const pairName = pairNameById.get(pairId) ?? pairId;
          const progress = runState.backendProgressByPair[pairId];
          return (
            <li
              key={`bg:${pairId}`}
              className="run-queue-item run-queue-item-active"
            >
              <span className="run-queue-kind kind-sync">Sync</span>
              <button
                type="button"
                className="run-queue-name"
                onClick={() => handleSelectPair(pairId)}
              >
                {pairName}
              </button>
              <span className="run-queue-status">
                {backgroundLabel(progress)}
              </span>
              <button
                type="button"
                className="btn-danger"
                onClick={() => void cancelBackgroundRun(pairId)}
              >
                Cancel
              </button>
            </li>
          );
        })}
        {queued.map((job, index) => (
          <li key={`${job.kind}:${job.pairId}`} className="run-queue-item">
            <span className={`run-queue-kind kind-${job.kind}`}>
              {job.kind === "preview" ? "Scan" : "Sync"}
            </span>
            <button
              type="button"
              className="run-queue-name"
              onClick={() => handleSelectPair(job.pairId)}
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
