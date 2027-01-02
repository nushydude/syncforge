mod fs_ops;
mod post_run;
mod preconditions;

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use uuid::Uuid;

use crate::diff::apply_conflict_resolutions;
use crate::fs_identity;
use crate::models::{
    ConflictResolution, FileEntry, FolderPair, RunItem, RunReport, RunStatus, SyncAction, SyncPlan,
};
use crate::path_normalization;
use crate::persistence::DatabaseHandle;
use crate::scanner::{
    assert_destructive_scan_allowed, reconcile_name_mapping_cancellable, ReconcileSides,
};

#[cfg(all(test, windows))]
pub(crate) use fs_ops::commit_temp_file;
use fs_ops::execute_action;
pub use fs_ops::join_relative;
#[cfg(test)]
use fs_ops::safe_copy_file_cancellable;
#[cfg(test)]
pub use fs_ops::{delete_path, rename_case_only, safe_copy_file};
use post_run::verify_post_run_baseline;
use preconditions::{
    expected_renames_match, format_fresh_precondition_error, preview_file_error,
    validate_action_precondition_in_phase, PreconditionError, PreconditionIndex, PreconditionPhase,
    ValidationBudget,
};
#[cfg(test)]
use preconditions::{
    validate_action_precondition, validate_plan_preconditions, validate_precondition,
};

const MAX_REPORT_ERRORS: usize = 500;

fn push_report_error(errors: &mut Vec<String>, message: String) {
    if errors.len() < MAX_REPORT_ERRORS {
        errors.push(message);
    } else if errors.len() == MAX_REPORT_ERRORS {
        errors.push(format!(
            "Additional errors omitted after {MAX_REPORT_ERRORS} entries; see run items for full details"
        ));
    }
}

#[cfg(test)]
use crate::scanner::scan_directory;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;

#[cfg(test)]
static PROGRESS_EMITS: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static MAX_RUN_ITEM_BUFFER: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub fn reset_progress_emit_counter() {
    PROGRESS_EMITS.store(0, Ordering::Relaxed);
    MAX_RUN_ITEM_BUFFER.store(0, Ordering::Relaxed);
}

#[cfg(test)]
pub fn progress_emit_count() -> usize {
    PROGRESS_EMITS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub fn max_run_item_buffer() -> usize {
    MAX_RUN_ITEM_BUFFER.load(Ordering::Relaxed)
}

/// Bounds run-item memory and SQLite transaction duration during large runs.
pub const RUN_ITEM_BATCH_SIZE: usize = 1_000;

#[derive(Debug, Clone)]
pub struct PlanPreconditions {
    pub left: Vec<FileEntry>,
    pub right: Vec<FileEntry>,
}

#[derive(Debug, Clone)]
pub struct PreparedPlan {
    pub plan: SyncPlan,
    pub preconditions: PlanPreconditions,
    pub root_keys: [String; 2],
    pub baseline_generation: Option<String>,
    pub baseline_revision: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub verify_hashes: bool,
    pub use_recycle_bin: bool,
    pub conflict_resolutions: HashMap<String, ConflictResolution>,
    /// Overrides the folder pair's error handling for this run.
    pub stop_on_error: Option<bool>,
    /// Precomputed plan from preview; skips the initial left/right directory scan when set.
    pub prepared: Option<PreparedPlan>,
    /// True when `prepared` was built on-the-fly for a fresh (non-reviewed) run.
    pub prebuilt_fresh: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            verify_hashes: false,
            use_recycle_bin: true,
            conflict_resolutions: HashMap::new(),
            stop_on_error: None,
            prepared: None,
            prebuilt_fresh: false,
        }
    }
}

