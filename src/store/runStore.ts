import * as previewApi from "../api/preview";
import * as runApi from "../api/run";
import { getErrorMessage } from "../lib/errorMessage";
import {
  clearPairPreview,
  getPairEditRevision,
  getPairPreview,
  isPreviewLoadingForPair,
  isPreviewRefreshRequired,
  markPreviewQueued,
  previewPairById,
  requireFreshPreview,
  setPreviewError,
} from "./pairsStore";
import type { FolderPair, RunPairOptions, RunReport } from "../types";
import { getAppSettings } from "./settingsStore";
import { requestConfirm } from "./dialogStore";
import {
  cancelConflictResolutionWithPump,
  confirmConflictResolutionWithRunner,
  loadConflictPage,
  refreshStaleConflictPreviewWithPump,
  resolveConflictsThenRun,
  setConflictResolution,
} from "./run/conflicts";
import {
  applyBackendActiveRuns,
  dismissWatchSkipped,
  ensureActiveSyncRunsListener,
  ensureProgressListener,
  ensureRunStoreListeners,
  ensureWatchHealthListener,
  ensureWatchSkippedListener,
  resetRunEventSubscriptions,
} from "./run/events";
import {
  getBackgroundActivePairIds,
  getPairRun,
  isPairBusy,
  isPreviewQueued,
  isQueueActive,
  isRunExecuting,
  isRunStatusBusy,
  queuePosition,
} from "./run/selectors";
import {
  abortRequested,
  activeRunIds,
  BUSY_RETRY_DELAY_MS,
  busyRequeues,
  clearActiveJob,
  consumeAbort,
  finishRun,
  MAX_BUSY_REQUEUES,
  patchRun,
  pendingPreRunScans,
  pendingStarts,
  queuedPairs,
  queuedSyncs,
  queueKey,
  resetRunInternalState,
  runStore,
  statusFromReport,
  verifyQueuedPairRevision,
} from "./run/state";
import type {
  PairRunState,
  PairRunStatus,
  PendingConflicts,
  QueuedJob,
  QueueJobKind,
  RunStoreState,
} from "./run/types";

export type {
  PairRunState,
  PairRunStatus,
  PendingConflicts,
  QueuedJob,
  QueueJobKind,
  RunStoreState,
};
export {
  dismissWatchSkipped,
  ensureActiveSyncRunsListener,
  ensureProgressListener,
  ensureRunStoreListeners,
  ensureWatchHealthListener,
  ensureWatchSkippedListener,
  getBackgroundActivePairIds,
  getPairRun,
  isPairBusy,
  isPreviewQueued,
  isQueueActive,
  isRunExecuting,
  isRunStatusBusy,
  loadConflictPage,
  queuePosition,
  setConflictResolution,
};

export const getRunState = runStore.getState;
export const subscribeRun = runStore.subscribe;

/** Backend error raised when watch/schedule already holds the pair's run slot. */
function isPairAlreadyRunningError(message: string): boolean {
  return message.includes("sync run already in progress");
}

async function executeRun(
  pair: FolderPair,
  options: RunPairOptions,
  pairEditRevision: number,
): Promise<RunReport | null> {
  if (abortRequested.has(pair.id)) {
    finishRun(pair.id, "cancelled");
    runStore.emit();
    return null;
  }
  activeRunIds.set(pair.id, null);
  patchRun(pair.id, {
    status: "running",
    startedAt: runStore.getState().runsByPair[pair.id]?.startedAt ?? Date.now(),
    progress: null,
    report: null,
    error: null,
  });
  runStore.emit();

  try {
    await ensureProgressListener();
    if (consumeAbort(pair.id)) {
      finishRun(pair.id, "cancelled");
      runStore.emit();
      return null;
    }
    if (options.intent.kind === "reviewed") {
      verifyQueuedPairRevision(pair.id, pairEditRevision);
    }
    const report = await runApi.runPair(pair, options);
    busyRequeues.delete(pair.id);
    const progress = runStore.getState().runsByPair[pair.id]?.progress ?? null;
    finishRun(pair.id, statusFromReport(report), {
      report,
      progress: progress ? { ...progress, report, phase: report.status } : null,
    });
    // The backend consumes a reused plan, so the cached preview is now stale.
    clearPairPreview(pair.id);
    runStore.emit();
    return report;
  } catch (e) {
    const message = getErrorMessage(e);
    // Watch or schedule beat us to this pair; wait our turn instead of failing.
    if (
      isPairAlreadyRunningError(message) &&
      requeueBusyPair(pair, options, pairEditRevision)
    ) {
      return null;
    }
    busyRequeues.delete(pair.id);
    finishRun(pair.id, "failed", {
      error: message,
      // Never keep progress adopted from another run in the failed record.
      progress: null,
    });
    if (options.intent.kind === "reviewed") {
      requireFreshPreview(
        pair.id,
        "Preview needs refreshing: review a new preview before syncing.",
      );
    } else {
      clearPairPreview(pair.id);
    }
    runStore.emit();
    return null;
  }
}

