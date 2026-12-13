import { useEffect, useMemo, useRef } from "react";
import { useHistoryStore } from "../../hooks/useHistoryStore";
import { selectPairsList, usePairsStore } from "../../hooks/usePairsStore";
import { runStatusLabel } from "../../lib/syncStats";
import {
  clearRunSelection,
  loadHistory,
  selectRun,
  setHideUnchanged,
  setPairFilter,
} from "../../store/historyStore";
import type { HistoryStoreState } from "../../store/historyStore";
import { RunDetail } from "./RunDetail";

function formatTimestamp(ms: number): string {
  return new Date(ms).toLocaleString();
}

function runStatusPillClass(status: string): string {
  switch (status) {
    case "completed":
      return "sf-pill sf-pill-success";
    case "failed":
      return "sf-pill sf-pill-danger";
    case "completedWithErrors":
      return "sf-pill sf-pill-warn";
    case "interrupted":
      return "sf-pill sf-pill-purple";
    default:
      return "sf-pill";
  }
}

const selectHistoryList = (s: HistoryStoreState) => ({
  runs: s.runs,
  pairFilter: s.pairFilter,
  hideUnchanged: s.hideUnchanged,
  selectedRunId: s.selectedRunId,
  loading: s.loading,
  error: s.error,
});

interface HistoryViewProps {
  /** When false, history is not fetched (panel may stay mounted but hidden). */
  active?: boolean;
  initialRunId?: string;
}

export function HistoryView({ active = true, initialRunId }: HistoryViewProps) {
  const pairs = usePairsStore(selectPairsList);
  const pairNames = useMemo(
    () => pairs.map((p) => ({ id: p.id, name: p.name })),
    [pairs],
  );
  const { runs, pairFilter, hideUnchanged, selectedRunId, loading, error } =
    useHistoryStore(selectHistoryList);
  const historyLoadedRef = useRef(false);

  useEffect(
    () => () => {
      clearRunSelection();
    },
    [],
  );

  useEffect(() => {
    if (!active) return;
    if (!historyLoadedRef.current) {
      historyLoadedRef.current = true;
      void loadHistory();
    }
    if (initialRunId) void selectRun(initialRunId);
  }, [active, initialRunId]);

  useEffect(() => {
    if (
      active &&
      !loading &&
      runs.length > 0 &&
      !selectedRunId &&
      !initialRunId
    ) {
      void selectRun(runs[0].runId);
    }
  }, [active, loading, runs, selectedRunId, initialRunId]);

  const pairNameById = useMemo(
    () => new Map(pairNames.map((p) => [p.id, p.name])),
    [pairNames],
  );
  const pairName = (pairId: string) => pairNameById.get(pairId) ?? pairId;

  return (
    <div className="history-panel">
      <aside className="history-sidebar">
        <header className="history-sidebar-header">
          <h2>Sync history</h2>
          <label className="history-filter">
            <span>Pair</span>
            <select
              value={pairFilter ?? ""}
              onChange={(e) =>
                setPairFilter(e.target.value ? e.target.value : null)
              }
            >
              <option value="">All pairs</option>
              {pairNames.map((pair) => (
                <option key={pair.id} value={pair.id}>
                  {pair.name}
                </option>
              ))}
            </select>
          </label>
          <label className="history-noop-toggle">
            <input
              type="checkbox"
              checked={hideUnchanged}
              onChange={(e) => setHideUnchanged(e.target.checked)}
            />
            Hide unchanged completed runs
          </label>
        </header>

        {loading && <p className="history-status">Loading history…</p>}
        {error && !selectedRunId && (
          <p className="form-error" role="alert">
            {error}
          </p>
        )}

        {!loading && runs.length === 0 && hideUnchanged && (
          <div className="history-empty-filtered">
            <p>No runs with file changes found.</p>
            <button type="button" onClick={() => setHideUnchanged(false)}>
              Show unchanged runs
            </button>
          </div>
        )}

        {!loading && runs.length === 0 && !hideUnchanged && (
          <p className="history-status">No sync runs recorded yet.</p>
        )}

        <ul className="history-run-list">
          {runs.map((run) => (
            <li key={run.runId}>
              <button
                type="button"
                aria-current={run.runId === selectedRunId ? "true" : undefined}
                className={
                  run.runId === selectedRunId
                    ? "history-run-item selected"
                    : "history-run-item"
                }
                onClick={() => void selectRun(run.runId)}
              >
                <span className="history-run-header">
                  <span className="history-run-pair">
                    {pairName(run.pairId)}
                  </span>
                  <span
                    className={`history-run-status status-${run.status} ${runStatusPillClass(run.status)}`}
                  >
                    {runStatusLabel(run.status)}
                  </span>
                </span>
                <span className="history-run-time">
                  {formatTimestamp(run.startedAt)}
                </span>
                <span className="history-run-meta">
                  {run.filesCopied} copied · {run.filesDeleted} deleted
                </span>
              </button>
            </li>
          ))}
        </ul>
      </aside>

      <section className="history-main">
        {selectedRunId ? (
          <RunDetail />
        ) : (
          <div className="history-hint">
            <p>Select a run to view details and export a report.</p>
          </div>
        )}
      </section>
    </div>
  );
}
