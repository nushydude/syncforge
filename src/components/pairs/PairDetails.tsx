import { useCallback, useEffect, useRef, useState } from "react";
import { PreviewResults } from "../preview/PreviewResults";
import { PreviewScanProgress } from "../preview/PreviewScanProgress";
import { RunProgress } from "../run/RunProgress";
import { usePairsStore } from "../../hooks/usePairsStore";
import { useRunStore } from "../../hooks/useRunStore";
import { formatDisplayPath } from "../../lib/formatPath";
import type { PairsStoreState } from "../../store/pairsStore";
import {
  beginEdit,
  emptyPairPreview,
  isPreviewRefreshRequired,
  markPreviewReviewed,
} from "../../store/pairsStore";
import {
  cancelPairPreview,
  enqueuePairPreview,
  enqueuePairRun,
  isPairBusy,
  queuePosition,
} from "../../store/runStore";
import type { RunStoreState } from "../../store/runStore";
import type { ConflictPolicy, FolderPair, SyncMode } from "../../types";
import { LastSyncedText } from "./LastSyncedText";

interface PairDetailsProps {
  pair: FolderPair;
  onViewReport?: (runId: string) => void;
  onViewPairHistory?: (pairId: string) => void;
  onInspectInSniffer?: (path: string) => void;
  onFindDuplicates?: (path: string) => void;
}

function modeLabel(mode: SyncMode): string {
  switch (mode) {
    case "synchronize":
      return "Synchronize both ways";
    case "echo":
      return "Echo left to right";
    case "contribute":
      return "Contribute to both folders";
  }
}

function conflictPolicyLabel(policy: ConflictPolicy): string {
  switch (policy) {
    case "newerWins":
      return "Newer file wins";
    case "left":
      return "Always use left";
    case "right":
      return "Always use right";
    case "keepBoth":
      return "Keep both files";
    case "ask":
      return "Ask before resolving";
  }
}

function listLabel(values: string[]): string {
  return values.length > 0 ? values.join(", ") : "None";
}

