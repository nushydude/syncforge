import { memo, useCallback } from "react";
import { useElapsedSeconds } from "../../hooks/useElapsedSeconds";
import { useRunStore } from "../../hooks/useRunStore";
import { runStatusLabel } from "../../lib/syncStats";
import {
  cancelBackgroundRun,
  cancelPairRun,
  dismissPairRun,
  getPairRun,
  isRunStatusBusy,
  queuePosition,
  type PairRunState,
  type RunStoreState,
} from "../../store/runStore";
import type { SyncProgress } from "../../types";

function ProgressBody({
  progress,
}: {
  progress: SyncProgress | null | undefined;
}) {
  const total = progress?.total ?? 0;
  const current = progress?.current ?? 0;
  const percent =
    total > 0 ? Math.min(100, Math.round((current / total) * 100)) : 0;
  return (
    <>
      {progress?.message && (
        <p className="run-progress-message">{progress.message}</p>
      )}
      {progress?.path && (
        <p className="run-progress-path" title={progress.path}>
          {progress.path}
        </p>
      )}
      {total > 0 && (
        <div className="run-progress-bar-wrap">
          <progress max={100} value={percent} />
          <span className="run-progress-count">
            {current} / {total}
          </span>
        </div>
      )}
    </>
  );
}

function phaseLabel(run: PairRunState): string {
  switch (run.status) {
    case "queued":
      return "Queued";
    case "awaitingInput":
      return "Waiting for conflict choices";
    case "completed":
    case "completedWithErrors":
    case "failed":
    case "cancelled":
      return runStatusLabel(run.status);
    default:
      break;
  }
  switch (run.progress?.phase) {
    case "scanning":
      return "Scanning…";
    case "running":
      return "Syncing…";
    default:
      return "Running…";
  }
}

export const RunProgress = memo(function RunProgress({
  pairId,
  onViewReport,
  inlineError,
}: {
  pairId: string;
  onViewReport?: (runId: string) => void;
  inlineError?: string;
}) {
  const { run, waitingAt, isBackendActive, backendProgress } = useRunStore(
    useCallback(
      (s: RunStoreState) => ({
        run: getPairRun(s, pairId),
        waitingAt: queuePosition(s, pairId, "sync"),
        isBackendActive: s.backendActivePairIds.includes(pairId),
        backendProgress: s.backendProgressByPair[pairId] ?? null,
      }),
      [pairId],
    ),
  );

  const active = isRunStatusBusy(run?.status);
  const isScanning =
    run?.status === "running" &&
    (!run.progress?.phase || run.progress.phase === "scanning");
  const startedAt = run?.startedAt ?? null;
  const elapsedSeconds = useElapsedSeconds(isScanning, startedAt);

  if (!active && !isBackendActive) {
    if (!run) {
      return null;
    }
  } else if (!active && isBackendActive) {
    return (
      <section className="run-progress run-progress-running" aria-live="polite">
        <header className="run-progress-header">
          <h3>
            {backendProgress?.phase === "scanning" ? "Scanning…" : "Syncing…"}
          </h3>
          <button
            type="button"
            className="btn-danger"
            onClick={() => void cancelBackgroundRun(pairId)}
          >
            Cancel
          </button>
        </header>
        <ProgressBody progress={backendProgress} />
      </section>
    );
  }

  if (!run) {
    return null;
  }

  const report = run.report;

  return (
    <section
      className={`run-progress run-progress-${run.status}`}
      aria-live="polite"
    >
      <header className="run-progress-header">
        <h3>{phaseLabel(run)}</h3>
        {active ? (
          <div className="run-progress-actions">
            {isScanning && startedAt !== null && (
              <span className="run-progress-elapsed" aria-hidden="true">
                {elapsedSeconds}s
              </span>
            )}
            <button
              type="button"
              className="btn-danger"
              onClick={() => void cancelPairRun(pairId)}
            >
              Cancel
            </button>
          </div>
        ) : (
          <div className="run-progress-actions">
            {report && onViewReport && (
              <button type="button" onClick={() => onViewReport(report.runId)}>
                View run report
              </button>
            )}
            <button type="button" onClick={() => dismissPairRun(pairId)}>
              Dismiss
            </button>
          </div>
        )}
      </header>

      {run.status === "queued" && (
        <p className="run-progress-message">
          {waitingAt >= 0
            ? `Waiting for ${waitingAt + 1} job${
                waitingAt === 0 ? "" : "s"
              } ahead of it.`
            : "Waiting to start."}
        </p>
      )}

      {run.error && run.error !== inlineError && (
        <p className="form-error" role="alert">
          {run.error}
        </p>
      )}

      <ProgressBody progress={run.progress} />

      {report && !active && (
        <p className="run-progress-summary">
          Copied {report.filesCopied} · Deleted {report.filesDeleted} ·{" "}
          {(report.bytesTransferred / 1024).toFixed(1)} KiB
          {report.errors.length > 0 && ` · ${report.errors.length} error(s)`}
        </p>
      )}
    </section>
  );
});
