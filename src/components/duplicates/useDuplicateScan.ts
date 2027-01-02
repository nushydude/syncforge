import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { pickFolder } from "../../api/dialog";
import {
  cancelDuplicateScan,
  getDuplicateGroupsPage,
  getDuplicateMembersPage,
  getDuplicateScan,
  recycleDuplicate,
  resumeDuplicateScan,
  revealDuplicate,
  startDuplicateScan,
} from "../../api/duplicates";
import { getErrorMessage } from "../../lib/errorMessage";
import { formatDisplayPath } from "../../lib/formatPath";
import { subscribeTauriEvent } from "../../lib/tauriEvents";
import type {
  DuplicateGroupsPage,
  DuplicateMatchMode,
  DuplicateMembersPage,
  DuplicateScanJob,
} from "../../types";
import { DUPLICATE_PROGRESS_EVENT } from "./duplicatesFormat";

export function useDuplicateScan(
  externalTarget?: { path: string; nonce: number } | null,
) {
  const [root, setRoot] = useState("");
  const lastExternalNonce = useRef<number | null>(null);
  const [mode, setMode] = useState<DuplicateMatchMode>("hash");
  const [job, setJob] = useState<DuplicateScanJob | null>(null);
  const [selectedFileIds, setSelectedFileIds] = useState<Set<string>>(
    () => new Set(),
  );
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
    setSelectedFileIds(new Set());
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
        setSelectedFileIds(new Set());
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
          setSelectedFileIds(new Set());
        }
      })
      .catch((e) => {
        if (active) setPageError(getErrorMessage(e));
      });
    return () => {
      active = false;
    };
  }, [job?.id, result?.revision, activeGroup, memberCursor, retryPage]);

  useEffect(() => {
    if (!externalTarget || externalTarget.nonce === lastExternalNonce.current)
      return;
    lastExternalNonce.current = externalTarget.nonce;
    if (latestJob.current?.status === "running" || cleaning) return;
    setRoot(formatDisplayPath(externalTarget.path));
  }, [externalTarget, cleaning]);

  const cancelling = scanning && job.cancelRequested;
  const selectionScope = `${job?.id ?? ""}:${result?.revision ?? ""}:${activeGroup ?? ""}:${memberCursor}`;
  const selectionValid = selectedScope === selectionScope;

  const activeSelectedIds = useMemo(
    () => (selectionValid ? selectedFileIds : new Set<string>()),
    [selectionValid, selectedFileIds],
  );

  const activeKeeperId = useMemo(() => {
    if (!activeGroup) return null;
    const explicit = keeperByGroup[activeGroup];
    if (explicit && !recycledIds.has(explicit)) return explicit;
    const firstLive = memberPage?.files.find(
      (f) => f.id && !recycledIds.has(f.id),
    );
    return firstLive?.id ?? null;
  }, [activeGroup, keeperByGroup, memberPage, recycledIds]);

  const selectedFiles = useMemo(() => {
    if (activeSelectedIds.size === 0 || !memberPage) return [];
    return memberPage.files.filter(
      (f) => Boolean(f.id) && activeSelectedIds.has(f.id!),
    );
  }, [activeSelectedIds, memberPage]);

  const selectedCount = selectedFiles.length;
  const selectedBytes = useMemo(
    () => selectedFiles.reduce((sum, file) => sum + file.size, 0),
    [selectedFiles],
  );

  const recyclableFiles = useMemo(() => {
    if (result?.mode !== "hash" || !cleanupAvailable) return [];
    return selectedFiles.filter(
      (file) =>
        Boolean(file.id) &&
        file.id !== activeKeeperId &&
        !recycledIds.has(file.id!),
    );
  }, [
    result?.mode,
    cleanupAvailable,
    selectedFiles,
    activeKeeperId,
    recycledIds,
  ]);

  const recyclableBytes = useMemo(
    () => recyclableFiles.reduce((sum, file) => sum + file.size, 0),
    [recyclableFiles],
  );

  const eligibleNonKeeperIds = useMemo(() => {
    if (result?.mode !== "hash" || !cleanupAvailable || !memberPage) return [];
    return memberPage.files
      .filter(
        (file) =>
          Boolean(file.id) &&
          Boolean(file.fingerprint) &&
          file.id !== activeKeeperId &&
          !recycledIds.has(file.id!),
      )
      .map((file) => file.id!);
  }, [result?.mode, cleanupAvailable, memberPage, activeKeeperId, recycledIds]);

  const canRecycleSelected = recyclableFiles.length > 0;
  const singleSelectedFile =
    selectedFiles.length === 1 ? selectedFiles[0] : null;
  const onlyKeeperSelected =
    selectedFiles.length > 0 &&
    recyclableFiles.length === 0 &&
    selectedFiles.every((file) => file.id === activeKeeperId);

  async function scan() {
    const trimmedRoot = root.trim();
    if (!trimmedRoot) {
      setError("Choose a folder to scan first.");
      return;
    }
    setError(null);
    setHandoffMessage(null);
    setSelectedFileIds(new Set());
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
    setSelectedFileIds(new Set());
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
    setSelectedFileIds((current) => {
      const base = selectionValid ? new Set(current) : new Set<string>();
      if (result?.mode !== "hash") {
        return base.has(itemId) ? new Set() : new Set([itemId]);
      }
      if (base.has(itemId)) {
        base.delete(itemId);
      } else {
        base.add(itemId);
      }
      return base;
    });
  }

  function selectAllNonKeepers() {
    setSelectedScope(selectionScope);
    setSelectedFileIds(new Set(eligibleNonKeeperIds));
  }

  function clearSelection() {
    setSelectedFileIds(new Set());
  }

  async function openSelectedInExplorer() {
    if (
      !result?.revision ||
      !job ||
      !cleanupAvailable ||
      !singleSelectedFile?.id
    )
      return;
    setCleaning(true);
    setError(null);
    setHandoffMessage(null);
    try {
      await revealDuplicate(job.id, result.revision, singleSelectedFile.id);
      setHandoffMessage(
        "Explorer request sent. Find and review the file there before removing it.",
      );
      setSelectedFileIds(new Set());
    } catch (handoffError) {
      setError(getErrorMessage(handoffError));
    } finally {
      setCleaning(false);
    }
  }

  async function confirmRecycleSelected() {
    if (!result?.revision || !job || recyclableFiles.length === 0) {
      return;
    }
    const targets = [...recyclableFiles];
    setCleaning(true);
    setRecycleError(null);
    setError(null);
    setHandoffMessage(null);
    const recycledNow: string[] = [];
    try {
      for (const target of targets) {
        if (!target.id) continue;
        await recycleDuplicate(
          job.id,
          result.revision,
          target.id,
          activeKeeperId,
        );
        recycledNow.push(target.id);
        setRecycledIds((prev) => new Set(prev).add(target.id!));
        setSelectedFileIds((prev) => {
          const next = new Set(prev);
          next.delete(target.id!);
          return next;
        });
      }
      setRecycleModalOpen(false);
      setHandoffMessage(
        targets.length === 1
          ? `Moved “${targets[0].relativePath}” to the Recycle Bin. Keeper copy remains protected.`
          : `Moved ${targets.length} duplicate files to the Recycle Bin. Keeper copy remains protected.`,
      );
    } catch (err) {
      const detail = getErrorMessage(err);
      setRecycleError(
        recycledNow.length > 0
          ? `Moved ${recycledNow.length} of ${targets.length} before an error: ${detail}`
          : detail,
      );
    } finally {
      setCleaning(false);
    }
  }

  return {
    root,
    setRoot,
    mode,
    setMode,
    job,
    result,
    scanning,
    cancelling,
    cleaning,
    loadingJob,
    cleanupAvailable,
    error,
    handoffMessage,
    handoffStatusRef,
    groupPage,
    memberPage,
    activeGroup,
    groupCursor,
    memberCursor,
    pageError,
    recycledIds,
    activeKeeperId,
    activeSelectedIds,
    selectedFiles,
    recyclableFiles,
    recyclableBytes,
    eligibleNonKeeperCount: eligibleNonKeeperIds.length,
    selectedCount,
    selectedBytes,
    canRecycleSelected,
    onlyKeeperSelected,
    recycleModalOpen,
    recycleError,
    scan,
    resume,
    cancelScan,
    chooseFolder,
    togglePath,
    selectAllNonKeepers,
    clearSelection,
    openSelectedInExplorer,
    confirmRecycleSelected,
    retryCurrentPage: () => setRetryPage((n) => n + 1),
    selectGroup: (groupId: string) => {
      setActiveGroup(groupId);
      setMemberCursor(0);
      setMemberPage(null);
      setSelectedFileIds(new Set());
    },
    changeGroupCursor: (nextCursor: number) => {
      setGroupPage(null);
      setMemberPage(null);
      setGroupCursor(nextCursor);
    },
    changeMemberCursor: (nextCursor: number) => {
      setMemberPage(null);
      setSelectedFileIds(new Set());
      setMemberCursor(nextCursor);
    },
    setKeeper: (groupId: string, itemId: string) => {
      setKeeperByGroup((prev) => ({ ...prev, [groupId]: itemId }));
      setSelectedFileIds((prev) => {
        if (!prev.has(itemId)) return prev;
        const next = new Set(prev);
        next.delete(itemId);
        return next;
      });
    },
    openRecycleModal: () => {
      setRecycleError(null);
      setRecycleModalOpen(true);
    },
    closeRecycleModal: () => {
      setRecycleModalOpen(false);
      setRecycleError(null);
    },
  };
}
