# SyncForge UI Polish — Typography, Layout & Table Readability

> Agreed 8 December 2026. Implementation on `codex/ui-polish-typography-layout` (based on `main` @ `610b71a`).
> Durable interactive preview: [ui-polish-preview.html](ui-polish-preview.html) (Rev 2 — independent design review verdict: `clear`).

## Context and Agreed Scope

Screenshot review of the desktop build on Windows surfaced six concrete visual and layout regressions across **Folder pairs** and **Sync history**, plus app-wide typography issues. This plan resolves them within SyncForge's existing `--sf-*` design system without adding dependencies or touching Rust backend code:

1. **Typography & Windows Monospace Fix (App-wide)**
   - Add `--sf-font-sans` (`"Segoe UI Variable", "Segoe UI", Inter, -apple-system, BlinkMacSystemFont, system-ui, sans-serif`) and `--sf-font-mono` (`"Cascadia Mono", "Cascadia Code", Consolas, "SFMono-Regular", Menlo, ui-monospace, monospace`) tokens.
   - Replace all 14 `ui-monospace`-first font declarations in `src/App.css` with `var(--sf-font-mono)` so Windows WebView2 renders Cascadia Mono / Consolas instead of Courier New.
   - Set `body` to `14px` (`line-height: 1.45`) while keeping `:root` at `16px` so `rem`-based views (`PairEditor`, `FolderSnifferView`, `DuplicatesView`, `SettingsView`, `PreviewResults`) do not unintentionally shrink.
   - Apply `font-variant-numeric: tabular-nums` to timestamps, byte sizes, counts, durations, and rail badges.

2. **Button Hierarchy & Desktop Sizing**
   - Tighten default desktop button sizing (`font-size: 13px`, `padding: 6px 12px`, `border-radius: 6px`, `line-height: 1.25`).
   - Add `.btn-secondary` (`--sf-accent-soft` background, `--sf-accent-soft-hover` hover, `--sf-accent-border`, `--sf-accent-text`) for **Preview sync**, keeping solid `.btn-primary` for **Run sync** and **New pair**.
   - Define `--sf-accent-soft-hover` (`#dbeafe` light / `#1e3a8a` dark, ~6.1:1 WCAG AA with `#93c5fd`) and `--sf-purple-*` (`Interrupted` status) across all three theme blocks (`:root`, `html[data-theme="dark"]`, and `@media (prefers-color-scheme: dark) { html[data-theme="system"] }`).

3. **Folder Pairs List (`PairList`)**
   - Fix horizontal overflow and left-clipping by locking `overflow-x: hidden`, `min-width: 0`, and `max-width: 100%` on `.pair-list-items`, `li`, `.pair-item`, and `.pair-item-paths`.
   - Align pair name (truncated) and right-aligned status pill (`Scheduled`, `Watching`, `Paused`, active run badges with `flex-shrink: 0`) on one header row.
   - Unify master sidebar width (`296px`, collapsing to `240px` at `<= 860px`) with `HistoryView`.
   - Keep `"Queue sync for N enabled pairs"` compact on a single line.

4. **Folder Pair Details (`PairDetails`)**
   - Fix the nested-border bug on `Sniff` / `Duplicates` by rendering `.pair-root-actions` as a valid `<dd className="pair-root-actions">` inside each folder root `<div className="sf-card">` (instead of a `<div>` matched by `.pair-details-grid div`), and use `.sf-card .pair-root-actions` (`0,2,0`) so `margin-top: 8px` overrides `.sf-card dd`.
   - Move `Enabled` / `Disabled` to a `.sf-pill` sibling of `<h2 id="pair-details-title">` (keeping `aria-labelledby` clean).
   - Structure `.pair-details-grid` wrapper (preserving `src/test/runQueueView.test.tsx:412`) into a 2-column folder roots `<dl>`, a balanced 3×2 metadata `<dl>` (2×3 on narrow), and a 2-column Include/Exclude filters `<dl>`.

5. **Sync History (`HistoryView` & `RunDetail`)**
   - Remove the redundant `← Back to list` button (`HistoryView` is a persistent split-pane on desktop and narrow widths and auto-selects `runs[0]` whenever `!selectedRunId`).
   - Align `Action` filter inline with `Items (N on this page)` in `.run-detail-items-header`, and preserve right chevron padding on `.history-filter select`.
   - Balance `.run-detail-stats` to a 3×2 grid (2×3 on narrow).
   - Polish `.run-detail-table`: `.run-detail-path` uses `var(--sf-font-mono)`, `min-width: 200px`, `overflow-wrap: anywhere; word-break: normal;` (no mid-word breaks on normal filenames, safe wrapping for unspaced tokens); `Action`, `Status`, and `Bytes` use `white-space: nowrap`; `Bytes` is right-aligned with `tabular-nums`; `Status` (and sidebar run statuses) render as semantic `.sf-pill` badges with a safe mapper for arbitrary `RunItem.status` strings.

6. **Dark-Mode Specificity & Accessibility Cleanup**
   - Refactor conflicting legacy `html[data-theme="dark"]` / `html[data-theme="system"]` overrides (`button`, `.pair-item`, `.history-run-item`, `.history-run-meta`, `.run-detail-subtitle`, and `button:hover:not(:disabled)`) so tokenized `--sf-*` styles and hover/selected states work consistently in all themes.
   - Add `:focus-visible` outlines to `.pair-item`, `.history-run-item`, buttons, and selects.

## Independent Design Review Record

- **Reviewer:** Independent `research` subagent (`889b6a54-ad76-4a50-b18f-b5d3593418e4`), distinct from design author.
- **Rev 1 → `changes_requested`:** Flagged 4 blockers: (1) dark-mode WCAG AA contrast failure on `.sf-btn-secondary:hover` (`#93c5fd` on `#3b82f6`), (2) invalid `<dl>` HTML semantics for `<div class="pair-root-actions">`, (3) `← Back to list` contradiction with persistent split-pane and auto-select, and (4) legacy dark-mode CSS specificity traps + preserving `.pair-details-grid` for `runQueueView.test.tsx:412`.
- **Rev 2 → `clear`:** All 4 blockers and optional polish items verified resolved in [ui-polish-preview.html](ui-polish-preview.html). Minor implementation note carried forward: use `.sf-card .pair-root-actions` (`0,2,0`) so `margin-top: 8px` beats `.sf-card dd`.

## Execution & Acceptance

- **Files:** `src/App.css`, `src/components/pairs/PairList.tsx`, `src/components/pairs/PairDetails.tsx`, `src/components/history/HistoryView.tsx`, `src/components/history/RunDetail.tsx`, and targeted Vitest coverage in `src/test/`.
- **Acceptance checks:**
  - `pnpm run ci:frontend` (`check:version`, `format:check`, `lint`, `test:run`, `build`) passes with zero warnings/errors.
  - Visual & layout checks against [ui-polish-preview.html](ui-polish-preview.html) (Light & Dark themes, Desktop & Narrow widths): zero horizontal scrollbar in `PairList`, no nested border on `Sniff`/`Duplicates`, single primary CTA (`Run sync`) + secondary `Preview sync`, balanced 3×2 grids in `PairDetails` & `RunDetail`, no `← Back to list`, inline `Action` filter, and readable non-wrapping `Action`/`Bytes` + pill `Status` in `RunDetail`.
  - Cleanup preview via `pnpm run clean:preview`.

## Execution Handoff

- **Orchestrator:** `$orchestrate docs/plans/ui-polish-typography-and-layout.md` (small/medium frontend-only polish; main agent implements directly + one independent code review pass).
