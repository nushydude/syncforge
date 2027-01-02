import { createStore } from "../../lib/createStore";
import type { FolderPair, RunPairOptions, RunReport } from "../../types";
import { getPairEditRevision } from "../pairsStore";
import {
  emptyRunStoreState,
  type PairRunState,
  type PairRunStatus,
  type QueuedJob,
  type QueueJobKind,
  type RunStoreState,
} from "./types";

export interface QueuedSync {
  options: RunPairOptions;
  pairEditRevision: number;
  conflictCount?: number;
  choicesReady?: boolean;
}

export type SettledRunStatus = Extract<
  PairRunStatus,
  "completed" | "completedWithErrors" | "failed" | "cancelled"
>;

export const MAX_BUSY_REQUEUES = 3;
export const BUSY_RETRY_DELAY_MS = 1500;

export const runStore = createStore<RunStoreState>(emptyRunStoreState());

/** Full pair snapshots for queued ids — the run uses the config as queued. */
export const queuedPairs = new Map<string, FolderPair>();
export const queuedSyncs = new Map<string, QueuedSync>();
/** UI-initiated run ownership — progress events must match to update state. */
export const activeRunIds = new Map<string, string | null>();
/** Active pairs whose backend run has not started yet — cancels abort locally. */
export const pendingStarts = new Set<string>();
/** Cancels received before the backend run existed, applied at the start gate. */
export const abortRequested = new Set<string>();
/** Tracks pairs currently inside the pre-run `previewPair` scan of `resolveConflictsThenRun`. */
export const pendingPreRunScans = new Map<string, number>();
export const busyRequeues = new Map<string, number>();

let conflictPageRequestId = 0;
let nextPreRunScanToken = 0;

export function bumpConflictPageRequestId(): number {
  return ++conflictPageRequestId;
}

export function currentConflictPageRequestId(): number {
  return conflictPageRequestId;
}

export function bumpPreRunScanToken(): number {
  return ++nextPreRunScanToken;
}

/** Queue entries are keyed by kind so a pair can hold a scan and a sync. */
export function queueKey(
  job: QueuedJob | { pairId: string; kind: QueueJobKind },
): string {
  return `${job.kind}:${job.pairId}`;
}

/** True when a cancel arrived while the pair was still starting up. */
export function consumeAbort(pairId: string): boolean {
  pendingStarts.delete(pairId);
  return abortRequested.delete(pairId);
}

export function patchRun(pairId: string, patch: Partial<PairRunState>): void {
  const state = runStore.getState();
  const current = state.runsByPair[pairId];
  if (!current) return;
  runStore.patchState({
    runsByPair: { ...state.runsByPair, [pairId]: { ...current, ...patch } },
  });
}

export function clearActiveJob(pairId: string): void {
  if (runStore.getState().activePairId === pairId) {
    runStore.patchState({
      activePairId: null,
      activePairName: null,
      activeKind: null,
    });
  }
}

export function finishRun(
  pairId: string,
  status: SettledRunStatus,
  patch: Partial<PairRunState> = {},
): void {
  activeRunIds.delete(pairId);
  queuedPairs.delete(queueKey({ pairId, kind: "sync" }));
  queuedSyncs.delete(pairId);
  pendingStarts.delete(pairId);
  abortRequested.delete(pairId);
  busyRequeues.delete(pairId);
  patchRun(pairId, { status, finishedAt: Date.now(), ...patch });
  clearActiveJob(pairId);
}

export function statusFromReport(report: RunReport): SettledRunStatus {
  switch (report.status) {
    case "completedWithErrors":
    case "failed":
    case "cancelled":
      return report.status;
    default:
      return "completed";
  }
}

export function verifyQueuedPairRevision(
  pairId: string,
  expected: number,
): void {
  if (getPairEditRevision(pairId) !== expected) {
    throw new Error(
      "Preview needs refreshing: the pair changed after this run was queued.",
    );
  }
}

export function resetRunInternalState(): void {
  queuedPairs.clear();
  queuedSyncs.clear();
  activeRunIds.clear();
  pendingStarts.clear();
  pendingPreRunScans.clear();
  abortRequested.clear();
  busyRequeues.clear();
  conflictPageRequestId = 0;
  runStore.setState(emptyRunStoreState());
}
