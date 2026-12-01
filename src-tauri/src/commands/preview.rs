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
    assert_destructive_scan_allowed, scan_directory_observed, validate_name_mapping_cancellable,
    ScanIntegrity,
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
) -> Result<HeavyJobPermit, String> {
    coordinator.acquire_manual(WorkRequest::new(roots, false, HeavyJobKind::Preview))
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

/// Reports `(phase, count, latest path)` throughout a preview.
pub(crate) type ScanReporter = Arc<dyn Fn(&str, u64, &str) + Send + Sync>;

fn silent_reporter() -> ScanReporter {
    Arc::new(|_, _, _| {})
}

pub(crate) fn build_preview(
    pair: &FolderPair,
    snapshot_entries: Option<&SyncBaseline>,
    cancel: &Arc<AtomicBool>,
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, snapshot_entries, cancel, &silent_reporter())
}

/// `on_scan` receives `(phase, count, latest path)` through every phase of the
/// preview — walking, comparing, and hashing — so a long pass never looks frozen.
pub(crate) fn build_preview_observed(
    pair: &FolderPair,
    snapshot_entries: Option<&SyncBaseline>,
    cancel: &Arc<AtomicBool>,
    on_scan: &ScanReporter,
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, snapshot_entries, cancel, on_scan)
}

pub(crate) fn build_fresh_plan(
    pair: &FolderPair,
    baseline: Option<&SyncBaseline>,
    cancel: &AtomicBool,
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    build_preview_inner(pair, baseline, cancel, &silent_reporter())
}

