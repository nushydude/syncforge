import {
  PairPreviewReadyCard,
  PairPreviewResultsView,
} from "../preview/PairPreviewPanel";
import { PreviewScanProgress } from "../preview/PreviewScanProgress";
import { usePairPreview } from "../preview/usePairPreview";
import { RunProgress } from "../run/RunProgress";
import { useCallback, useId, useState } from "react";
import { usePairsStore } from "../../hooks/usePairsStore";
import { useRunStore } from "../../hooks/useRunStore";
import {
  cancelEdit,
  deleteSelected,
  pickFolderForSide,
  saveEditing,
  updateEditing,
} from "../../store/pairsStore";
import type { PairsStoreState } from "../../store/pairsStore";
import { requestConfirm } from "../../store/dialogStore";
import {
  cancelPairPreview,
  enqueuePairPreview,
  getPairRun,
  isPairBusy,
  queuePosition,
  requestPairRun,
} from "../../store/runStore";
import type { RunStoreState } from "../../store/runStore";
import { ConflictPolicySelector } from "./ConflictPolicySelector";
import { FilterEditor } from "./FilterEditor";
import { ModeSelector } from "./ModeSelector";

const selectPairEditor = (s: PairsStoreState) => ({
  editing: s.editing,
  saving: s.saving,
  validationErrors: s.validationErrors,
  error: s.error,
  selectedId: s.selectedId,
  watchWarning: s.watchWarning,
  scheduleError: s.scheduleError,
  scheduleDescription: s.scheduleDescription,
});

