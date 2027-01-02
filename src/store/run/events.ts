import { getWatchHealth } from "../../api/pairs";
import * as runApi from "../../api/run";
import {
  createEventSubscription,
  type EventSubscription,
} from "../../lib/tauriEvents";
import type {
  SyncProgress,
  WatchPairHealth,
  WatchSkippedNotice,
} from "../../types";
import { setLastSyncedAt } from "../pairsStore";
import { activeRunIds, patchRun, runStore } from "./state";

function recordBackendProgress(pairId: string, progress: SyncProgress): void {
  const state = runStore.getState();
  if (!state.backendActivePairIds.includes(pairId)) {
    return;
  }
  runStore.patchState({
    backendProgressByPair: {
      ...state.backendProgressByPair,
      [pairId]: progress,
    },
  });
  runStore.emit();
}

function applyWatchHealth(health: WatchPairHealth[]): void {
  runStore.patchState({
    watchHealth: Object.fromEntries(
      health.map((entry) => [entry.pairId, entry]),
    ),
  });
  runStore.emit();
}

export function applyBackendActiveRuns(pairIds: string[]): void {
  const state = runStore.getState();
  const nextProgress: Record<string, SyncProgress | null> = {};
  for (const id of pairIds) {
    if (id in state.backendProgressByPair) {
      nextProgress[id] = state.backendProgressByPair[id];
    }
  }
  const sameIds =
    pairIds.length === state.backendActivePairIds.length &&
    pairIds.every((id, index) => id === state.backendActivePairIds[index]);
  const sameProgressKeys =
    Object.keys(nextProgress).length ===
    Object.keys(state.backendProgressByPair).length;
  if (sameIds && sameProgressKeys) {
    return;
  }
  runStore.patchState({
    backendActivePairIds: pairIds,
    backendProgressByPair: nextProgress,
  });
  runStore.emit();
}

const progressSub = createEventSubscription<SyncProgress>({
  event: "sync://progress",
  rethrow: true,
  onEvent(progress) {
    const state = runStore.getState();
    const pairId = progress.pairId;
    if (
      progress.report?.status === "completed" &&
      progress.report.finishedAt != null
    ) {
      setLastSyncedAt(pairId, progress.report.finishedAt);
    }
    // Only UI-owned runs drive the queue view; backend-initiated runs update background progress.
    const isOwnedActive =
      state.activePairId === pairId && activeRunIds.has(pairId);
    if (!isOwnedActive) {
      recordBackendProgress(pairId, progress);
      return;
    }
    const ownedRunId = activeRunIds.get(pairId) ?? null;
    if (ownedRunId === null) {
      if (progress.runId.startsWith("bg-scan-")) {
        recordBackendProgress(pairId, progress);
        return;
      }
      activeRunIds.set(pairId, progress.runId);
    } else if (progress.runId !== ownedRunId) {
      return;
    }
    const current = state.runsByPair[pairId];
    if (!current) {
      return;
    }
    patchRun(pairId, {
      progress,
      report: progress.report ?? current.report,
    });
    runStore.emit();
  },
});

const watchSkippedSub = createEventSubscription<WatchSkippedNotice>({
  event: "sync://watch-skipped",
  rethrow: true,
  onEvent(payload) {
    runStore.patchState({ watchSkipped: payload });
    runStore.emit();
  },
});

const watchHealthSub = createEventSubscription<WatchPairHealth[]>({
  event: "watch://health",
  onEvent: applyWatchHealth,
  loadInitial: () => getWatchHealth(),
});

const activeSyncRunsSub = createEventSubscription<string[]>({
  event: "sync://active-runs",
  onEvent: applyBackendActiveRuns,
  loadInitial: () => Promise.resolve(runApi.getActiveSyncRuns()),
});

const eventSubscriptions: readonly EventSubscription[] = [
  progressSub,
  watchSkippedSub,
  watchHealthSub,
  activeSyncRunsSub,
];

export function ensureProgressListener(): Promise<void> {
  return progressSub.ensure();
}

/** Subscribes to backend watch-auto-sync skip events (conflicts, errors). */
export function ensureWatchSkippedListener(): Promise<void> {
  return watchSkippedSub.ensure();
}

export function ensureWatchHealthListener(): Promise<void> {
  return watchHealthSub.ensure();
}

export function ensureActiveSyncRunsListener(): Promise<void> {
  return activeSyncRunsSub.ensure();
}

export function ensureRunStoreListeners(): void {
  for (const sub of eventSubscriptions) {
    void sub.ensure();
  }
}

export function dismissWatchSkipped(): void {
  runStore.patchState({ watchSkipped: null });
  runStore.emit();
}

export function resetRunEventSubscriptions(): void {
  for (const sub of eventSubscriptions) {
    sub.reset();
  }
}
