import { memo, useCallback, useEffect, useState } from "react";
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

function elapsedFrom(startedAt: number | null | undefined): number {
  if (!startedAt) return 0;
  return Math.max(0, Math.floor((Date.now() - startedAt) / 1000));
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
  const selectRun = useCallback(
    (s: RunStoreState) => getPairRun(s, pairId),
    [pairId],
  );
  const run = useRunStore(selectRun);
  const waitingAt = useRunStore(
    useCallback(
      (s: RunStoreState) => queuePosition(s, pairId, "sync"),
      [pairId],
    ),
  );
  const isBackendActive = useRunStore(
    useCallback(
      (s: RunStoreState) => s.backendActivePairIds.includes(pairId),
      [pairId],
    ),
  );
  const backendProgress = useRunStore(
    useCallback(
      (s: RunStoreState) => s.backendProgressByPair[pairId] ?? null,
      [pairId],
    ),
  );

  const active = isRunStatusBusy(run?.status);
  const isScanning =
    run?.status === "running" &&
    (!run.progress?.phase || run.progress.phase === "scanning");
  const startedAt = run?.startedAt ?? null;
  const [elapsedSeconds, setElapsedSeconds] = useState(() =>
    elapsedFrom(startedAt),
  );

  useEffect(() => {
    if (!isScanning || !startedAt) {
      setElapsedSeconds(0);
      return;
    }
    setElapsedSeconds(elapsedFrom(startedAt));
    const timer = window.setInterval(() => {
      setElapsedSeconds(elapsedFrom(startedAt));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [isScanning, startedAt]);

  if (!active && !isBackendActive) {
    if (!run) {
      return null;
    }
  } else if (!active && isBackendActive) {
    const total = backendProgress?.total ?? 0;
    const current = backendProgress?.current ?? 0;
    const percent =
      total > 0 ? Math.min(100, Math.round((current / total) * 100)) : 0;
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
        {backendProgress?.message && (
          <p className="run-progress-message">{backendProgress.message}</p>
        )}
        {backendProgress?.path && (
          <p className="run-progress-path" title={backendProgress.path}>
            {backendProgress.path}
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
      </section>
    );
  }

  if (!run) {
    return null;
  }

  const report = run.report;
  const total = run.progress?.total ?? 0;
  const current = run.progress?.current ?? 0;
  const percent =
    total > 0 ? Math.min(100, Math.round((current / total) * 100)) : 0;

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

      {run.progress?.message && (
        <p className="run-progress-message">{run.progress.message}</p>
      )}

      {run.progress?.path && (
        <p className="run-progress-path" title={run.progress.path}>
          {run.progress.path}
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
