import { usePairsStore } from "../../hooks/usePairsStore";
import { formatDisplayPath } from "../../lib/formatPath";
import { selectPair, startNewPair } from "../../store/pairsStore";
import type { PairsStoreState } from "../../store/pairsStore";
import { useRunStore } from "../../hooks/useRunStore";
import { enqueuePairRuns, type RunStoreState } from "../../store/runStore";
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

export function PairList() {
  const { pairs, previews, lastSyncedAtByPair, selectedId, loading } =
    usePairsStore(selectPairList);
  const runsByPair = useRunStore(selectRuns);
  const watchHealth = useRunStore(selectWatchHealth);

  const queueable = pairs.filter((pair) => {
    const status = runsByPair[pair.id]?.status;
    return (
      pair.enabled &&
      status !== "queued" &&
      status !== "running" &&
      status !== "awaitingInput" &&
      // A pair mid-scan is rejected by the store, so do not count it here.
      !previews[pair.id]?.loading
    );
  });

  return (
    <aside className="pair-list">
      <div className="pair-list-header">
        <h2>Folder pairs</h2>
        <button type="button" className="btn-primary" onClick={startNewPair}>
          New pair
        </button>
      </div>

      {pairs.length > 1 && (
        <button
          type="button"
          className="pair-list-sync-all"
          disabled={queueable.length === 0}
          onClick={() => enqueuePairRuns(queueable)}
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
          const badge = statusBadge(runsByPair[pair.id]);
          const run = runsByPair[pair.id];
          const watchStatus = watchHealth[pair.id]?.status;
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
                  {pair.name}
                  {badge ? (
                    <span className={`pair-item-badge badge-${run?.status}`}>
                      {badge}
                    </span>
                  ) : pair.enabled && pair.watchEnabled ? (
                    <span
                      className={
                        watchStatus === "degraded"
                          ? "sf-pill sf-pill-warn"
                          : "sf-pill sf-pill-success"
                      }
                    >
                      {watchStatus === "degraded" ? "Paused" : "Watching"}
                    </span>
                  ) : pair.enabled && pair.scheduleEnabled ? (
                    <span className="sf-pill">Scheduled</span>
                  ) : null}
                </span>
                <span className="pair-item-paths" title={displayPaths}>
                  {displayPaths}
                </span>
                <span className="pair-item-meta">
                  {pair.mode}
                  {!pair.enabled && " · disabled"}
                </span>
                <span className="pair-item-meta">
                  Last synced ·{" "}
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
