import { useRunStore } from "../../hooks/useRunStore";
import {
  cancelConflictResolution,
  confirmConflictResolutionAndRun,
  loadConflictPage,
  refreshStaleConflictPreview,
  setConflictResolution,
} from "../../store/runStore";
import { ConflictDialog } from "./ConflictDialog";

const CONFLICT_PAGE_SIZE = 200;

export function RunConflictDialog({
  onRefreshPair,
  onFocusFallback,
}: {
  onRefreshPair: (pairId: string) => void;
  onFocusFallback: () => void;
}) {
  const pendingConflicts = useRunStore((s) => s.pendingConflicts);
  const conflictResolutions = useRunStore((s) => s.conflictResolutions);

  if (!pendingConflicts) {
    return null;
  }

  return (
    <ConflictDialog
      key={pendingConflicts.planId}
      conflicts={pendingConflicts.conflicts}
      resolutions={conflictResolutions}
      onChoose={setConflictResolution}
      onConfirm={() => void confirmConflictResolutionAndRun()}
      onCancel={cancelConflictResolution}
      page={Math.floor(pendingConflicts.cursor / CONFLICT_PAGE_SIZE) + 1}
      total={pendingConflicts.total}
      hasNextPage={pendingConflicts.nextCursor != null}
      hasPreviousPage={pendingConflicts.cursor > 0}
      loading={pendingConflicts.loading}
      onNextPage={() => void loadConflictPage(pendingConflicts.nextCursor ?? 0)}
      onPreviousPage={() =>
        void loadConflictPage(
          Math.max(0, pendingConflicts.cursor - CONFLICT_PAGE_SIZE),
        )
      }
      pageError={pendingConflicts.pageError}
      onRetryPage={() => {
        if (pendingConflicts.pageError) {
          void loadConflictPage(pendingConflicts.pageError.cursor);
        }
      }}
      onRefresh={() => {
        const pairId = refreshStaleConflictPreview();
        if (pairId) onRefreshPair(pairId);
      }}
      onFocusFallback={onFocusFallback}
    />
  );
}