export function PairEditor({
  onViewReport,
}: { onViewReport?: (runId: string) => void } = {}) {
  const {
    editing,
    saving,
    validationErrors,
    error,
    selectedId,
    watchWarning,
    scheduleError,
    scheduleDescription,
  } = usePairsStore(selectPairEditor);
  const editingId = editing?.id ?? "";
  const {
    preview: {
      plan: previewPlan,
      reviewRequired: previewReviewRequired,
      queued: previewQueued,
      loading: previewLoading,
      error: previewError,
      startedAt: scanStartedAt,
      scannedEntries,
      scanSide,
      scanPath,
    },
    showResults,
    setShowResults,
    resultsTitleRef,
    resultsTriggerRef,
    previewNeedsRefresh,
    previewIsClean,
  } = usePairPreview(editingId);
  const {
    busy: runInProgress,
    scanPosition,
    runError,
  } = useRunStore(
    useCallback(
      (s: RunStoreState) => ({
        busy: isPairBusy(s, editingId),
        scanPosition: queuePosition(s, editingId, "preview"),
        runError: getPairRun(s, editingId)?.error,
      }),
      [editingId],
    ),
  );
  const [rootAttempt, setRootAttempt] = useState<{
    roots: string;
    action: "save" | "preview" | "run";
  }>();
  const rootErrorId = useId();

  if (!editing) {
    return null;
  }

  const isNew = !editing.id;
  const roots = JSON.stringify([
    editing.id,
    editing.leftPath,
    editing.rightPath,
  ]);
  const rootAttemptError =
    rootAttempt?.action === "save"
      ? error
      : rootAttempt?.action === "preview"
        ? previewError
        : runError;
  const rootError =
    rootAttempt?.roots === roots &&
    rootAttemptError?.startsWith("Invalid folder pair:")
      ? rootAttemptError
      : undefined;

  return (
    <form
      className="pair-editor"
      onSubmit={(e) => {
        e.preventDefault();
        if (runInProgress) return;
        setRootAttempt({ roots, action: "save" });
        void saveEditing();
      }}
    >
      <header className="pair-editor-header">
        <h2>{isNew ? "New folder pair" : "Edit folder pair"}</h2>
      </header>

      {/* Live scan and sync status stay directly under the header. */}
      {!isNew && (
        <PreviewScanProgress
          pairName={editing.name}
          loading={previewLoading}
          queued={previewQueued}
          position={scanPosition}
          startedAt={scanStartedAt}
          scannedEntries={scannedEntries}
          scanSide={scanSide}
          scanPath={scanPath}
          onCancel={() => void cancelPairPreview(editingId)}
        />
      )}
      {!isNew && (
        <RunProgress
          pairId={editing.id}
          onViewReport={onViewReport}
          inlineError={rootError}
        />
      )}

      {error && error !== rootError && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      {validationErrors.length > 0 && (
        <ul className="validation-errors" role="alert">
          {validationErrors.map((msg) => (
            <li key={msg}>{msg}</li>
          ))}
        </ul>
      )}

      <label className="field">
        Name
        <input
          type="text"
          value={editing.name}
          onChange={(e) => updateEditing({ name: e.target.value })}
          placeholder="e.g. Documents backup"
          disabled={saving}
          required
        />
      </label>

      <label className="field">
        Left folder
        <div className="path-row">
          <input
            type="text"
            value={editing.leftPath}
            onChange={(e) => updateEditing({ leftPath: e.target.value })}
            placeholder="C:\Users\you\Documents"
            disabled={saving}
            aria-invalid={!!rootError}
            aria-describedby={rootError ? rootErrorId : undefined}
          />
          <button
            type="button"
            onClick={() => void pickFolderForSide("leftPath")}
            disabled={saving}
          >
            Browse…
          </button>
        </div>
      </label>

      <label className="field">
        Right folder
        <div className="path-row">
          <input
            type="text"
            value={editing.rightPath}
            onChange={(e) => updateEditing({ rightPath: e.target.value })}
            placeholder="D:\Backup\Documents"
            disabled={saving}
            aria-invalid={!!rootError}
            aria-describedby={rootError ? rootErrorId : undefined}
          />
          <button
            type="button"
            onClick={() => void pickFolderForSide("rightPath")}
            disabled={saving}
          >
            Browse…
          </button>
        </div>
      </label>

      {rootError && (
        <p id={rootErrorId} className="form-error" role="alert">
          {rootError}
        </p>
      )}

      <ModeSelector
        value={editing.mode}
        onChange={(mode) => updateEditing({ mode })}
        disabled={saving}
      />

      <ConflictPolicySelector
        value={editing.conflictPolicy}
        onChange={(conflictPolicy) => updateEditing({ conflictPolicy })}
        disabled={saving}
      />

      <FilterEditor
        filters={editing.filters}
        onChange={(filters) => updateEditing({ filters })}
        disabled={saving}
      />

      <label className="field checkbox-field">
        <input
          type="checkbox"
          checked={editing.continueOnError}
          onChange={(e) => updateEditing({ continueOnError: e.target.checked })}
          disabled={saving}
        />
        Continue on file errors
      </label>

      <label className="field checkbox-field">
        <input
          type="checkbox"
          checked={editing.enabled}
          onChange={(e) => updateEditing({ enabled: e.target.checked })}
          disabled={saving}
        />
        Enabled
      </label>

      <label className="field checkbox-field">
        <input
          type="checkbox"
          checked={editing.watchEnabled}
          onChange={(e) => updateEditing({ watchEnabled: e.target.checked })}
          disabled={saving || !editing.enabled}
        />
        Watch for changes (auto-sync)
      </label>
      {watchWarning && (
        <p className="form-warning" role="status">
          {watchWarning}
        </p>
      )}

      <fieldset className="schedule-fieldset">
        <legend>Scheduled sync</legend>
        <label className="field checkbox-field">
          <input
            type="checkbox"
            checked={editing.scheduleEnabled}
            onChange={(e) =>
              updateEditing({
                scheduleEnabled: e.target.checked,
                scheduleCron: e.target.checked
                  ? (editing.scheduleCron ?? "0 9 * * *")
                  : null,
              })
            }
            disabled={saving || !editing.enabled}
          />
          Enable scheduled sync
        </label>
        {editing.scheduleEnabled && (
          <>
            <label className="field">
              Cron expression
              <input
                type="text"
                value={editing.scheduleCron ?? ""}
                onChange={(e) =>
                  updateEditing({ scheduleCron: e.target.value })
                }
                placeholder="0 9 * * * (minute hour day month weekday)"
                disabled={saving}
                spellCheck={false}
              />
            </label>
            {scheduleDescription && (
              <p className="schedule-description" role="status">
                {scheduleDescription}
              </p>
            )}
            {scheduleError && (
              <p className="form-error" role="alert">
                {scheduleError}
              </p>
            )}
          </>
        )}
      </fieldset>

      {!isNew && previewPlan && !previewLoading && !showResults && (
        <PairPreviewReadyCard
          pairId={editing.id}
          plan={previewPlan}
          isClean={previewIsClean}
          reviewRequired={!!previewReviewRequired}
          disabled={runInProgress}
          triggerRef={resultsTriggerRef}
          onOpenResults={() => setShowResults(true)}
        />
      )}

      {!isNew && showResults && previewPlan && (
        <PairPreviewResultsView
          pair={editing}
          plan={previewPlan}
          backLabel="← Back to pair editor"
          disabled={runInProgress}
          resultsTitleRef={resultsTitleRef}
          triggerRef={resultsTriggerRef}
          onClose={() => setShowResults(false)}
        />
      )}

      {!isNew && previewError && previewError !== rootError && (
        <p className="preview-error" role="alert">
          {previewError}
        </p>
      )}

      <div className="form-actions">
        {!isNew && (
          <>
            <button
              type="button"
              className="btn-primary"
              disabled={saving || previewLoading || previewQueued}
              onClick={() => {
                if (enqueuePairPreview(editing)) {
                  setRootAttempt({ roots, action: "preview" });
                }
              }}
            >
              {previewQueued
                ? "Queued to scan…"
                : previewLoading
                  ? "Scanning…"
                  : previewNeedsRefresh
                    ? "Refresh preview"
                    : "Preview sync"}
            </button>
            <button
              type="button"
              className="btn-primary"
              disabled={
                saving ||
                runInProgress ||
                previewNeedsRefresh ||
                previewReviewRequired
              }
              onClick={() => {
                void requestPairRun(editing).then((queued) => {
                  if (queued) {
                    setRootAttempt({ roots, action: "run" });
                  }
                });
              }}
            >
              {runInProgress ? "Queued…" : "Run sync"}
            </button>
          </>
        )}
        <button
          type="submit"
          className="btn-primary"
          disabled={saving || runInProgress}
        >
          {saving ? "Saving…" : "Save pair"}
        </button>
        <button
          type="button"
          onClick={cancelEdit}
          disabled={saving || runInProgress}
        >
          Cancel
        </button>
        {!isNew && (
          <button
            type="button"
            className="btn-danger"
            disabled={saving || runInProgress}
            onClick={() => {
              void requestConfirm({
                title: "Delete folder pair?",
                message: `Delete pair "${editing.name}"? This cannot be undone.`,
                confirmLabel: "Delete pair",
                tone: "danger",
              }).then((accepted) => {
                if (accepted) {
                  void deleteSelected();
                }
              });
            }}
          >
            Delete
          </button>
        )}
      </div>
      {!isNew && selectedId && (
        <p className="pair-id-hint">Pair ID: {selectedId}</p>
      )}
    </form>
  );
}
