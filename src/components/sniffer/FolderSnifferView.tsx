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
  SnifferQuery,
  SnifferScan,
  SnifferSummary,
  SnifferMapTile,
} from "../../types";

const PAGE_SIZE = 100;
const MAX_VISUAL_TILES = 8;
const terminal = new Set(["completed", "cancelled", "failed"]);

type SizeUnit = "B" | "KB" | "MB" | "GB";
const UNIT_MULTIPLIER: Record<SizeUnit, bigint> = {
  B: 1n,
  KB: 1024n,
  MB: 1024n * 1024n,
  GB: 1024n * 1024n * 1024n,
};

function toByteString(raw: string, unit: SizeUnit): string | undefined {
  const digits = raw.replace(/\D/g, "");
  if (!digits) return undefined;
  return (BigInt(digits) * UNIT_MULTIPLIER[unit]).toString();
}

function formatBytes(value: string): string {
  const bytes = BigInt(value);
  if (bytes < 1024n) return `${bytes.toLocaleString()} B`;
  const units = ["KB", "MB", "GB", "TB", "PB", "EB"];
  let divisor = 1024n;
  let unit = 0;
  while (bytes >= divisor * 1024n && unit < units.length - 1) {
    divisor *= 1024n;
    unit += 1;
  }
  const tenths = (bytes * 10n) / divisor;
  return tenths >= 100n
    ? `${(tenths / 10n).toLocaleString()} ${units[unit]}`
    : `${tenths / 10n}.${tenths % 10n} ${units[unit]}`;
}

const formatCount = (value: string | null) =>
  BigInt(value ?? "0").toLocaleString();

function formatPercent(value: string, total: string): string {
  const denominator = BigInt(total);
  if (denominator === 0n) return "—";
  const tenths = (BigInt(value) * 1000n) / denominator;
  return `${tenths / 10n}.${tenths % 10n}%`;
}

function errorDetail(error: unknown): SnifferError {
  if (typeof error === "object" && error && "message" in error) {
    return error as SnifferError;
  }
  return {
    code: "failed",
    operation: "query",
    retryable: true,
    message: String(error),
  };
}

function shortPath(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length > 4 ? `…/${parts.slice(-4).join("/")}` : path;
}

