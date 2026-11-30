# Contributing to SyncForge

Thank you for your interest in contributing.

## Development setup

1. Install [Node.js](https://nodejs.org/) (LTS), [pnpm](https://pnpm.io/), and [Rust](https://www.rust-lang.org/tools/install).
2. Clone the repository and install dependencies:

   ```bash
   git clone https://github.com/nushydude/syncforge.git
   cd syncforge
   pnpm install
   ```

3. Run the app in development mode:

   ```bash
   pnpm tauri dev
   ```

## Cleaning generated files on Windows

Use `pnpm run clean:preview` for regular closeout. The Windows-only command
below also measures allowlisted caches across the registered worktrees:

```powershell
pnpm run clean:preview:windows -AllWorktrees
```

For manual cleanup, run from the checkout that owns the output. Confirm the
builds, tests and development servers are stopped, check the exact directory
for retained files, and obtain authorization for that path. Git ignore status
alone cannot tell whether a file was intentionally kept. Run
`pnpm run clean:apply -Target "<absolute path from preview>" -WhatIf` for a dry
run, then omit `-WhatIf` to clean that one target. The command refuses a Cargo
target that contains a release bundle or is referenced by the Windows SyncForge
autostart entry. The next build regenerates the cache and may take longer.

Run `pnpm run test:cleanup` to check cleanup behavior in disposable Git fixtures.

## Quality gates

Before opening a pull request for a broad change, run the same checks as CI:

```bash
pnpm run ci:local
```

For a one-off audit or validation checkout, use `pnpm run validate:disposable ci:local`. For a standalone performance check, substitute `perf:small` or `perf:medium` and pass any workload flags after the script name. This starts from a cold Cargo target. Use the regular performance commands for warm-cache comparisons.

`pnpm run clean:preview` reports checkout build output and leftover disposable targets. Each disposable run prints its exact target at launch. A failed or interrupted run can leave its output for investigation. Keep reports and installers outside that target. Before cleaning a retained target, confirm its run has stopped and verify the exact path and contents.

This runs frontend format/lint/test/build and Rust fmt/clippy/test.

## Close out the work

The PR author or task owner handles closeout after merge, release, or abandonment. At PR handoff, name the owner and record anything that must be retained. For local-only work, record the same disposition in the task handoff.

1. Run `pnpm run clean:preview` and match the reported output and worktrees to the task. Stop related processes and preserve any verification evidence or installers outside disposable paths.
2. For each disposable worktree, verify the exact path, check `git -C "<path>" status --short`, and confirm the PR landed or that the work is intentionally being abandoned. Check for local-only commits. For squash or rebase merges, verify the merged PR directly.
3. Once authorized, use `git worktree remove "<path>"` without force. Keep dirty, locked, or active worktrees until their owner resolves the blocker. Use `git worktree prune --dry-run --verbose` to inspect stale registrations for paths already gone. Branch deletion is a separate decision.
4. Record what was removed, what was retained and why, and who owns any remaining action. PR authors can record this in a PR comment after merge. Local-only tasks can record it in the handoff.

If Windows leaves a directory behind after `git worktree remove`, check whether
Git already unregistered it. Inspect the exact remaining directory before
moving it to the Recycle Bin. Run the prune dry run separately.

GitHub Actions checks the code and build. The task owner verifies cleanup on the machine that created the artifacts and worktrees.

## Releasing a new version

SyncForge uses GitHub Actions to build and publish Windows installers (mirroring [LightFrame](https://github.com/nushydude/lightframe)).

Follow the detailed, deterministic [release guide](docs/RELEASE_GUIDE.md), including the version consistency, release-note, validation, and asset verification checklists below.

1. **Bump version numbers** on a branch — keep all four sources in sync (e.g. `0.1.0` → `0.2.0`):
   - `package.json`
   - `src-tauri/Cargo.toml`
   - `src-tauri/Cargo.lock` (`syncforge` package entry)
   - `src-tauri/tauri.conf.json`
2. **Merge to `main`** via pull request.
3. **Tag and push** to trigger the release workflow:

   ```bash
   git pull origin main
   git tag v0.2.0
   git push origin v0.2.0
   ```

4. **Publish the draft release**: The workflow builds `.msi` and `.exe` installers and attaches them to a **draft** GitHub release (`app-v<version>`). Edit the release notes on GitHub, then publish:
   - In the browser: **Releases** → open the draft → **Publish release**
   - Or via CLI: `gh release edit app-v0.2.0 --draft=false`

### Signing secrets (optional)

For update artifacts and signed installers, configure these repository secrets (same as LightFrame):

- `TAURI_SIGNING_PRIVATE_KEY`
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`

Without them, release builds still run; signing-dependent features are skipped.
