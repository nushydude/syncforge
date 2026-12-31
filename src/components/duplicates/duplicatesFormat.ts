import type {
  DuplicateGroupSummary,
  DuplicateMatchMode,
  DuplicateScanJob,
} from "../../types";

export const DUPLICATE_PROGRESS_EVENT = "syncforge://duplicates-progress";

export const modeDetails: Record<
  DuplicateMatchMode,
  { label: string; description: string }
> = {
  hash: {
    label: "Exact content (hash)",
    description:
      "Safest option. Files are grouped by streamed BLAKE3 content hashes after a size check.",
  },
  size: {
    label: "File size",
    description:
      "Fast candidate finder. Same-sized files may have different contents, so review before removing.",
  },
  filename: {
    label: "Filename",
    description:
      "Groups matching names across subfolders. This is a heuristic and does not prove identical content.",
  },
};

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = -1;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(value >= 10 ? 0 : 1)} ${units[unit]}`;
}

export function groupTitle(
  group: DuplicateGroupSummary,
  mode: DuplicateMatchMode,
): string {
  if (mode === "filename") return `Filename: ${group.key}`;
  if (mode === "size") return `Size: ${formatBytes(group.firstSize)}`;
  if (group.sampleName)
    return `${group.sampleName} (${group.key.slice(0, 8)}…)`;
  return `Hash: ${group.key.slice(0, 16)}...`;
}

export function phaseLabel(job: DuplicateScanJob): string {
  switch (job.phase) {
    case "collecting":
      return "Finding files";
    case "hashing":
      return "Comparing file contents";
    case "finalizing":
      return "Building duplicate groups";
    default:
      return "Preparing scan";
  }
}

export function progressPercent(job: DuplicateScanJob): number | null {
  if (job.phase === "hashing" && job.bytesTotal) {
    return Math.min(
      100,
      Math.round((job.bytesProcessed / job.bytesTotal) * 100),
    );
  }
  if (job.phase === "collecting" && job.totalFiles) {
    return Math.min(100, Math.round((job.filesFound / job.totalFiles) * 100));
  }
  return null;
}

export function progressDetail(job: DuplicateScanJob): string {
  if (job.phase === "hashing") {
    const hashTarget = job.hashTotal ?? job.totalFiles;
    const files = hashTarget
      ? `${job.hashedFiles.toLocaleString()} of ${hashTarget.toLocaleString()} candidate files hashed`
      : `${job.hashedFiles.toLocaleString()} files hashed`;
    const bytes = job.bytesTotal
      ? `${formatBytes(job.bytesProcessed)} of ${formatBytes(job.bytesTotal)}`
      : formatBytes(job.bytesProcessed);
    return `${files} - ${bytes}`;
  }
  if (job.phase === "collecting") {
    return job.totalFiles
      ? `${job.filesFound.toLocaleString()} of ${job.totalFiles.toLocaleString()} files found`
      : `${job.filesFound.toLocaleString()} files found`;
  }
  return `${job.filesFound.toLocaleString()} files found`;
}

export function statusLabel(status: DuplicateScanJob["status"]): string {
  switch (status) {
    case "interrupted":
      return "Previous scan interrupted";
    case "cancelled":
      return "Scan cancelled";
    case "failed":
      return "Scan failed";
    case "completed":
      return "Scan complete";
    default:
      return "Scanning";
  }
}
