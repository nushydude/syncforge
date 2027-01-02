import type { SnifferEntry, SnifferScan } from "../../types";
import { TERMINAL_SNIFFER_STATUSES } from "./useSnifferController";

interface SnifferBreadcrumbBarProps {
  scan: SnifferScan;
  directoryId: string;
  trail: SnifferEntry[];
  history: SnifferEntry[][];
  forward: SnifferEntry[][];
  refreshJob: SnifferScan | null;
  onNavigateToTrail: (
    nextTrail: SnifferEntry[],
    mode?: "push" | "back" | "forward",
  ) => void;
  onRefresh: () => void;
  onCancelRefresh: (scanId: string) => void;
}

export function SnifferBreadcrumbBar({
  scan,
  directoryId,
  trail,
  history,
  forward,
  refreshJob,
  onNavigateToTrail,
  onRefresh,
  onCancelRefresh,
}: SnifferBreadcrumbBarProps) {
  return (
    <div className="sniffer-breadcrumb">
      <nav className="sniffer-trail" aria-label="Folder path">
        <button
          type="button"
          className="sniffer-trail-link"
          onClick={() => onNavigateToTrail([])}
        >
          Root
        </button>
        {trail.map((item, index) => (
          <span key={item.nodeId} className="sniffer-trail-segment">
            <span aria-hidden="true"> / </span>
            <button
              type="button"
              className="sniffer-trail-link"
              aria-current={index === trail.length - 1 ? "location" : undefined}
              onClick={() => onNavigateToTrail(trail.slice(0, index + 1))}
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
            if (previous) onNavigateToTrail(previous, "back");
          }}
        >
          Back
        </button>
        <button
          type="button"
          disabled={forward.length === 0}
          onClick={() => {
            const next = forward[0];
            if (next) onNavigateToTrail(next, "forward");
          }}
        >
          Forward
        </button>
        <button
          type="button"
          disabled={directoryId === scan.rootNodeId}
          onClick={() => onNavigateToTrail(trail.slice(0, -1))}
        >
          Up
        </button>
        <button
          type="button"
          disabled={
            !TERMINAL_SNIFFER_STATUSES.has(scan.status) || Boolean(refreshJob)
          }
          onClick={onRefresh}
        >
          {refreshJob ? "Refreshing…" : "Refresh"}
        </button>
        {refreshJob && (
          <button type="button" onClick={() => onCancelRefresh(refreshJob.id)}>
            Cancel refresh
          </button>
        )}
      </div>
    </div>
  );
}
