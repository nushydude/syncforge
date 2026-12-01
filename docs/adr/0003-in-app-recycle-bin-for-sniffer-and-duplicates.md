# 0003. Safe in-app Recycle Bin deletion in Folder Sniffer and Duplicates

Status **Accepted** (supersedes [ADR 0002](0002-duplicate-removal-in-explorer.md) for Exact Content duplicates and enables Folder Sniffer Recycle Bin on Windows).

## Context

ADR 0002 restricted duplicate removal to Explorer handoff and Folder Sniffer returned `unsupported` for `recycle` because Windows path-based `trash::delete` cannot atomically bind to an open file handle (leaving a narrow theoretical TOCTOU window between identity verification and deletion). In practice, users cleaning storage or exact duplicates inside SyncForge expect a safe, confirmed in-app Recycle Bin action rather than bouncing to Explorer for every file.

## Decision

1. **Folder Sniffer (`recycle`)**: Enable `prepare_sniffer_action` / `execute_sniffer_action` for `recycle` on Windows. Require explicit user confirmation displaying item kind, logical size, descendant count (for directories), and exact path. Before calling `trash::delete`, acquire the root writer permit, consume the short-lived action token, and re-verify live target identity against the indexed observation. Mark the scan observation stale/updated afterward.
2. **Duplicates (`recycle_duplicates`)**: Enable in-app Recycle Bin deletion **only** for `Exact content (hash)` scans. Heuristic modes (`File size`, `Filename`) remain Explorer-handoff only. Require a designated live **Keeper** (`keeper_item_id`) that is never deleted; immediately before each `trash::delete`, acquire the root writer permit, re-verify the live Keeper identity + content hash, and re-verify each target candidate's live identity + content hash. Refuse stale, missing, or legacy rows.
3. **Explorer handoff preserved**: **Open in Explorer** / **Reveal in Explorer** remains available in both tools.

## Consequences

Users can safely move reviewed items and exact duplicates to the Windows Recycle Bin directly inside SyncForge with clear confirmation and live revalidation. The residual OS-level TOCTOU window of Windows Shell Recycle Bin operations is explicitly accepted and mitigated by immediate pre-delete verification and Recycle Bin recoverability.
