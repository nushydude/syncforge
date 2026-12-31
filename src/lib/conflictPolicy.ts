import type { ConflictPolicy, FileEntry, SyncAction } from "../types";

type PathChangeKind =
  | "inSync"
  | "newOnLeft"
  | "newOnRight"
  | "deletedOnLeft"
  | "deletedOnRight"
  | "leftChanged"
  | "rightChanged"
  | "bothChanged";

export type ConflictAction = Extract<SyncAction, { kind: "conflict" }>;

export const CONFLICT_POLICY_OPTIONS: {
  value: ConflictPolicy;
  label: string;
  hint: string;
}[] = [
  {
    value: "newerWins",
    label: "Newer wins",
    hint: "Copy the file with the latest modification time.",
  },
  {
    value: "left",
    label: "Prefer left",
    hint: "Always copy from the left folder.",
  },
  {
    value: "right",
    label: "Prefer right",
    hint: "Always copy from the right folder.",
  },
  {
    value: "keepBoth",
    label: "Keep both",
    hint: "Skip conflicting paths and leave both copies in place.",
  },
  {
    value: "ask",
    label: "Ask me",
    hint: "Prompt before each conflict when you run a sync.",
  },
];

export const CONFLICT_POLICY_LABELS: Record<ConflictPolicy, string> = {
  newerWins: "Newer file wins",
  left: "Always use left",
  right: "Always use right",
  keepBoth: "Keep both files",
  ask: "Ask before resolving",
};

function entriesEqual(a: FileEntry, b: FileEntry): boolean {
  return (
    !!a.deleted === !!b.deleted &&
    a.isDir === b.isDir &&
    a.size === b.size &&
    a.modifiedSecs === b.modifiedSecs &&
    (a.modifiedNanos ?? 0) === (b.modifiedNanos ?? 0)
  );
}

/**
 * Classify how a path changed relative to the last-sync snapshot.
 * Distinguishes new files, deletes, one-sided updates, and true conflicts.
 */
export function classifyPathChange(
  left: FileEntry | undefined,
  right: FileEntry | undefined,
  snapshot: FileEntry | undefined,
): PathChangeKind {
  if (left && right) {
    if (left.deleted && !right.deleted) return "deletedOnLeft";
    if (right.deleted && !left.deleted) return "deletedOnRight";
    if (entriesEqual(left, right)) {
      return "inSync";
    }
    if (!snapshot) {
      return "bothChanged";
    }
    const leftChanged = !entriesEqual(left, snapshot);
    const rightChanged = !entriesEqual(right, snapshot);
    if (leftChanged && rightChanged) {
      return "bothChanged";
    }
    if (leftChanged) {
      return "leftChanged";
    }
    if (rightChanged) {
      return "rightChanged";
    }
    return "inSync";
  }

  if (left && !right) {
    if (!snapshot) {
      return "newOnLeft";
    }
    if (entriesEqual(left, snapshot)) {
      return "deletedOnRight";
    }
    return "bothChanged";
  }

  if (!left && right) {
    if (!snapshot) {
      return "newOnRight";
    }
    if (entriesEqual(right, snapshot)) {
      return "deletedOnLeft";
    }
    return "bothChanged";
  }

  return "inSync";
}

export function pathChangeKindLabel(kind: PathChangeKind): string {
  switch (kind) {
    case "newOnLeft":
      return "New on left";
    case "newOnRight":
      return "New on right";
    case "deletedOnLeft":
      return "Deleted on left";
    case "deletedOnRight":
      return "Deleted on right";
    case "leftChanged":
      return "Updated on left";
    case "rightChanged":
      return "Updated on right";
    case "bothChanged":
      return "Conflict";
    default:
      return "In sync";
  }
}
