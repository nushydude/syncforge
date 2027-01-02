import type {
  SnifferEntry,
  SnifferEntryPage,
  SnifferQuery,
  SnifferScan,
} from "../../types";
import { formatBytes, formatCount, formatPercent } from "./snifferFormat";
import { TERMINAL_SNIFFER_STATUSES } from "./useSnifferController";

interface SnifferEntriesTableProps {
  scan: SnifferScan;
  page: SnifferEntryPage | null;
  scope: SnifferQuery["scope"];
  sortBy: SnifferQuery["sortBy"];
  sortDirection: "asc" | "desc";
  selected: SnifferEntry | null;
  checkedIds: ReadonlySet<string>;
  checkedCount: number;
  checkedTotalBytes: string;
  actionPending: boolean;
  pageIndex: number;
  loading: boolean;
  onRefreshProvisional: () => void;
  onSort: (column: SnifferQuery["sortBy"]) => void;
  onSelect: (entry: SnifferEntry) => void;
  onToggleChecked: (nodeId: string) => void;
  onToggleAllChecked: () => void;
  onClearChecked: () => void;
  onBatchRecycle: () => void;
  onNavigate: (entry: SnifferEntry) => void;
  onPrevPage: () => void;
  onNextPage: () => void;
}

const SORT_COLUMNS: ReadonlyArray<[SnifferQuery["sortBy"], string]> = [
  ["name", "Name"],
  ["size", "Logical size"],
  ["files", "Files"],
  ["modified", "Modified"],
];

export function SnifferEntriesTable({
  scan,
  page,
  scope,
  sortBy,
  sortDirection,
  selected,
  checkedIds,
  checkedCount,
  checkedTotalBytes,
  actionPending,
  pageIndex,
  loading,
  onRefreshProvisional,
  onSort,
  onSelect,
  onToggleChecked,
  onToggleAllChecked,
  onClearChecked,
  onBatchRecycle,
  onNavigate,
  onPrevPage,
  onNextPage,
}: SnifferEntriesTableProps) {
  const actionsReady =
    TERMINAL_SNIFFER_STATUSES.has(scan.status) && !actionPending;
  const selectableRows =
    page?.rows.filter(
      (row) => row.kind === "file" || row.kind === "directory",
    ) ?? [];
  const allChecked =
    selectableRows.length > 0 &&
    selectableRows.every((row) => checkedIds.has(row.nodeId));

  return (
    <>
      <div className="sniffer-table-meta">
        <span>
          {page
            ? `${formatCount(page.matchCount)} matches · ${formatBytes(page.matchedBytes)} filtered`
            : "Loading results…"}
        </span>
        {checkedCount > 0 && (
          <div className="sniffer-batch-bar">
            <span>
              {checkedCount} selected · {formatBytes(checkedTotalBytes)}
            </span>
            <button
              type="button"
              className="btn-danger btn-sm"
              disabled={!actionsReady}
              onClick={onBatchRecycle}
            >
              Recycle selected ({checkedCount})
            </button>
            <button
              type="button"
              className="btn-sm"
              disabled={actionPending}
              onClick={onClearChecked}
            >
              Clear
            </button>
          </div>
        )}
        {scan.status === "scanning" && (
          <button type="button" onClick={onRefreshProvisional}>
            Refresh provisional results
          </button>
        )}
      </div>
      <div className="sniffer-table-wrap">
        <table className="sniffer-table" tabIndex={-1}>
          <thead>
            <tr>
              <th className="sniffer-check-col">
                <input
                  type="checkbox"
                  aria-label="Select all items on page"
                  checked={allChecked}
                  disabled={!actionsReady || selectableRows.length === 0}
                  onChange={onToggleAllChecked}
                />
              </th>
              {SORT_COLUMNS.map(([key, label]) => (
                <th key={key}>
                  <button type="button" onClick={() => onSort(key)}>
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
              const selectable =
                entry.kind === "file" || entry.kind === "directory";
              return (
                <tr
                  key={entry.nodeId}
                  tabIndex={0}
                  aria-selected={selected?.nodeId === entry.nodeId}
                  onClick={() => onSelect(entry)}
                  onFocus={() => onSelect(entry)}
                  onKeyDown={(event) => {
                    if (event.key !== "Enter" && event.key !== " ") return;
                    event.preventDefault();
                    onSelect(entry);
                    if (event.key === "Enter" && entry.kind === "directory")
                      onNavigate(entry);
                  }}
                  onDoubleClick={() =>
                    entry.kind === "directory" && onNavigate(entry)
                  }
                >
                  <td
                    className="sniffer-check-col"
                    onClick={(event) => event.stopPropagation()}
                  >
                    <input
                      type="checkbox"
                      aria-label={`Select ${entry.name}`}
                      checked={checkedIds.has(entry.nodeId)}
                      disabled={!actionsReady || !selectable}
                      onChange={() => onToggleChecked(entry.nodeId)}
                    />
                  </td>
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
                    {entry.kind === "directory" ? formatCount(entry.files) : ""}
                  </td>
                  <td>
                    {entry.modifiedAt
                      ? new Date(entry.modifiedAt).toLocaleString()
                      : "—"}
                  </td>
                  <td>
                    {formatPercent(entry.logicalSize, page.directoryBytes)}
                    {scan.status === "scanning" && page.directoryBytes !== "0"
                      ? "*"
                      : ""}
                  </td>
                  <td title={entry.fullPath}>
                    {scope === "subtreeFiles" ? entry.relativePath : entry.name}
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
          onClick={onPrevPage}
        >
          Previous
        </button>
        <span>Page {pageIndex + 1}</span>
        <button
          type="button"
          disabled={!page?.nextCursor || loading}
          onClick={onNextPage}
        >
          Next
        </button>
      </nav>
    </>
  );
}
