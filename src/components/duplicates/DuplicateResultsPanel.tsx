import type {
  DuplicateGroupsPage,
  DuplicateMembersPage,
  DuplicateResultSummary,
} from "../../types";
import { formatBytes, groupTitle } from "./duplicatesFormat";

interface DuplicateResultsPanelProps {
  result: DuplicateResultSummary;
  groupPage: DuplicateGroupsPage | null;
  memberPage: DuplicateMembersPage | null;
  activeGroup: string | null;
  groupCursor: number;
  memberCursor: number;
  pageError: string | null;
  cleaning: boolean;
  cleanupAvailable: boolean;
  recycledIds: ReadonlySet<string>;
  activeKeeperId: string | null;
  activeSelectedIds: ReadonlySet<string>;
  eligibleNonKeeperCount: number;
  recyclableCount: number;
  selectedCount: number;
  selectedBytes: number;
  canRecycleSelected: boolean;
  onlyKeeperSelected: boolean;
  onRetryPage: () => void;
  onSelectGroup: (groupId: string) => void;
  onGroupCursorChange: (nextCursor: number) => void;
  onMemberCursorChange: (nextCursor: number) => void;
  onToggleFile: (itemId: string) => void;
  onSelectAllNonKeepers: () => void;
  onClearSelection: () => void;
  onSetKeeper: (groupId: string, itemId: string) => void;
  onOpenInExplorer: () => void;
  onRequestRecycle: () => void;
}

