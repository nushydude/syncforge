//! Core sync planning: parallel directory scans, case-rename reconciliation,
//! plan diffing, and preview content-hash population.

use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::diff::{build_sync_plan, DiffOptions};
use crate::fs_identity;
use crate::models::{FileEntry, FolderPair, SyncAction, SyncBaseline, SyncPlan};
use crate::path_normalization;
use crate::scanner::{
    apply_renames_to_path, assert_destructive_scan_allowed, reconcile_name_mapping_cancellable,
    scan_directory_observed, CaseRenameSide, ReconcileSides, ScanIntegrity,
};
use crate::state::{HeavyJobKind, HeavyJobPermit, WorkCoordinator, WorkRequest};

pub(crate) fn config_fingerprint(pair: &FolderPair) -> String {
    let encoded = serde_json::to_vec(pair).unwrap_or_default();
    blake3::hash(&encoded).to_hex().to_string()
}

pub(crate) fn admit_preview(
    coordinator: &Arc<WorkCoordinator>,
    roots: Vec<PathBuf>,
    cancel: &AtomicBool,
) -> Result<HeavyJobPermit, String> {
    coordinator
        .acquire_manual_cancellable(WorkRequest::new(roots, false, HeavyJobKind::Preview), cancel)
}

/// Core preview logic shared by the Tauri command, watcher, scheduler, and tests.
///
/// Uses `pair` for scan paths, filters, mode, and conflict policy (editor draft).
/// `baseline` must be loaded under a short DB lock before calling this function.
#[cfg(test)]
pub(crate) fn preview_pair_impl(
    pair: &FolderPair,
    baseline: Option<&SyncBaseline>,
    cancel: &Arc<AtomicBool>,
) -> Result<SyncPlan, String> {
    build_preview(pair, baseline, cancel).map(|(plan, _, _)| plan)
}

pub(crate) fn scan_pair_observed(
    left_root: &Path,
    right_root: &Path,
    filters: &crate::models::Filters,
    cancel: &AtomicBool,
    on_scan: &mut dyn FnMut(&str, u64, &str),
) -> (crate::scanner::ScanResult, crate::scanner::ScanResult) {
    #[cfg(test)]
    let counting = crate::scanner::is_counting_scans();
    let (tx, rx) = std::sync::mpsc::sync_channel::<(&'static str, u64, String)>(16);
    std::thread::scope(|s| {
        let tx_left = tx.clone();
        let left_handle = s.spawn(move || {
            let run = || {
                scan_directory_observed(left_root, filters, cancel, &mut |entries, path| {
                    let _ = tx_left.try_send(("left", entries, path.to_string()));
                })
            };
            #[cfg(test)]
            {
                crate::scanner::with_inherited_scan_counting(counting, run)
            }
            #[cfg(not(test))]
            {
                run()
            }
        });
        let right_handle = s.spawn(move || {
            let run = || {
                scan_directory_observed(right_root, filters, cancel, &mut |entries, path| {
                    let _ = tx.try_send(("right", entries, path.to_string()));
                })
            };
            #[cfg(test)]
            {
                crate::scanner::with_inherited_scan_counting(counting, run)
            }
            #[cfg(not(test))]
            {
                run()
            }
        });
        while let Ok((side, entries, path)) = rx.recv() {
            on_scan(side, entries, &path);
        }
        let left_res = left_handle.join().unwrap_or_else(|_| {
            Err(crate::scanner::ScanError::Io(std::io::Error::other("scan left panicked")))
        });
        let right_res = right_handle.join().unwrap_or_else(|_| {
            Err(crate::scanner::ScanError::Io(std::io::Error::other("scan right panicked")))
        });
        (left_res, right_res)
    })
}

#[cfg(test)]
pub(crate) fn build_preview(
    pair: &FolderPair,
    baseline: Option<&SyncBaseline>,
    cancel: &AtomicBool,
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, baseline, cancel, true, &mut |_, _, _| {})
}

/// `on_scan` receives `(phase, count, latest path)` through every phase of the
/// preview — walking, comparing, and hashing — so a long pass never looks frozen.
pub(crate) fn build_preview_observed(
    pair: &FolderPair,
    baseline: Option<&SyncBaseline>,
    cancel: &AtomicBool,
    on_scan: &mut dyn FnMut(&str, u64, &str),
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, baseline, cancel, true, on_scan)
}

