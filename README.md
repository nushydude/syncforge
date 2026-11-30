# SyncForge

A modern desktop folder-sync tool (SyncToy replacement) built with **Tauri 2**, **React**, **TypeScript**, and **Rust**.

## Features

- **Folder pairs** — Left/right folders with Synchronize, Echo, and Contribute modes
- **Preview before run** — See planned copies, updates, and deletes before executing
- **Work queue** — Scans and syncs for several pairs queue up and run one at a time, so spinning disks are never hit by two jobs at once; each pair keeps its own scan and run results, and any job can be cancelled
- **Sync engine** — Safe copies, Recycle Bin deletes, optional hash verification
- **Conflict policies** — Newer-wins, left/right, keep-both, or prompt
- **Real-time watch** — Auto-sync on file changes with debouncing
- **Scheduling** — Cron-based runs with desktop notifications
- **History** — Paged run details and complete CSV/JSON exports

Echo removes eligible files from the right folder and records retained directories as skipped. This preserves excluded or unreviewed contents. SyncForge stops a preview or run when the roots overlap or a filename could refer to two different entries on the destination filesystem.

A run based on a reviewed preview stops if its plan expires or the observed files change. Refresh and review the new preview to continue. Synchronize uses a verified baseline for the current roots to decide whether a missing file represents a deletion. The first sync for a new setup establishes that baseline.

Preview and Sync verify file contents in chunks and can cancel during verification. A reviewed plan whose estimated retained size exceeds 128 MiB needs a smaller scope.

If Watch loses access to one folder, that pair pauses while other pairs keep watching. SyncForge retries the registration and checks for changes once both folders are available again.

The Duplicates workspace finds candidate copies by exact content hash, file size, or filename. Use **Open in Explorer** to review one candidate before deciding whether to remove it there. Hash scanning streams file contents and only hashes files that share a size, so large files are not loaded into memory.

## Installation

Download the latest Windows installer from the [Releases](https://github.com/nushydude/syncforge/releases) page.

> **Windows:** New or unsigned apps may show SmartScreen (“Windows protected your PC”). Click **More info**, then **Run anyway**.

## Development

### Prerequisites

- [Node.js](https://nodejs.org/) (LTS)
- [pnpm](https://pnpm.io/) (`corepack enable` recommended)
- [Rust](https://www.rust-lang.org/tools/install)

### Run locally

```bash
git clone https://github.com/nushydude/syncforge.git
cd syncforge
pnpm install
pnpm start
```

You can also double-click `Start-SyncForge.cmd` from the project folder.
Do not launch `src-tauri/target/debug/syncforge.exe` directly; that debug binary
expects the Vite dev server to already be running and will show a localhost
connection error by itself.

The **SyncForge (Development)** window uses the separate `com.syncforge.dev`
profile. On Windows this separates the database and WebView settings from the
installed app and skips Windows login registration. Set up development Watch or
scheduled sync pairs explicitly with fixture folders.

| Command                     | Description                                   |
| --------------------------- | --------------------------------------------- |
| `pnpm start`                | Run the Tauri desktop app in development mode |
| `pnpm dev:desktop`          | Alias for `pnpm start`                        |
| `pnpm dev` / `pnpm dev:web` | Run only the Vite frontend dev server         |
| `pnpm test`                 | Vitest unit tests                             |
| `pnpm build`                | Typecheck and build the Vite frontend         |
| `pnpm lint`                 | ESLint                                        |
| `pnpm format`               | Prettier write                                |
| `pnpm ci:local`             | Full local CI gate (frontend + Rust)          |
| `cargo build`               | Build the Rust crate (from `src-tauri/`)      |

### Production build

```bash
pnpm tauri build
```

Installers are written under `src-tauri/target/release/bundle/`.

## Releasing

See [CONTRIBUTING.md](CONTRIBUTING.md#releasing-a-new-version) for version bumps, `v*` tags, and draft GitHub releases.

## Project layout

- `src/` — React UI
- `src-tauri/` — Tauri/Rust backend
- `docs/stories/` — User stories (S01–S09)
- `orchestrator/` — Optional Cursor CLI multi-agent build loop

## License

See repository license file when published.