/** Sends a pair that lost its slot to a background run back to the queue. */
function requeueBusyPair(
  pair: FolderPair,
  options: RunPairOptions,
  pairEditRevision: number,
): boolean {
  const attempts = (busyRequeues.get(pair.id) ?? 0) + 1;
  if (attempts > MAX_BUSY_REQUEUES) {
    return false;
  }
  busyRequeues.set(pair.id, attempts);
  activeRunIds.delete(pair.id);
  queuedPairs.set(queueKey({ pairId: pair.id, kind: "sync" }), pair);
  queuedSyncs.set(pair.id, { options, pairEditRevision, choicesReady: true });
  patchRun(pair.id, {
    status: "queued",
    progress: null,
    error: "Waiting for an active sync of this pair to finish.",
  });
  runStore.patchState({
    queue: [
      ...runStore.getState().queue,
      { pairId: pair.id, pairName: pair.name, kind: "sync" },
    ],
  });
  clearActiveJob(pair.id);
  runStore.emit();
  return true;
}

/**
 * Starts the next queued pair when nothing is executing. Runs are sequential by
 * design — one pair at a time, in the order they were queued.
 */
function pumpQueue(): void {
  const state = runStore.getState();
  if (state.activePairId !== null || state.pendingConflicts) {
    return;
  }
  const [next, ...rest] = state.queue;
  if (!next) {
    return;
  }
  const nextId = next.pairId;
  const pair = queuedPairs.get(queueKey(next));
  runStore.patchState({
    queue: rest,
    activePairId: nextId,
    activePairName: next.pairName,
    activeKind: next.kind,
  });
  if (!pair) {
    if (next.kind === "sync") {
      finishRun(nextId, "failed", {
        error: "queued pair is no longer available",
      });
    } else {
      clearActiveJob(nextId);
    }
    runStore.emit();
    pumpQueue();
    return;
  }

  if (next.kind === "preview") {
    runStore.emit();
    void runQueuedPreview(pair).finally(() => {
      pumpQueue();
    });
    return;
  }

  pendingStarts.add(nextId);
  const queued = queuedSyncs.get(nextId);
  runStore.emit();

  // A pair bounced by a background sync gets a breather before trying again.
  const retryDelay = busyRequeues.has(nextId) ? BUSY_RETRY_DELAY_MS : 0;
  const started = (async () => {
    if (retryDelay > 0) {
      await new Promise((resolve) => setTimeout(resolve, retryDelay));
    }
    if (!queued) {
      finishRun(pair.id, "failed", {
        error: "queued sync settings are missing",
      });
      runStore.emit();
      return null;
    }
    return pair.conflictPolicy === "ask" && !queued.choicesReady
      ? await resolveConflictsThenRun(pair, queued, executeRun)
      : await executeRun(pair, queued.options, queued.pairEditRevision);
  })();
  void started.finally(() => {
    pumpQueue();
  });
}

function clearWaitingPreview(pairId: string): void {
  if (getPairPreview(pairId).reviewRequired) {
    requireFreshPreview(
      pairId,
      "Preview needs refreshing: review a new preview before syncing.",
    );
  } else {
    clearPairPreview(pairId);
  }
}

async function runQueuedPreview(pair: FolderPair): Promise<void> {
  queuedPairs.delete(queueKey({ pairId: pair.id, kind: "preview" }));
  try {
    if (getPairPreview(pair.id).queued) await previewPairById(pair);
  } finally {
    clearActiveJob(pair.id);
    runStore.emit();
  }
}

/**
 * Queues a pair for syncing. Returns false when the pair is already queued or
 * running, has no id, or the user declined the confirmation prompt.
 */
function canQueuePairRun(pair: FolderPair): boolean {
  const preview = getPairPreview(pair.id);
  return (
    !!pair.id &&
    !isPairBusy(runStore.getState(), pair.id) &&
    !isPreviewRefreshRequired(preview.error) &&
    !preview.reviewRequired
  );
}