pub(crate) fn build_fresh_plan_observed(
    pair: &FolderPair,
    baseline: Option<&SyncBaseline>,
    cancel: &AtomicBool,
    on_scan: &mut dyn FnMut(&str, u64, &str),
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, baseline, cancel, false, on_scan)
}

fn build_preview_inner(
    pair: &FolderPair,
    baseline: Option<&SyncBaseline>,
    cancel: &AtomicBool,
    populate_action_hashes: bool,
    on_scan: &mut dyn FnMut(&str, u64, &str),
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    if pair.id.is_empty() {
        return Err("pair id required for preview".into());
    }

    let left_path = path_normalization::to_long_path(&pair.left_path);
    let right_path = path_normalization::to_long_path(&pair.right_path);
    fs_identity::validate_pair_roots(Path::new(&left_path), Path::new(&right_path))?;

    let left_root = Path::new(&left_path);
    let right_root = Path::new(&right_path);
    let (left_res, right_res) =
        scan_pair_observed(left_root, right_root, &pair.filters, cancel, on_scan);
    let mut left_scan = left_res.map_err(|e| format!("scan left failed: {e}"))?;
    let mut right_scan = right_res.map_err(|e| format!("scan right failed: {e}"))?;

    assert_destructive_scan_allowed(pair.mode, &left_scan, &right_scan)?;
    on_scan("reconciling", 0, "");
    let reconciled = reconcile_name_mapping_cancellable(
        ReconcileSides {
            left_root: Path::new(&left_path),
            right_root: Path::new(&right_path),
            left: &left_scan.entries,
            right: &right_scan.entries,
        },
        pair.mode,
        pair.conflict_policy,
        &pair.filters,
        baseline,
        cancel,
    )?;

    let scan = ScanIntegrity::from_sides(&left_scan, &right_scan);

    let left_renames_planned: Vec<(String, String)> = reconciled
        .renames
        .iter()
        .filter(|r| r.side == CaseRenameSide::Left)
        .map(|r| (r.from.clone(), r.to.clone()))
        .collect();
    let right_renames_planned: Vec<(String, String)> = reconciled
        .renames
        .iter()
        .filter(|r| r.side == CaseRenameSide::Right)
        .map(|r| (r.from.clone(), r.to.clone()))
        .collect();
    let mut plan = build_sync_plan(
        &pair.id,
        pair.mode,
        pair.conflict_policy,
        &reconciled.left_entries,
        &reconciled.right_entries,
        baseline,
        DiffOptions {
            left_root: Some(Path::new(&left_path).to_path_buf()),
            right_root: Some(Path::new(&right_path).to_path_buf()),
            left_disk_paths: Some(&reconciled.left_disk_paths),
            right_disk_paths: Some(&reconciled.right_disk_paths),
            left_renames: (!left_renames_planned.is_empty())
                .then_some(left_renames_planned.as_slice()),
            right_renames: (!right_renames_planned.is_empty())
                .then_some(right_renames_planned.as_slice()),
            scan,
            cancel: Some(cancel),
            hash_progress: Some(Box::new(|files, path: &str| {
                on_scan("comparing", files, path);
            })),
            ..DiffOptions::default()
        },
    );
    let crate::scanner::ReconciledMapping { renames, .. } = reconciled;
    if !renames.is_empty() {
        for rename in &renames {
            let action = match rename.side {
                CaseRenameSide::Left => {
                    SyncAction::RenameLeft { from: rename.from.clone(), path: rename.to.clone() }
                }
                CaseRenameSide::Right => {
                    SyncAction::RenameRight { from: rename.from.clone(), path: rename.to.clone() }
                }
            };
            plan.actions.push(action);
        }
        crate::diff::sort_actions(&mut plan.actions);
    }
    // Planning reads file contents; bail out before reporting a degraded plan.
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("scan cancelled".into());
    }
    if plan.requires_attention
        && matches!(pair.mode, crate::models::SyncMode::Echo | crate::models::SyncMode::Synchronize)
    {
        return Err("Preview requires attention: a content hash could not be read safely. Fix access and preview again.".into());
    }
    if populate_action_hashes {
        let mut preview_hash_files = 0;
        let mut hash_ctx = PreviewHashContext {
            actions: &plan.actions,
            hashed_files: &mut preview_hash_files,
            cancel,
            file_errors: pair.continue_on_error.then_some(&mut plan.preview_file_errors),
        };
        populate_preview_hashes_for_actions(
            &mut left_scan.entries,
            Path::new(&left_path),
            &left_renames_planned,
            &mut hash_ctx,
            &mut |files, path| on_scan("hashing left", files, path),
        )?;

        populate_preview_hashes_for_actions(
            &mut right_scan.entries,
            Path::new(&right_path),
            &right_renames_planned,
            &mut hash_ctx,
            &mut |files, path| on_scan("hashing right", files, path),
        )?;
        if let Some(first_error) = plan.preview_file_errors.values().next() {
            plan.scan_warnings.push(format!(
                "{} file(s) could not be verified. Affected actions will be skipped. {first_error}",
                plan.preview_file_errors.len()
            ));
        }
    }
    Ok((plan, left_scan.entries, right_scan.entries))
}

