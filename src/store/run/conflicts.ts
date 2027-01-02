import * as previewApi from "../../api/preview";
import type { ConflictAction } from "../../lib/conflictPolicy";
import { getErrorMessage } from "../../lib/errorMessage";
import type {
  ConflictChoice,
  FolderPair,
  PreviewSummary,
  RunPairOptions,
  RunReport,
} from "../../types";
import {
  clearPairPreview,
  isPreviewRefreshRequired,
  requireFreshPreview,
} from "../pairsStore";
import {
  abortRequested,
  bumpConflictPageRequestId,
  bumpPreRunScanToken,
  consumeAbort,
  currentConflictPageRequestId,
  finishRun,
  patchRun,
  pendingPreRunScans,
  queuedSyncs,
  runStore,
  verifyQueuedPairRevision,
  type QueuedSync,
} from "./state";

function isCancellationError(message: string): boolean {
  const normalized = message.trim().toLowerCase();
  return (
    normalized === "cancelled" ||
    normalized === "scan cancelled" ||
    normalized === "preview cancelled" ||
    normalized === "run cancelled" ||
    normalized === "sync cancelled" ||
    normalized === "operation cancelled"
  );
}

/** Scans first for `ask` pairs so conflicts can be resolved before executing. */
export async function resolveConflictsThenRun(
  pair: FolderPair,
  queued: QueuedSync,
  executeRun: (
    pair: FolderPair,
    options: RunPairOptions,
    pairEditRevision: number,
  ) => Promise<RunReport | null>,
): Promise<RunReport | null> {
  const { options, pairEditRevision } = queued;
  // The pre-run scan is real work — show it, and let the user cancel out of it.
  patchRun(pair.id, {
    status: "running",
    startedAt: Date.now(),
    progress: null,
    error: null,
  });
  runStore.emit();
  try {
    if (abortRequested.has(pair.id)) {
      consumeAbort(pair.id);
      finishRun(pair.id, "cancelled");
      runStore.emit();
      return null;
    }
    verifyQueuedPairRevision(pair.id, pairEditRevision);
    let plan: PreviewSummary | null = null;
    if (options.intent.kind === "fresh") {
      const scanToken = bumpPreRunScanToken();
      pendingPreRunScans.set(pair.id, scanToken);
      try {
        plan = await previewApi.previewPair(pair);
      } finally {
        if (pendingPreRunScans.get(pair.id) === scanToken) {
          pendingPreRunScans.delete(pair.id);
        }
      }
    }
    if (abortRequested.has(pair.id)) {
      consumeAbort(pair.id);
      finishRun(pair.id, "cancelled");
      runStore.emit();
      return null;
    }
    const planId =
      options.intent.kind === "reviewed" ? options.intent.planId : plan?.planId;
    if (!planId)
      throw new Error("Preview needs refreshing: missing reviewed plan.");
    const total = plan?.conflictCount ?? queued.conflictCount;
    const firstPage =
      total === 0
        ? { actions: [], nextCursor: undefined }
        : plan && total === undefined
          ? { actions: plan.actions, nextCursor: undefined }
          : await previewApi.getPreviewConflicts(pair, planId, 0);
    if (abortRequested.has(pair.id)) {
      consumeAbort(pair.id);
      finishRun(pair.id, "cancelled");
      runStore.emit();
      return null;
    }
    verifyQueuedPairRevision(pair.id, pairEditRevision);
    const conflicts = firstPage.actions.filter(
      (action): action is ConflictAction => action.kind === "conflict",
    );
    if (conflicts.length > 0) {
      patchRun(pair.id, { status: "awaitingInput" });
      runStore.patchState({
        pendingConflicts: {
          pair,
          conflicts,
          planId,
          cursor: 0,
          nextCursor: firstPage.nextCursor,
          total: total ?? conflicts.length,
          loading: false,
        },
        conflictResolutions: {},
      });
      bumpConflictPageRequestId();
      runStore.emit();
      return null;
    }
    return await executeRun(pair, options, pairEditRevision);
  } catch (e) {
    const message = getErrorMessage(e);
    const wasCancelled =
      abortRequested.has(pair.id) || isCancellationError(message);
    if (wasCancelled) {
      consumeAbort(pair.id);
      finishRun(pair.id, "cancelled");
      runStore.emit();
      return null;
    }
    finishRun(pair.id, "failed", { error: message });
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

export async function loadConflictPage(cursor: number): Promise<void> {
  const pending = runStore.getState().pendingConflicts;
  if (!pending || pending.loading || pending.pageError?.stale) return;
  const requestId = bumpConflictPageRequestId();
  runStore.patchState({
    pendingConflicts: { ...pending, loading: true, pageError: undefined },
  });
  runStore.emit();
  try {
    const page = await previewApi.getPreviewConflicts(
      pending.pair,
      pending.planId,
      cursor,
    );
    if (
      requestId !== currentConflictPageRequestId() ||
      runStore.getState().pendingConflicts?.planId !== pending.planId
    ) {
      return;
    }
    runStore.patchState({
      pendingConflicts: {
        ...pending,
        conflicts: page.actions.filter(
          (action): action is ConflictAction => action.kind === "conflict",
        ),
        cursor,
        nextCursor: page.nextCursor,
        loading: false,
        pageError: undefined,
      },
    });
  } catch (e) {
    if (
      requestId !== currentConflictPageRequestId() ||
      runStore.getState().pendingConflicts?.planId !== pending.planId
    ) {
      return;
    }
    const message = getErrorMessage(e);
    const stale = isPreviewRefreshRequired(message);
    runStore.patchState({
      pendingConflicts: {
        ...pending,
        loading: false,
        pageError: { cursor, message, stale },
      },
      conflictResolutions: stale ? {} : runStore.getState().conflictResolutions,
    });
  }
  runStore.emit();
}

export function setConflictResolution(
  path: string,
  choice: ConflictChoice,
): void {
  const state = runStore.getState();
  if (
    state.pendingConflicts?.pageError?.stale ||
    !state.pendingConflicts?.conflicts.some(
      (conflict) => conflict.path === path,
    )
  )
    return;
  runStore.patchState({
    conflictResolutions: { ...state.conflictResolutions, [path]: choice },
  });
  runStore.emit();
}

export function cancelConflictResolutionWithPump(pumpQueue: () => void): void {
  const pending = runStore.getState().pendingConflicts;
  bumpConflictPageRequestId();
  runStore.patchState({ pendingConflicts: null, conflictResolutions: {} });
  if (pending) {
    finishRun(pending.pair.id, "cancelled");
  }
  runStore.emit();
  pumpQueue();
}

export function refreshStaleConflictPreviewWithPump(
  pumpQueue: () => void,
): string | null {
  const pending = runStore.getState().pendingConflicts;
  if (!pending?.pageError?.stale) return null;
  requireFreshPreview(
    pending.pair.id,
    "Preview needs refreshing: review a new preview before syncing.",
  );
  cancelConflictResolutionWithPump(pumpQueue);
  return pending.pair.id;
}

export async function confirmConflictResolutionWithRunner(
  executeRun: (
    pair: FolderPair,
    options: RunPairOptions,
    pairEditRevision: number,
  ) => Promise<RunReport | null>,
  pumpQueue: () => void,
): Promise<RunReport | null> {
  const state = runStore.getState();
  const pending = state.pendingConflicts;
  const queued = pending && queuedSyncs.get(pending.pair.id);
  if (
    !pending ||
    !queued ||
    pending.loading ||
    pending.pageError?.stale ||
    Object.keys(state.conflictResolutions).length !== pending.total ||
    state.runsByPair[pending.pair.id]?.status === "running"
  ) {
    return null;
  }
  const resolutions = state.conflictResolutions;
  runStore.patchState({ pendingConflicts: null, conflictResolutions: {} });
  runStore.emit();
  try {
    return await executeRun(
      pending.pair,
      {
        ...queued.options,
        conflictResolutions: resolutions,
        intent: { kind: "reviewed", planId: pending.planId },
      },
      queued.pairEditRevision,
    );
  } finally {
    pumpQueue();
  }
}