export function enqueuePairRun(pair: FolderPair, skipConfirm = false): boolean {
  if (!canQueuePairRun(pair)) return false;
  const state = runStore.getState();
  const preview = getPairPreview(pair.id);
  const settings = getAppSettings();
  if (
    !skipConfirm &&
    settings.confirmBeforeRun &&
    typeof window !== "undefined"
  ) {
    const position = state.activePairId !== null ? state.queue.length + 1 : 0;
    const message =
      position > 0
        ? `Queue sync for "${pair.name}"? It will start after ${position} run${
            position === 1 ? "" : "s"
          } ahead of it.`
        : `Start sync for "${pair.name}"?`;
    if (!window.confirm(message)) {
      return false;
    }
  }

  const plan = preview.plan?.pairId === pair.id ? preview.plan : null;
  queuedSyncs.set(pair.id, {
    options: {
      intent: plan?.planId
        ? { kind: "reviewed", planId: plan.planId }
        : { kind: "fresh" },
      verifyHashes: settings.verifyHashesAfterCopy,
      useRecycleBin: settings.moveDeletesToRecycleBin,
      conflictResolutions: {},
    },
    pairEditRevision: getPairEditRevision(pair.id),
    conflictCount: plan?.conflictCount,
  });
  queuedPairs.set(queueKey({ pairId: pair.id, kind: "sync" }), pair);
  const now = Date.now();
  const latest = runStore.getState();
  runStore.patchState({
    queue: [
      ...latest.queue,
      { pairId: pair.id, pairName: pair.name, kind: "sync" },
    ],
    runsByPair: {
      ...latest.runsByPair,
      [pair.id]: {
        pairId: pair.id,
        pairName: pair.name,
        status: "queued",
        progress: null,
        report: null,
        error: null,
        queuedAt: now,
        startedAt: null,
        finishedAt: null,
      },
    },
  });
  runStore.emit();
  pumpQueue();
  return true;
}

/**
 * Prompts with the styled in-app confirmation modal when `confirmBeforeRun` is enabled,
 * then queues the pair for syncing.
 */
export async function requestPairRun(pair: FolderPair): Promise<boolean> {
  if (!canQueuePairRun(pair)) return false;
  const settings = getAppSettings();
  if (settings.confirmBeforeRun) {
    const state = runStore.getState();
    const position = state.activePairId !== null ? state.queue.length + 1 : 0;
    const message =
      position > 0
        ? `Queue sync for "${pair.name}"? It will start after ${position} run${
            position === 1 ? "" : "s"
          } ahead of it.`
        : `Start sync for "${pair.name}"?`;
    const accepted = await requestConfirm({
      title: position > 0 ? "Queue sync?" : "Start sync?",
      message,
      confirmLabel: position > 0 ? "Queue sync" : "Start sync",
    });
    if (!accepted) return false;
  }
  return enqueuePairRun(pair, true);
}

/**
 * Prompts once for a batch of pairs when `confirmBeforeRun` is enabled, then queues them.
 */
export async function requestPairRuns(pairs: FolderPair[]): Promise<number> {
  const startable = pairs.filter(canQueuePairRun);
  if (startable.length === 0) return 0;
  const settings = getAppSettings();
  if (settings.confirmBeforeRun) {
    const names = startable.map((pair) => pair.name).join(", ");
    const accepted = await requestConfirm({
      title: `Queue sync for ${startable.length} pair${startable.length === 1 ? "" : "s"}?`,
      message: `Queue sync for ${startable.length} pair${
        startable.length === 1 ? "" : "s"
      } (${names})? They run one at a time.`,
      confirmLabel: "Queue all",
    });
    if (!accepted) return 0;
  }
  let queued = 0;
  for (const pair of startable) {
    if (enqueuePairRun(pair, true)) {
      queued += 1;
    }
  }
  return queued;
}

/**
 * Queues every pair that is not disabled and not already busy. Confirmation is
 * asked once for the batch rather than once per pair.
 */
export function enqueuePairRuns(pairs: FolderPair[]): number {
  const startable = pairs.filter(canQueuePairRun);
  if (startable.length === 0) {
    return 0;
  }

  const settings = getAppSettings();
  if (settings.confirmBeforeRun && typeof window !== "undefined") {
    const names = startable.map((pair) => pair.name).join(", ");
    if (
      !window.confirm(
        `Queue sync for ${startable.length} pair${
          startable.length === 1 ? "" : "s"
        } (${names})? They run one at a time.`,
      )
    ) {
      return 0;
    }
  }

  let queued = 0;
  for (const pair of startable) {
    if (enqueuePairRun(pair, true)) {
      queued += 1;
    }
  }
  return queued;
}

/**
 * Queues a scan for `pair`. Scans share the sync queue so only one job walks the
 * disk at a time — concurrent scans are what make spinning drives crawl.
 */
export function enqueuePairPreview(pair: FolderPair): boolean {
  const state = runStore.getState();
  if (!pair.id || isPreviewQueued(state, pair.id)) {
    return false;
  }
  queuedPairs.set(queueKey({ pairId: pair.id, kind: "preview" }), pair);
  markPreviewQueued(pair.id);
  runStore.patchState({
    queue: [
      ...runStore.getState().queue,
      { pairId: pair.id, pairName: pair.name, kind: "preview" },
    ],
  });
  runStore.emit();
  pumpQueue();
  return true;
}