pub(crate) struct PreviewHashContext<'a> {
    pub(crate) actions: &'a [SyncAction],
    pub(crate) hashed_files: &'a mut usize,
    pub(crate) cancel: &'a AtomicBool,
    pub(crate) file_errors: Option<&'a mut BTreeMap<String, String>>,
}

pub(crate) fn populate_preview_hashes_for_actions(
    entries: &mut [FileEntry],
    root: &Path,
    renames: &[(String, String)],
    ctx: &mut PreviewHashContext<'_>,
    on_hash: &mut dyn FnMut(u64, &str),
) -> Result<(), String> {
    let mut paths = HashSet::new();
    let mut deleted_directories = HashSet::new();
    for action in ctx.actions {
        if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        match action {
            SyncAction::CopyLeftToRight { path }
            | SyncAction::CopyRightToLeft { path }
            | SyncAction::CreateDirLeft { path }
            | SyncAction::CreateDirRight { path }
            | SyncAction::RenameLeft { path, .. }
            | SyncAction::RenameRight { path, .. }
            | SyncAction::Conflict { path, .. } => {
                paths.insert(path.as_str());
            }
            SyncAction::DeleteLeft { path } | SyncAction::DeleteRight { path } => {
                paths.insert(path.as_str());
                deleted_directories.insert(path.as_str());
            }
            SyncAction::Skip { .. } => {}
        }
    }
    for entry in entries.iter_mut() {
        if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        let projected = if renames.is_empty() {
            std::borrow::Cow::Borrowed(entry.relative_path.as_str())
        } else {
            std::borrow::Cow::Owned(apply_renames_to_path(&entry.relative_path, renames))
        };
        let under_deleted_directory = !deleted_directories.is_empty()
            && crate::scanner::has_ancestor_in(&deleted_directories, projected.as_ref());
        let is_selected = paths.contains(projected.as_ref()) || under_deleted_directory;
        if !is_selected || entry.is_dir || entry.size == 0 || entry.hash.is_some() {
            continue;
        }
        *ctx.hashed_files += 1;
        // Hashing is the slowest phase of a preview; without this check a cancel
        // during it would be ignored until every selected file had been read.
        if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        on_hash(*ctx.hashed_files as u64, &entry.relative_path);
        let path = crate::engine::join_relative(root, &entry.relative_path);
        match crate::hashing::hash_file_with_progress(&path, |_, _| {
            !ctx.cancel.load(std::sync::atomic::Ordering::Relaxed)
        }) {
            Ok(hash) => entry.hash = Some(hash),
            Err(error) => {
                if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err("scan cancelled".into());
                }
                let message = format!("content hash failed at {}: {error}", entry.relative_path);
                match ctx.file_errors.as_deref_mut() {
                    Some(file_errors) if error.kind() != ErrorKind::NotFound => {
                        file_errors.insert(projected.into_owned(), message);
                    }
                    _ => return Err(message),
                }
            }
        }
    }
    Ok(())
}
