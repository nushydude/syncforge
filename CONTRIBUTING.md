# Contributing to SyncForge

Thank you for your interest in contributing.

## Development setup

Follow the [Windows setup in the README](README.md#develop-on-windows). The [architecture guide](docs/ARCHITECTURE.md) maps the UI, native commands, services, and storage.

Run `git status --short --branch` before editing. Use a focused `codex/` or `story/` branch, preserve unrelated work, and use disposable fixture folders when testing file operations. The development profile isolates app settings and metadata. Sync operations still act on the folder paths you enter. See [AGENTS.md](AGENTS.md) for the repository's safety and Git rules.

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

Run the narrowest checks for the area you are changing. Before handing off a broad change or opening a pull request, run the local frontend and Rust gates.

```powershell
pnpm run ci:local
```

| Command                                    | Coverage                                                                                                                                                     |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `pnpm run ci:frontend`                     | Version consistency, backlog validation (`pnpm run check:backlog`), Prettier, ESLint, Vitest, build-output/version/backlog script tests, and frontend build. |
| `pnpm run ci:rust`                         | Rust formatting, Clippy with warnings denied, and Rust tests.                                                                                                |
| `pnpm run test:cleanup`                    | Windows cleanup behavior in disposable Git fixtures.                                                                                                         |
| `pnpm run perf:small -- --enforce-budgets` | Small production sync workload and counter checks. Substitute `perf:medium` for the medium case.                                                             |

The [hosted workflow](.github/workflows/ci.yml) runs the frontend on Linux, Rust on Linux and Windows, cleanup fixtures on Windows, and both performance cases on Linux. Record checks you ran and any that were unavailable. For changes that affect Explorer, the tray, or filesystem behavior, exercise the Windows app with fixture data and record the scenario and result.

For one-off release or audit validation, use `pnpm run validate:disposable ci:local`. For an isolated performance check, use `pnpm run validate:disposable perf:small -- --enforce-budgets` or substitute `perf:medium`. Each starts from a new Cargo target. Use the regular performance commands for warm-cache comparisons.

`pnpm run clean:preview` reports checkout build output and leftover disposable targets. Each disposable run prints its exact target at launch. A failed or interrupted run can leave its output for investigation. Keep reports and installers outside that target. Before cleaning a retained target, confirm its run has stopped and verify the exact path and contents.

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

Use the [release guide](docs/RELEASE_GUIDE.md) for the version-bump PR, validation, tags, release notes, installer verification, and publication.
