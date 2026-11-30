# Lifecycle and release policy

## Development lifecycle

- Read `AGENTS.md` before changes.
- Treat filesystem operations as high risk and use fixtures for tests.
- Work on focused branches. Use Git worktrees for parallel or disposable checkouts. Push or publish with explicit authorization.
- Preserve unrelated work and verify the exact branch, diff, and upstream before delivery.
- Use [Contributing](../CONTRIBUTING.md#close-out-the-work) to record the disposition of task-created build output and worktrees after merge, release, or abandonment.

## Release lifecycle

Follow the [release guide](RELEASE_GUIDE.md) from version selection through publication and local closeout.

## Data boundaries

SyncForge operates on real user files. Use disposable fixture folders for tests. The app stores state under separate production and development profiles. See [Architecture](ARCHITECTURE.md#data-retention-and-identity) for the data paths and retention limits. Build-cache cleanup is scoped by [repository instructions](../AGENTS.md) and the [cleanup procedure](../CONTRIBUTING.md#cleaning-generated-files-on-windows).
