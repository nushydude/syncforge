# SyncForge local story orchestrator

This optional PowerShell runner replays the [historical S01–S18 story sequence](../docs/stories/README.md). Use [Contributing](../CONTRIBUTING.md) for current development and PRs.

Each iteration invokes a fresh Cursor CLI session per role.

1. **Implementer** uses write, trust, and MCP approval flags. It must leave a clean worktree with a commit on the story branch and end with `IMPLEMENT_STATUS: DONE` or `IMPLEMENT_STATUS: BLOCKED`.
2. **Reviewer** runs in ask mode. It ends with `REVIEW_VERDICT: APPROVED` or `REVIEW_VERDICT: CHANGES_REQUESTED`. Requested changes feed into the next implementation iteration. The default limit is five.
3. **Approver** runs in ask mode after review approval. It ends with `APPROVE_VERDICT: YES` or `APPROVE_VERDICT: NO`.

The runner reads the final non-empty line for each verdict. See the [role prompts](prompts/) and [parser](lib/Parse-Verdict.ps1) for the exact protocol.

## Run from the repository root

You need PowerShell, Git with a local `main` branch, and the Cursor CLI (`agent`). Authenticate with `agent login` and check `agent status` and `agent models`. Start from a clean checkout. The runner switches branches and performs a local merge after approval.

```powershell
# Run the configured stories in order.
.\orchestrator\Run-All.ps1

# Run one story.
.\orchestrator\Run-Story.ps1 -StoryId S01

# Begin at S04 once its dependencies are recorded as completed.
.\orchestrator\Run-All.ps1 -StartFrom S04
```

## Stop gracefully

Create `orchestrator/STOP` to stop at the next story or implementation-iteration boundary. A CLI session already running can finish. Remove the stop file before resuming. `Run-All.ps1` skips stories marked complete in the state file.

## State and logs

| Path                                       | Purpose                                                              |
| ------------------------------------------ | -------------------------------------------------------------------- |
| `orchestrator/state.json`                  | Per-story status, iteration count                                    |
| `orchestrator/logs/<story>/`               | Rendered prompts and agent output.                                   |
| [Story archive](../docs/stories/README.md) | Original story requirements.                                         |
| [stories.json](stories.json)               | Story order, dependencies, branch names, model, and iteration limit. |

## Git workflow

Each story uses a `story/Sxx-...` branch. The runner reuses an existing story branch or creates it from local `main`. After approval it merges with `--no-ff` into local `main`. Remote synchronization and publication are separate steps governed by [AGENTS.md](../AGENTS.md).

## Model

The configured model ID is `composer-2.5` in [stories.json](stories.json). Check the available IDs with `agent models` before running.