fn format_count(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub(crate) fn format_scan_progress_message(phase: &str, count: u64) -> String {
    match phase {
        "left" => {
            if count > 0 {
                format!("Scanning left folder ({} entries)", format_count(count))
            } else {
                "Scanning left folder".into()
            }
        }
        "right" => {
            if count > 0 {
                format!("Scanning right folder ({} entries)", format_count(count))
            } else {
                "Scanning right folder".into()
            }
        }
        "reconciling" => "Checking folder names".into(),
        "comparing" => {
            if count > 0 {
                format!("Comparing contents ({} files)", format_count(count))
            } else {
                "Comparing folders".into()
            }
        }
        "hashing left" => format!("Verifying left contents ({} files)", format_count(count)),
        "hashing right" => format!("Verifying right contents ({} files)", format_count(count)),
        _ => "Scanning folders".into(),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub run_id: String,
    pub pair_id: String,
    pub phase: String,
    pub current: u32,
    pub total: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<RunReport>,
}

/// Borrowed progress fields used before the bridge sink decides to deliver an event.
pub struct ProgressUpdate<'a> {
    pub run_id: &'a str,
    pub pair_id: &'a str,
    pub phase: &'a str,
    pub current: u32,
    pub total: u32,
    pub path: Option<&'a str>,
    pub message: Option<&'a str>,
}

pub enum ProgressEvent<'a> {
    Update(ProgressUpdate<'a>),
    Owned(SyncProgress),
}

fn flush_run_items(db: &dyn DatabaseHandle, items: &mut Vec<RunItem>) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    db.insert_run_items(items).map_err(|e| {
        format!("history persistence failed while flushing {} run items: {e}", items.len())
    })?;
    items.clear();
    Ok(())
}

pub fn run_pair_impl<F>(
    db: &dyn DatabaseHandle,
    pair: &FolderPair,
    options: RunOptions,
    cancel: &AtomicBool,
    mut emit: F,
) -> Result<RunReport, String>
where
    F: FnMut(ProgressEvent<'_>),
{
    if pair.id.is_empty() {
        return Err("pair id required for run".into());
    }

    let run_id = Uuid::new_v4().to_string();
    let started_at = crate::now_millis();
    let left_root = PathBuf::from(path_normalization::to_long_path(&pair.left_path));
    let right_root = PathBuf::from(path_normalization::to_long_path(&pair.right_path));

    let mut report = RunReport {
        run_id: run_id.clone(),
        pair_id: pair.id.clone(),
        started_at,
        finished_at: None,
        status: RunStatus::Running,
        files_copied: 0,
        files_deleted: 0,
        bytes_transferred: 0,
        errors: vec![],
    };

    db.save_run(&report).map_err(|e| e.to_string())?;

    let mut counted_emit = |progress: ProgressEvent<'_>| {
        #[cfg(test)]
        PROGRESS_EMITS.fetch_add(1, Ordering::Relaxed);
        emit(progress);
    };

    let result = fs_identity::validate_pair_roots(&left_root, &right_root).and_then(|()| {
        run_pair_impl_inner(
            db,
            pair,
            options,
            cancel,
            &mut report,
            &mut counted_emit,
            RunRoots { run_id: &run_id, left_root: &left_root, right_root: &right_root },
        )
    });

    if matches!(&result, Err(error) if error == "scan cancelled") {
        return finish_cancelled(db, &mut report, &mut counted_emit, 0, 0, None);
    }
    if let Err(ref error) = result {
        if report.finished_at.is_none() {
            finish_failed(db, &mut report, &mut counted_emit, error)?;
        }
    }

    result
}

struct RunRoots<'a> {
    run_id: &'a str,
    left_root: &'a Path,
    right_root: &'a Path,
}

