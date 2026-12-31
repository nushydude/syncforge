import { formatDisplayPath } from "../../lib/formatPath";
import type { DuplicateMatchMode, DuplicateScanJob } from "../../types";
import {
  modeDetails,
  phaseLabel,
  progressDetail,
  progressPercent,
  statusLabel,
} from "./duplicatesFormat";

interface DuplicateScanControlsProps {
  root: string;
  mode: DuplicateMatchMode;
  job: DuplicateScanJob | null;
  scanning: boolean;
  cancelling: boolean;
  cleaning: boolean;
  loadingJob: boolean;
  onRootChange: (value: string) => void;
  onModeChange: (value: DuplicateMatchMode) => void;
  onChooseFolder: () => void;
  onScan: () => void;
  onCancel: () => void;
  onResume: () => void;
}

export function DuplicateScanControls({
  root,
  mode,
  job,
  scanning,
  cancelling,
  cleaning,
  loadingJob,
  onRootChange,
  onModeChange,
  onChooseFolder,
  onScan,
  onCancel,
  onResume,
}: DuplicateScanControlsProps) {
  const percent = job ? progressPercent(job) : null;
  const selectedModeDetails = modeDetails[mode] ?? modeDetails.hash;

  return (
    <>
      <div className="duplicates-controls">
        <label className="field">
          Folder to scan
          <div className="path-row">
            <input
              type="text"
              value={root}
              onChange={(event) => onRootChange(event.target.value)}
              placeholder="C:\\Users\\you\\Documents"
              disabled={scanning || cleaning}
            />
            <button
              type="button"
              onClick={onChooseFolder}
              disabled={scanning || cleaning}
            >
              Browse...
            </button>
          </div>
        </label>

        <label className="field">
          Match duplicates by
          <select
            value={mode}
            onChange={(event) =>
              onModeChange(event.target.value as DuplicateMatchMode)
            }
            disabled={scanning || cleaning}
          >
            <option value="hash">{modeDetails.hash.label}</option>
            <option value="size">{modeDetails.size.label}</option>
            <option value="filename">{modeDetails.filename.label}</option>
          </select>
          <span className="field-hint">{selectedModeDetails.description}</span>
        </label>

        <div className="form-actions duplicates-actions">
          <button
            type="button"
            className="btn-primary"
            onClick={onScan}
            disabled={scanning || cleaning || loadingJob}
          >
            {scanning && job ? phaseLabel(job) : "Scan folder"}
          </button>
          {scanning && (
            <button
              type="button"
              className="btn-danger"
              onClick={onCancel}
              disabled={cancelling}
            >
              {cancelling ? "Cancelling..." : "Cancel scan"}
            </button>
          )}
          {!scanning &&
            job &&
            (job.status === "interrupted" || job.status === "cancelled") && (
              <button
                type="button"
                onClick={onResume}
                disabled={cleaning || loadingJob}
              >
                Resume scan
              </button>
            )}
        </div>
      </div>

      {job && (scanning || job.status !== "completed") && (
        <section className="duplicate-progress" aria-live="polite">
          <div className="duplicate-progress-header">
            <div>
              <p className="duplicate-progress-eyebrow">
                {statusLabel(job.status)}
              </p>
              <h3>{scanning ? phaseLabel(job) : statusLabel(job.status)}</h3>
            </div>
            {scanning && (
              <span>{percent === null ? "Working" : `${percent}%`}</span>
            )}
          </div>
          {scanning && (
            <>
              <progress
                max={100}
                value={percent === null ? undefined : percent}
                aria-label="Duplicate scan progress"
              />
              <div className="duplicate-progress-stats">
                <span>{progressDetail(job)}</span>
                <span>
                  Cancel is safe; no files are changed during analysis.
                </span>
              </div>
              {job.currentPath && (
                <p
                  className="duplicate-progress-path"
                  title={formatDisplayPath(job.currentPath)}
                >
                  {formatDisplayPath(job.currentPath)}
                </p>
              )}
            </>
          )}
          {!scanning && job.error && (
            <p className="form-warning">{job.error}</p>
          )}
        </section>
      )}
    </>
  );
}
