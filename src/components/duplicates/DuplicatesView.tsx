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

  return (
    <section className="duplicates-view">
      <header className="workspace-header">
        <div>
          <h2>Find duplicate files</h2>
          <p>
            Scan one folder, review duplicate candidates, and move unwanted
            copies in Explorer.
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
          activeSelectedId={ctrl.activeSelectedId}
          selectedFile={ctrl.selectedFile}
          selectedCount={ctrl.selectedCount}
          selectedBytes={ctrl.selectedBytes}
          canRecycleSelected={ctrl.canRecycleSelected}
          onRetryPage={ctrl.retryCurrentPage}
          onSelectGroup={ctrl.selectGroup}
          onGroupCursorChange={ctrl.changeGroupCursor}
          onMemberCursorChange={ctrl.changeMemberCursor}
          onToggleFile={ctrl.togglePath}
          onSetKeeper={ctrl.setKeeper}
          onOpenInExplorer={() => void ctrl.openSelectedInExplorer()}
          onRequestRecycle={ctrl.openRecycleModal}
        />
      )}

      <RecycleConfirmModal
        open={ctrl.recycleModalOpen && ctrl.selectedFile !== null}
        title="Move duplicate to Recycle Bin?"
        description="SyncForge will re-verify live file identity, BLAKE3 content hash, and your protected Keeper copy immediately before moving this duplicate to the Windows Recycle Bin."
        metaBadges={
          ctrl.selectedFile
            ? [
                "Exact content duplicate",
                formatBytes(ctrl.selectedFile.size),
                "Keeper remains protected",
              ]
            : []
        }
        paths={ctrl.selectedFile ? [ctrl.selectedFile.relativePath] : []}
        busy={ctrl.cleaning}
        error={ctrl.recycleError}
        onCancel={ctrl.closeRecycleModal}
        onConfirm={() => void ctrl.confirmRecycleSelected()}
      />
    </section>
  );
}