fn run_pair_impl_inner<F>(
    db: &dyn DatabaseHandle,
    pair: &FolderPair,
    options: RunOptions,
    cancel: &AtomicBool,
    report: &mut RunReport,
    emit: &mut F,
    roots: RunRoots<'_>,
) -> Result<RunReport, String>
where
    F: FnMut(ProgressEvent<'_>),
{
    let RunRoots { run_id, left_root, right_root } = roots;
    let RunOptions {
        verify_hashes,
        use_recycle_bin,
        conflict_resolutions,
        stop_on_error,
        prepared,
        prebuilt_fresh,
    } = options;
    let stop_on_error = stop_on_error.unwrap_or(!pair.continue_on_error);
    let is_reviewed = prepared.is_some() && !prebuilt_fresh;

    let mut progress =
        |phase: &str, current: u32, total: u32, path: Option<&str>, message: Option<&str>| {
            emit(ProgressEvent::Update(ProgressUpdate {
                run_id,
                pair_id: &pair.id,
                phase,
                current,
                total,
                path,
                message,
            }));
        };

    if !prebuilt_fresh {
        progress("scanning", 0, 0, None, Some("Scanning folders"));
    }

    let mut run_items: Vec<RunItem> = Vec::new();

    if cancel.load(Ordering::Relaxed) {
        flush_run_items(db, &mut run_items)?;
        return finish_cancelled(db, report, emit, 0, 0, None);
    }

    if !is_reviewed && !conflict_resolutions.is_empty() {
        return Err("Preview needs refreshing: conflict choices require a reviewed plan".into());
    }
    let root_keys = crate::fs_identity::pair_root_keys(left_root, right_root)?;
    let baseline = db.load_sync_baseline(pair, &root_keys).map_err(|e| e.to_string())?;
    let prepared = if let Some(prepared) = prepared {
        if prepared.root_keys != root_keys
            || prepared.baseline_generation != baseline.generation
            || prepared.baseline_revision.as_deref()
                != baseline.baseline.as_ref().map(|b| b.revision.as_str())
            || prepared.plan.pair_id != pair.id
        {
            return Err(if is_reviewed {
                "Preview needs refreshing: roots or baseline changed".into()
            } else {
                "Sync roots or baseline changed before execution".into()
            });
        }
        if prebuilt_fresh {
            prepared
        } else {
            let (left_res, right_res) = crate::planner::scan_pair_observed(
                left_root,
                right_root,
                &pair.filters,
                cancel,
                &mut |side, count, path| {
                    let msg = format_scan_progress_message(side, count);
                    progress("scanning", 0, 0, (!path.is_empty()).then_some(path), Some(&msg));
                },
            );
            let left = left_res.map_err(|e| {
                if matches!(e, crate::scanner::ScanError::Cancelled) {
                    "scan cancelled".into()
                } else {
                    format!("Preview needs refreshing: scan left failed: {e}")
                }
            })?;
            let right = right_res.map_err(|e| {
                if matches!(e, crate::scanner::ScanError::Cancelled) {
                    "scan cancelled".into()
                } else {
                    format!("Preview needs refreshing: scan right failed: {e}")
                }
            })?;
            assert_destructive_scan_allowed(pair.mode, &left, &right)
                .map_err(|e| format!("Preview needs refreshing: {e}"))?;
            let reconciling_msg = format_scan_progress_message("reconciling", 0);
            progress("scanning", 0, 0, None, Some(&reconciling_msg));
            let reconciled = reconcile_name_mapping_cancellable(
                ReconcileSides {
                    left_root,
                    right_root,
                    left: &left.entries,
                    right: &right.entries,
                },
                pair.mode,
                pair.conflict_policy,
                &pair.filters,
                baseline.baseline.as_ref(),
                cancel,
            )
            .map_err(|e| {
                if e == "scan cancelled" {
                    e
                } else {
                    format!("Preview needs refreshing: {e}")
                }
            })?;
            if !expected_renames_match(&prepared.plan.actions, &reconciled.renames) {
                return Err("Preview needs refreshing: case mapping changed".into());
            }
            let check_scope = |observed: &[FileEntry],
                               expected: &[FileEntry]|
             -> Result<(), String> {
                if observed.len() != expected.len() {
                    return Err("Preview needs refreshing: folder contents changed".into());
                }
                let strictly_sorted = |entries: &[FileEntry]| {
                    entries.windows(2).all(|w| w[0].relative_path < w[1].relative_path)
                };
                if strictly_sorted(observed) && strictly_sorted(expected) {
                    for (idx, (entry, old)) in observed.iter().zip(expected.iter()).enumerate() {
                        if idx.is_multiple_of(512) && cancel.load(Ordering::Relaxed) {
                            return Err("scan cancelled".into());
                        }
                        if entry.relative_path != old.relative_path {
                            let missing = expected
                                .binary_search_by(|candidate| {
                                    candidate.relative_path.cmp(&entry.relative_path)
                                })
                                .is_err();
                            let detail_path =
                                if missing { &entry.relative_path } else { &old.relative_path };
                            return Err(format!(
                                "Preview needs refreshing: folder contents changed at {detail_path}"
                            ));
                        }
                        if entry.is_dir != old.is_dir
                            || entry.size != old.size
                            || entry.modified_secs != old.modified_secs
                            || entry.modified_nanos != old.modified_nanos
                        {
                            return Err(format!(
                                "Preview needs refreshing: folder contents changed at {}",
                                entry.relative_path
                            ));
                        }
                    }
                    return Ok(());
                }
                let mut expected_map = HashMap::new();
                for entry in expected {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("scan cancelled".into());
                    }
                    expected_map.insert(entry.relative_path.as_str(), entry);
                }
                let expected = expected_map;
                for entry in observed {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("scan cancelled".into());
                    }
                    let Some(old) = expected.get(entry.relative_path.as_str()) else {
                        return Err(format!(
                            "Preview needs refreshing: folder contents changed at {}",
                            entry.relative_path
                        ));
                    };
                    if entry.is_dir != old.is_dir
                        || entry.size != old.size
                        || entry.modified_secs != old.modified_secs
                        || entry.modified_nanos != old.modified_nanos
                    {
                        return Err(format!(
                            "Preview needs refreshing: folder contents changed at {}",
                            entry.relative_path
                        ));
                    }
                }
                Ok(())
            };
            check_scope(&left.entries, &prepared.preconditions.left)?;
            check_scope(&right.entries, &prepared.preconditions.right)?;
            prepared
        }
    } else {
        let (plan, left, right) = crate::planner::build_fresh_plan_observed(
            pair,
            baseline.baseline.as_ref(),
            cancel,
            &mut |side, count, path| {
                let msg = format_scan_progress_message(side, count);
                progress("scanning", 0, 0, (!path.is_empty()).then_some(path), Some(&msg));
            },
        )
        .map_err(|e| {
            if matches!(
                e.as_str(),
                "scan left failed: cancelled" | "scan right failed: cancelled" | "scan cancelled"
            ) {
                "scan cancelled".into()
            } else {
                e
            }
        })?;
        PreparedPlan {
            plan,
            preconditions: PlanPreconditions { left, right },
            root_keys: root_keys.clone(),
            baseline_generation: baseline.generation.clone(),
            baseline_revision: baseline.baseline.as_ref().map(|b| b.revision.clone()),
        }
    };
    let PreparedPlan { mut plan, preconditions, .. } = prepared;
    if !conflict_resolutions.is_empty() {
        apply_conflict_resolutions(&mut plan.actions, &conflict_resolutions);
    }

    if is_reviewed {
        // Old cached plans may still contain recursive directory deletions.
        for action in &plan.actions {
            if cancel.load(Ordering::Relaxed) {
                return finish_cancelled(db, report, emit, 0, 0, None);
            }
            let candidate = match action {
                SyncAction::DeleteLeft { path } => Some((left_root, path.clone())),
                SyncAction::DeleteRight { path } => Some((right_root, path.clone())),
                _ => None,
            };
            if let Some((root, path)) = candidate {
                match fs::symlink_metadata(join_relative(root, &path)) {
                    Ok(metadata) if metadata.is_dir() || metadata.file_type().is_symlink() => {
                        return Err(format!("Preview needs refreshing: planned file changed to a directory or link at {path}"));
                    }
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(format!("Cannot inspect planned deletion: {error}"))
                    }
                    _ => {}
                }
            }
        }
    }

    if plan.requires_attention
        && matches!(pair.mode, crate::models::SyncMode::Echo | crate::models::SyncMode::Synchronize)
    {
        return Err(if is_reviewed {
            "Preview needs refreshing: content verification requires attention. Fix file access and preview again.".into()
        } else {
            "Sync cannot continue: content verification requires attention. Fix file access and try again.".into()
        });
    }

    let precondition_index =
        PreconditionIndex::new_cancellable_with_actions(&preconditions, &plan.actions, cancel)?;
    if is_reviewed {
        let mut initial_validation_budget = ValidationBudget {
            cancel: Some(cancel),
            verify_content_hash: false,
            verify_readable_only: true,
        };
        let total_actions = plan.actions.len() as u32;
        for (idx, action) in plan.actions.iter().enumerate() {
            if matches!(action, SyncAction::Skip { .. })
                || preview_file_error(&plan, action).is_some()
            {
                continue;
            }
            progress(
                "scanning",
                idx as u32 + 1,
                total_actions,
                Some(action.path()),
                Some("Verifying planned files"),
            );
            match validate_action_precondition_in_phase(
                action,
                left_root,
                right_root,
                &precondition_index,
                PreconditionPhase::BeforeExecution,
                &mut initial_validation_budget,
            ) {
                Ok(()) => {}
                Err(error) => {
                    if matches!(error, PreconditionError::Cancelled) {
                        return finish_cancelled(db, report, emit, 0, 0, None);
                    }
                    return Err(format!("Preview needs refreshing: {error}"));
                }
            }
        }
    }

    if plan.actions.iter().any(|action| matches!(action, SyncAction::Conflict { .. })) {
        return Err(
            "Cannot run sync: unresolved conflicts remain. Resolve every conflict and try again."
                .into(),
        );
    }

    let total =
        plan.actions.iter().filter(|a| !matches!(a, SyncAction::Skip { .. })).count() as u32;

    progress("running", 0, total, None, Some("Applying sync actions"));

    for action in &plan.actions {
        if cancel.load(Ordering::Relaxed) {
            flush_run_items(db, &mut run_items)?;
            return finish_cancelled(db, report, emit, 0, total, None);
        }
        if let SyncAction::Skip { path, reason } = action {
            run_items.push(RunItem {
                id: Uuid::new_v4().to_string(),
                run_id: run_id.to_string(),
                path: path.clone(),
                action: "skip".into(),
                status: "skipped".into(),
                message: Some(reason.clone()),
                bytes: None,
            });
            if run_items.len() >= RUN_ITEM_BATCH_SIZE {
                flush_run_items(db, &mut run_items)?;
            }
        }
    }

    let mut stopped_on_error = false;
    let mut last_executed_path = None;
    let mut last_current = 0;
    let mut last_root_check = std::time::Instant::now();
    let mut failed_dir_renames_left: Vec<String> = Vec::new();
    let mut failed_dir_renames_right: Vec<String> = Vec::new();
    let mut action_validation_budget = ValidationBudget {
        cancel: Some(cancel),
        verify_content_hash: is_reviewed,
        verify_readable_only: false,
    };
    for (index, action) in
        plan.actions.iter().filter(|a| !matches!(a, SyncAction::Skip { .. })).enumerate()
    {
        if cancel.load(Ordering::Relaxed) {
            flush_run_items(db, &mut run_items)?;
            return finish_cancelled(
                db,
                report,
                emit,
                index as u32,
                total,
                last_executed_path.map(str::to_owned),
            );
        }

        let is_high_risk_action = matches!(
            action,
            SyncAction::DeleteLeft { .. }
                | SyncAction::DeleteRight { .. }
                | SyncAction::RenameLeft { .. }
                | SyncAction::RenameRight { .. }
        );
        if index == 0
            || is_high_risk_action
            || index.is_multiple_of(256)
            || last_root_check.elapsed() >= std::time::Duration::from_millis(500)
        {
            match fs_identity::pair_root_keys(left_root, right_root) {
                Ok(current_keys) if current_keys == root_keys => {
                    last_root_check = std::time::Instant::now();
                }
                Ok(_) => {
                    flush_run_items(db, &mut run_items)?;
                    return Err(if is_reviewed {
                        "Preview needs refreshing: sync roots changed during execution".into()
                    } else {
                        "Sync roots changed during execution".into()
                    });
                }
                Err(e) => {
                    flush_run_items(db, &mut run_items)?;
                    return Err(if is_reviewed {
                        format!("Preview needs refreshing: {e}")
                    } else {
                        e
                    });
                }
            }
        }
        let current = index as u32 + 1;
        last_current = current;
        let path = action.path();
        progress("running", current, total, Some(path), None);

        let item_id = Uuid::new_v4().to_string();
        let kind = action.kind();
        last_executed_path = Some(path);
        let under_failed_dir_rename = {
            let under_prefix = |prefixes: &[String]| {
                prefixes.iter().any(|p| {
                    path.len() > p.len()
                        && path.starts_with(p.as_str())
                        && path.as_bytes()[p.len()] == b'/'
                })
            };
            match action {
                SyncAction::CopyRightToLeft { .. }
                | SyncAction::DeleteLeft { .. }
                | SyncAction::CreateDirLeft { .. }
                | SyncAction::RenameLeft { .. } => under_prefix(&failed_dir_renames_left),
                SyncAction::CopyLeftToRight { .. }
                | SyncAction::DeleteRight { .. }
                | SyncAction::CreateDirRight { .. }
                | SyncAction::RenameRight { .. } => under_prefix(&failed_dir_renames_right),
                _ => false,
            }
        };
        let result = if under_failed_dir_rename {
            Err("skipped because parent folder rename failed".into())
        } else if let Some(error) = preview_file_error(&plan, action) {
            Err(error.to_owned())
        } else {
            let precondition = validate_action_precondition_in_phase(
                action,
                left_root,
                right_root,
                &precondition_index,
                PreconditionPhase::AtExecution,
                &mut action_validation_budget,
            );
            match precondition {
                Ok(()) => execute_action(
                    action,
                    left_root,
                    right_root,
                    verify_hashes,
                    use_recycle_bin,
                    cancel,
                ),
                Err(error) => {
                    if matches!(error, PreconditionError::Cancelled) {
                        flush_run_items(db, &mut run_items)?;
                        return finish_cancelled(
                            db,
                            report,
                            emit,
                            index as u32,
                            total,
                            last_executed_path.map(str::to_owned),
                        );
                    }
                    if is_reviewed {
                        flush_run_items(db, &mut run_items)?;
                        return Err(format!("Preview needs refreshing: {error}"));
                    }
                    Err(format_fresh_precondition_error(&error))
                }
            }
        };
        if result.is_err() {
            match action {
                SyncAction::RenameLeft { path: to, .. }
                    if precondition_index.left.get(to.as_str()).is_some_and(|e| e.is_dir) =>
                {
                    failed_dir_renames_left.push(to.clone());
                }
                SyncAction::RenameRight { path: to, .. }
                    if precondition_index.right.get(to.as_str()).is_some_and(|e| e.is_dir) =>
                {
                    failed_dir_renames_right.push(to.clone());
                }
                _ => {}
            }
        }

        match result {
            Ok(stats) => {
                report.files_copied += stats.copied;
                report.files_deleted += stats.deleted;
                report.bytes_transferred += stats.bytes;
                let item_message = match action {
                    SyncAction::RenameLeft { from, .. } | SyncAction::RenameRight { from, .. } => {
                        Some(format!("Renamed from {from}"))
                    }
                    _ => None,
                };
                let run_item = RunItem {
                    id: item_id,
                    run_id: run_id.to_string(),
                    path: path.to_string(),
                    action: kind.to_string(),
                    status: "completed".into(),
                    message: item_message,
                    bytes: if stats.bytes > 0 { Some(stats.bytes) } else { None },
                };
                run_items.push(run_item);
                #[cfg(test)]
                MAX_RUN_ITEM_BUFFER.fetch_max(run_items.len(), Ordering::Relaxed);
                if run_items.len() >= RUN_ITEM_BATCH_SIZE {
                    flush_run_items(db, &mut run_items)?;
                }
            }
            Err(e) => {
                if e == "copy verification cancelled" {
                    flush_run_items(db, &mut run_items)?;
                    return finish_cancelled(
                        db,
                        report,
                        emit,
                        index as u32,
                        total,
                        last_executed_path.map(str::to_owned),
                    );
                }
                let msg = e.to_string();
                push_report_error(&mut report.errors, format!("{path}: {msg}"));
                let is_conflict = matches!(action, SyncAction::Conflict { .. });
                let run_item = RunItem {
                    id: item_id,
                    run_id: run_id.to_string(),
                    path: path.to_string(),
                    action: kind.to_string(),
                    status: if is_conflict { "skipped".into() } else { "failed".into() },
                    message: Some(msg),
                    bytes: None,
                };
                run_items.push(run_item);
                #[cfg(test)]
                MAX_RUN_ITEM_BUFFER.fetch_max(run_items.len(), Ordering::Relaxed);
                if run_items.len() >= RUN_ITEM_BATCH_SIZE {
                    flush_run_items(db, &mut run_items)?;
                }
                if !is_conflict && stop_on_error {
                    stopped_on_error = true;
                    break;
                }
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        flush_run_items(db, &mut run_items)?;
        return finish_cancelled(
            db,
            report,
            emit,
            last_current,
            total,
            last_executed_path.map(str::to_owned),
        );
    }

    flush_run_items(db, &mut run_items)?;

    let can_advance_snapshot = report.errors.is_empty()
        && !plan.actions.iter().any(|action| matches!(action, SyncAction::Skip { .. }));
    let mut verified_entries = None;
    if can_advance_snapshot {
        progress("scanning", total, total, None, Some("Capturing snapshot"));
        let snapshot_result =
            verify_post_run_baseline(pair, left_root, right_root, &root_keys, cancel);
        if cancel.load(Ordering::Relaxed) {
            return finish_cancelled(
                db,
                report,
                emit,
                last_current,
                total,
                last_executed_path.map(str::to_owned),
            );
        }
        verified_entries = snapshot_result?;
    }

    let mut terminal = report.clone();
    terminal.status = if stopped_on_error {
        RunStatus::Failed
    } else if report.errors.is_empty() {
        RunStatus::Completed
    } else {
        RunStatus::CompletedWithErrors
    };
    terminal.finished_at = Some(crate::now_millis());
    if cancel.load(Ordering::Relaxed) {
        return finish_cancelled(
            db,
            report,
            emit,
            last_current,
            total,
            last_executed_path.map(str::to_owned),
        );
    }
    if let (Some(entries), Some(generation)) =
        (verified_entries.as_deref(), baseline.generation.as_deref())
    {
        if fs_identity::pair_root_keys(left_root, right_root)? != root_keys {
            return Err("Post-run roots changed; baseline retained".into());
        }
        if !db
            .save_sync_baseline_and_run(
                pair,
                &root_keys,
                generation,
                baseline.baseline.as_ref().map(|b| b.revision.as_str()),
                entries,
                &terminal,
            )
            .map_err(|e| e.to_string())?
        {
            return Err("Post-run baseline changed; baseline retained".into());
        }
    } else {
        db.save_run(&terminal).map_err(|e| e.to_string())?;
    }
    *report = terminal;
    let final_path = last_executed_path.map(str::to_owned);

    emit(ProgressEvent::Owned(SyncProgress {
        run_id: run_id.to_string(),
        pair_id: pair.id.clone(),
        phase: match report.status {
            RunStatus::Completed => "completed",
            RunStatus::CompletedWithErrors => "completedWithErrors",
            _ => "failed",
        }
        .into(),
        current: last_current,
        total,
        path: final_path,
        message: None,
        report: Some(report.clone()),
    }));

    Ok(report.clone())
}

fn finish_failed<F>(
    db: &dyn DatabaseHandle,
    report: &mut RunReport,
    emit: &mut F,
    error: &str,
) -> Result<(), String>
where
    F: FnMut(ProgressEvent<'_>),
{
    if !report.errors.iter().any(|e| e == error) {
        // Always record fatal run errors even if per-item errors reached MAX_REPORT_ERRORS.
        report.errors.push(error.to_string());
    }
    report.status = RunStatus::Failed;
    report.finished_at = Some(crate::now_millis());
    db.save_run(report).map_err(|e| e.to_string())?;
    emit(ProgressEvent::Owned(SyncProgress {
        run_id: report.run_id.clone(),
        pair_id: report.pair_id.clone(),
        phase: "failed".into(),
        current: 0,
        total: 0,
        path: None,
        message: Some(error.to_string()),
        report: Some(report.clone()),
    }));
    Ok(())
}

fn finish_cancelled<F>(
    db: &dyn DatabaseHandle,
    report: &mut RunReport,
    emit: &mut F,
    current: u32,
    total: u32,
    path: Option<String>,
) -> Result<RunReport, String>
where
    F: FnMut(ProgressEvent<'_>),
{
    report.status = RunStatus::Cancelled;
    report.finished_at = Some(crate::now_millis());
    db.save_run(report).map_err(|e| e.to_string())?;
    emit(ProgressEvent::Owned(SyncProgress {
        run_id: report.run_id.clone(),
        pair_id: report.pair_id.clone(),
        phase: "cancelled".into(),
        current,
        total,
        path,
        message: Some("Run cancelled".into()),
        report: Some(report.clone()),
    }));
    Ok(report.clone())
}

#[cfg(test)]
#[path = "../engine_tests/mod.rs"]
mod tests;
