import type { ConflictChoice } from "./pair";
import type { RunReport } from "./history";

export type SyncProgressPhase =
  | "scanning"
  | "running"
  | "completed"
  | "completedWithErrors"
  | "failed"
  | "cancelled";

export interface SyncProgress {
  runId: string;
  pairId: string;
  phase: SyncProgressPhase | (string & {});
  current: number;
  total: number;
  path?: string;
  message?: string;
  report?: RunReport;
}

export interface RunPairOptions {
  intent: RunIntent;
  verifyHashes?: boolean;
  useRecycleBin?: boolean;
  conflictResolutions?: Record<string, ConflictChoice>;
  /** Overrides the folder pair's error handling for this run. */
  stopOnError?: boolean;
}

export type RunIntent =
  | { kind: "fresh" }
  | { kind: "reviewed"; planId: string };

/** Emitted when a debounced watch run is skipped (conflicts, errors). */
export interface WatchSkippedNotice {
  pairId: string;
  reason: string;
}

export interface WatchPairHealth {
  pairId: string;
  status: "watching" | "degraded";
  issues: string[];
}
