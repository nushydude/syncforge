# 0002. Duplicate removal in Explorer

Status **Accepted**, recorded from the remediation plan and implementation in `87f82a6`.

## Context

Duplicate scans produce observations. Files and their reference copies can change after a scan. A path-based Windows recycle operation can resolve a replacement file after an application has checked the identity at that path.

## Decision

Bind each **Open in Explorer** request to a completed result revision and one indexed candidate. Revalidate the candidate against its live identity and, for exact content results, verify the live reference copy and content evidence. Refuse stale, missing, or legacy rows that lack the required evidence. The user inspects the highlighted file in Explorer and decides whether to remove it there.

## Consequences

The handoff performs no file removal. The Explorer selection can become stale after handoff, so the user makes the final decision there. Older results stay browsable, with a rescan required when they lack handoff evidence.

See the [remediation plan](../plans/audit-remediation-marathon.md), [duplicate commands and tests](../../src-tauri/src/commands/duplicates.rs), and [Duplicates UI](../../src/components/duplicates/DuplicatesView.tsx).