function localDateBoundary(value: string, nextDay = false): number | undefined {
  if (!value) return undefined;
  const date = new Date(`${value}T00:00:00`);
  if (nextDay) date.setDate(date.getDate() + 1);
  return date.getTime();
}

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

          <div className="sniffer-toolbar">
            <select
              aria-label="Result scope"
              value={scope}
              onChange={(event) =>
                setScope(event.target.value as SnifferQuery["scope"])
              }
            >
              <option value="children">Current folder</option>
              <option value="subtreeFiles">Largest files in subtree</option>
            </select>
            <input
              aria-label="Search names and paths"
              type="search"
              placeholder="Search names and paths"
              value={search}
              onChange={(event) => setSearch(event.target.value)}
            />
            <button
              type="button"
              aria-expanded={filtersOpen}
              onClick={() => setFiltersOpen((open) => !open)}
            >
              Filters
              {advancedFilterCount > 0 ? ` (${advancedFilterCount})` : ""}{" "}
              {filtersOpen ? "▴" : "▾"}
            </button>
            {filtered && (
              <button
                type="button"
                onClick={() => {
                  setSearch("");
                  setKind("all");
                  setExtension("");
                  setMinSize("");
                  setMaxSize("");
                  setModifiedFrom("");
                  setModifiedTo("");
                }}
              >
                Clear filters
              </button>
            )}
          </div>

          {filtersOpen && (
            <div className="sniffer-filter-drawer">
              <label className="sniffer-filter-field">
                Item type
                <select
                  aria-label="Item kind"
                  value={kind}
                  onChange={(event) => setKind(event.target.value)}
                >
                  <option value="all">All items</option>
                  <option value="directory">Folders</option>
                  <option value="file">Files</option>
                  <option value="link">Skipped links</option>
                </select>
              </label>
              <label className="sniffer-filter-field">
                Extension
                <input
                  aria-label="Extension"
                  placeholder="e.g. mp4, png"
                  value={extension}
                  onChange={(event) => setExtension(event.target.value)}
                />
              </label>
              <label className="sniffer-filter-field">
                Minimum size
                <div className="sniffer-size-input">
                  <input
                    aria-label="Minimum size"
                    inputMode="numeric"
                    placeholder="Any"
                    value={minSize}
                    onChange={(event) =>
                      setMinSize(event.target.value.replace(/\D/g, ""))
                    }
                  />
                  <select
                    aria-label="Minimum size unit"
                    value={minUnit}
                    onChange={(event) =>
                      setMinUnit(event.target.value as SizeUnit)
                    }
                  >
                    <option value="B">B</option>
                    <option value="KB">KB</option>
                    <option value="MB">MB</option>
                    <option value="GB">GB</option>
                  </select>
                </div>
              </label>
              <label className="sniffer-filter-field">
                Maximum size
                <div className="sniffer-size-input">
                  <input
                    aria-label="Maximum size"
                    inputMode="numeric"
                    placeholder="Any"
                    value={maxSize}
                    onChange={(event) =>
                      setMaxSize(event.target.value.replace(/\D/g, ""))
                    }
                  />
                  <select
                    aria-label="Maximum size unit"
                    value={maxUnit}
                    onChange={(event) =>
                      setMaxUnit(event.target.value as SizeUnit)
                    }
                  >
                    <option value="B">B</option>
                    <option value="KB">KB</option>
                    <option value="MB">MB</option>
                    <option value="GB">GB</option>
                  </select>
                </div>
              </label>
              <label className="sniffer-filter-field">
                Modified on or after
                <input
                  aria-label="Modified on or after"
                  type="date"
                  value={modifiedFrom}
                  onChange={(event) => setModifiedFrom(event.target.value)}
                />
              </label>
              <label className="sniffer-filter-field">
                Modified on or before
                <input
                  aria-label="Modified on or before"
                  type="date"
                  value={modifiedTo}
                  onChange={(event) => setModifiedTo(event.target.value)}
                />
              </label>
            </div>
          )}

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
                <section className="sniffer-issues" aria-label="Scan issues">
                  <h3>Scan issues</h3>
                  {issues.rows.map((issue) => (
                    <article key={issue.id}>
                      <strong>{issue.category}</strong>
                      <span title={issue.path}>{issue.path}</span>
                      <small>
                        {issue.message}
                        {issue.code ? ` (OS ${issue.code})` : ""}
                      </small>
                    </article>
                  ))}
                  {Number(issues.omittedDetails) > 0 && (
                    <p>
                      {issues.omittedDetails} issue details were omitted after
                      the retention cap.
                    </p>
                  )}
                  <nav className="preview-pagination" aria-label="Issue pages">
                    <button
                      type="button"
                      disabled={issuePageIndex === 0}
                      onClick={() => {
                        const nextIndex = issuePageIndex - 1;
                        setIssuePageIndex(nextIndex);
                        void loadIssuePage(issueCursors[nextIndex]);
                      }}
                    >
                      Previous issues
                    </button>
                    <span>Page {issuePageIndex + 1}</span>
                    <button
                      type="button"
                      disabled={!issues.nextCursor}
                      onClick={() => {
                        if (!issues.nextCursor) return;
                        const nextIndex = issuePageIndex + 1;
                        setIssueCursors((items) => [
                          ...items.slice(0, nextIndex),
                          issues.nextCursor ?? undefined,
                        ]);
                        setIssuePageIndex(nextIndex);
                        void loadIssuePage(issues.nextCursor);
                      }}
                    >
                      Next issues
                    </button>
                  </nav>
                </section>
              )}
              <header className="sniffer-map-header">
                <div>
                  <h3>{filtered ? "Filtered results" : "Storage map"}</h3>
                  <p>
                    Top {MAX_VISUAL_TILES} largest items proportional to logical
                    size (remaining grouped in Other). Displayed:{" "}
                    {mapTotalFormatted}.
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => setMapHidden((hidden) => !hidden)}
                >
                  {mapHidden ? "Show map" : "Hide map"}
                </button>
              </header>
              {!mapHidden && (
                <div className="sniffer-map sniffer-map-indexed">
                  {tileViews.map(({ tile, weight, formattedSize }) => (
                    <button
                      type="button"
                      key={`${tile.kind}-${tile.nodeId ?? "other"}`}
                      className={`sniffer-tile ${tile.kind === "other" ? "other" : "folder"}`}
                      style={{ flex: `${weight} 1 0%` }}
                      title={`${tile.name} — ${formattedSize}`}
                      onClick={() => {
                        if (!tile.nodeId) {
                          setOtherOpen(true);
                          document
                            .querySelector<HTMLTableElement>(".sniffer-table")
                            ?.focus();
                          return;
                        }
                        void getSnifferNode(
                          scan.id,
                          scan.generationId,
                          tile.nodeId,
                        )
                          .then((entry) => {
                            if (entry.kind === "directory")
                              void navigate(entry);
                            else setSelected(entry);
                          })
                          .catch((nextError) =>
                            setError(errorDetail(nextError)),
                          );
                      }}
                    >
                      <span className="sniffer-tile-name">{tile.name}</span>
                      <span className="sniffer-tile-size">{formattedSize}</span>
                    </button>
                  ))}
                </div>
              )}
              {otherOpen &&
                summary.tiles.some((tile) => tile.kind === "other") && (
                  <section
                    className="sniffer-other"
                    aria-label="Other indexed items"
                  >
                    <div>
                      <strong>Other items</strong>
                      <span>
                        Browse the paged table below for items outside the top
                        40.
                      </span>
                    </div>
                    <button type="button" onClick={() => setOtherOpen(false)}>
                      Close
                    </button>
                  </section>
                )}
            </>
          )}

          <div className="sniffer-table-meta">
            <span>
              {page
                ? `${formatCount(page.matchCount)} matches · ${formatBytes(page.matchedBytes)} filtered`
                : "Loading results…"}
            </span>
            {scan.status === "scanning" && (
              <button
                type="button"
                onClick={() =>
                  void loadResults(scan, directoryId, cursors[pageIndex])
                }
              >
                Refresh provisional results
              </button>
            )}
          </div>
          <div className="sniffer-table-wrap">
            <table className="sniffer-table" tabIndex={-1}>
              <thead>
                <tr>
                  {[
                    ["name", "Name"],
                    ["size", "Logical size"],
                    ["files", "Files"],
                    ["modified", "Modified"],
                  ].map(([key, label]) => (
                    <th key={key}>
                      <button
                        type="button"
                        onClick={() => {
                          if (sortBy === key)
                            setSortDirection((value) =>
                              value === "asc" ? "desc" : "asc",
                            );
                          else setSortBy(key as SnifferQuery["sortBy"]);
                        }}
                      >
                        {label}
                        {sortBy === key
                          ? sortDirection === "asc"
                            ? " ↑"
                            : " ↓"
                          : ""}
                      </button>
                    </th>
                  ))}
                  <th>% of folder</th>
                  <th>Path</th>
                  <th>Status</th>
                </tr>
              </thead>
              <tbody>
                {page?.rows.map((entry) => {
                  return (
                    <tr
                      key={entry.nodeId}
                      tabIndex={0}
                      aria-selected={selected?.nodeId === entry.nodeId}
                      onClick={() => setSelected(entry)}
                      onFocus={() => setSelected(entry)}
                      onKeyDown={(event) => {
                        if (event.key !== "Enter" && event.key !== " ") return;
                        event.preventDefault();
                        setSelected(entry);
                        if (event.key === "Enter" && entry.kind === "directory")
                          void navigate(entry);
                      }}
                      onDoubleClick={() =>
                        entry.kind === "directory" && void navigate(entry)
                      }
                    >
                      <td>
                        {entry.kind === "directory"
                          ? "📁 "
                          : entry.kind === "file"
                            ? "📄 "
                            : "↗ "}
                        {entry.name}
                      </td>
                      <td>{formatBytes(entry.logicalSize)}</td>
                      <td>
                        {entry.kind === "directory"
                          ? formatCount(entry.files)
                          : ""}
                      </td>
                      <td>
                        {entry.modifiedAt
                          ? new Date(entry.modifiedAt).toLocaleString()
                          : "—"}
                      </td>
                      <td>
                        {formatPercent(entry.logicalSize, page.directoryBytes)}
                        {scan.status === "scanning" &&
                        page.directoryBytes !== "0"
                          ? "*"
                          : ""}
                      </td>
                      <td title={entry.fullPath}>
                        {scope === "subtreeFiles"
                          ? entry.relativePath
                          : entry.name}
                      </td>
                      <td>{entry.status}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
          <nav className="preview-pagination" aria-label="Result pages">
            <button
              type="button"
              disabled={pageIndex === 0 || loading}
              onClick={() => setPageIndex((value) => value - 1)}
            >
              Previous
            </button>
            <span>Page {pageIndex + 1}</span>
            <button
              type="button"
              disabled={!page?.nextCursor || loading}
              onClick={() => {
                if (!page?.nextCursor) return;
                setCursors((items) => [
                  ...items.slice(0, pageIndex + 1),
                  page.nextCursor!,
                ]);
                setPageIndex((value) => value + 1);
              }}
            >
              Next
            </button>
          </nav>

          {selected && (
            <aside
              className="sniffer-details"
              aria-label="Selected item details"
            >
              <h3>{selected.name}</h3>
              <p title={formatDisplayPath(selected.fullPath)}>
                {formatDisplayPath(selected.fullPath)}
              </p>
              <dl>
                <dt>Logical size</dt>
                <dd>{formatBytes(selected.logicalSize)}</dd>
                <dt>Completeness</dt>
                <dd>{selected.status}</dd>
                <dt>Scan time</dt>
                <dd>{new Date(scan.startedAt).toLocaleString()}</dd>
              </dl>
              <div className="sniffer-detail-actions">
                {selected.kind === "directory" && (
                  <button type="button" onClick={() => void navigate(selected)}>
                    Open folder
                  </button>
                )}
                <button
                  type="button"
                  onClick={() =>
                    void openSnifferItem(scan.id, selected.nodeId).catch((e) =>
                      setError({ ...errorDetail(e), operation: "open" }),
                    )
                  }
                >
                  Open externally
                </button>
                <button
                  type="button"
                  onClick={() =>
                    void revealItemInDir(selected.fullPath).catch((e) =>
                      setError({ ...errorDetail(e), operation: "open" }),
                    )
                  }
                >
                  Show in Explorer
                </button>
                <button
                  type="button"
                  onClick={() =>
                    void navigator.clipboard
                      .writeText(selected.fullPath)
                      .catch((e) =>
                        setError({ ...errorDetail(e), operation: "copy" }),
                      )
                  }
                >
                  Copy path
                </button>
                <button
                  type="button"
                  onClick={() =>
                    void showSnifferItemProperties(
                      scan.id,
                      selected.nodeId,
                    ).catch((e) => setError(errorDetail(e)))
                  }
                >
                  Properties
                </button>
                <button
                  type="button"
                  disabled={actionPending}
                  onClick={() => void runAction("rename")}
                >
                  Rename…
                </button>
                <button
                  type="button"
                  className="btn-danger-soft sniffer-context-danger"
                  disabled={actionPending}
                  onClick={() => void runAction("recycle")}
                >
                  Move to Recycle Bin…
                </button>
              </div>
            </aside>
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
