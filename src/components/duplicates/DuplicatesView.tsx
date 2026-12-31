import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { pickFolder } from "../../api/pairs";
import {
  cancelDuplicateScan,
  getDuplicateScan,
  getDuplicateGroupsPage,
  getDuplicateMembersPage,
  recycleDuplicate,
  revealDuplicate,
  resumeDuplicateScan,
  startDuplicateScan,
} from "../../api/duplicates";
import { getErrorMessage } from "../../lib/errorMessage";
import { formatDisplayPath } from "../../lib/formatPath";
import { subscribeTauriEvent } from "../../lib/tauriEvents";
import { RecycleConfirmModal } from "../common/RecycleConfirmModal";
import type {
  DuplicateGroupsPage,
  DuplicateMembersPage,
  DuplicateMatchMode,
  DuplicateScanJob,
} from "../../types";
import { DuplicateResultsPanel } from "./DuplicateResultsPanel";
import { DuplicateScanControls } from "./DuplicateScanControls";
import { DUPLICATE_PROGRESS_EVENT, formatBytes } from "./duplicatesFormat";

export interface DuplicatesViewProps {
  externalTarget?: { path: string; nonce: number } | null;
}

export function DuplicatesView({ externalTarget }: DuplicatesViewProps = {}) {
  const [root, setRoot] = useState("");
  const lastExternalNonce = useRef<number | null>(null);
  const [mode, setMode] = useState<DuplicateMatchMode>("hash");
  const [job, setJob] = useState<DuplicateScanJob | null>(null);
  const [selectedFileId, setSelectedFileId] = useState<string | null>(null);
  const [selectedScope, setSelectedScope] = useState("");
  const [keeperByGroup, setKeeperByGroup] = useState<Record<string, string>>(
    {},
  );
  const [recycledIds, setRecycledIds] = useState<Set<string>>(new Set());
  const [recycleModalOpen, setRecycleModalOpen] = useState(false);
  const [recycleError, setRecycleError] = useState<string | null>(null);
  const [cleaning, setCleaning] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [handoffMessage, setHandoffMessage] = useState<string | null>(null);
  const handoffStatusRef = useRef<HTMLParagraphElement>(null);
  const [loadingJob, setLoadingJob] = useState(true);
  const lastSequence = useRef(-1);
  const latestJob = useRef<DuplicateScanJob | null>(null);
  const pendingFailure = useRef<{
    jobId: string;
    attempt: number;
    message: string;
  } | null>(null);
  const [groupCursor, setGroupCursor] = useState(0);
  const [memberCursor, setMemberCursor] = useState(0);
  const [groupPage, setGroupPage] = useState<DuplicateGroupsPage | null>(null);
  const [memberPage, setMemberPage] = useState<DuplicateMembersPage | null>(
    null,
  );
  const [activeGroup, setActiveGroup] = useState<string | null>(null);
  const [pageError, setPageError] = useState<string | null>(null);
  const [retryPage, setRetryPage] = useState(0);
  useEffect(() => {
    if (handoffMessage) handoffStatusRef.current?.focus();
  }, [handoffMessage]);

  const acceptJob = useCallback((next: DuplicateScanJob) => {
    if (next.sequence <= lastSequence.current) return;
    lastSequence.current = next.sequence;
    const failure = pendingFailure.current;
    if (
      failure &&
      next.id === failure.jobId &&
      next.attempt === failure.attempt &&
      next.status === "running"
    ) {
      next = { ...next, status: "interrupted", error: failure.message };
    } else if (
      failure &&
      (next.id !== failure.jobId ||
        next.attempt !== failure.attempt ||
        next.status !== "running")
    ) {
      pendingFailure.current = null;
    }
    latestJob.current = next;
    setJob(next);
    if (lastExternalNonce.current === null) {
      setRoot(formatDisplayPath(next.root));
    }
    setMode(next.mode);
  }, []);

  useEffect(() => {
    let active = true;
    const stopFailure = subscribeTauriEvent<{
      jobId: string;
      attempt: number;
      message: string;
    }>(
      "syncforge://duplicates-persistence-error",
      (failure) => {
        const current = latestJob.current;
        if (
          current &&
          (current.id !== failure.jobId ||
            current.attempt !== failure.attempt ||
            current.status !== "running")
        )
          return;
        pendingFailure.current = failure;
        if (current) {
          const overlay: DuplicateScanJob = {
            ...current,
            status: "interrupted",
            error: failure.message,
          };
          latestJob.current = overlay;
          setJob(overlay);
        }
      },
      (reason) =>
        setError(
          `Could not listen for scan errors: ${getErrorMessage(reason)}`,
        ),
    );
    const stopProgress = subscribeTauriEvent<DuplicateScanJob>(
      DUPLICATE_PROGRESS_EVENT,
      acceptJob,
      (reason) =>
        setError(
          `Could not listen for scan updates: ${getErrorMessage(reason)}`,
        ),
    );

    void getDuplicateScan()
      .then((savedJob) => {
        if (
          !active ||
          !savedJob ||
          typeof savedJob !== "object" ||
          !("id" in savedJob)
        ) {
          return;
        }
        acceptJob(savedJob);
      })
      .catch((loadError) => {
        if (active) setError(getErrorMessage(loadError));
      })
      .finally(() => {
        if (active) setLoadingJob(false);
      });

    return () => {
      active = false;
      stopProgress();
      stopFailure();
    };
  }, [acceptJob]);

  useEffect(() => {
    if (job?.status !== "running") return;
    let active = true;
    let inFlight = false;
    const refresh = () => {
      if (inFlight) return;
      inFlight = true;
      void getDuplicateScan()
        .then((snapshot) => {
          if (active && snapshot) acceptJob(snapshot);
        })
        .catch((reason) => {
          if (active)
            setError(
              `Could not refresh scan status: ${getErrorMessage(reason)}`,
            );
        })
        .finally(() => {
          inFlight = false;
        });
    };
    refresh();
    const timer = window.setInterval(refresh, 2000);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [job?.id, job?.attempt, job?.status, acceptJob]);

  const result = job?.summary ?? null;
  const scanning = job?.status === "running";
  const cleanupAvailable =
    !!result?.cleanupAvailable && job?.status === "completed";

  useEffect(() => {
    setSelectedFileId(null);
    setRecycledIds(new Set());
    setKeeperByGroup({});
    setRecycleModalOpen(false);
    setRecycleError(null);
    setHandoffMessage(null);
    setGroupCursor(0);
    setMemberCursor(0);
    setGroupPage(null);
    setMemberPage(null);
    setActiveGroup(null);
  }, [job?.id, result?.revision]);

  useEffect(() => {
    if (!job?.id || !result?.revision) return;
    let active = true;
    setPageError(null);
    void getDuplicateGroupsPage(job.id, result.revision, groupCursor)
      .then((page) => {
        if (!active) return;
        setGroupPage(page);
        setActiveGroup(page.groups[0]?.id ?? null);
        setMemberCursor(0);
        setSelectedFileId(null);
      })
      .catch((e) => {
        if (active) setPageError(getErrorMessage(e));
      });
    return () => {
      active = false;
    };
  }, [job?.id, result?.revision, groupCursor, retryPage]);

  useEffect(() => {
    if (!job?.id || !result?.revision || !activeGroup) return;
    let active = true;
    setPageError(null);
    void getDuplicateMembersPage(
      job.id,
      result.revision,
      activeGroup,
      memberCursor,
    )
      .then((page) => {
        if (active) {
          setMemberPage(page);
          setSelectedFileId(null);
        }
      })
      .catch((e) => {
        if (active) setPageError(getErrorMessage(e));
      });
    return () => {
      active = false;
    };
  }, [job?.id, result?.revision, activeGroup, memberCursor, retryPage]);

  const cancelling = scanning && job.cancelRequested;
  const selectionScope = `${job?.id ?? ""}:${result?.revision ?? ""}:${activeGroup ?? ""}:${memberCursor}`;
  const selectionValid = selectedScope === selectionScope;
  const activeSelectedId = selectionValid ? selectedFileId : null;
  const selectedCount = activeSelectedId ? 1 : 0;

  async function scan() {
    const trimmedRoot = root.trim();
    if (!trimmedRoot) {
      setError("Choose a folder to scan first.");
      return;
    }
    setError(null);
    setHandoffMessage(null);
    setSelectedFileId(null);
    try {
      const nextJob = await startDuplicateScan(trimmedRoot, mode);
      acceptJob(nextJob);
    } catch (scanError) {
      setError(getErrorMessage(scanError));
    }
  }

  async function resume() {
    if (!job) return;
    setError(null);
    setSelectedFileId(null);
    try {
      const nextJob = await resumeDuplicateScan(job.id);
      acceptJob(nextJob);
    } catch (resumeError) {
      setError(getErrorMessage(resumeError));
    }
  }

  async function cancelScan() {
    if (!job || !scanning || cancelling) return;
    try {
      const nextJob = await cancelDuplicateScan(job.id, job.attempt);
      if (nextJob) acceptJob(nextJob);
    } catch (cancelError) {
      setError(getErrorMessage(cancelError));
    }
  }

  async function chooseFolder() {
    try {
      const folder = await pickFolder();
      if (folder) setRoot(folder);
    } catch (pickError) {
      setError(getErrorMessage(pickError));
    }
  }

  function togglePath(itemId: string) {
    setSelectedScope(selectionScope);
    setSelectedFileId((current) =>
      selectionValid && current === itemId ? null : itemId,
    );
  }

  useEffect(() => {
    if (!externalTarget || externalTarget.nonce === lastExternalNonce.current)
      return;
    lastExternalNonce.current = externalTarget.nonce;
    if (latestJob.current?.status === "running" || cleaning) return;
    setRoot(formatDisplayPath(externalTarget.path));
  }, [externalTarget, cleaning]);

  async function openSelectedInExplorer() {
    if (!result?.revision || !job || !cleanupAvailable || !activeSelectedId)
      return;
    setCleaning(true);
    setError(null);
    setHandoffMessage(null);
    try {
      await revealDuplicate(job.id, result.revision, activeSelectedId);
      setHandoffMessage(
        "Explorer request sent. Find and review the file there before removing it.",
      );
      setSelectedFileId(null);
    } catch (handoffError) {
      setError(getErrorMessage(handoffError));
    } finally {
      setCleaning(false);
    }
  }

  const activeKeeperId = useMemo(() => {
    if (!activeGroup) return null;
    const explicit = keeperByGroup[activeGroup];
    if (explicit && !recycledIds.has(explicit)) return explicit;
    const firstLive = memberPage?.files.find(
      (f) => f.id && !recycledIds.has(f.id),
    );
    return firstLive?.id ?? null;
  }, [activeGroup, keeperByGroup, memberPage, recycledIds]);

  const selectedFile = useMemo(() => {
    if (!activeSelectedId || !memberPage) return null;
    return memberPage.files.find((f) => f.id === activeSelectedId) ?? null;
  }, [activeSelectedId, memberPage]);
  const selectedBytes = selectedFile?.size ?? 0;

  const canRecycleSelected =
    Boolean(result?.mode === "hash") &&
    cleanupAvailable &&
    Boolean(selectedFile?.id) &&
    selectedFile?.id !== activeKeeperId &&
    !recycledIds.has(selectedFile?.id ?? "");

  async function confirmRecycleSelected() {
    if (!result?.revision || !job || !selectedFile?.id || !canRecycleSelected) {
      return;
    }
    const targetId = selectedFile.id;
    setCleaning(true);
    setRecycleError(null);
    setError(null);
    setHandoffMessage(null);
    try {
      await recycleDuplicate(job.id, result.revision, targetId, activeKeeperId);
      setRecycledIds((prev) => new Set(prev).add(targetId));
      setSelectedFileId(null);
      setRecycleModalOpen(false);
      setHandoffMessage(
        `Moved “${selectedFile.relativePath}” to the Recycle Bin. Keeper copy remains protected.`,
      );
    } catch (err) {
      setRecycleError(getErrorMessage(err));
    } finally {
      setCleaning(false);
    }
  }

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
        root={root}
        mode={mode}
        job={job}
        scanning={scanning}
        cancelling={cancelling}
        cleaning={cleaning}
        loadingJob={loadingJob}
        onRootChange={setRoot}
        onModeChange={setMode}
        onChooseFolder={() => void chooseFolder()}
        onScan={() => void scan()}
        onCancel={() => void cancelScan()}
        onResume={() => void resume()}
      />

      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}
      {handoffMessage && (
        <p ref={handoffStatusRef} role="status" tabIndex={-1}>
          {handoffMessage}
        </p>
      )}
      {result && !cleanupAvailable && (
        <p className="form-warning">
          You can browse these results. Opening a reviewed file in Explorer
          requires a fresh Windows scan.
        </p>
      )}

      {result && (
        <DuplicateResultsPanel
          result={result}
          groupPage={groupPage}
          memberPage={memberPage}
          activeGroup={activeGroup}
          groupCursor={groupCursor}
          memberCursor={memberCursor}
          pageError={pageError}
          cleaning={cleaning}
          cleanupAvailable={cleanupAvailable}
          recycledIds={recycledIds}
          activeKeeperId={activeKeeperId}
          activeSelectedId={activeSelectedId}
          selectedFile={selectedFile}
          selectedCount={selectedCount}
          selectedBytes={selectedBytes}
          canRecycleSelected={canRecycleSelected}
          onRetryPage={() => setRetryPage((n) => n + 1)}
          onSelectGroup={(groupId) => {
            setActiveGroup(groupId);
            setMemberCursor(0);
            setMemberPage(null);
            setSelectedFileId(null);
          }}
          onGroupCursorChange={(nextCursor) => {
            setGroupPage(null);
            setMemberPage(null);
            setGroupCursor(nextCursor);
          }}
          onMemberCursorChange={(nextCursor) => {
            setMemberPage(null);
            setSelectedFileId(null);
            setMemberCursor(nextCursor);
          }}
          onToggleFile={togglePath}
          onSetKeeper={(groupId, itemId) => {
            setKeeperByGroup((prev) => ({
              ...prev,
              [groupId]: itemId,
            }));
            setSelectedFileId((prev) => (prev === itemId ? null : prev));
          }}
          onOpenInExplorer={() => void openSelectedInExplorer()}
          onRequestRecycle={() => {
            setRecycleError(null);
            setRecycleModalOpen(true);
          }}
        />
      )}

      <RecycleConfirmModal
        open={recycleModalOpen && selectedFile !== null}
        title="Move duplicate to Recycle Bin?"
        description="SyncForge will re-verify live file identity, BLAKE3 content hash, and your protected Keeper copy immediately before moving this duplicate to the Windows Recycle Bin."
        metaBadges={
          selectedFile
            ? [
                "Exact content duplicate",
                formatBytes(selectedFile.size),
                "Keeper remains protected",
              ]
            : []
        }
        paths={selectedFile ? [selectedFile.relativePath] : []}
        busy={cleaning}
        error={recycleError}
        onCancel={() => {
          setRecycleModalOpen(false);
          setRecycleError(null);
        }}
        onConfirm={() => void confirmRecycleSelected()}
      />
    </section>
  );
}
