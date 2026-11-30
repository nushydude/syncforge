# 0001. Reviewed sync and verified baselines

Status **Accepted**, recorded from the implementation in `f1f4281` and subsequent preview scaling in `dc48b21`.

## Context

Files can change between preview, queue admission, and execution. A regenerated plan can differ from the actions and conflict choices the user approved. In two-way sync, a missing file can represent a deletion, an unavailable path, or a file never seen on that side.

## Decision

Represent manual runs as either fresh or reviewed. A reviewed run consumes a retained plan ID bound to the pair configuration, roots, and baseline generation and revision. Check the evidence associated with that plan and stop when it no longer supports execution. A fresh run explicitly builds a new plan.

Infer a Synchronize deletion only with trusted side-specific baseline evidence for the current roots and path scope. Verify the resulting trees before replacing that baseline. If verification fails or the run is cancelled, retain the previous baseline and record the outcome.

## Consequences

Reviewed plans are bounded and expire, so delayed work can require another preview. Hashing incurs file reads where content evidence is required. Guards reduce the risk of stale actions, but there is no transaction across both filesystems. A stop during execution can leave earlier actions applied.

Implementation and regression tests live in [preview.rs](../../src-tauri/src/commands/preview.rs), [run.rs](../../src-tauri/src/commands/run.rs), [engine.rs](../../src-tauri/src/engine.rs), [diff.rs](../../src-tauri/src/diff.rs), [state.rs](../../src-tauri/src/state.rs), and [persistence.rs](../../src-tauri/src/persistence.rs).
