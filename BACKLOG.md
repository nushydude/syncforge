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

| ID  | Priority | Category | Area | Effort | Status | Title | Closed / Notes |
| --- | -------- | -------- | ---- | ------ | ------ | ----- | -------------- |