export function PairDetails({
  pair,
  onViewReport,
  onViewPairHistory,
  onInspectInSniffer,
  onFindDuplicates,
}: PairDetailsProps) {
  const [showResults, setShowResults] = useState(false);
  const resultsTitleRef = useRef<HTMLHeadingElement>(null);
  const resultsTriggerRef = useRef<HTMLButtonElement>(null);
  const {
    plan: previewPlan,
    reviewRequired: previewReviewRequired,
    queued: previewQueued,
    loading: previewLoading,
    error: previewError,
    startedAt: scanStartedAt,
    scannedEntries,
    scanSide,
    scanPath,
  } = usePairsStore(
    useCallback(
      (s: PairsStoreState) => s.previews[pair.id] ?? emptyPairPreview,
      [pair.id],
    ),
  );
  const { busy, scanPosition, watchStatus } = useRunStore(
    useCallback(
      (s: RunStoreState) => ({
        busy: isPairBusy(s, pair.id),
        scanPosition: queuePosition(s, pair.id, "preview"),
        watchStatus: s.watchHealth[pair.id]?.status,
      }),
      [pair.id],
    ),
  );
  const lastSyncedAt = usePairsStore(
    useCallback(
      (s: PairsStoreState) => s.lastSyncedAtByPair[pair.id],
      [pair.id],
    ),
  );
  const previewNeedsRefresh = isPreviewRefreshRequired(previewError);
  const scanBusy = previewLoading || previewQueued;
  // Warnings still deserve a look, so only a warning-free empty plan is "clean".
  const previewIsClean =
    previewPlan !== null &&
    (previewPlan.actionCount ?? previewPlan.actions.length) === 0 &&
    (previewPlan.scanWarnings?.length ?? 0) === 0;

  useEffect(() => {
    setShowResults(false);
  }, [pair.id, previewPlan]);

  useEffect(() => {
    if (showResults) {
      window.requestAnimationFrame(() => resultsTitleRef.current?.focus());
    }
  }, [showResults]);

  return (
    <section className="pair-details" aria-labelledby="pair-details-title">
      <header className="pair-details-header">
        <div>
          <div className="pair-details-title-row">
            <h2 id="pair-details-title">{pair.name}</h2>
            <span
              className={pair.enabled ? "sf-pill sf-pill-success" : "sf-pill"}
            >
              {pair.enabled ? "Enabled" : "Disabled"}
            </span>
          </div>
          <p className="pair-details-subtitle">Folder pair details</p>
        </div>
        {/* While a scan is queued or running, cancelling is the only action —
            showing disabled Edit/Run buttons just invites dead clicks. The
            status card below already says what is happening. */}
        {!scanBusy && (
          <div className="pair-details-actions">
            {onViewPairHistory && (
              <button type="button" onClick={() => onViewPairHistory(pair.id)}>
                History
              </button>
            )}
            <button type="button" onClick={beginEdit} disabled={busy}>
              Edit pair
            </button>
            <button
              type="button"
              className="btn-secondary"
              onClick={() => enqueuePairPreview(pair)}
            >
              {previewNeedsRefresh ? "Refresh preview" : "Preview sync"}
            </button>
            <button
              type="button"
              className="btn-primary"
              disabled={busy || previewNeedsRefresh || previewReviewRequired}
              onClick={() => enqueuePairRun(pair)}
            >
              {busy ? "Queued…" : "Run sync"}
            </button>
          </div>
        )}
      </header>

      {/* Live scan and sync status stay directly under the header. */}
      <PreviewScanProgress
        pairName={pair.name}
        loading={previewLoading}
        queued={previewQueued}
        position={scanPosition}
        startedAt={scanStartedAt}
        scannedEntries={scannedEntries}
        scanSide={scanSide}
        scanPath={scanPath}
        onCancel={() => void cancelPairPreview(pair.id)}
      />
      <RunProgress pairId={pair.id} onViewReport={onViewReport} />

      {showResults && previewPlan ? (
        <>
          <button
            type="button"
            className="preview-back-button"
            onClick={() => {
              setShowResults(false);
              window.requestAnimationFrame(() =>
                resultsTriggerRef.current?.focus(),
              );
            }}
          >
            ← Back to pair details
          </button>
          <PreviewResults
            plan={previewPlan}
            pair={pair}
            resultsTitleRef={resultsTitleRef}
          />
        </>
      ) : (
        <>
          {previewPlan && !previewLoading && (
            <section
              className={
                previewIsClean
                  ? "preview-ready-card preview-ready-clean"
                  : "preview-ready-card"
              }
              aria-live="polite"
            >
              <div>
                <strong>
                  {previewIsClean ? "Nothing to sync" : "Preview ready"}
                </strong>
                <p>
                  {previewIsClean
                    ? "Both folders are already identical."
                    : "Review the planned changes before syncing."}
                </p>
              </div>
              {/* A clean result has nothing to page through — do not make the
                  user click into an empty table to learn that. */}
              {!previewIsClean && (
                <button
                  ref={resultsTriggerRef}
                  type="button"
                  onClick={() => {
                    if (previewPlan?.planId)
                      markPreviewReviewed(pair.id, previewPlan.planId);
                    setShowResults(true);
                  }}
                >
                  {previewReviewRequired
                    ? "Review refreshed preview"
                    : "View results"}
                </button>
              )}
            </section>
          )}

          <div className="pair-details-grid">
            <dl className="pair-roots-grid">
              <div className="sf-card">
                <dt>Left folder</dt>
                <dd className="pair-details-value-path">
                  {formatDisplayPath(pair.leftPath)}
                </dd>
                {(onInspectInSniffer || onFindDuplicates) && (
                  <dd className="pair-root-actions">
                    {onInspectInSniffer && (
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={() => onInspectInSniffer(pair.leftPath)}
                      >
                        Sniff
                      </button>
                    )}
                    {onFindDuplicates && (
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={() => onFindDuplicates(pair.leftPath)}
                      >
                        Duplicates
                      </button>
                    )}
                  </dd>
                )}
              </div>
              <div className="sf-card">
                <dt>Right folder</dt>
                <dd className="pair-details-value-path">
                  {formatDisplayPath(pair.rightPath)}
                </dd>
                {(onInspectInSniffer || onFindDuplicates) && (
                  <dd className="pair-root-actions">
                    {onInspectInSniffer && (
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={() => onInspectInSniffer(pair.rightPath)}
                      >
                        Sniff
                      </button>
                    )}
                    {onFindDuplicates && (
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={() => onFindDuplicates(pair.rightPath)}
                      >
                        Duplicates
                      </button>
                    )}
                  </dd>
                )}
              </div>
            </dl>

            <dl className="pair-meta-grid">
              <div className="sf-card">
                <dt>Sync mode</dt>
                <dd>{modeLabel(pair.mode)}</dd>
              </div>
              <div className="sf-card">
                <dt>Conflict policy</dt>
                <dd>{conflictPolicyLabel(pair.conflictPolicy)}</dd>
              </div>
              <div className="sf-card">
                <dt>On file errors</dt>
                <dd>
                  {pair.continueOnError ? "Continue syncing" : "Stop sync"}
                </dd>
              </div>
              <div className="sf-card">
                <dt>Last synced</dt>
                <dd>
                  <LastSyncedText timestamp={lastSyncedAt} />
                </dd>
              </div>
              <div className="sf-card">
                <dt>Watch for changes</dt>
                <dd>
                  {!pair.watchEnabled || !pair.enabled
                    ? "Disabled"
                    : watchStatus === "watching"
                      ? "Watching"
                      : watchStatus === "degraded"
                        ? "Paused"
                        : "Enabled"}
                </dd>
              </div>
              <div className="sf-card">
                <dt>Scheduled sync</dt>
                <dd>
                  {pair.scheduleEnabled
                    ? `Enabled${pair.scheduleCron ? ` (${pair.scheduleCron})` : ""}`
                    : "Disabled"}
                </dd>
              </div>
            </dl>

            <dl className="sf-card pair-details-filters">
              <div>
                <dt>Include filters</dt>
                <dd>{listLabel(pair.filters.include)}</dd>
              </div>
              <div>
                <dt>Exclude filters</dt>
                <dd>{listLabel(pair.filters.exclude)}</dd>
              </div>
            </dl>
          </div>
          {previewError && (
            <p className="preview-error" role="alert">
              {previewError}
            </p>
          )}
        </>
      )}
    </section>
  );
}
