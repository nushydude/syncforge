# SyncForge story archive

These are the original requirements for the foundation and performance stories. They describe earlier versions of SyncForge. See [Architecture](../ARCHITECTURE.md) and the [user guide](../USER_GUIDE.md) for current behavior. The [optional story runner](../../orchestrator/README.md) reads branch names and dependencies from [stories.json](../../orchestrator/stories.json).

## Foundation

| ID  | Story                                                      |
| --- | ---------------------------------------------------------- |
| S01 | [Project scaffold](S01-scaffold.md)                        |
| S02 | [Domain models and persistence](S02-models-persistence.md) |
| S03 | [Folder pair CRUD UI](S03-pair-crud.md)                    |
| S04 | [Scan, diff, and preview](S04-scan-diff-preview.md)        |
| S05 | [Sync run engine](S05-run-engine.md)                       |
| S06 | [Conflict resolution](S06-conflicts.md)                    |
| S07 | [Real-time watch and system tray](S07-watch-tray.md)       |
| S08 | [Scheduling and notifications](S08-schedule.md)            |
| S09 | [History and export](S09-history.md)                       |

## Performance and stability

| ID  | Story                                                                           | Historical dependencies |
| --- | ------------------------------------------------------------------------------- | ----------------------- |
| S10 | [Engine safety (cancel, snapshot, stop-on-error)](S10-engine-safety.md)         | S09                     |
| S11 | [Precise change detection](S11-change-detection.md)                             | S10                     |
| S12 | [Scan integrity and destructive guards](S12-scan-integrity.md)                  | S10                     |
| S13 | [Non-blocking preview](S13-async-preview.md)                                    | S12                     |
| S14 | [Eliminate redundant scans](S14-scan-deduplication.md)                          | S10, S13                |
| S15 | [Lean persistence (WAL, snapshot prune)](S15-persistence-lean.md)               | S10                     |
| S16 | [Per-pair concurrency and watch suppression](S16-concurrency.md)                | S14                     |
| S17 | [Frontend stability (races, progress ownership)](S17-frontend-stability.md)     | S10                     |
| S18 | [Frontend performance (selectors, virtualization)](S18-frontend-performance.md) | S17                     |
