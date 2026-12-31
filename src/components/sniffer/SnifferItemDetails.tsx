import { formatDisplayPath } from "../../lib/formatPath";
import type { SnifferEntry, SnifferScan } from "../../types";
import { formatBytes } from "./snifferFormat";

interface SnifferItemDetailsProps {
  scan: SnifferScan;
  selected: SnifferEntry;
  actionPending: boolean;
  onOpenFolder: () => void;
  onOpenExternally: () => void;
  onShowInExplorer: () => void;
  onCopyPath: () => void;
  onShowProperties: () => void;
  onRename: () => void;
  onRecycle: () => void;
}

export function SnifferItemDetails({
  scan,
  selected,
  actionPending,
  onOpenFolder,
  onOpenExternally,
  onShowInExplorer,
  onCopyPath,
  onShowProperties,
  onRename,
  onRecycle,
}: SnifferItemDetailsProps) {
  return (
    <aside className="sniffer-details" aria-label="Selected item details">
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
          <button type="button" onClick={onOpenFolder}>
            Open folder
          </button>
        )}
        <button type="button" onClick={onOpenExternally}>
          Open externally
        </button>
        <button type="button" onClick={onShowInExplorer}>
          Show in Explorer
        </button>
        <button type="button" onClick={onCopyPath}>
          Copy path
        </button>
        <button type="button" onClick={onShowProperties}>
          Properties
        </button>
        <button type="button" disabled={actionPending} onClick={onRename}>
          Rename…
        </button>
        <button
          type="button"
          className="btn-danger-soft sniffer-context-danger"
          disabled={actionPending}
          onClick={onRecycle}
        >
          Move to Recycle Bin…
        </button>
      </div>
    </aside>
  );
}
