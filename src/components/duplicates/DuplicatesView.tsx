import { RecycleConfirmModal } from "../common/RecycleConfirmModal";
import { DuplicateResultsPanel } from "./DuplicateResultsPanel";
import { DuplicateScanControls } from "./DuplicateScanControls";
import { formatBytes } from "./duplicatesFormat";
import { useDuplicateScan } from "./useDuplicateScan";

interface DuplicatesViewProps {
  externalTarget?: { path: string; nonce: number } | null;
}

export function DuplicatesView({ externalTarget }: DuplicatesViewProps = {}) {
  const ctrl = useDuplicateScan(externalTarget);
  const recycleCount = ctrl.recyclableFiles.length;

  return (
    <section className="duplicates-view">
      <header className="workspace-header">
        <div>
          <h2>Find duplicate files</h2>
          <p>
            Scan one folder, review duplicate candidates, and clean up unwanted
            copies safely.
          </p>
        </div>
      </header>

      <DuplicateScanControls
        root={ctrl.root}
        mode={ctrl.mode}
        job={ctrl.job}
        scanning={ctrl.scanning}
        cancelling={ctrl.cancelling}
        cleaning={ctrl.cleaning}
        loadingJob={ctrl.loadingJob}
        onRootChange={ctrl.setRoot}
        onModeChange={ctrl.setMode}
        onChooseFolder={() => void ctrl.chooseFolder()}
        onScan={() => void ctrl.scan()}
        onCancel={() => void ctrl.cancelScan()}
        onResume={() => void ctrl.resume()}
      />

      {ctrl.error && (
        <p className="form-error" role="alert">
          {ctrl.error}
        </p>
      )}
      {ctrl.handoffMessage && (
        <p ref={ctrl.handoffStatusRef} role="status" tabIndex={-1}>
          {ctrl.handoffMessage}
        </p>
      )}
      {ctrl.result && !ctrl.cleanupAvailable && (
        <p className="form-warning">
          You can browse these results. Opening a reviewed file in Explorer
          requires a fresh Windows scan.
        </p>
      )}

      {ctrl.result && (
        <DuplicateResultsPanel
          result={ctrl.result}
          groupPage={ctrl.groupPage}
          memberPage={ctrl.memberPage}
          activeGroup={ctrl.activeGroup}
          groupCursor={ctrl.groupCursor}
          memberCursor={ctrl.memberCursor}
          pageError={ctrl.pageError}
          cleaning={ctrl.cleaning}
          cleanupAvailable={ctrl.cleanupAvailable}
          recycledIds={ctrl.recycledIds}
          activeKeeperId={ctrl.activeKeeperId}
          activeSelectedIds={ctrl.activeSelectedIds}
          eligibleNonKeeperCount={ctrl.eligibleNonKeeperCount}
          recyclableCount={recycleCount}
          selectedCount={ctrl.selectedCount}
          selectedBytes={ctrl.selectedBytes}
          canRecycleSelected={ctrl.canRecycleSelected}
          onlyKeeperSelected={ctrl.onlyKeeperSelected}
          onRetryPage={ctrl.retryCurrentPage}
          onSelectGroup={ctrl.selectGroup}
          onGroupCursorChange={ctrl.changeGroupCursor}
          onMemberCursorChange={ctrl.changeMemberCursor}
          onToggleFile={ctrl.togglePath}
          onSelectAllNonKeepers={ctrl.selectAllNonKeepers}
          onClearSelection={ctrl.clearSelection}
          onSetKeeper={ctrl.setKeeper}
          onOpenInExplorer={() => void ctrl.openSelectedInExplorer()}
          onRequestRecycle={ctrl.openRecycleModal}
        />
      )}

      <RecycleConfirmModal
        open={ctrl.recycleModalOpen && recycleCount > 0}
        title={
          recycleCount === 1
            ? "Move duplicate to Recycle Bin?"
            : `Move ${recycleCount} duplicates to Recycle Bin?`
        }
        description="SyncForge will re-verify live file identity, BLAKE3 content hash, and your protected Keeper copy immediately before moving each duplicate to the Windows Recycle Bin."
        metaBadges={
          recycleCount > 0
            ? [
                recycleCount === 1
                  ? "Exact content duplicate"
                  : `${recycleCount} exact duplicates`,
                formatBytes(ctrl.recyclableBytes),
                "Keeper remains protected",
              ]
            : []
        }
        paths={ctrl.recyclableFiles.map((file) => file.relativePath)}
        busy={ctrl.cleaning}
        error={ctrl.recycleError}
        onCancel={ctrl.closeRecycleModal}
        onConfirm={() => void ctrl.confirmRecycleSelected()}
      />
    </section>
  );
}
