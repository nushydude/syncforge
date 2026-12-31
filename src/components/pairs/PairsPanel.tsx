import { useEffect } from "react";
import { usePairsStore } from "../../hooks/usePairsStore";
import { useRunStore } from "../../hooks/useRunStore";
import { loadPairs, selectPair, startNewPair } from "../../store/pairsStore";
import type { PairsStoreState } from "../../store/pairsStore";
import { dismissWatchSkipped } from "../../store/runStore";
import type { RunStoreState } from "../../store/runStore";
import { PairDetails } from "./PairDetails";
import { PairEditor } from "./PairEditor";
import { PairList } from "./PairList";

const selectPairsPanel = (s: PairsStoreState) => ({
  pairs: s.pairs,
  hasEditing: s.editing !== null,
  editorOpen: s.editorOpen,
  selectedId: s.selectedId,
  loading: s.loading,
  loadError: s.loadError,
});

const selectWatchSkipped = (s: RunStoreState) => s.watchSkipped;
const selectWatchHealth = (s: RunStoreState) => s.watchHealth;

export interface PairsPanelProps {
  onViewReport?: (runId: string) => void;
  onViewPairHistory?: (pairId: string) => void;
  onInspectInSniffer?: (path: string) => void;
  onFindDuplicates?: (path: string) => void;
}

export function PairsPanel({
  onViewReport,
  onViewPairHistory,
  onInspectInSniffer,
  onFindDuplicates,
}: PairsPanelProps) {
  const { pairs, hasEditing, editorOpen, selectedId, loading, loadError } =
    usePairsStore(selectPairsPanel);
  const watchSkipped = useRunStore(selectWatchSkipped);
  const watchHealth = useRunStore(selectWatchHealth);

  useEffect(() => {
    if (!loading && pairs.length > 0 && !selectedId && !hasEditing) {
      selectPair(pairs[0].id);
    }
  }, [loading, pairs, selectedId, hasEditing]);

  const showEmpty = !loading && pairs.length === 0 && !hasEditing;
  const skippedPairName =
    watchSkipped && pairs.find((p) => p.id === watchSkipped.pairId)?.name;
  const selectedPair = pairs.find((pair) => pair.id === selectedId);
  const pausedPairs = pairs.filter(
    (pair) =>
      pair.enabled &&
      pair.watchEnabled &&
      watchHealth[pair.id]?.status === "degraded",
  );

  return (
    <>
      {pausedPairs.length > 0 && (
        <aside aria-label="Watch status" role="status">
          {pausedPairs.map((pair) => (
            <div className="watch-skipped-banner" key={pair.id}>
              <div>
                <p>
                  <strong>Watch paused for {pair.name}</strong>
                </p>
                <p>{watchHealth[pair.id].issues.join(" ")}</p>
                <p>Watching will resume when both folders are available.</p>
              </div>
            </div>
          ))}
        </aside>
      )}
      {watchSkipped && (
        <div className="watch-skipped-banner" role="alert">
          <p>
            Watch auto-sync skipped
            {skippedPairName ? ` for “${skippedPairName}”` : ""}:{" "}
            {watchSkipped.reason}
          </p>
          <button type="button" onClick={dismissWatchSkipped}>
            Dismiss
          </button>
        </div>
      )}
      <div className="pairs-panel">
        <PairList />
        <section className="pairs-main">
          {loadError ? (
            <div className="pairs-load-error" role="alert">
              <h2>Could not load folder pairs</h2>
              <p>{loadError}</p>
              <button type="button" onClick={() => void loadPairs()}>
                Retry
              </button>
            </div>
          ) : showEmpty ? (
            <div className="pairs-empty-state">
              <h2>No folder pairs</h2>
              <p>
                Create a pair to sync two folders with include/exclude filters
                and a sync mode.
              </p>
              <button
                type="button"
                className="btn-primary"
                onClick={startNewPair}
              >
                Create your first pair
              </button>
            </div>
          ) : hasEditing && editorOpen ? (
            <PairEditor onViewReport={onViewReport} />
          ) : selectedPair ? (
            <PairDetails
              pair={selectedPair}
              onViewReport={onViewReport}
              onViewPairHistory={onViewPairHistory}
              onInspectInSniffer={onInspectInSniffer}
              onFindDuplicates={onFindDuplicates}
            />
          ) : (
            <div className="pairs-hint">
              <p>Select a pair from the list or create a new one.</p>
              <button type="button" onClick={startNewPair}>
                New pair
              </button>
            </div>
          )}
        </section>
      </div>
    </>
  );
}
