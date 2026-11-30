# SyncForge

SyncForge is a Windows desktop app for synchronizing folder pairs, exploring disk usage, and finding duplicate files. It uses Tauri 2, React, TypeScript, Rust, and SQLite.

## Install and get started

Download the Windows `.exe` or `.msi` installer from [GitHub Releases](https://github.com/nushydude/syncforge/releases). Open **Sync folder pairs**, create a pair with two separate folders, choose a sync mode, and run **Preview sync** before the first run.

| Workspace             | What you can do                                                                                                                                                      |
| --------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Sync folder pairs** | Copy updates left to right with Contribute, mirror eligible files with Echo, or sync both ways with Synchronize. Preview changes, resolve conflicts, and queue work. |
| **History**           | Open a run report, filter its actions, and export the full report as CSV or JSON.                                                                                    |
| **Folder sniffer**    | Scan once, then browse indexed folder sizes, search the subtree, and inspect the largest files.                                                                      |
| **Duplicates**        | Group candidate files by content hash, size, or name and inspect individual candidates in Explorer.                                                                  |
| **Settings**          | Set sync defaults, including confirmation, Recycle Bin use, and optional copy verification.                                                                          |

Enabled pairs can also run on file changes or on a UTC schedule while SyncForge is open or in the system tray. See the [user guide](docs/USER_GUIDE.md) for mode semantics, deletion behavior, and recovery steps.

## Develop on Windows

Use Node.js 24 to match CI, the pnpm version pinned in [package.json](package.json), and stable Rust with the MSVC toolchain. Install the **Desktop development with C++** workload and ensure WebView2 is available. See [Tauri’s Windows prerequisites](https://v2.tauri.app/start/prerequisites/#windows).

```powershell
git clone https://github.com/nushydude/syncforge.git
cd syncforge
pnpm install --frozen-lockfile
pnpm start
```

After installing dependencies, you can also launch development mode with [Start-SyncForge.cmd](Start-SyncForge.cmd). The **SyncForge (Development)** window uses a separate app and WebView profile and skips login registration. Use fixture folders for development Watch and scheduled syncs. If launching the debug executable gives a localhost connection error, use `pnpm start` to start both Vite and Tauri.

| Command                            | Purpose                                                                                                                |
| ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `pnpm start` or `pnpm dev:desktop` | Run the Tauri desktop app with Vite.                                                                                   |
| `pnpm dev` or `pnpm dev:web`       | Run Vite only. Native commands need the desktop host.                                                                  |
| `pnpm test`                        | Run Vitest and the build-output script tests.                                                                          |
| `pnpm run build`                   | Type-check and build the web frontend.                                                                                 |
| `pnpm run ci:local`                | Run the frontend and Rust quality gates.                                                                               |
| `pnpm tauri build`                 | Produce release-mode Windows bundles under `src-tauri/target/release/bundle/` with the default Cargo target directory. |

Start with the [documentation index](docs/README.md) for the architecture, decision records, contribution workflow, and release guide.

## License

[MIT](LICENSE).
