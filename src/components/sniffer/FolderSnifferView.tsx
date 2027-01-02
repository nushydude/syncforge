import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { openSnifferItem, showSnifferItemProperties } from "../../api/sniffer";
import { RecycleConfirmModal } from "../common/RecycleConfirmModal";
import { SnifferBreadcrumbBar } from "./SnifferBreadcrumbBar";
import { SnifferEntriesTable } from "./SnifferEntriesTable";
import { SnifferFilterBar } from "./SnifferFilterBar";
import { SnifferIssuesDrawer } from "./SnifferIssuesDrawer";
import { SnifferItemDetails } from "./SnifferItemDetails";
import { SnifferScanHeader } from "./SnifferScanHeader";
import { SnifferStorageMap } from "./SnifferStorageMap";
import { errorDetail, formatBytes, formatCount } from "./snifferFormat";
import { MAX_VISUAL_TILES, useSnifferController } from "./useSnifferController";

interface FolderSnifferViewProps {
  externalTarget?: { path: string; nonce: number } | null;
}

export function FolderSnifferView({
  externalTarget,
}: FolderSnifferViewProps = {}) {
  const ctrl = useSnifferController(externalTarget);
  const { scan, summary, directoryId, selected, pendingRecycle } = ctrl;

  return (
    <section className="sniffer-view" ref={ctrl.viewRef}>
      <SnifferScanHeader
        scan={scan}
        error={ctrl.error}
        mutationWarning={ctrl.mutationWarning}
        elapsed={ctrl.elapsed}
        canRetry={Boolean(scan?.rootNodeId)}
        onChooseFolder={() => void ctrl.chooseFolder()}
        onCancelScan={ctrl.cancelScan}
        onRetry={() =>
          scan && directoryId && void ctrl.loadResults(scan, directoryId)
        }
      />

      {scan?.rootNodeId && directoryId && (
        <section
          className="sniffer-results"
          aria-label="Indexed folder contents"
        >
          <SnifferBreadcrumbBar
            scan={scan}
            directoryId={directoryId}
            trail={ctrl.trail}
            history={ctrl.history}
            forward={ctrl.forward}
            refreshJob={ctrl.refreshJob}
            onNavigateToTrail={(nextTrail, mode) =>
              void ctrl.navigateToTrail(nextTrail, mode)
            }
            onRefresh={() =>
              void ctrl
                .startRefresh(directoryId)
                .catch((e) => ctrl.setError(errorDetail(e)))
            }
            onCancelRefresh={ctrl.cancelScan}
          />

          <SnifferFilterBar
            scope={ctrl.scope}
            search={ctrl.search}
            filtersOpen={ctrl.filtersOpen}
            filtered={ctrl.filtered}
            advancedFilterCount={ctrl.advancedFilterCount}
            kind={ctrl.kind}
            extension={ctrl.extension}
            minSize={ctrl.minSize}
            minUnit={ctrl.minUnit}
            maxSize={ctrl.maxSize}
            maxUnit={ctrl.maxUnit}
            modifiedFrom={ctrl.modifiedFrom}
            modifiedTo={ctrl.modifiedTo}
            onScopeChange={ctrl.setScope}
            onSearchChange={ctrl.setSearch}
            onToggleFilters={() => ctrl.setFiltersOpen((open) => !open)}
            onClearFilters={ctrl.clearFilters}
            onKindChange={ctrl.setKind}
            onExtensionChange={ctrl.setExtension}
            onMinSizeChange={ctrl.setMinSize}
            onMinUnitChange={ctrl.setMinUnit}
            onMaxSizeChange={ctrl.setMaxSize}
            onMaxUnitChange={ctrl.setMaxUnit}
            onModifiedFromChange={ctrl.setModifiedFrom}
            onModifiedToChange={ctrl.setModifiedTo}
          />

          {summary && (
            <>
              <div className="sniffer-summary">
                <div>
                  <strong>{formatBytes(summary.logicalBytes)}</strong>
                  <span>Logical size</span>
                </div>
                <div>
                  <strong>{formatCount(summary.folders)}</strong>
                  <span>Subfolders</span>
                </div>
                <div>
                  <strong>{formatCount(summary.files)}</strong>
                  <span>Files</span>
                </div>
                <div>
                  <strong>{formatCount(summary.zeroSizeCount)}</strong>
                  <span>Zero-size items</span>
                </div>
              </div>
              {(!summary.coverageComplete || scan.status === "cancelled") && (
                <p className="form-warning" role="status">
                  Partial{scan.status === "cancelled" ? " — cancelled" : ""}.
                  Some entries could not be measured; unknown folders are not
                  treated as empty.
                </p>
              )}
              {(summary.stale || scan.stale) && (
                <p className="form-warning" role="status">
                  Stale — files changed after this observation. Refresh to
                  measure again.
                </p>
              )}
              {BigInt(scan.issueCount) > 0n && (
                <button
                  type="button"
                  onClick={() => {
                    const opening = !ctrl.issuesOpen;
                    ctrl.setIssuesOpen(opening);
                    if (opening && !ctrl.issues) {
                      ctrl.setIssueCursors([undefined]);
                      ctrl.setIssuePageIndex(0);
                      void ctrl.loadIssuePage();
                    }
                  }}
                >
                  {formatCount(scan.issueCount)} scan issues
                </button>
              )}
              {ctrl.issuesOpen && ctrl.issues && (
                <SnifferIssuesDrawer
                  issues={ctrl.issues}
                  issuePageIndex={ctrl.issuePageIndex}
                  onPrevPage={() => {
                    const nextIndex = ctrl.issuePageIndex - 1;
                    ctrl.setIssuePageIndex(nextIndex);
                    void ctrl.loadIssuePage(ctrl.issueCursors[nextIndex]);
                  }}
                  onNextPage={() => {
                    if (!ctrl.issues?.nextCursor) return;
                    const nextIndex = ctrl.issuePageIndex + 1;
                    const nextCursor = ctrl.issues.nextCursor;
                    ctrl.setIssueCursors((items) => [
                      ...items.slice(0, nextIndex),
                      nextCursor ?? undefined,
                    ]);
                    ctrl.setIssuePageIndex(nextIndex);
                    void ctrl.loadIssuePage(nextCursor);
                  }}
                />
              )}
              <SnifferStorageMap
                filtered={ctrl.filtered}
                maxVisualTiles={MAX_VISUAL_TILES}
                mapTotalFormatted={ctrl.mapTotalFormatted}
                mapHidden={ctrl.mapHidden}
                otherOpen={ctrl.otherOpen}
                hasOtherTile={summary.tiles.some(
                  (tile) => tile.kind === "other",
                )}
                tileViews={ctrl.tileViews}
                onToggleHidden={() => ctrl.setMapHidden((hidden) => !hidden)}
                onClickOther={() => {
                  ctrl.setOtherOpen(true);
                  document
                    .querySelector<HTMLTableElement>(".sniffer-table")
                    ?.focus();
                }}
                onCloseOther={() => ctrl.setOtherOpen(false)}
                onSelectTileNode={ctrl.selectTileNode}
              />
            </>
          )}

          <SnifferEntriesTable
            scan={scan}
            page={ctrl.page}
            scope={ctrl.scope}
            sortBy={ctrl.sortBy}
            sortDirection={ctrl.sortDirection}
            selected={selected}
            checkedIds={ctrl.checkedIds}
            checkedCount={ctrl.checkedEntries.length}
            checkedTotalBytes={ctrl.checkedTotalBytes}
            actionPending={ctrl.actionPending}
            pageIndex={ctrl.pageIndex}
            loading={ctrl.loading}
            onRefreshProvisional={() =>
              void ctrl.loadResults(
                scan,
                directoryId,
                ctrl.cursors[ctrl.pageIndex],
              )
            }
            onSort={(key) => {
              if (ctrl.sortBy === key)
                ctrl.setSortDirection((value) =>
                  value === "asc" ? "desc" : "asc",
                );
              else ctrl.setSortBy(key);
            }}
            onSelect={ctrl.setSelected}
            onToggleChecked={ctrl.toggleChecked}
            onToggleAllChecked={ctrl.toggleAllCheckedOnPage}
            onClearChecked={ctrl.clearChecked}
            onBatchRecycle={() => void ctrl.prepareBatchRecycle()}
            onNavigate={(entry) => void ctrl.navigate(entry)}
            onPrevPage={() => ctrl.setPageIndex((value) => value - 1)}
            onNextPage={() => {
              const nextCursor = ctrl.page?.nextCursor;
              if (!nextCursor) return;
              ctrl.setCursors((items) => [
                ...items.slice(0, ctrl.pageIndex + 1),
                nextCursor,
              ]);
              ctrl.setPageIndex((value) => value + 1);
            }}
          />

          {selected && (
            <SnifferItemDetails
              scan={scan}
              selected={selected}
              actionPending={ctrl.actionPending}
              onOpenFolder={() => void ctrl.navigate(selected)}
              onOpenExternally={() =>
                void openSnifferItem(scan.id, selected.nodeId).catch((e) =>
                  ctrl.setError({ ...errorDetail(e), operation: "open" }),
                )
              }
              onShowInExplorer={() =>
                void revealItemInDir(selected.fullPath).catch((e) =>
                  ctrl.setError({ ...errorDetail(e), operation: "open" }),
                )
              }
              onCopyPath={() =>
                void navigator.clipboard
                  .writeText(selected.fullPath)
                  .catch((e) =>
                    ctrl.setError({ ...errorDetail(e), operation: "copy" }),
                  )
              }
              onShowProperties={() =>
                void showSnifferItemProperties(scan.id, selected.nodeId).catch(
                  (e) => ctrl.setError(errorDetail(e)),
                )
              }
              onRename={() => void ctrl.runAction("rename")}
              onRecycle={() => void ctrl.runAction("recycle")}
            />
          )}
        </section>
      )}

      <RecycleConfirmModal
        open={pendingRecycle.length > 0}
        title={
          pendingRecycle.length === 1
            ? "Move to Recycle Bin?"
            : `Move ${pendingRecycle.length} items to Recycle Bin?`
        }
        description="SyncForge will re-verify live item identity immediately before moving each item to the Windows Recycle Bin."
        metaBadges={
          pendingRecycle.length === 1
            ? [
                pendingRecycle[0].entry.kind === "directory"
                  ? "Folder"
                  : "File",
                formatBytes(pendingRecycle[0].entry.logicalSize),
                ...(pendingRecycle[0].entry.kind === "directory"
                  ? [`${formatCount(pendingRecycle[0].entry.files)} files`]
                  : []),
              ]
            : pendingRecycle.length > 1
              ? [
                  `${pendingRecycle.length} items`,
                  formatBytes(
                    pendingRecycle
                      .reduce(
                        (sum, item) => sum + BigInt(item.entry.logicalSize),
                        0n,
                      )
                      .toString(),
                  ),
                ]
              : []
        }
        paths={pendingRecycle.map((item) => item.review.fullPath)}
        busy={ctrl.actionPending}
        error={ctrl.recycleError}
        onCancel={() => {
          ctrl.setPendingRecycle([]);
          ctrl.setRecycleError(null);
        }}
        onConfirm={() => {
          if (pendingRecycle.length === 0) return;
          const refreshDir =
            pendingRecycle.length === 1
              ? (pendingRecycle[0].entry.parentId ?? directoryId)
              : directoryId;
          void ctrl.executeReviewedActions(
            pendingRecycle.map((item) => ({
              token: item.review.token,
              nodeId: item.entry.nodeId,
            })),
            refreshDir,
            "recycle",
          );
        }}
      />
    </section>
  );
}
