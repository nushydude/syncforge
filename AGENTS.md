# SyncForge agent instructions

Apply throughout the repository. Follow stricter nested instructions.

## Implement

- Run `git status --short --branch` before editing. Preserve unrelated changes. Keep feature, release, and cleanup work separate.
- Trace acceptance criteria to entry points and tests. Search narrowly, batch independent reads, and reuse evidence for unchanged code.
- Make the smallest complete change using existing APIs and patterns. Preserve supported inputs and legacy data. Handle partial failure, cancellation, retries, and concurrency where relevant.
- SyncForge mutates real files. Verify path identity and scope before mutation, refuse ambiguous targets, and use disposable test fixtures. Omit secrets and unrelated private paths from prompts, logs, and fixtures.
- Bound memory, I/O, and payloads on affected hot paths. Measure claimed speedups using comparable workloads, build, and cache conditions. See the [performance harness](docs/performance-baseline.md).

## Verify and report

- Iterate with targeted checks and repeatable fixtures for success and failure paths. Run `pnpm run ci:local` before handing off a broad change or opening a PR. See [quality gates](CONTRIBUTING.md#quality-gates).
- Use `pnpm run validate:disposable ci:local` for one-off release and audit checks. Substitute `perf:small` or `perf:medium` for isolated performance checks. Use normal commands for development and warm-cache measurements.
- Report outcomes, actual checks or direct CI evidence for the candidate, blockers, and cleanup. Name unavailable checks and why. Summarize the location and cause of failures.

## Git and releases

- Use a focused `codex/` or `story/` branch for feature work. Stage task files explicitly. Write focused commits that explain the change.
- Deleting, overwriting, resetting, or force-pushing user work requires explicit authorization and verification of the exact target.
- Push or open a PR only when requested or explicitly in scope. First verify branch, upstream, diff, and worktree. After pushing, inspect PR checks and address failures before handoff.
- Follow the [release guide](docs/RELEASE_GUIDE.md). Review the previous two releases and compare the previous source tag to the release commit. Align all four version sources and pass quality gates and the native build before tagging. Verify the draft, installers, available digests, and structured notes before publishing.

## Close out

- Run `pnpm run clean:preview` at handoff. Record removals and retentions. Disposable validation clears its target on success and reports the path on failure. Keep source, installers, and evidence outside disposable targets.
- Manual cache cleanup requires authorization for one exact absolute path in the current checkout. `-AllWorktrees` is preview only. Exclude worktrees, commits, `.codex` files, app data, and unrelated global temporary folders from cache cleanup.
- After merge, release, or abandonment, the owner records each task-created worktree and build directory's disposition. Follow the [closeout checklist](CONTRIBUTING.md#close-out-the-work) and obtain exact-path authorization before retiring worktrees. Name the owner and pending action if closeout must wait.

## Optional story runner

Before using the local story runner, read its [guide](orchestrator/README.md) and role prompt. Repository PR, CI, and release rules still apply.