fn build_preview_inner(
    pair: &FolderPair,
    snapshot_entries: Option<&SyncBaseline>,
    cancel: &AtomicBool,
    on_scan: &ScanReporter,
) -> Result<(SyncPlan, Vec<FileEntry>, Vec<FileEntry>), String> {
    if pair.id.is_empty() {
        return Err("pair id required for preview".into());
    }

    let left_path = path_normalization::to_long_path(&pair.left_path);
    let right_path = path_normalization::to_long_path(&pair.right_path);
    path_normalization::validate_pair_roots(Path::new(&left_path), Path::new(&right_path))?;

    let left_root = Path::new(&left_path);
    let right_root = Path::new(&right_path);
    #[cfg(test)]
    let counting = crate::scanner::is_counting_scans();
    let (left_res, right_res) = std::thread::scope(|s| {
        let on_left = Arc::clone(on_scan);
        let left_handle = s.spawn(move || {
            let run = || {
                scan_directory_observed(left_root, &pair.filters, cancel, &mut |entries, path| {
                    on_left("left", entries, path)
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
        let right_res =
            scan_directory_observed(right_root, &pair.filters, cancel, &mut |entries, path| {
                on_scan("right", entries, path)
            });
        let left_res = left_handle.join().unwrap_or_else(|_| {
            Err(crate::scanner::ScanError::Io(std::io::Error::other("scan left panicked")))
        });
        (left_res, right_res)
    });
    let mut left_scan = left_res.map_err(|e| format!("scan left failed: {e}"))?;
    let mut right_scan = right_res.map_err(|e| format!("scan right failed: {e}"))?;

    assert_destructive_scan_allowed(pair.mode, &left_scan, &right_scan)?;
    validate_name_mapping_cancellable(
        Path::new(&left_path),
        Path::new(&right_path),
        &left_scan.entries,
        &right_scan.entries,
        cancel,
    )?;

    let scan = ScanIntegrity::from_sides(&left_scan, &right_scan);

    let mut plan = build_sync_plan(
        &pair.id,
        pair.mode,
        pair.conflict_policy,
        &left_scan.entries,
        &right_scan.entries,
        snapshot_entries,
        scan,
        DiffOptions {
            left_root: Some(Path::new(&left_path).to_path_buf()),
            right_root: Some(Path::new(&right_path).to_path_buf()),
            cancel: Some(cancel),
            hash_progress: Some({
                let reporter = Arc::clone(on_scan);
                Arc::new(move |files, path: &str| reporter("comparing", files, path))
            }),
            ..DiffOptions::default()
        },
    );
    // Planning reads file contents; bail out before reporting a degraded plan.
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err("scan cancelled".into());
    }
    if plan.requires_attention
        && matches!(pair.mode, crate::models::SyncMode::Echo | crate::models::SyncMode::Synchronize)
    {
        return Err("Preview requires attention: a content hash could not be read safely. Fix access and preview again.".into());
    }
    let mut preview_hash_files = 0;
    populate_preview_hashes_for_actions(
        &mut left_scan.entries,
        Path::new(&left_path),
        &plan.actions,
        &mut preview_hash_files,
        cancel,
        pair.continue_on_error.then_some(&mut plan.preview_file_errors),
        &mut |files, path| on_scan("hashing left", files, path),
    )?;

    populate_preview_hashes_for_actions(
        &mut right_scan.entries,
        Path::new(&right_path),
        &plan.actions,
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
    Ok((plan, left_scan.entries, right_scan.entries))
}

#[allow(clippy::too_many_arguments)]
fn populate_preview_hashes_for_actions(
    entries: &mut [FileEntry],
    root: &Path,
    actions: &[SyncAction],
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
        let under_deleted_directory = !deleted_directories.is_empty()
            && entry
                .relative_path
                .split('/')
                .scan(String::new(), |prefix, part| {
                    if !prefix.is_empty() {
                        prefix.push('/');
                    }
                    prefix.push_str(part);
                    Some(deleted_directories.contains(prefix.as_str()))
                })
                .any(|is_match| is_match);
        let is_selected = paths.contains(entry.relative_path.as_str()) || under_deleted_directory;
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
        let path = root.join(entry.relative_path.replace('/', std::path::MAIN_SEPARATOR_STR));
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
                        file_errors.insert(entry.relative_path.clone(), message);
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
    let roots = canonical_job_roots(&[&pair.left_path, &pair.right_path]);
    let cancel = register_preview_cancel(&state, &pair.id)?;
    let cancel_pair_id = pair.id.clone();
    let cancel_state = Arc::clone(&state);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _permit = admit_preview(&work_coordinator, roots)?;
        let root_keys = path_normalization::pair_root_keys(
            Path::new(&pair.left_path),
            Path::new(&pair.right_path),
        )?;
        let baseline = db.load_sync_baseline(&pair, &root_keys).map_err(|e| e.to_string())?;
        let progress_pair_id = pair.id.clone();
        let last_event = std::sync::Mutex::new(None::<std::time::Instant>);
        let reporter: ScanReporter = Arc::new(move |side: &str, entries, path: &str| {
            {
                let Ok(mut last) = last_event.lock() else {
                    return;
                };
                let now = std::time::Instant::now();
                // Always let a phase change through, otherwise the UI can sit on
                // a stale phase for as long as the throttle window.
                let phase_changed = last.is_none();
                if !phase_changed
                    && last.is_some_and(|at| now.duration_since(at) < SCAN_EVENT_INTERVAL)
                {
                    return;
                }
                *last = Some(now);
            }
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
        });
        let (plan, left_preconditions, right_preconditions) =
            build_preview_observed(&pair, baseline.baseline.as_ref(), &cancel, &reporter)?;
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
mod tests {
    use crate::models::{ConflictPolicy, FileEntry, Filters, FolderPair, Snapshot, SyncMode};
    use crate::persistence::{new_pair_id, Database};
    use std::fs;
    use tempfile::TempDir;

    fn save_echo_pair(
        db: &Database,
        id: &str,
        left_dir: &std::path::Path,
        right_dir: &std::path::Path,
    ) {
        db.save_pair(&FolderPair {
            id: id.to_string(),
            name: "Test".into(),
            left_path: left_dir.to_string_lossy().into_owned(),
            right_path: right_dir.to_string_lossy().into_owned(),
            mode: SyncMode::Echo,
            filters: Filters::default(),
            conflict_policy: ConflictPolicy::NewerWins,
            enabled: true,
            continue_on_error: true,
            watch_enabled: false,
            schedule_enabled: false,
            schedule_cron: None,
            created_at: 1,
            updated_at: 2,
        })
        .expect("save");
    }

    fn preview_with_db(
        db: &Database,
        pair: &FolderPair,
    ) -> Result<crate::models::SyncPlan, String> {
        let keys = crate::path_normalization::pair_root_keys(
            std::path::Path::new(&pair.left_path),
            std::path::Path::new(&pair.right_path),
        )?;
        let baseline = crate::persistence::DatabaseHandle::load_sync_baseline(db, pair, &keys)
            .map_err(|e| e.to_string())?;
        super::preview_pair_impl(
            pair,
            baseline.baseline.as_ref(),
            &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
    }

    #[test]
    fn preview_pair_impl_echo_plan_from_temp_folders() {
        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");

        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).expect("mkdir left");
        fs::create_dir_all(&right_dir).expect("mkdir right");
        fs::write(left_dir.join("keep.txt"), "a").expect("write");
        fs::write(left_dir.join("sync.txt"), "b").expect("write");
        fs::write(right_dir.join("keep.txt"), "a").expect("write");
        fs::write(right_dir.join("remove.txt"), "gone").expect("write");

        let id = new_pair_id();
        save_echo_pair(&db, &id, &left_dir, &right_dir);
        let pair = db.get_pair(&id).expect("get").expect("pair");

        let plan = preview_with_db(&db, &pair).expect("preview");
        assert!(plan.actions.iter().any(|a| {
            matches!(
                a,
                crate::models::SyncAction::CopyLeftToRight { path }
                    if path == "sync.txt"
            )
        }));
        assert!(plan.actions.iter().any(|a| {
            matches!(
                a,
                crate::models::SyncAction::DeleteRight { path }
                    if path == "remove.txt"
            )
        }));
    }

    /// A cancel raised after the walk (during planning/hashing) must still stop
    /// the preview — that phase reads file contents and used to run to completion.
    #[test]
    fn preview_stops_when_cancelled_before_planning() {
        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");

        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).expect("mkdir left");
        fs::create_dir_all(&right_dir).expect("mkdir right");
        fs::write(left_dir.join("a.txt"), "a").expect("write");
        fs::write(right_dir.join("b.txt"), "b").expect("write");

        let id = new_pair_id();
        save_echo_pair(&db, &id, &left_dir, &right_dir);
        let pair = db.get_pair(&id).expect("get").expect("pair");

        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let error = super::preview_pair_impl(&pair, None, &cancel).expect_err("cancelled");

        assert!(error.contains("cancelled"), "unexpected error: {error}");
    }

    #[test]
    #[cfg(windows)]
    fn continue_on_error_skips_files_locked_during_preview() {
        run_preview_with_locked_file(true);
    }

    #[test]
    #[cfg(windows)]
    fn continue_on_error_skips_files_locked_after_preview() {
        run_preview_with_locked_file(false);
    }

    #[cfg(windows)]
    fn run_preview_with_locked_file(lock_before_preview: bool) {
        use crate::engine::{run_pair_impl, PlanPreconditions, RunOptions};
        use crate::models::RunStatus;
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::{atomic::AtomicBool, Arc};

        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");
        let left = data_dir.path().join("left");
        let right = data_dir.path().join("right");
        fs::create_dir_all(&left).expect("mkdir left");
        fs::create_dir_all(&right).expect("mkdir right");
        fs::write(left.join("locked.txt"), "locked").expect("write");
        fs::write(left.join("ok.txt"), "ok").expect("write");
        let lock_file = || {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(left.join("locked.txt"))
                .expect("hold exclusive file handle")
        };
        let lock = lock_before_preview.then(lock_file);
        save_echo_pair(&db, "preview-lock", &left, &right);
        let pair = db.get_pair("preview-lock").expect("load pair").expect("pair");
        let cancel = Arc::new(AtomicBool::new(false));

        let (plan, left_preconditions, right_preconditions) =
            super::build_preview(&pair, None, &cancel).expect("preview with locked file");
        assert_eq!(plan.preview_file_errors.contains_key("locked.txt"), lock_before_preview);
        assert!(!plan.requires_attention);
        drop(lock);
        let lock = (!lock_before_preview).then(lock_file);

        let root_keys = crate::path_normalization::pair_root_keys(&left, &right).unwrap();
        let baseline =
            crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
        let options = RunOptions {
            prepared: Some(crate::engine::PreparedPlan {
                plan,
                preconditions: PlanPreconditions {
                    left: left_preconditions,
                    right: right_preconditions,
                },
                root_keys,
                baseline_generation: baseline.generation,
                baseline_revision: baseline.baseline.map(|b| b.revision),
            }),
            ..RunOptions::default()
        };
        if !lock_before_preview {
            let error = run_pair_impl(&db, &pair, options, &cancel, |_| {})
                .expect_err("lost evidence must reject the preview");
            assert!(error.starts_with("Preview needs refreshing:"));
            assert!(!right.join("ok.txt").exists());
            return;
        }
        let report = run_pair_impl(&db, &pair, options, &cancel, |_| {}).expect("run preview");
        assert_eq!(report.status, RunStatus::CompletedWithErrors);
        assert_eq!(report.files_copied, 1);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].starts_with("locked.txt:"));
        assert!(!right.join("locked.txt").exists());
        assert!(right.join("ok.txt").exists());
        drop(lock);

        let retry = run_pair_impl(&db, &pair, RunOptions::default(), &cancel, |_| {})
            .expect("retry with fresh scan");
        assert_eq!(retry.status, RunStatus::Completed);
        assert!(right.join("locked.txt").exists());
    }

    #[test]
    fn preview_pair_command_delegates_to_impl() {
        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");

        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).expect("mkdir");
        fs::create_dir_all(&right_dir).expect("mkdir");
        fs::write(left_dir.join("only-left.txt"), "x").expect("write");

        let id = new_pair_id();
        save_echo_pair(&db, &id, &left_dir, &right_dir);
        let pair = db.get_pair(&id).expect("get").expect("pair");

        let plan = preview_with_db(&db, &pair).expect("preview");
        assert!(plan.actions.iter().any(|a| {
            matches!(
                a,
                crate::models::SyncAction::CopyLeftToRight { path }
                    if path == "only-left.txt"
            )
        }));
    }

    #[test]
    fn preview_does_not_modify_files() {
        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");

        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).expect("mkdir");
        fs::create_dir_all(&right_dir).expect("mkdir");
        fs::write(left_dir.join("a.txt"), "left").expect("write");
        fs::write(right_dir.join("b.txt"), "right").expect("write");

        let id = new_pair_id();
        db.save_pair(&FolderPair {
            id: id.clone(),
            name: "T".into(),
            left_path: left_dir.to_string_lossy().into_owned(),
            right_path: right_dir.to_string_lossy().into_owned(),
            mode: SyncMode::Echo,
            filters: Filters::default(),
            conflict_policy: ConflictPolicy::Ask,
            enabled: true,
            continue_on_error: true,
            watch_enabled: false,
            schedule_enabled: false,
            schedule_cron: None,
            created_at: 1,
            updated_at: 2,
        })
        .expect("save");

        let pair = db.get_pair(&id).expect("get").expect("pair");
        let _plan = preview_with_db(&db, &pair).expect("preview");

        assert!(right_dir.join("b.txt").exists());
        assert!(!right_dir.join("a.txt").exists());
    }

    #[test]
    fn preview_uses_snapshot_when_present() {
        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");

        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).expect("mkdir");
        fs::create_dir_all(&right_dir).expect("mkdir");
        fs::write(left_dir.join("both.txt"), "new-left").expect("write");
        fs::write(right_dir.join("both.txt"), "new-right").expect("write");

        let id = new_pair_id();
        db.save_pair(&FolderPair {
            id: id.clone(),
            name: "Sync".into(),
            left_path: left_dir.to_string_lossy().into_owned(),
            right_path: right_dir.to_string_lossy().into_owned(),
            mode: SyncMode::Synchronize,
            filters: Filters::default(),
            conflict_policy: ConflictPolicy::Ask,
            enabled: true,
            continue_on_error: true,
            watch_enabled: false,
            schedule_enabled: false,
            schedule_cron: None,
            created_at: 1,
            updated_at: 2,
        })
        .expect("save");

        db.save_snapshot(&Snapshot {
            id: uuid::Uuid::new_v4().to_string(),
            pair_id: id.clone(),
            captured_at: 1,
            entries: vec![FileEntry {
                relative_path: "both.txt".into(),
                size: 1,
                modified_secs: 1,
                modified_nanos: 0,
                is_dir: false,
                hash: None,
                deleted: false,
            }],
        })
        .expect("snapshot");

        let pair = db.get_pair(&id).expect("get").expect("pair");
        let plan = preview_with_db(&db, &pair).expect("preview");
        assert!(plan.actions.iter().any(|a| {
            matches!(
                a,
                crate::models::SyncAction::Conflict { path, .. }
                    if path == "both.txt"
            )
        }));
    }

    #[test]
    fn preview_uses_passed_config_not_persisted_pair() {
        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");

        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).expect("mkdir");
        fs::create_dir_all(&right_dir).expect("mkdir");
        fs::write(left_dir.join("keep.txt"), "a").expect("write");
        fs::write(left_dir.join("skip.tmp"), "tmp").expect("write");

        let id = new_pair_id();
        save_echo_pair(&db, &id, &left_dir, &right_dir);

        let mut draft = db.get_pair(&id).expect("get").expect("pair");
        draft.filters = Filters { include: vec![], exclude: vec!["*.tmp".into()] };

        let plan = preview_with_db(&db, &draft).expect("preview");
        assert!(plan.actions.iter().any(|a| {
            matches!(
                a,
                crate::models::SyncAction::CopyLeftToRight { path }
                    if path == "keep.txt"
            )
        }));
        assert!(!plan.actions.iter().any(|a| {
            matches!(
                a,
                crate::models::SyncAction::CopyLeftToRight { path }
                    if path == "skip.tmp"
            )
        }));

        let persisted =
            preview_with_db(&db, &db.get_pair(&id).expect("get").expect("pair")).expect("preview");
        assert!(persisted.actions.iter().any(|a| {
            matches!(
                a,
                crate::models::SyncAction::CopyLeftToRight { path }
                    if path == "skip.tmp"
            )
        }));
    }

    #[test]
    #[cfg(all(unix, not(target_os = "linux")))]
    fn preview_echo_refuses_when_scan_skips_paths() {
        use std::os::unix::fs::PermissionsExt;

        let data_dir = TempDir::new().expect("tempdir");
        let db = Database::open(&data_dir.path().join("test.db")).expect("db");

        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).expect("mkdir left");
        fs::create_dir_all(&right_dir).expect("mkdir right");
        fs::write(left_dir.join("visible.txt"), "ok").expect("write");
        let secret = left_dir.join("secret.txt");
        fs::write(&secret, "hidden").expect("write");
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).expect("chmod");
        fs::write(right_dir.join("orphan.txt"), "gone").expect("write");

        let id = new_pair_id();
        save_echo_pair(&db, &id, &left_dir, &right_dir);
        let pair = db.get_pair(&id).expect("get").expect("pair");

        let err = preview_with_db(&db, &pair).expect_err("preview must fail");
        assert!(err.contains("Cannot run Echo sync"));
        assert!(err.contains("skipped"));

        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).expect("restore");
    }
    #[test]
    fn selection_does_not_impose_read_budgets() {
        use crate::models::SyncAction;
        use std::sync::atomic::AtomicBool;
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("fixture"), b"x").unwrap();
        // Synthetic sizes exercise the old per-file and aggregate guards without
        // allocating hundreds of MiB. The repeated entries exercise the old file cap.
        let item = FileEntry {
            relative_path: "fixture".into(),
            size: 513 * 1024 * 1024,
            modified_secs: 0,
            modified_nanos: 0,
            is_dir: false,
            hash: None,
            deleted: false,
        };
        let mut entries = vec![item; 10_001];
        let actions = vec![SyncAction::CopyLeftToRight { path: "fixture".into() }];
        let mut count = 0;
        super::populate_preview_hashes_for_actions(
            &mut entries,
            dir.path(),
            &actions,
            &mut count,
            &AtomicBool::new(false),
            None,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(count, 10_001);
        assert!(entries.iter().all(|entry| entry.hash.is_some()));
    }
    #[cfg(windows)]
    fn create_sparse_fixture(path: &std::path::Path, size: u64) {
        use std::ffi::c_void;
        use std::os::windows::io::AsRawHandle;
        #[link(name = "kernel32")]
        extern "system" {
            fn DeviceIoControl(
                device: *mut c_void,
                code: u32,
                input: *const c_void,
                input_len: u32,
                output: *mut c_void,
                output_len: u32,
                returned: *mut u32,
                overlapped: *mut c_void,
            ) -> i32;
        }
        let file = fs::File::create(path).unwrap();
        let mut returned = 0;
        let marked_sparse = unsafe {
            DeviceIoControl(
                file.as_raw_handle(),
                0x0009_00c4,
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(
            marked_sparse,
            0,
            "mark generated fixture sparse: {}",
            std::io::Error::last_os_error()
        );
        file.set_len(size).unwrap();
        drop(file);
    }
    #[test]
    #[cfg(windows)]
    fn preview_accepts_real_sparse_file_over_512_mib() {
        let data = TempDir::new().unwrap();
        let left = data.path().join("left");
        let right = data.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        create_sparse_fixture(&left.join("large.bin"), 512 * 1024 * 1024 + 1);
        let db = Database::open(&data.path().join("test.db")).unwrap();
        save_echo_pair(&db, "large", &left, &right);
        let pair = db.get_pair("large").unwrap().unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (plan, entries, right_entries) = super::build_preview(&pair, None, &cancel).unwrap();
        assert!(plan.actions.iter().any(|a| matches!(a, crate::models::SyncAction::CopyLeftToRight { path } if path == "large.bin")));
        assert_eq!(entries[0].size, 512 * 1024 * 1024 + 1);
        assert!(entries[0].hash.is_some());
        let root_keys = crate::path_normalization::pair_root_keys(&left, &right).unwrap();
        let baseline =
            crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
        let options = crate::engine::RunOptions {
            prepared: Some(crate::engine::PreparedPlan {
                plan,
                preconditions: crate::engine::PlanPreconditions {
                    left: entries,
                    right: right_entries,
                },
                root_keys,
                baseline_generation: baseline.generation,
                baseline_revision: baseline.baseline.map(|value| value.revision),
            }),
            use_recycle_bin: false,
            ..Default::default()
        };
        let report = crate::engine::run_pair_impl(&db, &pair, options, &cancel, |_| {}).unwrap();
        assert_eq!(report.status, crate::models::RunStatus::Completed);
        assert_eq!(report.files_copied, 1);
        assert_eq!(report.bytes_transferred, 512 * 1024 * 1024 + 1);
        assert_eq!(fs::metadata(right.join("large.bin")).unwrap().len(), 512 * 1024 * 1024 + 1);
    }
    #[test]
    fn reviewed_run_rejects_late_target_edit_with_same_size_and_mtime() {
        let data = TempDir::new().unwrap();
        let left = data.path().join("left");
        let right = data.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        fs::write(left.join("file.txt"), b"source").unwrap();
        let target = right.join("file.txt");
        fs::write(&target, b"before").unwrap();
        let set_time = |time| {
            fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(time))
                .unwrap();
        };
        set_time(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000));
        let reviewed_mtime = fs::metadata(&target).unwrap().modified().unwrap();
        let db = Database::open(&data.path().join("test.db")).unwrap();
        save_echo_pair(&db, "late-edit", &left, &right);
        let pair = db.get_pair("late-edit").unwrap().unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (plan, left_entries, right_entries) =
            super::build_preview(&pair, None, &cancel).unwrap();
        let root_keys = crate::path_normalization::pair_root_keys(&left, &right).unwrap();
        let baseline =
            crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
        let options = crate::engine::RunOptions {
            prepared: Some(crate::engine::PreparedPlan {
                plan,
                preconditions: crate::engine::PlanPreconditions {
                    left: left_entries,
                    right: right_entries,
                },
                root_keys,
                baseline_generation: baseline.generation,
                baseline_revision: baseline.baseline.map(|value| value.revision),
            }),
            use_recycle_bin: false,
            ..Default::default()
        };
        let error = crate::engine::run_pair_impl(&db, &pair, options, &cancel, |event| {
            if matches!(event, crate::engine::ProgressEvent::Update(update)
                if update.phase == "running" && update.path == Some("file.txt"))
            {
                fs::write(&target, b"edited").unwrap();
                set_time(reviewed_mtime);
            }
        })
        .unwrap_err();
        assert!(error.contains("target content changed"), "{error}");
        assert_eq!(fs::read(target).unwrap(), b"edited");
    }

    #[test]
    fn reviewed_run_accepts_over_10000_distinct_files() {
        let data = TempDir::new().unwrap();
        let left = data.path().join("left");
        let right = data.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        for i in 0..10_001 {
            fs::write(left.join(format!("{i:05}.txt")), b"x").unwrap();
        }
        let db = Database::open(&data.path().join("test.db")).unwrap();
        save_echo_pair(&db, "many", &left, &right);
        let pair = db.get_pair("many").unwrap().unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (plan, left_entries, right_entries) =
            super::build_preview(&pair, None, &cancel).unwrap();
        assert_eq!(plan.actions.len(), 10_001);
        assert!(left_entries.iter().all(|entry| entry.hash.is_some()));
        let root_keys = crate::path_normalization::pair_root_keys(&left, &right).unwrap();
        let baseline =
            crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
        let prepared = crate::engine::PreparedPlan {
            plan,
            preconditions: crate::engine::PlanPreconditions {
                left: left_entries,
                right: right_entries,
            },
            root_keys,
            baseline_generation: baseline.generation,
            baseline_revision: baseline.baseline.map(|value| value.revision),
        };
        let mut cache = crate::state::PreviewPlanStore::new();
        let handle = cache.insert("many".into(), "fingerprint".into(), prepared, 1).unwrap();
        let prepared = cache.take(&handle, "many", "fingerprint", 2).unwrap();
        let options = crate::engine::RunOptions {
            prepared: Some(prepared),
            use_recycle_bin: false,
            ..Default::default()
        };
        let report = crate::engine::run_pair_impl(&db, &pair, options, &cancel, |_| {}).unwrap();
        assert_eq!(report.status, crate::models::RunStatus::Completed);
        assert_eq!(report.files_copied, 10_001);
        assert_eq!(report.bytes_transferred, 10_001);
    }
    #[test]
    #[cfg(windows)]
    fn preview_accepts_aggregate_over_512_mib() {
        let data = TempDir::new().unwrap();
        let left = data.path().join("left");
        let right = data.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        create_sparse_fixture(&left.join("a.bin"), 256 * 1024 * 1024 + 1);
        create_sparse_fixture(&left.join("b.bin"), 256 * 1024 * 1024 + 1);
        let db = Database::open(&data.path().join("test.db")).unwrap();
        save_echo_pair(&db, "aggregate", &left, &right);
        let pair = db.get_pair("aggregate").unwrap().unwrap();
        let (plan, entries, _) = super::build_preview(
            &pair,
            None,
            &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(plan.actions.len(), 2);
        assert_eq!(entries.iter().map(|e| e.size).sum::<u64>(), 512 * 1024 * 1024 + 2);
        assert!(entries.iter().all(|e| e.hash.is_some()));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let report = crate::engine::run_pair_impl(
            &db,
            &pair,
            crate::engine::RunOptions { use_recycle_bin: false, ..Default::default() },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(report.status, crate::models::RunStatus::Completed);
        assert_eq!(report.files_copied, 2);
        assert_eq!(report.bytes_transferred, 512 * 1024 * 1024 + 2);
    }
}
