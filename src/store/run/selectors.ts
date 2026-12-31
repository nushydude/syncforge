import type {
  PairRunState,
  PairRunStatus,
  QueueJobKind,
  RunStoreState,
} from "./types";

export function getPairRun(
  runState: RunStoreState,
  pairId: string | null | undefined,
): PairRunState | null {
  if (!pairId) return null;
  return runState.runsByPair[pairId] ?? null;
}

/** True while a pair is queued, executing, or waiting on conflict choices. */
export function isPairBusy(
  runState: RunStoreState,
  pairId: string | null | undefined,
): boolean {
  const run = getPairRun(runState, pairId);
  return (
    run !== null &&
    (run.status === "queued" ||
      run.status === "running" ||
      run.status === "awaitingInput")
  );
}

/** True while anything is executing or waiting in the queue. */
export function isQueueActive(runState: RunStoreState): boolean {
  return runState.activePairId !== null || runState.queue.length > 0;
}

/**
 * True only while a pair is actually being scanned or synced. A queue parked on
 * a conflict prompt is not "executing" — it must not lock the user out of the
 * rest of the app while it waits for them.
 */
export function isRunExecuting(runState: RunStoreState): boolean {
  if (runState.activePairId === null) return false;
  if (runState.activeKind === "preview") return true;
  return getPairRun(runState, runState.activePairId)?.status === "running";
}

/** True when a scan for this pair is queued or running. */
export function isPreviewQueued(
  runState: RunStoreState,
  pairId: string | null | undefined,
): boolean {
  if (!pairId) return false;
  return (
    (runState.activePairId === pairId && runState.activeKind === "preview") ||
    runState.queue.some(
      (job) => job.pairId === pairId && job.kind === "preview",
    )
  );
}

/** Returns backend-active pair IDs not currently owned by an executing UI sync. */
export function getBackgroundActivePairIds(runState: RunStoreState): string[] {
  const uiRunningPairId =
    runState.activeKind === "sync" &&
    runState.activePairId &&
    runState.runsByPair[runState.activePairId]?.status === "running"
      ? runState.activePairId
      : null;
  return runState.backendActivePairIds.filter((id) => id !== uiRunningPairId);
}

/** True when a pair run record is in an active (non-settled) state. */
export function isRunStatusBusy(status: PairRunStatus | undefined): boolean {
  return (
    status === "queued" || status === "running" || status === "awaitingInput"
  );
}

/** Position of a pair's job in the waiting list, or -1 when not waiting. */
export function queuePosition(
  runState: RunStoreState,
  pairId: string | null | undefined,
  kind: QueueJobKind,
): number {
  if (!pairId) return -1;
  return runState.queue.findIndex(
    (job) => job.pairId === pairId && job.kind === kind,
  );
}
