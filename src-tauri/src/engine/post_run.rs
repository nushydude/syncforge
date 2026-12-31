use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::hashing;
use crate::models::{FileEntry, FolderPair};
use crate::scanner::scan_directory_cancellable;

use super::join_relative;

/// Verify post-run convergence from fresh scans and build the next trusted baseline.
///
/// Cancelled, failed, partially applied, and explicitly skipped runs retain the
/// previous baseline so the next run can reconcile unresolved paths safely.
pub(super) fn verify_post_run_baseline(
    pair: &FolderPair,
    left_root: &Path,
    right_root: &Path,
    root_keys: &[String; 2],
    cancel: &AtomicBool,
) -> Result<Option<Vec<(FileEntry, FileEntry)>>, String> {
    if pair.mode != crate::models::SyncMode::Synchronize {
        return Ok(None);
    }
    #[cfg(test)]
    let counting = crate::scanner::is_counting_scans();
    let (left_res, right_res) = std::thread::scope(|s| {
        let left_handle = s.spawn(move || {
            let run = || scan_directory_cancellable(left_root, &pair.filters, cancel);
            #[cfg(test)]
            {
                crate::scanner::with_inherited_scan_counting(counting, run)
            }
            #[cfg(not(test))]
            {
                run()
            }
        });
        let right_res = scan_directory_cancellable(right_root, &pair.filters, cancel);
        let left_res = left_handle.join().unwrap_or_else(|_| {
            Err(crate::scanner::ScanError::Io(io::Error::other("post-run scan left panicked")))
        });
        (left_res, right_res)
    });
    let left_after = left_res.map_err(|e| format!("post-run scan left failed: {e}"))?;
    let right_after = right_res.map_err(|e| format!("post-run scan right failed: {e}"))?;
    if left_after.skipped_entries != 0 || right_after.skipped_entries != 0 {
        return Err("Post-run verification incomplete; baseline retained".into());
    }
    if left_after.entries.len() != right_after.entries.len() {
        return Err("Post-run folders did not converge; baseline retained".into());
    }
    let mut entries = Vec::with_capacity(left_after.entries.len());
    for (mut l, mut r) in left_after.entries.into_iter().zip(right_after.entries) {
        if cancel.load(Ordering::Relaxed) {
            return Err("post-run verification cancelled".into());
        }
        if l.relative_path != r.relative_path || l.is_dir != r.is_dir || l.size != r.size {
            return Err("Post-run folders did not converge; baseline retained".into());
        }
        if !l.is_dir {
            let lh = hashing::hash_file_with_progress(
                &join_relative(left_root, &l.relative_path),
                |_, _| !cancel.load(Ordering::Relaxed),
            )
            .map_err(|e| format!("Post-run verification failed: {e}"))?;
            let rh = hashing::hash_file_with_progress(
                &join_relative(right_root, &r.relative_path),
                |_, _| !cancel.load(Ordering::Relaxed),
            )
            .map_err(|e| format!("Post-run verification failed: {e}"))?;
            if lh != rh {
                return Err("Post-run content did not converge; baseline retained".into());
            }
            l.hash = Some(lh);
            r.hash = Some(rh);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("post-run verification cancelled".into());
        }
        // Re-check metadata after hashing to detect concurrent modifications without re-hashing.
        for (root, expected, label) in
            [(left_root, &l, "post-run left"), (right_root, &r, "post-run right")]
        {
            let entry_path = join_relative(root, &expected.relative_path);
            let meta = fs::symlink_metadata(&entry_path)
                .map_err(|e| format!("Post-run verification failed ({label}): {e}"))?;
            if crate::scanner::is_reparse_link(&entry_path, &meta) {
                return Err(format!(
                    "Post-run verification failed: {label} became a link during verification"
                ));
            }
            let (secs, nanos) = crate::scanner::metadata_modified(&meta);
            if meta.is_dir() != expected.is_dir
                || (!expected.is_dir
                    && (meta.len() != expected.size
                        || secs != expected.modified_secs
                        || nanos != expected.modified_nanos))
            {
                return Err(format!(
                    "Post-run verification failed: {label} changed during verification"
                ));
            }
        }
        entries.push((l, r));
    }
    if crate::fs_identity::pair_root_keys(left_root, right_root)? != *root_keys {
        return Err("Post-run roots changed; baseline retained".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("post-run verification cancelled".into());
    }
    Ok(Some(entries))
}
