import { formatDisplayPath } from "../../lib/formatPath";
import type { SnifferError, SnifferScan } from "../../types";
import { formatBytes, formatCount, shortPath } from "./snifferFormat";
import { TERMINAL_SNIFFER_STATUSES } from "./useSnifferController";

interface SnifferScanHeaderProps {
  scan: SnifferScan | null;
  error: SnifferError | null;
  mutationWarning: string | null;
  elapsed: number;
  canRetry: boolean;
  onChooseFolder: () => void;
  onCancelScan: (scanId: string) => void;
  onRetry: () => void;
}

export function SnifferScanHeader({
  scan,
  error,
  mutationWarning,
  elapsed,
  canRetry,
  onChooseFolder,
  onCancelScan,
  onRetry,
}: SnifferScanHeaderProps) {
  return (
    <>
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
            onClick={onChooseFolder}
          >
            Choose folder to scan
          </button>
        </section>
      )}

      {scan && !TERMINAL_SNIFFER_STATUSES.has(scan.status) && (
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
            <button type="button" onClick={() => onCancelScan(scan.id)}>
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

      {scan && TERMINAL_SNIFFER_STATUSES.has(scan.status) && (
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
              onClick={onChooseFolder}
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
          {error.retryable && canRetry && (
            <button type="button" onClick={onRetry}>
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
    </>
  );
}
