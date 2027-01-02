import { useEffect, useMemo, useRef, useState, type RefObject } from "react";
import { getPreviewActions } from "../../api/preview";
import { getErrorMessage } from "../../lib/errorMessage";
import { formatAction, formatPlanSummary } from "../../lib/planFormatting";
import type { FolderPair, PreviewSummary, SyncAction } from "../../types";

const PAGE_SIZE = 50;
const BACKEND_PAGE_SIZE = 200;

type ToneFilter =
  | "all"
  | "copy"
  | "delete"
  | "mkdir"
  | "rename"
  | "conflict"
  | "skip";

const TONE_LABELS: ReadonlyArray<[Exclude<ToneFilter, "all">, string]> = [
  ["copy", "Copy"],
  ["delete", "Delete"],
  ["mkdir", "Folders"],
  ["rename", "Rename"],
  ["conflict", "Conflicts"],
  ["skip", "Skipped"],
];

function kindToTone(kind: string): Exclude<ToneFilter, "all"> | null {
  switch (kind) {
    case "copyLeftToRight":
    case "copyRightToLeft":
      return "copy";
    case "deleteLeft":
    case "deleteRight":
      return "delete";
    case "createDirLeft":
    case "createDirRight":
      return "mkdir";
    case "renameLeft":
    case "renameRight":
      return "rename";
    case "conflict":
      return "conflict";
    case "skip":
      return "skip";
    default:
      return null;
  }
}

