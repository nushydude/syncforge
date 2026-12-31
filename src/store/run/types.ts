import type { ConflictAction } from "../../lib/conflictPolicy";
import type {
  ConflictChoice,
  FolderPair,
  RunReport,
  SyncProgress,
  WatchPairHealth,
  WatchSkippedNotice,
} from "../../types";

export interface PendingConflicts {
  pair: FolderPair;
  conflicts: ConflictAction[];
  planId: string;
  cursor: number;
  nextCursor?: number | null;
  total: number;
  loading: boolean;
  pageError?: { cursor: number; message: string; stale: boolean };
}

/**
 * Lifecycle of one queued sync. `awaitingInput` means the run reached the front
 * of the queue but needs conflict choices before it can execute.
 */
export type PairRunStatus =
  | "queued"
  | "running"
  | "awaitingInput"
  | "completed"
  | "completedWithErrors"
  | "failed"
  | "cancelled";

export interface PairRunState {
  pairId: string;
  pairName: string;
  status: PairRunStatus;
  progress: SyncProgress | null;
  report: RunReport | null;
  error: string | null;
  queuedAt: number;
  startedAt: number | null;
  finishedAt: number | null;
}

/**
 * Previews and syncs share one queue: both walk both folders, and running two
 * at once thrashes spinning disks. One job touches the disk at a time.
 */
export type QueueJobKind = "preview" | "sync";

export interface QueuedJob {
  pairId: string;
  pairName: string;
  kind: QueueJobKind;
}

export interface RunStoreState {
  /** Latest run record per pair — kept after completion so results stay per pair. */
  runsByPair: Record<string, PairRunState>;
  /** Jobs waiting their turn, in FIFO order. Excludes the active job. */
  queue: QueuedJob[];
  /** Pair currently executing (or awaiting conflict input). */
  activePairId: string | null;
  /** Display name of the active pair — scans have no run record to read it from. */
  activePairName: string | null;
  /** What the active pair is doing — a scan or a sync. */
  activeKind: QueueJobKind | null;
  pendingConflicts: PendingConflicts | null;
  conflictResolutions: Record<string, ConflictChoice>;
  watchSkipped: WatchSkippedNotice | null;
  watchHealth: Record<string, WatchPairHealth>;
  /** Pair IDs currently holding a sync slot in the backend (includes tray/watch/schedule). */
  backendActivePairIds: string[];
  /** Latest progress events for backend-initiated syncs not owned by the UI queue. */
  backendProgressByPair: Record<string, SyncProgress | null>;
}

export function emptyRunStoreState(): RunStoreState {
  return {
    runsByPair: {},
    queue: [],
    activePairId: null,
    activePairName: null,
    activeKind: null,
    pendingConflicts: null,
    conflictResolutions: {},
    watchSkipped: null,
    watchHealth: {},
    backendActivePairIds: [],
    backendProgressByPair: {},
  };
}
