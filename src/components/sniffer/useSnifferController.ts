import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { pickFolder } from "../../api/dialog";
import { formatDisplayPath } from "../../lib/formatPath";
import { requestConfirm, requestPrompt } from "../../store/dialogStore";
import {
  cancelSnifferScan,
  executeSnifferAction,
  getSnifferNode,
  getSnifferScan,
  getSnifferSummary,
  pinSnifferScan,
  prepareSnifferAction,
  querySnifferEntries,
  querySnifferIssues,
  refreshSnifferSubtree,
  startSnifferScan,
} from "../../api/sniffer";
import type {
  SnifferActionReview,
  SnifferEntry,
  SnifferEntryPage,
  SnifferError,
  SnifferIssuePage,
  SnifferMapTile,
  SnifferQuery,
  SnifferScan,
  SnifferSummary,
} from "../../types";
import {
  errorDetail,
  formatBytes,
  localDateBoundary,
  toByteString,
  type SizeUnit,
} from "./snifferFormat";

const PAGE_SIZE = 100;
export const MAX_VISUAL_TILES = 8;
export const TERMINAL_SNIFFER_STATUSES = new Set([
  "completed",
  "cancelled",
  "failed",
]);

export function useSnifferController(
  externalTarget?: { path: string; nonce: number } | null,
) {
  const viewRef = useRef<HTMLElement>(null);
  const scanRef = useRef<SnifferScan | null>(null);
  const lastExternalNonce = useRef<number | null>(null);
  const requestToken = useRef(0);
  const pendingRefreshId = useRef<string | null>(null);
  const refreshTrail = useRef<SnifferEntry[]>([]);
  const acceptedRevisions = useRef(new Map<string, number>());
  const pendingEvents = useRef(new Map<string, SnifferScan>());
  const skipNextLoadRef = useRef<string | null>(null);

  const [scan, setScan] = useState<SnifferScan | null>(null);
  const [page, setPage] = useState<SnifferEntryPage | null>(null);
  const [summary, setSummary] = useState<SnifferSummary | null>(null);
  const [directoryId, setDirectoryId] = useState<string | null>(null);
  const [trail, setTrail] = useState<SnifferEntry[]>([]);
  const [history, setHistory] = useState<SnifferEntry[][]>([]);
  const [forward, setForward] = useState<SnifferEntry[][]>([]);
  const [selected, setSelected] = useState<SnifferEntry | null>(null);
  const [scope, setScope] = useState<SnifferQuery["scope"]>("children");
  const [sortBy, setSortBy] = useState<SnifferQuery["sortBy"]>("size");
  const [sortDirection, setSortDirection] =
    useState<SnifferQuery["sortDirection"]>("desc");
  const [search, setSearch] = useState("");
  const [kind, setKind] = useState("all");
  const [extension, setExtension] = useState("");
  const [minSize, setMinSize] = useState("");
  const [minUnit, setMinUnit] = useState<SizeUnit>("MB");
  const [maxSize, setMaxSize] = useState("");
  const [maxUnit, setMaxUnit] = useState<SizeUnit>("MB");
  const [modifiedFrom, setModifiedFrom] = useState("");
  const [modifiedTo, setModifiedTo] = useState("");
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [mapHidden, setMapHidden] = useState(false);
  const [pendingRecycle, setPendingRecycle] = useState<
    Array<{ review: SnifferActionReview; entry: SnifferEntry }>
  >([]);
  const [checkedIds, setCheckedIds] = useState<Set<string>>(() => new Set());
  const [recycleError, setRecycleError] = useState<string | null>(null);
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const [pageIndex, setPageIndex] = useState(0);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<SnifferError | null>(null);
  const [issuesOpen, setIssuesOpen] = useState(false);
  const [issues, setIssues] = useState<SnifferIssuePage | null>(null);
  const [issueCursors, setIssueCursors] = useState<(string | undefined)[]>([
    undefined,
  ]);
  const [issuePageIndex, setIssuePageIndex] = useState(0);
  const [otherOpen, setOtherOpen] = useState(false);
  const [actionPending, setActionPending] = useState(false);
  const [mutationWarning, setMutationWarning] = useState<string | null>(null);
  const [refreshJob, setRefreshJob] = useState<SnifferScan | null>(null);

  const loadResults = useCallback(
    async (
      activeScan: SnifferScan,
      activeDirectory: string,
      cursor?: string,
      commit = true,
    ) => {
      const token = ++requestToken.current;
      setLoading(true);
      try {
        const request: SnifferQuery = {
          scanId: activeScan.id,
          generationId: activeScan.generationId,
          directoryId: activeDirectory,
          scope,
          sortBy,
          sortDirection,
          search,
          extension: extension || undefined,
          minSize: toByteString(minSize, minUnit),
          maxSize: toByteString(maxSize, maxUnit),
          modifiedFrom: localDateBoundary(modifiedFrom),
          modifiedTo: localDateBoundary(modifiedTo, true),
          itemKind: kind,
          cursor,
          limit: PAGE_SIZE,
        };
        let nextPage: SnifferEntryPage | undefined;
        let nextSummary: SnifferSummary | undefined;
        for (let attempt = 0; attempt < 3; attempt += 1) {
          [nextPage, nextSummary] = await Promise.all([
            querySnifferEntries(request),
            getSnifferSummary(
              activeScan.id,
              activeScan.generationId,
              activeDirectory,
              request,
            ),
          ]);
          if (nextPage.revision === nextSummary.revision) break;
          nextPage = undefined;
          nextSummary = undefined;
        }
        if (!nextPage || !nextSummary) {
          const stale: SnifferError = {
            code: "staleCursor",
            operation: "query",
            retryable: true,
            message: "The index changed while loading. Refresh the results.",
          };
          throw Object.assign(new Error(stale.message), stale);
        }
        if (token !== requestToken.current) return;
        if (commit) {
          setPage(nextPage);
          setSummary(nextSummary);
          setSelected((current) =>
            current
              ? (nextPage.rows.find((row) => row.nodeId === current.nodeId) ??
                null)
              : null,
          );
          setError(null);
        }
        return { page: nextPage, summary: nextSummary };
      } catch (nextError) {
        if (token === requestToken.current) setError(errorDetail(nextError));
        return false;
      } finally {
        if (token === requestToken.current) setLoading(false);
      }
    },
    [
      extension,
      kind,
      maxSize,
      maxUnit,
      minSize,
      minUnit,
      modifiedFrom,
      modifiedTo,
      scope,
      search,
      sortBy,
      sortDirection,
    ],
  );

  const resolveTrail = useCallback(
    async (activeScan: SnifferScan, previousTrail: SnifferEntry[]) => {
      if (!activeScan.rootNodeId) return [];
      const resolved: SnifferEntry[] = [];
      let parentId = activeScan.rootNodeId;
      for (const previous of previousTrail) {
        let cursor: string | undefined;
        let match: SnifferEntry | undefined;
        do {
          const result = await querySnifferEntries({
            scanId: activeScan.id,
            generationId: activeScan.generationId,
            directoryId: parentId,
            scope: "children",
            sortBy: "name",
            sortDirection: "asc",
            search: previous.name,
            itemKind: "directory",
            cursor,
            limit: PAGE_SIZE,
          });
          match = result.rows.find(
            (entry) =>
              entry.name === previous.name &&
              entry.fullPath === previous.fullPath,
          );
          cursor = result.nextCursor ?? undefined;
        } while (!match && cursor);
        if (!match) break;
        resolved.push(match);
        parentId = match.nodeId;
      }
      return resolved;
    },
    [],
  );

  const loadResultsRef = useRef(loadResults);
  const resolveTrailRef = useRef(resolveTrail);
  loadResultsRef.current = loadResults;
  resolveTrailRef.current = resolveTrail;

  const acceptScan = useCallback((next: SnifferScan, allowNew = false) => {
    if (
      !next ||
      typeof next.id !== "string" ||
      typeof next.revision !== "number" ||
      typeof next.logicalBytes !== "string"
    )
      return;
    const currentRevision = acceptedRevisions.current.get(next.id);
    if (currentRevision !== undefined && currentRevision > next.revision)
      return;
    const knownJob =
      next.id === scanRef.current?.id ||
      next.id === pendingRefreshId.current ||
      (!scanRef.current && !pendingRefreshId.current);
    if (!allowNew && !knownJob) {
      const buffered = pendingEvents.current.get(next.id);
      if (!buffered || buffered.revision < next.revision)
        pendingEvents.current.set(next.id, next);
      return;
    }
    acceptedRevisions.current.set(next.id, next.revision);
    if (pendingRefreshId.current === next.id) {
      if (next.status === "completed" && next.rootNodeId) {
        pendingRefreshId.current = null;
        setRefreshJob(null);
        const previousScanId = scanRef.current?.id;
        const previousTrail = refreshTrail.current;
        void resolveTrailRef
          .current(next, previousTrail)
          .then(async (resolved) => {
            if (scanRef.current?.id !== previousScanId) return;
            const target =
              resolved[resolved.length - 1]?.nodeId ?? next.rootNodeId!;
            const results = await loadResultsRef.current(
              next,
              target,
              undefined,
              false,
            );
            if (!results || scanRef.current?.id !== previousScanId) return;
            scanRef.current = next;
            setScan(next);
            setTrail(resolved);
            setDirectoryId(target);
            setHistory([]);
            setForward([]);
            setCursors([undefined]);
            setPageIndex(0);
            setPage(results.page);
            setSummary(results.summary);
            setSelected(null);
            setError(null);
          })
          .catch((nextError) => {
            if (scanRef.current?.id !== previousScanId) return;
            setError(errorDetail(nextError));
          });
      } else if (next.status === "failed" || next.status === "cancelled") {
        pendingRefreshId.current = null;
        setRefreshJob(null);
        if (next.status === "failed")
          setError(
            next.error ?? {
              code: "failed",
              operation: "refresh",
              retryable: true,
              message: "Refresh failed. The previous scan is still available.",
            },
          );
      } else {
        setRefreshJob(next);
      }
      return;
    }
    setScan((current) => {
      if (current && current.id === next.id && current.revision > next.revision)
        return current;
      scanRef.current = next;
      return next;
    });
    if (next.rootNodeId)
      setDirectoryId((current) => current ?? next.rootNodeId);
  }, []);

  const adoptCommandScan = useCallback(
    (next: SnifferScan) => {
      acceptScan(next, true);
      const buffered = pendingEvents.current.get(next.id);
      if (buffered) {
        pendingEvents.current.delete(next.id);
        acceptScan(buffered);
      }
      void getSnifferScan(next.id)
        .then((latest) => latest && acceptScan(latest))
        .catch((nextError) => setError(errorDetail(nextError)));
    },
    [acceptScan],
  );

  useEffect(() => {
    let active = true;
    let stop: (() => void) | undefined;
    void listen<SnifferScan>("syncforge://sniffer-progress", ({ payload }) => {
      if (active) acceptScan(payload);
    })
      .then((unlisten) => {
        if (!active) {
          unlisten();
          return null;
        }
        stop = unlisten;
        return getSnifferScan();
      })
      .then((snapshot) => {
        if (active && snapshot) acceptScan(snapshot, true);
      })
      .catch((nextError) => {
        if (active) setError(errorDetail(nextError));
      });
    return () => {
      active = false;
      stop?.();
    };
  }, [acceptScan]);

  useEffect(() => {
    const activeScan = scanRef.current;
    if (!activeScan?.rootNodeId || !directoryId) return;
    const cursor = cursors[pageIndex];
    const key = `${activeScan.id}:${directoryId}:${cursor ?? ""}`;
    if (skipNextLoadRef.current === key) {
      skipNextLoadRef.current = null;
      return;
    }
    void loadResults(activeScan, directoryId, cursor);
  }, [
    scan?.id,
    scan?.rootNodeId,
    scan?.status,
    directoryId,
    loadResults,
    pageIndex,
    cursors,
  ]);

  useEffect(() => {
    setCursors([undefined]);
    setPageIndex(0);
  }, [
    scope,
    sortBy,
    sortDirection,
    search,
    kind,
    extension,
    minSize,
    minUnit,
    maxSize,
    maxUnit,
    modifiedFrom,
    modifiedTo,
  ]);

  const navigateToTrail = useCallback(
    async (
      nextTrail: SnifferEntry[],
      mode: "push" | "back" | "forward" = "push",
    ) => {
      if (!scan?.rootNodeId) return;
      const targetId =
        nextTrail[nextTrail.length - 1]?.nodeId ?? scan.rootNodeId;
      const loaded = await loadResults(scan, targetId, undefined);
      if (!loaded) return;
      if (mode === "back") {
        setForward((items) => [trail, ...items]);
        setHistory((items) => items.slice(0, -1));
      } else if (mode === "forward") {
        setHistory((items) => [...items, trail]);
        setForward((items) => items.slice(1));
      } else {
        setHistory((items) => [...items, trail]);
        setForward([]);
      }
      skipNextLoadRef.current = `${scan.id}:${targetId}:`;
      setTrail(nextTrail);
      setDirectoryId(targetId);
      setCursors([undefined]);
      setPageIndex(0);
    },
    [loadResults, scan, trail],
  );

  const navigate = useCallback(
    async (entry: SnifferEntry) => {
      if (entry.kind === "directory") await navigateToTrail([...trail, entry]);
    },
    [navigateToTrail, trail],
  );

  const keydownStateRef = useRef({
    selected,
    trail,
    navigate,
    navigateToTrail,
  });
  keydownStateRef.current = { selected, trail, navigate, navigateToTrail };

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (viewRef.current?.closest("[hidden]")) return;
      const target = event.target;
      if (
        target instanceof HTMLInputElement ||
        target instanceof HTMLSelectElement ||
        target instanceof HTMLTextAreaElement ||
        target instanceof HTMLButtonElement ||
        (target instanceof HTMLElement && target.isContentEditable)
      )
        return;
      const current = keydownStateRef.current;
      if (event.key === "Enter" && current.selected?.kind === "directory") {
        event.preventDefault();
        void current.navigate(current.selected);
      }
      if (
        event.altKey &&
        event.key === "ArrowLeft" &&
        current.trail.length > 0
      ) {
        event.preventDefault();
        void current.navigateToTrail(current.trail.slice(0, -1));
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const startScanForPath = useCallback(
    async (root: string) => {
      try {
        const next = await startSnifferScan(root);
        requestToken.current += 1;
        setPage(null);
        setSummary(null);
        setDirectoryId(null);
        setTrail([]);
        setHistory([]);
        setForward([]);
        setError(null);
        setMutationWarning(null);
        adoptCommandScan(next);
      } catch (nextError) {
        setError(errorDetail(nextError));
      }
    },
    [adoptCommandScan],
  );

  useEffect(() => {
    if (!externalTarget || externalTarget.nonce === lastExternalNonce.current)
      return;
    lastExternalNonce.current = externalTarget.nonce;
    if (
      scanRef.current &&
      !TERMINAL_SNIFFER_STATUSES.has(scanRef.current.status)
    )
      return;
    void startScanForPath(externalTarget.path);
  }, [externalTarget, startScanForPath]);

  useEffect(() => {
    setCheckedIds(new Set());
  }, [scan?.id, directoryId, pageIndex, page]);

  useEffect(() => {
    setIssues(null);
    setIssuesOpen(false);
    setIssueCursors([undefined]);
    setIssuePageIndex(0);
  }, [scan?.id]);

  useEffect(() => {
    void pinSnifferScan(scan?.id ?? null).catch((nextError) =>
      setError(errorDetail(nextError)),
    );
    return () => {
      void pinSnifferScan(null);
    };
  }, [scan?.id]);

  async function chooseFolder() {
    try {
      const root = await pickFolder();
      if (!root) return;
      await startScanForPath(root);
    } catch (nextError) {
      setError(errorDetail(nextError));
    }
  }

  async function startRefresh(directory: string) {
    if (!scan) return;
    refreshTrail.current = trail;
    const next = await refreshSnifferSubtree(
      scan.id,
      scan.generationId,
      directory,
    );
    pendingRefreshId.current = next.id;
    adoptCommandScan(next);
  }

  async function executeReviewedActions(
    items: Array<{ token: string; nodeId?: string }>,
    refreshDirectory: string | null,
    operation: "rename" | "recycle",
  ) {
    setActionPending(true);
    const warnings: string[] = [];
    let succeeded = 0;
    try {
      for (const item of items) {
        const result = await executeSnifferAction(item.token);
        succeeded += 1;
        if (result.warning) warnings.push(result.warning);
        if (item.nodeId) {
          setCheckedIds((prev) => {
            if (!prev.has(item.nodeId!)) return prev;
            const next = new Set(prev);
            next.delete(item.nodeId!);
            return next;
          });
        }
      }
      setPendingRecycle([]);
      setRecycleError(null);
      setSelected(null);
      setError(null);
      const combinedWarning = warnings.length > 0 ? warnings.join(" ") : null;
      setMutationWarning(combinedWarning);
      setScan((current) =>
        current
          ? { ...current, stale: true, revision: current.revision + 1 }
          : current,
      );
      setSummary((current) =>
        current ? { ...current, stale: true } : current,
      );
      if (refreshDirectory) {
        void startRefresh(refreshDirectory).catch((refreshError) => {
          const detail = errorDetail(refreshError);
          setMutationWarning(
            [combinedWarning, `Refresh failed: ${detail.message}`]
              .filter(Boolean)
              .join(" "),
          );
        });
      }
    } catch (nextError) {
      const detail = errorDetail(nextError);
      const msg =
        succeeded > 0
          ? `Moved ${succeeded} of ${items.length} before an error: ${detail.message}`
          : detail.message;
      if (operation === "recycle") {
        setRecycleError(msg);
      } else {
        setError({ ...detail, operation: "rename" });
      }
      if (succeeded > 0 && refreshDirectory) {
        void startRefresh(refreshDirectory).catch(() => {});
      }
    } finally {
      setActionPending(false);
    }
  }

  async function runAction(action: "rename" | "recycle") {
    if (!scan || !selected || actionPending) return;
    const rawName =
      action === "rename"
        ? await requestPrompt({
            title: "Rename item",
            label: "New name",
            defaultValue: selected.name,
            confirmLabel: "Continue",
          })
        : undefined;
    const newName = rawName?.trim();
    if (action === "rename" && !newName) return;
    try {
      const review = await prepareSnifferAction({
        scanId: scan.id,
        generationId: scan.generationId,
        nodeId: selected.nodeId,
        action,
        newName,
      });
      if (action === "recycle") {
        setRecycleError(null);
        setPendingRecycle([{ review, entry: selected }]);
        return;
      }
      const message = `Rename this ${review.kind}?\n\n${formatDisplayPath(review.fullPath)}\n→ ${review.newPath ? formatDisplayPath(review.newPath) : ""}`;
      const accepted = await requestConfirm({
        title: `Rename ${review.kind}?`,
        message,
        confirmLabel: "Rename",
      });
      if (!accepted) return;
      await executeReviewedActions(
        [{ token: review.token, nodeId: selected.nodeId }],
        selected.parentId ?? directoryId,
        "rename",
      );
    } catch (nextError) {
      setError({ ...errorDetail(nextError), operation: action });
    }
  }

  const checkedEntries = useMemo(() => {
    if (!page || checkedIds.size === 0) return [];
    return page.rows.filter((row) => checkedIds.has(row.nodeId));
  }, [page, checkedIds]);

  const checkedTotalBytes = useMemo(
    () =>
      checkedEntries
        .reduce((sum, entry) => sum + BigInt(entry.logicalSize), 0n)
        .toString(),
    [checkedEntries],
  );

  function toggleChecked(nodeId: string) {
    setCheckedIds((prev) => {
      const next = new Set(prev);
      if (next.has(nodeId)) next.delete(nodeId);
      else next.add(nodeId);
      return next;
    });
  }

  function toggleAllCheckedOnPage() {
    if (!page) return;
    const selectable = page.rows
      .filter((row) => row.kind === "file" || row.kind === "directory")
      .map((row) => row.nodeId);
    const allSelected =
      selectable.length > 0 && selectable.every((id) => checkedIds.has(id));
    setCheckedIds(allSelected ? new Set() : new Set(selectable));
  }

  async function prepareBatchRecycle() {
    if (!scan || checkedEntries.length === 0 || actionPending) return;
    try {
      const prepared: Array<{
        review: SnifferActionReview;
        entry: SnifferEntry;
      }> = [];
      for (const entry of checkedEntries) {
        const review = await prepareSnifferAction({
          scanId: scan.id,
          generationId: scan.generationId,
          nodeId: entry.nodeId,
          action: "recycle",
        });
        prepared.push({ review, entry });
      }
      setRecycleError(null);
      setPendingRecycle(prepared);
    } catch (nextError) {
      setError({ ...errorDetail(nextError), operation: "recycle" });
    }
  }

  async function loadIssuePage(cursor?: string) {
    if (!scan) return;
    try {
      setIssues(await querySnifferIssues(scan.id, undefined, cursor));
    } catch (nextError) {
      setError(errorDetail(nextError));
    }
  }

  function clearFilters() {
    setSearch("");
    setKind("all");
    setExtension("");
    setMinSize("");
    setMaxSize("");
    setModifiedFrom("");
    setModifiedTo("");
  }

  function selectTileNode(nodeId: string) {
    if (!scan) return;
    void getSnifferNode(scan.id, scan.generationId, nodeId)
      .then((entry) => {
        if (entry.kind === "directory") void navigate(entry);
        else setSelected(entry);
      })
      .catch((nextError) => setError(errorDetail(nextError)));
  }

  const elapsed = scan
    ? Math.max(0, (scan.finishedAt ?? Date.now()) - scan.startedAt)
    : 0;
  const filtered = Boolean(
    search ||
    extension ||
    minSize ||
    maxSize ||
    modifiedFrom ||
    modifiedTo ||
    kind !== "all",
  );
  const advancedFilterCount = [
    kind !== "all",
    Boolean(extension),
    Boolean(minSize),
    Boolean(maxSize),
    Boolean(modifiedFrom),
    Boolean(modifiedTo),
  ].filter(Boolean).length;

  const displayTiles = useMemo<SnifferMapTile[]>(() => {
    if (!summary?.tiles.length) return [];
    const regular = summary.tiles.filter((tile) => tile.kind !== "other");
    const existingOther = summary.tiles.find((tile) => tile.kind === "other");
    if (regular.length <= MAX_VISUAL_TILES) {
      return summary.tiles;
    }
    const kept = regular.slice(0, MAX_VISUAL_TILES);
    const overflow = regular.slice(MAX_VISUAL_TILES);
    const overflowBytes =
      overflow.reduce((sum, tile) => sum + BigInt(tile.logicalSize), 0n) +
      BigInt(existingOther?.logicalSize ?? "0");
    const overflowCount =
      overflow.reduce((sum, tile) => sum + BigInt(tile.itemCount), 0n) +
      BigInt(existingOther?.itemCount ?? "0");
    return [
      ...kept,
      {
        nodeId: null,
        name: `Other (${overflowCount.toLocaleString()})`,
        kind: "other",
        logicalSize: overflowBytes.toString(),
        itemCount: overflowCount.toString(),
      },
    ];
  }, [summary]);

  const { mapTotalFormatted, tileViews } = useMemo(() => {
    const totalBigInt =
      summary?.tiles.reduce(
        (sum, tile) => sum + BigInt(tile.logicalSize),
        0n,
      ) ?? 0n;
    return {
      mapTotalFormatted: formatBytes(totalBigInt.toString()),
      tileViews: displayTiles.map((tile) => ({
        tile,
        formattedSize: formatBytes(tile.logicalSize),
        weight:
          totalBigInt > 0n
            ? Math.max(
                1,
                Number((BigInt(tile.logicalSize) * 1000n) / totalBigInt),
              )
            : 1,
      })),
    };
  }, [summary, displayTiles]);

  return {
    viewRef,
    scan,
    page,
    summary,
    directoryId,
    trail,
    history,
    forward,
    selected,
    setSelected,
    scope,
    setScope,
    sortBy,
    setSortBy,
    sortDirection,
    setSortDirection,
    search,
    setSearch,
    kind,
    setKind,
    extension,
    setExtension,
    minSize,
    setMinSize,
    minUnit,
    setMinUnit,
    maxSize,
    setMaxSize,
    maxUnit,
    setMaxUnit,
    modifiedFrom,
    setModifiedFrom,
    modifiedTo,
    setModifiedTo,
    filtersOpen,
    setFiltersOpen,
    mapHidden,
    setMapHidden,
    pendingRecycle,
    setPendingRecycle,
    checkedIds,
    checkedEntries,
    checkedTotalBytes,
    toggleChecked,
    toggleAllCheckedOnPage,
    clearChecked: () => setCheckedIds(new Set()),
    prepareBatchRecycle,
    recycleError,
    setRecycleError,
    cursors,
    setCursors,
    pageIndex,
    setPageIndex,
    loading,
    error,
    setError,
    issuesOpen,
    setIssuesOpen,
    issues,
    issueCursors,
    setIssueCursors,
    issuePageIndex,
    setIssuePageIndex,
    otherOpen,
    setOtherOpen,
    actionPending,
    mutationWarning,
    refreshJob,
    elapsed,
    filtered,
    advancedFilterCount,
    mapTotalFormatted,
    tileViews,
    loadResults,
    acceptScan,
    navigateToTrail,
    navigate,
    chooseFolder,
    startRefresh,
    runAction,
    executeReviewedActions,
    loadIssuePage,
    clearFilters,
    selectTileNode,
    cancelScan: (id: string) => void cancelSnifferScan(id).then(acceptScan),
  };
}
