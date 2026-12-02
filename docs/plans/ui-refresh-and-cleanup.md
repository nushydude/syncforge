# SyncForge UI Refresh, Bug Fixes, and Safe In-App Cleanup

> Agreed 1 December 2026. Implementation in progress on `codex/audit-wave-3`.
> Durable interactive preview: [ui-refresh-preview.html](ui-refresh-preview.html) (Rev 2 — independent design review verdict: `clear`).

## Context and Agreed Scope

SyncForge has grown into a three-tool desktop suite (**Sync folder pairs** + **Sync history**, **Folder sniffer**, **Duplicates**, plus **Settings**). This plan refreshes the shell and workflows together so visual polish aligns with the tightened feature set:

1. **App shell & navigation**: Replace the stacked top header and secondary Sync tab bar with a compact left navigation rail (`Folder pairs`, `Sync history`, `Folder sniffer`, `Duplicates`, bottom-pinned `Settings`), a shell-level `RunQueuePanel` / `ConflictDialog` host, and a persistent bottom status bar (live Watch status, active sync state, version, tray readiness). Keep navigation unlocked while a sync runs; handle writer-permit contention per action.
2. **Design tokens & themes**: Formalize `src/App.css` into semantic CSS custom properties with WCAG AA dark-mode contrast (`--accent-text: #93c5fd`, `--danger-text: #fca5a5`) and full `System default` / `Light` / `Dark` support.
3. **Sync folder pairs & Sync history**:
   - Auto-select the first pair and first visible run (no blank right panes when items exist).
   - Single-line truncated paths and Watch / Scheduled / Paused badges on pair cards.
   - Cross-tool `Sniff` and `Duplicates` buttons on both Left and Right roots in `PairDetails` (pre-fills target path without clobbering an active scan).
   - **Hide unchanged completed runs** toggle in Sync History (default ON), strictly filtering `status === "completed" && filesCopied === 0 && filesDeleted === 0` in SQLite so failed/error/cancelled runs are never hidden and pagination stays accurate, with an empty-filtered fallback.
4. **Folder sniffer**:
   - Single primary CTA empty state; compact top scan bar (strip Windows `\\?\` prefix; stop showing `provisional` on completed scans).
   - Collapsible `Filters ▾` drawer preserving all 6 filters (`Item type`, `Extension`, `Min size`, `Max size`, `Modified on or after`, `Modified on or before`) with `B / KB / MB / GB` unit selectors and styled date inputs.
   - Balanced 4-column stat strip (wraps 2×2 on narrow widths).
   - Proportional Storage Map capped to Top 8 items + aggregate `Other` tile with stacked `name` + `size` labels and `Hide map` toggle.
   - Contextual selection action bar + accessible **Move to Recycle Bin** confirmation modal showing item kind, size, descendant file count, and exact path.
5. **Duplicates**:
   - Fix `src-tauri/src/duplicates.rs` progress bug where `hash_total` summed bytes instead of candidate file count. Strip `\\?\` display prefix.
   - Master-detail groups/members layout with `sampleName` on `DuplicateGroupSummary`.
   - Switchable protected **Keeper** (`keeperItemId` tracked across paginated pages) and **Move selected to Recycle Bin** restricted to `Exact content (hash)` mode only (heuristic `File size` / `Filename` modes remain Explorer-handoff only with an inline warning).
6. **Safety / ADR update**: Supersedes [ADR 0002](../adr/0002-duplicate-removal-in-explorer.md) via [ADR 0003](../adr/0003-in-app-recycle-bin-for-sniffer-and-duplicates.md). Immediately before calling `trash::delete`, the backend acquires the root writer permit and re-verifies live file identity (and live Keeper + content evidence for exact duplicates).

## Independent Design Review Record

- **Reviewer**: Independent `research` subagent (`eda6990f-d18d-4f10-9a98-0c72abf26a82`), distinct from design author.
- **Rev 1 → `changes_requested`**: Identified heuristic-mode duplicate deletion risk, locked Keeper, missing folder scope in Sniffer modal, dark-mode WCAG AA contrast on soft-tinted controls, dropped `System default` theme, ARIA/keyboard gaps, 40-tile map overflow, and missing production slots.
- **Rev 2 → `clear`**: All blockers verified resolved in [ui-refresh-preview.html](ui-refresh-preview.html). Carry-forward implementation notes: `Tab`/`Shift+Tab` modal focus trap, clearing checked state when promoting a row to Keeper, empty-filtered History state, live status bar wiring.

## Acceptance & Validation

- Rust regression tests for `hash_total` candidate file count vs bytes, `hide_unchanged` SQLite filtering, and identity-revalidated Recycle Bin execution/refusal in Sniffer & Duplicates.
- Frontend Vitest tests for left rail navigation, unlocked nav during sync, auto-select, History no-op filter, Sniffer collapsible filters/Storage Map/Recycle Bin modal, and Duplicates Keeper/heuristic-mode guard.
- Full local quality gate: `pnpm run ci:local` and `pnpm run clean:preview`.
