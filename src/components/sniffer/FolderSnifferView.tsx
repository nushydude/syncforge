import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { pickFolder } from "../../api/pairs";
import { formatDisplayPath } from "../../lib/formatPath";
import { RecycleConfirmModal } from "../common/RecycleConfirmModal";
import {
  cancelSnifferScan,
  executeSnifferAction,
  getSnifferScan,
  getSnifferNode,
  getSnifferSummary,
  pinSnifferScan,
  prepareSnifferAction,
  querySnifferEntries,
  querySnifferIssues,
  refreshSnifferSubtree,
  openSnifferItem,
  showSnifferItemProperties,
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
import { SnifferEntriesTable } from "./SnifferEntriesTable";
import { SnifferFilterBar } from "./SnifferFilterBar";
import { SnifferIssuesDrawer } from "./SnifferIssuesDrawer";
import { SnifferItemDetails } from "./SnifferItemDetails";
import { SnifferStorageMap } from "./SnifferStorageMap";
import {
  errorDetail,
  formatBytes,
  formatCount,
  localDateBoundary,
  shortPath,
  toByteString,
  type SizeUnit,
} from "./snifferFormat";

const PAGE_SIZE = 100;
const MAX_VISUAL_TILES = 8;
const terminal = new Set(["completed", "cancelled", "failed"]);

export interface FolderSnifferViewProps {
  externalTarget?: { path: string; nonce: number } | null;
}

export function FolderSnifferView({
  externalTarget,
}: FolderSnifferViewProps = {}) {
  const viewRef = useRef<HTMLElement>(null);
  const scanRef = useRef<SnifferScan | null>(null);
  const lastExternalNonce = useRef<number | null>(null);
  const requestToken = useRef(0);
  const pendingRefreshId = useRef<string | null>(null);
  const refreshTrail = useRef<SnifferEntry[]>([]);
  const acceptedRevisions = useRef(new Map<string, number>());
  const pendingEvents = useRef(new Map<string, SnifferScan>());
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
  const [pendingRecycle, setPendingRecycle] = useState<{
    review: SnifferActionReview;
    entry: SnifferEntry;
  } | null>(null);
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

  const skipNextLoadRef = useRef<string | null>(null);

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
    if (scanRef.current && !terminal.has(scanRef.current.status)) return;
    void startScanForPath(externalTarget.path);
  }, [externalTarget, startScanForPath]);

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

  async function runAction(action: "rename" | "recycle") {
    if (!scan || !selected || actionPending) return;
    const newName =
      action === "rename"
        ? window.prompt("New name", selected.name)?.trim()
        : undefined;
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
        setPendingRecycle({ review, entry: selected });
        return;
      }
      const message = `Rename this ${review.kind}?\n\n${formatDisplayPath(review.fullPath)}\n→ ${review.newPath ? formatDisplayPath(review.newPath) : ""}`;
      if (!window.confirm(message)) return;
      await executeReviewedAction(
        review.token,
        selected.parentId ?? directoryId,
      );
    } catch (nextError) {
      setError({ ...errorDetail(nextError), operation: action });
    }
  }

  async function executeReviewedAction(
    token: string,
    refreshDirectory: string | null,
  ) {
    setActionPending(true);
    try {
      const result = await executeSnifferAction(token);
      setPendingRecycle(null);
      setRecycleError(null);
      setSelected(null);
      setError(null);
      setMutationWarning(result.warning);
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
            [result.warning, `Refresh failed: ${detail.message}`]
              .filter(Boolean)
              .join(" "),
          );
        });
      }
    } catch (nextError) {
      const detail = errorDetail(nextError);
      if (pendingRecycle) {
        setRecycleError(detail.message);
      } else {
        setError({ ...detail, operation: "rename" });
      }
    } finally {
      setActionPending(false);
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

  return (
    <section className="sniffer-view" ref={viewRef}>
      {!scan && !error && (
        <section className="sniffer-empty">
          <div className="sniffer-empty-icon" aria-hidden="true">
            ◒
          </div>
          <h3>Find where your storage is going</h3>
          <p>Select one folder to build a retained, browsable storage index.</p>
          <button
            type="button"
            className="btn-primary"
            onClick={() => void chooseFolder()}
          >
            Choose folder to scan
          </button>
        </section>
      )}

      {scan && !terminal.has(scan.status) && (
        <section
          className="sniffer-scan-progress"
          aria-live="polite"
          aria-atomic="true"
        >
          <div className="sniffer-scan-progress-heading">
            <span className="sniffer-scan-spinner" aria-hidden="true" />
            <strong>
              {scan.status === "queued"
                ? "Queued"
                : scan.status === "cancelling"
                  ? "Cancelling…"
                  : "Scanning…"}
            </strong>
            <button
              type="button"
              onClick={() => void cancelSnifferScan(scan.id).then(acceptScan)}
            >
              Cancel
            </button>
          </div>
          <p className="sniffer-root-path" title={formatDisplayPath(scan.root)}>
            {formatDisplayPath(scan.root)}
          </p>
          <div className="sniffer-progress-track" aria-label="Scan in progress">
            <div className="sniffer-progress-indeterminate" />
          </div>
          <small>
            {formatCount(scan.filesVisited)} files ·{" "}
            {formatCount(scan.foldersVisited)} folders ·{" "}
            {formatBytes(scan.logicalBytes)} provisional ·{" "}
            {(elapsed / 1000).toFixed(1)}s
            {scan.currentDirectory
              ? ` · ${shortPath(formatDisplayPath(scan.currentDirectory))}`
              : ""}
          </small>
        </section>
      )}

      {scan && terminal.has(scan.status) && (
        <header className="sniffer-compact-bar" aria-live="polite">
          <div className="sniffer-compact-path">
            <span
              className={
                scan.status === "completed"
                  ? "sf-pill sf-pill-success"
                  : "sf-pill sf-pill-warn"
              }
            >
              {scan.status === "completed"
                ? `Complete · ${(elapsed / 1000).toFixed(1)}s`
                : scan.status}
            </span>
            <code title={formatDisplayPath(scan.root)}>
              {formatDisplayPath(scan.root)}
            </code>
          </div>
          <div className="sniffer-breadcrumb-actions">
            <button
              type="button"
              className="btn-primary"
              onClick={() => void chooseFolder()}
            >
              Change folder
            </button>
          </div>
        </header>
      )}

      {error && (
        <section className="sniffer-error" role="alert">
          <strong>
            {error.operation === "rename"
              ? "Rename failed"
              : error.operation === "recycle"
                ? "Recycle failed"
                : error.operation === "scan"
                  ? "Scan failed"
                  : "Could not load Folder Sniffer results"}
          </strong>
          <p>{error.message}</p>
          {error.retryable && scan?.rootNodeId && (
            <button
              type="button"
              onClick={() => directoryId && void loadResults(scan, directoryId)}
            >
              Retry
            </button>
          )}
        </section>
      )}

      {mutationWarning && (
        <p className="form-warning" role="status">
          The file action succeeded. {mutationWarning}
        </p>
      )}

      {scan?.rootNodeId && directoryId && (
        <section
          className="sniffer-results"
          aria-label="Indexed folder contents"
        >
          <div className="sniffer-breadcrumb">
            <nav className="sniffer-trail" aria-label="Folder path">
              <button
                type="button"
                className="sniffer-trail-link"
                onClick={() => void navigateToTrail([])}
              >
                Root
              </button>
              {trail.map((item, index) => (
                <span key={item.nodeId} className="sniffer-trail-segment">
                  <span aria-hidden="true"> / </span>
                  <button
                    type="button"
                    className="sniffer-trail-link"
                    aria-current={
                      index === trail.length - 1 ? "location" : undefined
                    }
                    onClick={() =>
                      void navigateToTrail(trail.slice(0, index + 1))
                    }
                  >
                    {item.name}
                  </button>
                </span>
              ))}
            </nav>
            <div className="sniffer-breadcrumb-actions">
              <button
                type="button"
                disabled={history.length === 0}
                onClick={() => {
                  const previous = history[history.length - 1];
                  if (!previous) return;
                  void navigateToTrail(previous, "back");
                }}
              >
                Back
              </button>
              <button
                type="button"
                disabled={forward.length === 0}
                onClick={() => {
                  const next = forward[0];
                  if (next) void navigateToTrail(next, "forward");
                }}
              >
                Forward
              </button>
              <button
                type="button"
                disabled={directoryId === scan.rootNodeId}
                onClick={() => void navigateToTrail(trail.slice(0, -1))}
              >
                Up
              </button>
              <button
                type="button"
                disabled={!terminal.has(scan.status) || Boolean(refreshJob)}
                onClick={() =>
                  void startRefresh(directoryId).catch((e) =>
                    setError(errorDetail(e)),
                  )
                }
              >
                {refreshJob ? "Refreshing…" : "Refresh"}
              </button>
              {refreshJob && (
                <button
                  type="button"
                  onClick={() =>
                    void cancelSnifferScan(refreshJob.id).then(acceptScan)
                  }
                >
                  Cancel refresh
                </button>
              )}
            </div>
          </div>

          <SnifferFilterBar
            scope={scope}
            search={search}
            filtersOpen={filtersOpen}
            filtered={filtered}
            advancedFilterCount={advancedFilterCount}
            kind={kind}
            extension={extension}
            minSize={minSize}
            minUnit={minUnit}
            maxSize={maxSize}
            maxUnit={maxUnit}
            modifiedFrom={modifiedFrom}
            modifiedTo={modifiedTo}
            onScopeChange={setScope}
            onSearchChange={setSearch}
            onToggleFilters={() => setFiltersOpen((open) => !open)}
            onClearFilters={() => {
              setSearch("");
              setKind("all");
              setExtension("");
              setMinSize("");
              setMaxSize("");
              setModifiedFrom("");
              setModifiedTo("");
            }}
            onKindChange={setKind}
            onExtensionChange={setExtension}
            onMinSizeChange={setMinSize}
            onMinUnitChange={setMinUnit}
            onMaxSizeChange={setMaxSize}
            onMaxUnitChange={setMaxUnit}
            onModifiedFromChange={setModifiedFrom}
            onModifiedToChange={setModifiedTo}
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
                    const opening = !issuesOpen;
                    setIssuesOpen(opening);
                    if (opening && !issues) {
                      setIssueCursors([undefined]);
                      setIssuePageIndex(0);
                      void loadIssuePage();
                    }
                  }}
                >
                  {formatCount(scan.issueCount)} scan issues
                </button>
              )}
              {issuesOpen && issues && (
                <SnifferIssuesDrawer
                  issues={issues}
                  issuePageIndex={issuePageIndex}
                  onPrevPage={() => {
                    const nextIndex = issuePageIndex - 1;
                    setIssuePageIndex(nextIndex);
                    void loadIssuePage(issueCursors[nextIndex]);
                  }}
                  onNextPage={() => {
                    if (!issues.nextCursor) return;
                    const nextIndex = issuePageIndex + 1;
                    setIssueCursors((items) => [
                      ...items.slice(0, nextIndex),
                      issues.nextCursor ?? undefined,
                    ]);
                    setIssuePageIndex(nextIndex);
                    void loadIssuePage(issues.nextCursor);
                  }}
                />
              )}
              <SnifferStorageMap
                filtered={filtered}
                maxVisualTiles={MAX_VISUAL_TILES}
                mapTotalFormatted={mapTotalFormatted}
                mapHidden={mapHidden}
                otherOpen={otherOpen}
                hasOtherTile={summary.tiles.some(
                  (tile) => tile.kind === "other",
                )}
                tileViews={tileViews}
                onToggleHidden={() => setMapHidden((hidden) => !hidden)}
                onClickOther={() => {
                  setOtherOpen(true);
                  document
                    .querySelector<HTMLTableElement>(".sniffer-table")
                    ?.focus();
                }}
                onCloseOther={() => setOtherOpen(false)}
                onSelectTileNode={(nodeId) => {
                  void getSnifferNode(scan.id, scan.generationId, nodeId)
                    .then((entry) => {
                      if (entry.kind === "directory") void navigate(entry);
                      else setSelected(entry);
                    })
                    .catch((nextError) => setError(errorDetail(nextError)));
                }}
              />
            </>
          )}

          <SnifferEntriesTable
            scan={scan}
            page={page}
            scope={scope}
            sortBy={sortBy}
            sortDirection={sortDirection}
            selected={selected}
            pageIndex={pageIndex}
            loading={loading}
            onRefreshProvisional={() =>
              void loadResults(scan, directoryId, cursors[pageIndex])
            }
            onSort={(key) => {
              if (sortBy === key)
                setSortDirection((value) => (value === "asc" ? "desc" : "asc"));
              else setSortBy(key);
            }}
            onSelect={setSelected}
            onNavigate={(entry) => void navigate(entry)}
            onPrevPage={() => setPageIndex((value) => value - 1)}
            onNextPage={() => {
              if (!page?.nextCursor) return;
              setCursors((items) => [
                ...items.slice(0, pageIndex + 1),
                page.nextCursor!,
              ]);
              setPageIndex((value) => value + 1);
            }}
          />

          {selected && (
            <SnifferItemDetails
              scan={scan}
              selected={selected}
              actionPending={actionPending}
              onOpenFolder={() => void navigate(selected)}
              onOpenExternally={() =>
                void openSnifferItem(scan.id, selected.nodeId).catch((e) =>
                  setError({ ...errorDetail(e), operation: "open" }),
                )
              }
              onShowInExplorer={() =>
                void revealItemInDir(selected.fullPath).catch((e) =>
                  setError({ ...errorDetail(e), operation: "open" }),
                )
              }
              onCopyPath={() =>
                void navigator.clipboard
                  .writeText(selected.fullPath)
                  .catch((e) =>
                    setError({ ...errorDetail(e), operation: "copy" }),
                  )
              }
              onShowProperties={() =>
                void showSnifferItemProperties(scan.id, selected.nodeId).catch(
                  (e) => setError(errorDetail(e)),
                )
              }
              onRename={() => void runAction("rename")}
              onRecycle={() => void runAction("recycle")}
            />
          )}
        </section>
      )}

      <RecycleConfirmModal
        open={pendingRecycle !== null}
        title="Move to Recycle Bin?"
        description="SyncForge will re-verify live item identity immediately before moving this item to the Windows Recycle Bin."
        metaBadges={
          pendingRecycle
            ? [
                pendingRecycle.entry.kind === "directory" ? "Folder" : "File",
                formatBytes(pendingRecycle.entry.logicalSize),
                ...(pendingRecycle.entry.kind === "directory"
                  ? [`${formatCount(pendingRecycle.entry.files)} files`]
                  : []),
              ]
            : []
        }
        paths={pendingRecycle ? [pendingRecycle.review.fullPath] : []}
        busy={actionPending}
        error={recycleError}
        onCancel={() => {
          setPendingRecycle(null);
          setRecycleError(null);
        }}
        onConfirm={() => {
          if (!pendingRecycle) return;
          void executeReviewedAction(
            pendingRecycle.review.token,
            pendingRecycle.entry.parentId ?? directoryId,
          );
        }}
      />
    </section>
  );
}