/** Drops a waiting scan, or stops the running one via the backend. */
export async function cancelPairPreview(pairId: string): Promise<void> {
  const state = runStore.getState();
  const waitingAt = queuePosition(state, pairId, "preview");
  if (waitingAt >= 0) {
    queuedPairs.delete(queueKey({ pairId, kind: "preview" }));
    runStore.patchState({
      queue: state.queue.filter(
        (job) => !(job.pairId === pairId && job.kind === "preview"),
      ),
    });
    clearWaitingPreview(pairId);
    runStore.emit();
    return;
  }

  if (state.activePairId !== pairId || state.activeKind !== "preview") {
    return;
  }

  try {
    await previewApi.cancelPreview(pairId);
  } catch (e) {
    // Never swallow this: a cancel that silently fails leaves the user watching
    // a scan they asked to stop.
    const message = getErrorMessage(e);
    if (isPreviewLoadingForPair(pairId)) {
      setPreviewError(pairId, `Could not cancel the scan: ${message}`);
    }
  }
}

/** Removes a queued pair, or cancels it when it is the pair being executed. */
export async function cancelPairRun(pairId: string): Promise<void> {
  const state = runStore.getState();
  const run = state.runsByPair[pairId];
  if (!run) {
    return;
  }

  if (state.activePairId !== pairId || state.activeKind !== "sync") {
    queuedPairs.delete(queueKey({ pairId, kind: "sync" }));
    queuedSyncs.delete(pairId);
    busyRequeues.delete(pairId);
    const runsByPair = { ...state.runsByPair };
    delete runsByPair[pairId];
    runStore.patchState({
      queue: state.queue.filter(
        (job) => !(job.pairId === pairId && job.kind === "sync"),
      ),
      runsByPair,
    });
    runStore.emit();
    return;
  }

  if (run.status === "awaitingInput") {
    cancelConflictResolution();
    return;
  }

  // The backend has no run for this pair yet (queue delay or pre-run scan), so
  // cancel_run would fail — or worse, cancel an unrelated background sync.
  if (pendingStarts.has(pairId)) {
    abortRequested.add(pairId);
    patchRun(pairId, { error: null });
    runStore.emit();
    if (pendingPreRunScans.has(pairId)) {
      void Promise.resolve(previewApi.cancelPreview?.(pairId)).catch(() => {});
    }
    return;
  }

  try {
    await runApi.cancelRun(pairId);
  } catch (e) {
    patchRun(pairId, { error: getErrorMessage(e) });
    runStore.emit();
  }
}

/** Cancels a backend-initiated sync (tray, watch, or schedule) safely. */
export async function cancelBackgroundRun(pairId: string): Promise<void> {
  try {
    await runApi.cancelRun(pairId);
  } catch (e) {
    const message = getErrorMessage(e);
    if (message.includes("no sync run in progress")) {
      applyBackendActiveRuns(
        runStore.getState().backendActivePairIds.filter((id) => id !== pairId),
      );
      return;
    }
    console.error(`Failed to cancel background sync for ${pairId}:`, e);
  }
}

/** Drops every waiting job; the job already executing keeps going. */
export function clearRunQueue(): void {
  const state = runStore.getState();
  if (state.queue.length === 0) {
    return;
  }
  const runsByPair = { ...state.runsByPair };
  const waitingPreviews: string[] = [];
  for (const job of state.queue) {
    queuedPairs.delete(queueKey(job));
    if (job.kind === "sync") {
      queuedSyncs.delete(job.pairId);
      busyRequeues.delete(job.pairId);
      delete runsByPair[job.pairId];
    } else {
      waitingPreviews.push(job.pairId);
    }
  }
  runStore.patchState({ queue: [], runsByPair });
  runStore.emit();
  waitingPreviews.forEach(clearWaitingPreview);
}

/** Clears a settled run record so the pair view returns to its idle state. */
export function dismissPairRun(pairId: string): void {
  const state = runStore.getState();
  const run = state.runsByPair[pairId];
  if (!run || isPairBusy(state, pairId)) {
    return;
  }
  const runsByPair = { ...state.runsByPair };
  delete runsByPair[pairId];
  runStore.patchState({ runsByPair });
  runStore.emit();
}

export function cancelConflictResolution(): void {
  cancelConflictResolutionWithPump(pumpQueue);
}

export function refreshStaleConflictPreview(): string | null {
  return refreshStaleConflictPreviewWithPump(pumpQueue);
}

export function confirmConflictResolutionAndRun(): Promise<RunReport | null> {
  return confirmConflictResolutionWithRunner(executeRun, pumpQueue);
}

/** Test helper — reset module state between Vitest cases. */
export function resetRunStoreForTests(): void {
  resetRunEventSubscriptions();
  resetRunInternalState();
  runStore.emit();
}
