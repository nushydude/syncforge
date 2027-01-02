import { usePairsStore } from "../../hooks/usePairsStore";
import { formatDisplayPath } from "../../lib/formatPath";
import { describeCronExpression } from "../../lib/scheduleParsing";
import { selectPair, startNewPair } from "../../store/pairsStore";
import type { PairsStoreState } from "../../store/pairsStore";
import { useRunStore } from "../../hooks/useRunStore";
import {
  isRunStatusBusy,
  requestPairRuns,
  type RunStoreState,
} from "../../store/runStore";
import type { PairRunState } from "../../store/runStore";
import { LastSyncedText } from "./LastSyncedText";

const selectPairList = (s: PairsStoreState) => ({
  pairs: s.pairs,
  previews: s.previews,
  lastSyncedAtByPair: s.lastSyncedAtByPair,
  selectedId: s.selectedId,
  loading: s.loading,
});
const selectRuns = (s: RunStoreState) => s.runsByPair;
const selectWatchHealth = (s: RunStoreState) => s.watchHealth;
const selectBackendActive = (s: RunStoreState) => s.backendActivePairIds;
const selectBackendProgress = (s: RunStoreState) => s.backendProgressByPair;

function statusBadge(run: PairRunState | undefined): string | null {
  switch (run?.status) {
    case "queued":
      return "Queued";
    case "running":
      return run.progress?.phase === "scanning" ? "Scanning" : "Syncing";
    case "awaitingInput":
      return "Needs input";
    case "completed":
      return "Done";
    case "completedWithErrors":
      return "Done with errors";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
    default:
      return null;
  }
}

function statusPillClass(status: PairRunState["status"] | undefined): string {
  switch (status) {
    case "queued":
    case "running":
      return "sf-pill sf-pill-accent";
    case "awaitingInput":
    case "completedWithErrors":
      return "sf-pill sf-pill-warn";
    case "completed":
      return "sf-pill sf-pill-success";
    case "failed":
      return "sf-pill sf-pill-danger";
    default:
      return "sf-pill";
  }
}

export function PairList() {
  const { pairs, previews, lastSyncedAtByPair, selectedId, loading } =
    usePairsStore(selectPairList);
  const runsByPair = useRunStore(selectRuns);
  const watchHealth = useRunStore(selectWatchHealth);
  const backendActivePairIds = useRunStore(selectBackendActive);
  const backendProgressByPair = useRunStore(selectBackendProgress);

  const backendActiveSet = new Set(backendActivePairIds);
  const queueable = pairs.filter((pair) => {
    const status = runsByPair[pair.id]?.status;
    return (
      pair.enabled &&
      !isRunStatusBusy(status) &&
      !backendActiveSet.has(pair.id) &&
      // A pair mid-scan is rejected by the store, so do not count it here.
      !previews[pair.id]?.loading
    );
  });

  return (
    <aside className="pair-list">
      <div className="pair-list-header">
        <h2>Folder pairs</h2>
        <button
          type="button"
          className="btn-primary btn-sm"
          onClick={startNewPair}
        >
          New pair
        </button>
      </div>

      {pairs.length > 1 && (
        <button
          type="button"
          className="pair-list-sync-all"
          disabled={queueable.length === 0}
          onClick={() => void requestPairRuns(queueable)}
        >
          Queue sync for {queueable.length} enabled pair
          {queueable.length === 1 ? "" : "s"}
        </button>
      )}

      {loading && <p className="pair-list-status">Loading…</p>}

      {!loading && pairs.length === 0 && (
        <p className="pair-list-empty">
          No pairs yet. Create one to get started.
        </p>
      )}

      <ul className="pair-list-items">
        {pairs.map((pair) => {
          const run = runsByPair[pair.id];
          const isBgActive = backendActiveSet.has(pair.id);
          const bgProgress = backendProgressByPair[pair.id];
          const isBusy = isRunStatusBusy(run?.status);
          const badge =
            (isBusy ? statusBadge(run) : null) ??
            (isBgActive
              ? bgProgress?.phase === "scanning"
                ? "Scanning"
                : "Syncing"
              : statusBadge(run));
          const badgeStatus = isBusy
            ? run?.status
            : isBgActive
              ? "running"
              : run?.status;
          const watchInfo = watchHealth[pair.id];
          const watchStatus = watchInfo?.status;
          const scheduleSummary =
            pair.enabled && pair.scheduleEnabled && pair.scheduleCron
              ? describeCronExpression(pair.scheduleCron)
              : null;
          const displayPaths = `${formatDisplayPath(pair.leftPath)} ↔ ${formatDisplayPath(pair.rightPath)}`;
          return (
            <li key={pair.id}>
              <button
                type="button"
                aria-current={selectedId === pair.id ? "true" : undefined}
                className={
                  selectedId === pair.id ? "pair-item selected" : "pair-item"
                }
                onClick={() => selectPair(pair.id)}
              >
                <span className="pair-item-name">
                  <span className="pair-item-name-text">{pair.name}</span>
                  {badge ? (
                    <span
                      className={`pair-item-badge badge-${badgeStatus} ${statusPillClass(badgeStatus)}`}
                    >
                      {badge}
                    </span>
                  ) : (
                    <>
                      {pair.enabled && pair.watchEnabled && (
                        <span
                          className={
                            watchStatus === "degraded"
                              ? "sf-pill sf-pill-warn"
                              : "sf-pill sf-pill-success"
                          }
                          title={
                            watchStatus === "degraded"
                              ? watchInfo?.issues.join("; ") ||
                                "Auto-sync watch paused"
                              : "Watching both folders for changes"
                          }
                        >
                          {watchStatus === "degraded" ? "Paused" : "Watching"}
                        </span>
                      )}
                      {scheduleSummary && (
                        <span className="sf-pill" title={scheduleSummary}>
                          Scheduled
                        </span>
                      )}
                    </>
                  )}
                </span>
                <span className="pair-item-paths" title={displayPaths}>
                  {displayPaths}
                </span>
                <span className="pair-item-meta">
                  {pair.mode}
                  {!pair.enabled && " · disabled"}
                  {scheduleSummary && ` · ${scheduleSummary}`} ·{" "}
                  <LastSyncedText timestamp={lastSyncedAtByPair[pair.id]} />
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </aside>
  );
}
