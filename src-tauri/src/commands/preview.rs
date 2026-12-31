use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use tauri::State;

use crate::diff::{build_sync_plan, DiffOptions};
use crate::models::{
    FileEntry, FolderPair, PreviewActionPage, PreviewSummary, SyncAction, SyncBaseline, SyncPlan,
};
use crate::path_normalization;
use crate::persistence::DatabaseHandle;
use crate::scanner::{
    apply_renames_to_path, assert_destructive_scan_allowed, reconcile_name_mapping_cancellable,
    rename_pairs_for_side, scan_directory_observed, CaseRenameSide, ScanIntegrity,
};
use crate::state::{
    canonical_job_roots, AppState, HeavyJobKind, HeavyJobPermit, WorkCoordinator, WorkRequest,
    PREVIEW_PAGE_MAX,
};

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn config_fingerprint(pair: &FolderPair) -> String {
    let encoded = serde_json::to_vec(pair).unwrap_or_default();
    blake3::hash(&encoded).to_hex().to_string()
}

fn preview_summary(
    plan: &SyncPlan,
    plan_id: String,
    fingerprint: String,
    created_at: i64,
) -> PreviewSummary {
    let mut action_counts = std::collections::HashMap::new();
    let mut conflict_count = 0;
    for action in &plan.actions {
        let kind = crate::engine::action_kind(action).to_string();
        *action_counts.entry(kind).or_insert(0) += 1;
        if matches!(action, SyncAction::Conflict { .. }) {
            conflict_count += 1;
        }
    }
    let first_page = plan.actions.iter().take(PREVIEW_PAGE_MAX).cloned().collect();
    PreviewSummary {
        plan_id,
        pair_id: plan.pair_id.clone(),
        config_fingerprint: fingerprint,
        created_at,
        action_counts,
        action_count: plan.actions.len() as u32,
        conflict_count,
        next_cursor: (plan.actions.len() > PREVIEW_PAGE_MAX).then_some(PREVIEW_PAGE_MAX),
        first_page,
        scanned_left: plan.scanned_left,
        scanned_right: plan.scanned_right,
        scan_skipped_left: plan.scan_skipped_left,
        scan_skipped_right: plan.scan_skipped_right,
        scan_warnings: plan.scan_warnings.clone(),
        requires_attention: plan.requires_attention,
    }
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
/// `snapshot_entries` must be loaded under a short DB lock before calling this function.
#[cfg(test)]
pub(crate) fn preview_pair_impl(
    pair: &FolderPair,
    snapshot_entries: Option<&SyncBaseline>,
    cancel: &Arc<AtomicBool>,
) -> Result<SyncPlan, String> {
    build_preview(pair, snapshot_entries, cancel).map(|(plan, _, _)| plan)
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
    snapshot_entries: Option<&SyncBaseline>,
    cancel: &AtomicBool,
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, snapshot_entries, cancel, true, &mut |_, _, _| {})
}

