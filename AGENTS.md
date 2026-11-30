# Agent instructions for SyncForge

These instructions apply to any agent working in this repository. More specific instructions in a subdirectory may add constraints, but must not weaken these rules.

## Project safety

- SyncForge copies, deletes, and moves real user files. Treat filesystem operations as high risk.
- Do not delete, overwrite, reset, or force-push user work unless the user explicitly authorizes it and the exact target is verified first.
- Preserve unrelated working-tree changes. Before editing, inspect `git status` and avoid overlapping changes when possible.
- Keep changes scoped to the requested task. Do not silently mix feature work, release work, and cleanup work.

## Validation

- Keep manual cleanup scoped to an explicitly approved absolute path in the
  current checkout. On Windows, `-AllWorktrees` is available for preview only.
- Do not delete whole worktrees, commits, `.codex` files, application data, or
  unrelated global temporary folders as part of cache cleanup.

For code changes, run the narrowest relevant checks while iterating. Before handing off a broad change or opening a PR, run:

```powershell
pnpm run ci:local
```

Report any checks that could not run and why. Do not describe a check as passing without running it or having direct CI evidence.

Use `pnpm run validate:disposable ci:local` for one-off release and audit validation. Use the same wrapper with `perf:small` or `perf:medium` when a performance check needs its own Cargo target. Keep using the normal commands for day-to-day development and warm-cache measurements.

Run `pnpm run clean:preview` at handoff and record what was removed or retained. The wrapper clears its own Cargo target on success and reports the path on failure. Keep source, installers and verification evidence outside disposable targets.

Cleanup is a required closeout step after merge, release, or abandonment of a disposable task. The owner must record a disposition for each worktree and build directory created for the task. Retire worktrees using the [closeout checklist](CONTRIBUTING.md#close-out-the-work) after verifying their status and obtaining authorization for the exact paths. If closeout depends on a pending merge or authorization, record who owns it and what needs to happen in the handoff.

## Git and PR workflow

- Use a focused `codex/` or `story/` branch; do not work directly on `main` for feature changes.
- Make focused commits with messages that explain the change.
- Do not push or create a PR unless the user asks for publishing or the task explicitly includes it.
- Before publishing, verify the branch, upstream, diff, and working-tree state.
- After pushing, inspect the PR checks and address failures before declaring the work complete.

## Releases

Follow [docs/RELEASE_GUIDE.md](docs/RELEASE_GUIDE.md) exactly. In particular:

1. Inspect the previous two GitHub releases before drafting notes.
2. Compare the release range from the previous tag to the release commit.
3. Keep `package.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`, and `src-tauri/tauri.conf.json` on the same version.
4. Run the quality gates and production build before tagging.
5. Verify the generated draft release, installer assets, checksums when available, and final notes before publishing.

Never publish a release with a one-line placeholder body when earlier releases use structured notes.

## Agentic orchestration

The scripts under `orchestrator/` are an optional local story workflow. Read `orchestrator/README.md` and the relevant prompt before using them. The orchestrator is local-only by design; it does not replace the PR, CI, or release workflow described above.