export function DuplicateResultsPanel({
  result,
  groupPage,
  memberPage,
  activeGroup,
  groupCursor,
  memberCursor,
  pageError,
  cleaning,
  cleanupAvailable,
  recycledIds,
  activeKeeperId,
  activeSelectedIds,
  eligibleNonKeeperCount,
  recyclableCount,
  selectedCount,
  selectedBytes,
  canRecycleSelected,
  onlyKeeperSelected,
  onRetryPage,
  onSelectGroup,
  onGroupCursorChange,
  onMemberCursorChange,
  onToggleFile,
  onSelectAllNonKeepers,
  onClearSelection,
  onSetKeeper,
  onOpenInExplorer,
  onRequestRecycle,
}: DuplicateResultsPanelProps) {
  return (
    <>
      <div className="duplicate-summary" aria-live="polite">
        <div>
          <strong>{result.scannedFiles.toLocaleString()}</strong>
          <span>files scanned</span>
        </div>
        <div>
          <strong>{result.groupCount.toLocaleString()}</strong>
          <span>duplicate groups</span>
        </div>
        <div>
          <strong>{formatBytes(result.potentialSavingsBytes)}</strong>
          <span>potential savings</span>
        </div>
        {result.mode === "hash" && (
          <div>
            <strong>{result.hashedFiles.toLocaleString()}</strong>
            <span>files hashed</span>
          </div>
        )}
      </div>

      {result.skippedFiles > 0 && (
        <p className="form-warning" role="status">
          {result.skippedFiles} file{result.skippedFiles === 1 ? "" : "s"} could
          not be scanned.
        </p>
      )}
      {result.warnings.length > 0 && (
        <details className="duplicate-warnings">
          <summary>Show scan warnings ({result.warnings.length})</summary>
          <ul>
            {result.warnings.map((warning) => (
              <li key={warning}>{warning}</li>
            ))}
          </ul>
        </details>
      )}

      {result.groupCount === 0 ? (
        <p className="duplicates-empty">
          No duplicate candidates found with this matching method.
        </p>
      ) : (
        <div className="duplicate-groups">
          {pageError && (
            <p role="alert">
              Could not load results: {pageError}{" "}
              <button type="button" onClick={onRetryPage}>
                Retry
              </button>
            </p>
          )}
          <nav aria-label="Duplicate groups">
            {groupPage?.revision === result.revision &&
              groupPage.groups.map((group) => (
                <button
                  type="button"
                  key={group.id}
                  aria-pressed={activeGroup === group.id}
                  onClick={() => onSelectGroup(group.id)}
                >
                  {groupTitle(group, result.mode)} ({group.fileCount})
                </button>
              ))}
            <button
              type="button"
              disabled={cleaning || groupCursor === 0}
              onClick={() => onGroupCursorChange(Math.max(0, groupCursor - 50))}
            >
              Previous groups
            </button>
            <button
              type="button"
              disabled={cleaning || groupPage?.nextCursor == null}
              onClick={() => {
                if (groupPage?.nextCursor != null) {
                  onGroupCursorChange(groupPage.nextCursor);
                }
              }}
            >
              Next groups
            </button>
          </nav>
          {memberPage?.revision === result.revision &&
            memberPage.groupId === activeGroup && (
              <article className="duplicate-group">
                {result.mode !== "hash" && (
                  <p className="form-warning" role="status">
                    In-app Recycle Bin is disabled for heuristic modes (File
                    size / Filename) because files may have different contents.
                    Use Open in Explorer to inspect before removing.
                  </p>
                )}
                {result.mode === "hash" && cleanupAvailable && (
                  <div className="duplicate-group-toolbar">
                    <button
                      type="button"
                      className="btn-sm"
                      disabled={cleaning || eligibleNonKeeperCount === 0}
                      onClick={onSelectAllNonKeepers}
                    >
                      Select non-keepers ({eligibleNonKeeperCount})
                    </button>
                    {selectedCount > 0 && (
                      <button
                        type="button"
                        className="btn-sm"
                        disabled={cleaning}
                        onClick={onClearSelection}
                      >
                        Clear selection
                      </button>
                    )}
                  </div>
                )}
                <ul className="duplicate-file-list">
                  {memberPage.files.map((file) => {
                    const isRecycled = Boolean(
                      file.id && recycledIds.has(file.id),
                    );
                    const isKeeper = Boolean(
                      result.mode === "hash" &&
                      file.id &&
                      file.id === activeKeeperId,
                    );
                    return (
                      <li key={file.id ?? file.relativePath}>
                        <label className="duplicate-file-row">
                          <input
                            type="checkbox"
                            checked={
                              Boolean(file.id) &&
                              activeSelectedIds.has(file.id!)
                            }
                            onChange={() => file.id && onToggleFile(file.id)}
                            disabled={
                              cleaning ||
                              !cleanupAvailable ||
                              !file.id ||
                              !file.fingerprint ||
                              isRecycled
                            }
                          />
                          <span className="duplicate-file-path">
                            {file.relativePath}
                          </span>
                          <span className="duplicate-file-size">
                            {formatBytes(file.size)}
                          </span>
                          {isRecycled ? (
                            <span className="sf-pill">Recycled</span>
                          ) : isKeeper ? (
                            <span className="sf-pill sf-pill-success">
                              Keeper
                            </span>
                          ) : result.mode === "hash" && file.id ? (
                            <button
                              type="button"
                              onClick={(event) => {
                                event.preventDefault();
                                if (activeGroup && file.id) {
                                  onSetKeeper(activeGroup, file.id);
                                }
                              }}
                            >
                              Set as Keeper
                            </button>
                          ) : null}
                        </label>
                      </li>
                    );
                  })}
                </ul>
                <button
                  type="button"
                  disabled={cleaning || memberCursor === 0}
                  onClick={() =>
                    onMemberCursorChange(Math.max(0, memberCursor - 50))
                  }
                >
                  Previous files
                </button>
                <button
                  type="button"
                  disabled={cleaning || memberPage.nextCursor == null}
                  onClick={() => {
                    if (memberPage.nextCursor != null) {
                      onMemberCursorChange(memberPage.nextCursor);
                    }
                  }}
                >
                  Next files
                </button>
              </article>
            )}
        </div>
      )}

      {selectedCount > 0 && (
        <div className="duplicate-selection-bar">
          <span>
            {selectedCount} selected - {formatBytes(selectedBytes)}
          </span>
          <div className="duplicate-selection-actions">
            <button
              type="button"
              onClick={onOpenInExplorer}
              disabled={cleaning || selectedCount !== 1}
              title={
                selectedCount !== 1
                  ? "Select a single file to open in Explorer"
                  : undefined
              }
            >
              {cleaning ? "Opening..." : "Open in Explorer"}
            </button>
            {result.mode === "hash" && (
              <button
                type="button"
                className="btn-danger-soft"
                disabled={cleaning || !canRecycleSelected}
                title={
                  onlyKeeperSelected
                    ? "Protected Keeper copy cannot be recycled"
                    : undefined
                }
                onClick={onRequestRecycle}
              >
                {recyclableCount > 1
                  ? `Move ${recyclableCount} to Recycle Bin`
                  : "Move to Recycle Bin"}
              </button>
            )}
          </div>
        </div>
      )}
    </>
  );
}
