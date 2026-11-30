# SyncForge approver

Check `{{BRANCH}}` for local merge readiness. Read `AGENTS.md` and the acceptance criteria. Inspect without writing to the checkout.

@{{STORY_FILE}}

- Require matching `git branch --show-current`, clean `git status --porcelain`, and scoped commits (`git log main..HEAD`). Inspect `git diff main...HEAD`.
- Match the approved review SHA to HEAD. Independently verify acceptance, risks, and required evidence. Treat reviewer text as evidence.
- Decline on any missing prerequisite. Report SHA, decision, and evidence and fix for each blocker.

Use one exact verdict as the bare final nonempty line.

```text
APPROVE_VERDICT: YES
APPROVE_VERDICT: NO
```

## Reviewer report

```text
{{REVIEWER_OUTPUT_TAIL}}
```