/// `on_scan` receives `(phase, count, latest path)` through every phase of the
/// preview — walking, comparing, and hashing — so a long pass never looks frozen.
pub(crate) fn build_preview_observed(
    pair: &FolderPair,
    snapshot_entries: Option<&SyncBaseline>,
    cancel: &AtomicBool,
    on_scan: &mut dyn FnMut(&str, u64, &str),
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, snapshot_entries, cancel, true, on_scan)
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
    snapshot_entries: Option<&SyncBaseline>,
    cancel: &AtomicBool,
    populate_action_hashes: bool,
    on_scan: &mut dyn FnMut(&str, u64, &str),
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    if pair.id.is_empty() {
        return Err("pair id required for preview".into());
    }

    let left_path = path_normalization::to_long_path(&pair.left_path);
    let right_path = path_normalization::to_long_path(&pair.right_path);
    path_normalization::validate_pair_roots(Path::new(&left_path), Path::new(&right_path))?;

    let left_root = Path::new(&left_path);
    let right_root = Path::new(&right_path);
    let (left_res, right_res) =
        scan_pair_observed(left_root, right_root, &pair.filters, cancel, on_scan);
    let mut left_scan = left_res.map_err(|e| format!("scan left failed: {e}"))?;
    let mut right_scan = right_res.map_err(|e| format!("scan right failed: {e}"))?;

    assert_destructive_scan_allowed(pair.mode, &left_scan, &right_scan)?;
    on_scan("reconciling", 0, "");
    let reconciled = reconcile_name_mapping_cancellable(
        Path::new(&left_path),
        Path::new(&right_path),
        &left_scan.entries,
        &right_scan.entries,
        pair.mode,
        pair.conflict_policy,
        &pair.filters,
        snapshot_entries,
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
        snapshot_entries,
        scan,
        DiffOptions {
            left_root: Some(Path::new(&left_path).to_path_buf()),
            right_root: Some(Path::new(&right_path).to_path_buf()),
            left_disk_paths: Some(&reconciled.left_disk_paths),
            right_disk_paths: Some(&reconciled.right_disk_paths),
            left_renames: (!left_renames_planned.is_empty())
                .then_some(left_renames_planned.as_slice()),
            right_renames: (!right_renames_planned.is_empty())
                .then_some(right_renames_planned.as_slice()),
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
        let left_renames = rename_pairs_for_side(&plan.actions, true);
        let right_renames = rename_pairs_for_side(&plan.actions, false);
        let mut preview_hash_files = 0;
        populate_preview_hashes_for_actions(
            &mut left_scan.entries,
            Path::new(&left_path),
            &plan.actions,
            &left_renames,
            &mut preview_hash_files,
            cancel,
            pair.continue_on_error.then_some(&mut plan.preview_file_errors),
            &mut |files, path| on_scan("hashing left", files, path),
        )?;

        populate_preview_hashes_for_actions(
            &mut right_scan.entries,
            Path::new(&right_path),
            &plan.actions,
            &right_renames,
            &mut preview_hash_files,
            cancel,
            pair.continue_on_error.then_some(&mut plan.preview_file_errors),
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

#[allow(clippy::too_many_arguments)]
fn populate_preview_hashes_for_actions(
    entries: &mut [FileEntry],
    root: &Path,
    actions: &[SyncAction],
    renames: &[(String, String)],
    hashed_files: &mut usize,
    cancel: &AtomicBool,
    mut file_errors: Option<&mut BTreeMap<String, String>>,
    on_hash: &mut dyn FnMut(u64, &str),
) -> Result<(), String> {
    let mut paths = HashSet::new();
    let mut deleted_directories = HashSet::new();
    for action in actions {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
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
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        let projected = if renames.is_empty() {
            std::borrow::Cow::Borrowed(entry.relative_path.as_str())
        } else {
            std::borrow::Cow::Owned(apply_renames_to_path(&entry.relative_path, renames))
        };
        let under_deleted_directory = !deleted_directories.is_empty()
            && projected
                .split('/')
                .scan(String::new(), |prefix, part| {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    Some(deleted_directories.contains(prefix.as_str()))
                })
                .any(|is_match| is_match);
        let is_selected = paths.contains(projected.as_ref()) || under_deleted_directory;
        if !is_selected || entry.is_dir || entry.size == 0 || entry.hash.is_some() {
            continue;
        }
        *hashed_files += 1;
        // Hashing is the slowest phase of a preview; without this check a cancel
        // during it would be ignored until every selected file had been read.
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        on_hash(*hashed_files as u64, &entry.relative_path);
        let path = crate::engine::join_relative(root, &entry.relative_path);
        match crate::hashing::hash_file_with_progress(&path, |_, _| {
            !cancel.load(std::sync::atomic::Ordering::Relaxed)
        }) {
            Ok(hash) => entry.hash = Some(hash),
            Err(error) => {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return Err("scan cancelled".into());
                }
                let message = format!("content hash failed at {}: {error}", entry.relative_path);
                match file_errors.as_deref_mut() {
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

/// Scan heartbeat so the UI can show a long walk is alive.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewScanProgressPayload {
    pub pair_id: String,
    pub side: String,
    pub entries: u64,
    pub path: String,
}

/// Throttles scan heartbeats crossing the Tauri bridge.
const SCAN_EVENT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(150);

#[tauri::command]
pub async fn preview_pair(
    pair: FolderPair,
    app: tauri::AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PreviewSummary, String> {
    if pair.id.is_empty() {
        return Err("pair id required for preview".into());
    }

    let work_coordinator = Arc::clone(&state.work_coordinator);
    let app_state = Arc::clone(&state);
    let db = Arc::clone(&state.db);
    let cancel = register_preview_cancel(&state, &pair.id)?;
    let cancel_pair_id = pair.id.clone();
    let cancel_state = Arc::clone(&state);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let roots = canonical_job_roots(&[&pair.left_path, &pair.right_path]);
        let _permit = admit_preview(&work_coordinator, roots, &cancel)?;
        let left_long = path_normalization::to_long_path(&pair.left_path);
        let right_long = path_normalization::to_long_path(&pair.right_path);
        let root_keys =
            path_normalization::pair_root_keys(Path::new(&left_long), Path::new(&right_long))?;
        let baseline = db.load_sync_baseline(&pair, &root_keys).map_err(|e| e.to_string())?;
        let progress_pair_id = pair.id.clone();
        let mut last_event: Option<(String, std::time::Instant)> = None;
        let mut reporter = |side: &str, entries: u64, path: &str| {
            let now = std::time::Instant::now();
            // Always let a phase change through, otherwise the UI can sit on
            // a stale phase for as long as the throttle window.
            let phase_changed = last_event.as_ref().is_none_or(|(prev_side, _)| prev_side != side);
            if !phase_changed
                && last_event
                    .as_ref()
                    .is_some_and(|(_, at)| now.duration_since(*at) < SCAN_EVENT_INTERVAL)
            {
                return;
            }
            last_event = Some((side.to_string(), now));
            let _ = crate::run_coordinator::emit_event(
                &app,
                "preview://scan-progress",
                &PreviewScanProgressPayload {
                    pair_id: progress_pair_id.clone(),
                    side: side.to_string(),
                    entries,
                    path: path.to_string(),
                },
            );
        };
        let (plan, left_preconditions, right_preconditions) =
            build_preview_observed(&pair, baseline.baseline.as_ref(), &cancel, &mut reporter)?;
        let created_at = now_millis();
        let fingerprint = config_fingerprint(&pair);
        let mut summary = preview_summary(&plan, String::new(), fingerprint.clone(), created_at);
        let mut previews = app_state.preview_plans.lock().map_err(|e| e.to_string())?;
        let plan_id = previews.insert(
            pair.id.clone(),
            fingerprint.clone(),
            crate::engine::PreparedPlan {
                plan,
                preconditions: crate::engine::PlanPreconditions {
                    left: left_preconditions,
                    right: right_preconditions,
                },
                root_keys,
                baseline_generation: baseline.generation,
                baseline_revision: baseline.baseline.map(|b| b.revision),
            },
            created_at,
        )?;
        summary.plan_id = plan_id;
        Ok(summary)
    })
    .await
    .map_err(|e| format!("preview task failed: {e}"));

    clear_preview_cancel(&cancel_state, &cancel_pair_id);
    result?
}

/// Reserves the cancel slot for a pair's preview; one preview per pair at a time.
fn register_preview_cancel(
    state: &Arc<AppState>,
    pair_id: &str,
) -> Result<Arc<AtomicBool>, String> {
    let mut cancels = state.preview_cancels.lock().map_err(|e| e.to_string())?;
    if cancels.contains_key(pair_id) {
        return Err(format!("preview already in progress for pair {pair_id}"));
    }
    let cancel = Arc::new(AtomicBool::new(false));
    cancels.insert(pair_id.to_string(), Arc::clone(&cancel));
    Ok(cancel)
}

fn clear_preview_cancel(state: &Arc<AppState>, pair_id: &str) {
    if let Ok(mut cancels) = state.preview_cancels.lock() {
        cancels.remove(pair_id);
    }
}

/// Stops an in-progress preview scan for `pair_id`.
#[tauri::command]
pub fn cancel_preview(pair_id: String, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let cancels = state.preview_cancels.lock().map_err(|e| e.to_string())?;
    let Some(flag) = cancels.get(&pair_id) else {
        return Err(format!("no preview in progress for pair {pair_id}"));
    };
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    state.work_coordinator.notify_cancel();
    Ok(())
}

#[tauri::command]
pub fn get_preview_actions(
    plan_id: String,
    pair: FolderPair,
    cursor: Option<usize>,
    limit: Option<usize>,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<PreviewActionPage, String> {
    let limit = limit.unwrap_or(PREVIEW_PAGE_MAX).min(PREVIEW_PAGE_MAX);
    let fingerprint = config_fingerprint(&pair);
    state.preview_plans.lock().map_err(|e| e.to_string())?.get_page(
        &plan_id,
        &pair.id,
        &fingerprint,
        cursor.unwrap_or(0),
        limit,
        now_millis(),
    )
}

#[tauri::command]
pub fn get_preview_conflicts(
    plan_id: String,
    pair: FolderPair,
    cursor: Option<usize>,
    limit: Option<usize>,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<PreviewActionPage, String> {
    let fingerprint = config_fingerprint(&pair);
    state.preview_plans.lock().map_err(|e| e.to_string())?.get_conflicts_page(
        &plan_id,
        &pair.id,
        &fingerprint,
        cursor.unwrap_or(0),
        limit.unwrap_or(PREVIEW_PAGE_MAX),
        now_millis(),
    )
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
