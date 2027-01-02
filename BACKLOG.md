# Project Backlog

Canonical, git-tracked backlog for deferred enhancements, performance work, bug fixes, tech debt, and cleanups. Record new backlog items here (or via `node scripts/backlog.mjs add` / `pnpm run backlog -- add`) instead of creating standalone backlog markdown files.

## Conventions

- **Priority:** `P0` (critical), `P1` (high), `P2` (medium), `P3` (low / structural)
- **Category:** `perf`, `ux`, `cleanup`, `bug`, `feature`, `arch`
- **Area:** aligns with [the architecture code map](docs/ARCHITECTURE.md#code-map) (`coordination`, `desktop-shell`, `docs`, `duplicates`, `pairs`, `perf`, `persistence`, `release`, `scripts`, `sniffer`, `sync-engine`, `ui`)
- **Effort:** `S` (< half day), `M` (1-2 days), `L` (multi-day; split before implementing)
- **Status:** `open`, `in-progress`, `blocked`, `done`, `wontfix`

```powershell
node scripts/backlog.mjs list --priority P1
node scripts/backlog.mjs add --title "..." --priority P2 --category perf --area sync-engine --effort S --ref "src-tauri/src/scanner.rs"
node scripts/backlog.mjs status BL-001 done --note "Shipped in commit ..."
node scripts/backlog.mjs check
```

## Agent Execution Contract

Follow this lifecycle whenever asked to work one or more `BL-###` items (from any coding agent):

1. **Select & scope:** Pick the requested `BL-###` ID (or the highest-priority `open` item via `node scripts/backlog.mjs list --priority P1`). Read the item's `Ref / Notes`, any linked ADR/plan/audit document, and the corresponding area in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).
2. **Claim before editing:** Run `git status --short --branch` and use a focused `codex/` or `story/` branch for feature or fix work. Mark the item in progress (`node scripts/backlog.mjs status BL-NNN in-progress`). Keep one item (or one tightly coupled small batch) per commit/PR. Split `L`-effort items into smaller `S`/`M` items via `node scripts/backlog.mjs add` before coding.
3. **Hard guardrails:**
   - Preserve unrelated working-tree changes and keep feature, release, and cleanup work separate.
   - Never delete, overwrite, reset, or force-push user work without explicit authorization.
   - Verify path identity and scope before filesystem mutations and use disposable test fixtures.
   - Do not push, open a PR, or bump release versions unless requested or explicitly in scope (follow [`docs/RELEASE_GUIDE.md`](docs/RELEASE_GUIDE.md)).
   - Follow [`board.md`](board.md) for proactive Agent Message Board updates on project `syncforge`.
4. **Implement & verify:** Add or update focused unit/regression tests alongside the change. Iterate with the narrowest checks for the area, run `pnpm run ci:local` (or `pnpm run validate:disposable ci:local` for one-off release/audit validation) before handing off a broad change or opening a PR, and run `pnpm run perf:small -- --enforce-budgets` / `perf:medium` for sync hot-path changes.
5. **Close, check, and commit:**
   - Mark the item closed in `BACKLOG.md` with `node scripts/backlog.mjs status BL-NNN done --note "<short outcome>"` (or `blocked --note "<reason>"` if blocked on user input).
   - Run `pnpm run check:backlog` and `pnpm run format:check`.
   - Stage only task files explicitly, commit explaining **why** the change was made (not a file list), and run `pnpm run clean:preview` at handoff (following [`CONTRIBUTING.md`](CONTRIBUTING.md#close-out-the-work) after merge).
6. **Log discoveries:** Record any newly discovered out-of-scope bugs, cleanups, or follow-ups via `node scripts/backlog.mjs add ...` instead of expanding the current commit or creating standalone backlog docs.

## Active Backlog

| ID  | Priority | Category | Area | Effort | Status | Title | Ref / Notes |
| --- | -------- | -------- | ---- | ------ | ------ | ----- | ----------- |

## Completed

| ID     | Priority | Category | Area         | Effort | Status | Title                                                                                                              | Closed / Notes                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ------ | -------- | -------- | ------------ | ------ | ------ | ------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| BL-009 | P2       | arch     | ui           | M      | done   | Modularize remaining large views, stores, and duplicate runner; remove too_many_arguments                          | 2027-01-02: Split FolderSnifferView (1134->255 LOC), DuplicatesView (511->118 LOC), pairsStore, and runStore into focused hooks/submodules; extracted duplicates/runner.rs from commands/duplicates.rs; eliminated all 12 clippy::too_many_arguments suppressions; split engine_tests and persistence_tests into topical modules; synced docs/ARCHITECTURE.md.                                                                                  |
| BL-008 | P2       | cleanup  | persistence  | M      | done   | Shrink dead code and consolidate Win32 FFI, SQLite, CSS, and frontend utilities                                    | 2027-01-02: Removed dead set_schedule command and unused starter SVGs; consolidated Win32 FFI (to_wide_nul, file IDs, named flags, canonical roots), SQLite auto_vacuum/reclaim, commands::run_blocking, update_channels helpers, CSS cascade duplicates/ownership, formatBytes, createStore, usePairPreview, and API/test alignment; gated windows-sys to Windows targets.                                                                     |
| BL-007 | P1       | arch     | sync-engine  | L      | done   | PR 2: Modularize Rust and frontend monoliths, fix architecture boundaries, and improve naming                      | 2026-12-31: Modularized Rust (planner, fs_identity, state/, engine/, scanner/, duplicates/, persistence/, sniffer/, 6 test suites) and frontend (9 CSS modules, sniffer/duplicates components, run/pairs stores, RunDetailPanel, filterPatterns)                                                                                                                                                                                                |
| BL-006 | P1       | cleanup  | sync-engine  | M      | done   | PR 1: Dead code, unused dependency, and duplication sweep across Rust and frontend                                 | 2026-12-31: Removed dead Rust/TS/CSS code, @tanstack/react-virtual, 2 redundant mutexes, and all 16 allow(dead_code) sites; consolidated shared helpers and dark theme resolution                                                                                                                                                                                                                                                               |
| BL-005 | P1       | ux       | ui           | M      | done   | Wave 5: Fix React UI/store races, CSS grid/dark-mode regressions, filter parity, and orchestrator/build scripts    | 2026-12-31: Fixed ConflictDialog/RecycleConfirmModal focus-stealing effects, PairsPanel loadError separation, AppStatusBar subscription isolation, runStore pre-run scan cancellation, Duplicates/Sniffer UI & CSS layout regressions, filterMatching \*\*/ zero-segment, SettingsView/UpdateNotification update UX, ErrorBoundary recovery, orchestrator PowerShell/Windows build-output/cleanup scripts, and Node 25+ test localStorage shim. |
| BL-004 | P1       | arch     | coordination | M      | done   | Wave 4: Harden Tauri CSP/opener capability, relaunch lock, Sniffer/Duplicates races, and coordination              | 2026-12-31: Hardened Tauri CSP & replaced wildcard opener:allow-open-path with open_sniffer_item, added relaunch lock retry, fixed admission wakeups & overlap normalization, watcher respawn, scheduler error/sleep bounds, tray/updater generation guards & closed-window notifs, Sniffer published refresh & mid-tx cancel safety, and Duplicates cancel/progress/cursor safety                                                              |
| BL-003 | P1       | perf     | sync-engine  | M      | done   | Wave 3: Harden staged copy publication, Windows MAX_PATH, Synchronize 4x hashing, and per-action root checks       | 2026-12-31: Hardened staged copy publication (atomic no-replace, file identity, no-follow), fixed Windows MAX_PATH/verbatim path normalization, skipped Synchronize re-hashing on verified baseline metadata match, throttled per-action root checks, fixed reviewed conflict order, failed dir rename children, Watch overflow/pruning, and export pre-check                                                                                   |
| BL-002 | P0       | bug      | sync-engine  | M      | done   | Wave 2: Fix Duplicates SMB fallback, symlink safety, case-rename resurrection, Watch loop, and cron/DST scheduling | 2026-12-31: Fixed Duplicates SMB/exFAT/FAT32 file identity fallback, symlink/reparse scan & hash safety, case-only folder rename deletion preservation, exact-name dir/file skip, POSIX cron weekday & DST fall-back scheduling, atomic save_pair, and Watch echo/contribute hash-dedup & temp filtering                                                                                                                                        |
| BL-001 | P0       | perf     | persistence  | M      | done   | Wave 1: Fix SQLite run retention, WAL checkpointing, auto_vacuum, legacy snapshots, and Sniffer reclaim            | 2026-12-31: Fixed DatabaseManager::save_run retention, run_items cap, auto_vacuum/incremental_vacuum/WAL truncation, legacy snapshot v2 purge, baseline WAL skip, hide_unchanged fast path, and Sniffer reclaim                                                                                                                                                                                                                                 |