export function PreviewResults({
  plan,
  pair,
  resultsTitleRef,
}: {
  plan: PreviewSummary;
  pair?: FolderPair;
  resultsTitleRef?: RefObject<HTMLHeadingElement | null>;
}) {
  const [page, setPage] = useState(1);
  const [actions, setActions] = useState<SyncAction[]>(plan.actions);
  const [toneFilter, setToneFilter] = useState<ToneFilter>("all");
  const [pathSearch, setPathSearch] = useState("");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const requestId = useRef(0);

  const pageRows = useMemo(() => {
    const visibleActions = plan.planId
      ? actions.slice(0, BACKEND_PAGE_SIZE)
      : actions.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE);
    return visibleActions.map(formatAction);
  }, [actions, page, plan.planId]);

  const toneCounts = useMemo(() => {
    const counts: Record<Exclude<ToneFilter, "all">, number> = {
      copy: 0,
      delete: 0,
      mkdir: 0,
      rename: 0,
      conflict: 0,
      skip: 0,
    };
    if (plan.actionCounts) {
      for (const [kind, count] of Object.entries(plan.actionCounts)) {
        const tone = kindToTone(kind);
        if (tone) counts[tone] += count;
      }
    } else {
      for (const action of plan.actions) {
        const tone = kindToTone(action.kind);
        if (tone) counts[tone] += 1;
      }
    }
    return counts;
  }, [plan.actionCounts, plan.actions]);

  const trimmedSearch = pathSearch.trim().toLowerCase();
  const filteredRows = useMemo(() => {
    return pageRows.filter((row) => {
      if (toneFilter !== "all" && row.tone !== toneFilter) return false;
      if (
        trimmedSearch &&
        !row.path.toLowerCase().includes(trimmedSearch) &&
        !row.detail.toLowerCase().includes(trimmedSearch) &&
        !row.label.toLowerCase().includes(trimmedSearch)
      ) {
        return false;
      }
      return true;
    });
  }, [pageRows, toneFilter, trimmedSearch]);

  const isFiltered = toneFilter !== "all" || trimmedSearch.length > 0;
  const totalActions = plan.actionCount ?? plan.actions.length;
  const pageCount = Math.max(
    1,
    Math.ceil(totalActions / (plan.planId ? BACKEND_PAGE_SIZE : PAGE_SIZE)),
  );

  useEffect(() => {
    setPage(1);
    setActions(plan.actions);
    setToneFilter("all");
    setPathSearch("");
    setLoading(false);
    setError(null);
    return () => {
      requestId.current += 1;
    };
  }, [plan]);

  async function changePage(nextPage: number): Promise<void> {
    if (loading || nextPage < 1 || nextPage > pageCount || nextPage === page)
      return;
    if (!plan.planId) {
      setPage(nextPage);
      return;
    }
    if (!pair) return;
    const currentRequest = ++requestId.current;
    setLoading(true);
    setError(null);
    try {
      const result = await getPreviewActions(
        pair,
        plan.planId,
        (nextPage - 1) * BACKEND_PAGE_SIZE,
        BACKEND_PAGE_SIZE,
      );
      if (currentRequest !== requestId.current) return;
      setActions(result.actions);
      setPage(nextPage);
    } catch (loadError) {
      if (currentRequest === requestId.current) {
        setError(
          `Could not load preview page: ${getErrorMessage(loadError)}. Try again.`,
        );
      }
    } finally {
      if (currentRequest === requestId.current) setLoading(false);
    }
  }

  return (
    <section
      className="preview-results"
      aria-labelledby="preview-results-title"
      aria-busy={loading}
    >
      <header className="preview-results-header">
        <div>
          <p className="preview-eyebrow">Preview complete</p>
          <h3 id="preview-results-title" tabIndex={-1} ref={resultsTitleRef}>
            Review changes
          </h3>
          <p className="preview-summary">
            {plan.actionCount !== undefined
              ? `${plan.actionCount} action${plan.actionCount === 1 ? "" : "s"}`
              : formatPlanSummary(plan)}
          </p>
        </div>
        <span className="preview-results-count">
          {totalActions === 0
            ? "No changes"
            : `${totalActions} change${totalActions === 1 ? "" : "s"}`}
        </span>
      </header>

      {plan.scanWarnings && plan.scanWarnings.length > 0 && (
        <ul className="preview-warnings" role="status">
          {plan.scanWarnings.map((warning) => (
            <li key={warning}>{warning}</li>
          ))}
        </ul>
      )}

      {error && (
        <p className="form-error" role="alert">
          {error}
        </p>
      )}

      {totalActions > 0 && (
        <div className="preview-filter-bar">
          <div
            className="preview-filter-chips"
            role="group"
            aria-label="Filter by action type"
          >
            <button
              type="button"
              className={
                toneFilter === "all" ? "btn-sm btn-secondary" : "btn-sm"
              }
              aria-pressed={toneFilter === "all"}
              onClick={() => setToneFilter("all")}
            >
              All ({totalActions})
            </button>
            {TONE_LABELS.filter(([tone]) => toneCounts[tone] > 0).map(
              ([tone, label]) => (
                <button
                  key={tone}
                  type="button"
                  className={
                    toneFilter === tone ? "btn-sm btn-secondary" : "btn-sm"
                  }
                  aria-pressed={toneFilter === tone}
                  onClick={() =>
                    setToneFilter((current) =>
                      current === tone ? "all" : tone,
                    )
                  }
                >
                  {label} ({toneCounts[tone]})
                </button>
              ),
            )}
          </div>
          <div className="preview-filter-search">
            <input
              type="search"
              aria-label="Filter preview paths"
              placeholder="Filter paths…"
              value={pathSearch}
              onChange={(event) => setPathSearch(event.target.value)}
            />
            {isFiltered && (
              <button
                type="button"
                className="btn-sm"
                onClick={() => {
                  setToneFilter("all");
                  setPathSearch("");
                }}
              >
                Clear
              </button>
            )}
          </div>
        </div>
      )}

      {pageRows.length === 0 ? (
        <p className="preview-empty">
          No changes needed — folders are in sync.
        </p>
      ) : filteredRows.length === 0 ? (
        <p className="preview-empty">
          No actions on this page match your filter.
        </p>
      ) : (
        <div className="preview-results-table-wrap">
          <table className="preview-table">
            <thead>
              <tr>
                <th>Action</th>
                <th>Path</th>
                <th>Details</th>
              </tr>
            </thead>
            <tbody>
              {filteredRows.map((row, index) => (
                <tr
                  key={`${row.label}-${row.path}-${index}`}
                  className={`tone-${row.tone}`}
                >
                  <td>{row.label}</td>
                  <td className="preview-path">{row.path}</td>
                  <td className="preview-detail">{row.detail || "—"}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}

      {pageCount > 1 && (
        <nav className="preview-pagination" aria-label="Preview results pages">
          <button
            type="button"
            onClick={() => void changePage(page - 1)}
            disabled={page === 1 || loading}
          >
            Previous
          </button>
          <span>
            Page {page} of {pageCount}
          </span>
          <button
            type="button"
            onClick={() => void changePage(page + 1)}
            disabled={page === pageCount || loading}
          >
            {loading ? "Loading..." : "Next"}
          </button>
        </nav>
      )}
    </section>
  );
}
