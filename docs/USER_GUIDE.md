# SyncForge user guide

## Set up a folder pair

1. Open **Sync folder pairs** and create a pair. Give it a name and choose two existing folders. Use separate trees. Identical or nested roots are rejected.
2. Choose a sync mode and conflict policy. Add include or exclude patterns if the pair should cover only part of either tree.
3. Save the pair and select **Preview sync**. Use **View results** to review copies, updates, deletions, skips, warnings, and any conflicts.
4. Select **Run sync**. The work queue keeps manual previews and runs for multiple pairs in order. You can cancel a queued or active job. Cancellation stops remaining work when the engine reaches a cancellation check. Completed changes stay on disk.

| Mode            | Copies and updates                                                                | Deletions                                                                                                                                                                                                        |
| --------------- | --------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Contribute**  | Left to right. Changed files can replace their right-side versions.               | Extra right-side files are kept.                                                                                                                                                                                 |
| **Echo**        | Left to right. Use the left folder as the source of truth.                        | Eligible files found only on the right are removed. Directories are retained, including those with excluded or unreviewed contents.                                                                              |
| **Synchronize** | Both ways. New files and verified one-sided changes can flow in either direction. | A trusted baseline for the current roots is needed to infer that a missing file was deleted. The first successful, verified sync establishes that baseline. A modified survivor can require conflict resolution. |

When two versions need a decision, the pair’s conflict policy chooses the newer file, prefers a side, leaves conflicting paths alone with **Keep both**, or prompts you with **Ask me**. A manual run can wait in the queue for your choices. Automatic runs skip plans that need manual choices.

### Filters

Enter one glob per line. Empty include rules allow all paths that pass the exclusions. Exclusions take precedence over includes. A pattern without a slash, such as `*.pdf` or `Thumbs.db`, can match anywhere in the tree. Use paths relative to each root for targeted patterns, such as `Projects/**/*.pdf` or `Scratch/**`. Preview with representative files before relying on a filter in an automatic run.

### Review and recover

- A reviewed run can stop if the plan expires or the relevant file evidence changes. Select **Refresh preview**, review the refreshed results, and run again. If a preview exceeds the in-memory plan budget, narrow the pair’s scope or split it into separate pairs.
- **Continue on file errors** is enabled for new pairs. A run can apply other eligible actions and finish with errors. Clear the option to stop on the first applicable file error. Review **History** to see which actions completed and which failed.
- **Move deleted files to the Recycle Bin** is on by default for manual runs. Disabling it permits permanent file deletion. Watch and scheduled runs request Recycle Bin deletes. Check the run report for failures and use Windows to check what is recoverable.
- **Verify file hashes after copying** adds content verification for manual copies. SyncForge also uses content evidence for reviewed plans and Synchronize’s safety checks.
- From **View run report** or **History**, inspect the run and filter by action, including both deletion directions. **Export CSV** and **Export JSON** save all recorded items in a finished report, regardless of table paging or filters. The report records what happened during the run. Recovery is handled in Windows.

## Run automatically

Enable **Watch for changes (auto-sync)** or **Enable scheduled sync** on an enabled pair. Watch batches filesystem changes. If Watch loses access to a folder, the affected pair pauses, retries registration, and checks for changes after recovery. Other healthy pairs can continue. Inspect the Watch status in the Sync workspace.

The schedule editor uses five fields in the order `minute hour day-of-month month weekday`. Schedules run in **UTC**. For example, `0 9 * * *` runs daily at 09:00 UTC.

Closing or minimizing the window leaves SyncForge in the tray. If you launch the same profile again, a Windows notice directs you to **Show SyncForge** in the tray. Use **Quit** from the tray to exit and stop automatic runs. Fully quit SyncForge before switching between versions, including when rolling back.

## Explore storage with Folder Sniffer

Choose a folder to start a scan. Browse the results table or storage map, drill into indexed folders, or switch to **Largest files in subtree**. Use search and filters to refine the results. The map groups smaller entries under **Other items**. The table also includes zero-size entries.

Sizes represent logical file lengths observed during the scan. Sparse files, compression, and hard links can make physical disk usage differ from the reported total. Inspect **Scan issues** and coverage before drawing conclusions about unreadable or skipped paths. A cancelled scan can retain partial results. Use **Refresh** when the index is stale or you want to recheck the selected directory.

Use the selection details to inspect an item, open or reveal it, or copy its path. An eligible Windows item can be renamed after reviewing its old and new paths. The **Move to Recycle Bin** action currently returns an unavailable-operation message. Use **Show in Explorer** to inspect and remove a file in Windows.

## Find duplicate candidates

Choose a folder and one of the matching modes. **Exact content (hash)** groups by file size and streamed BLAKE3 hash. **File size** and **Filename** find candidates for manual inspection. Browse the paged groups, select one candidate, and use **Open in Explorer**. If SyncForge reports that the candidate or its reference copy changed, rescan before relying on the result. Legacy scans may also require a rescan before Explorer handoff.
