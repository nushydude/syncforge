use std::sync::Arc;

use tauri::{AppHandle, Emitter, State};

use crate::duplicates::runner::{
    canonical_root, launch_scan, new_job, recover_pending_failure, request_active_cancel,
    run_reviewed_duplicate_command, ReviewedDuplicateRequest, PROGRESS_EVENT,
};
use crate::duplicates::{
    self, DuplicateJobSnapshot, DuplicateMatchMode, DuplicateScanPhase, DuplicateScanStatus,
};
use crate::state::AppState;

#[cfg(test)]
pub(crate) use crate::duplicates::runner::admit_duplicate;

#[tauri::command]
pub async fn start_duplicate_scan(
    root: String,
    mode: DuplicateMatchMode,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<DuplicateJobSnapshot, String> {
    let state = state.inner().clone();
    recover_pending_failure(&state)?;
    let root = canonical_root(&root)?;
    let current = state.db.latest_duplicate_snapshot().map_err(|error| error.to_string())?;
    if current.is_some_and(|snapshot| snapshot.job.status == DuplicateScanStatus::Running) {
        return Err("A duplicate scan is already running.".into());
    }
    launch_scan(app, state, new_job(root, mode)).map(DuplicateJobSnapshot::from_job)
}

#[tauri::command]
pub async fn get_duplicate_scan(
    state: State<'_, Arc<AppState>>,
) -> Result<Option<DuplicateJobSnapshot>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        recover_pending_failure(&state)?;
        state.db.latest_duplicate_snapshot().map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("Could not load duplicate scan: {error}"))?
}

#[tauri::command]
pub async fn resume_duplicate_scan(
    id: String,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<DuplicateJobSnapshot, String> {
    let state = state.inner().clone();
    recover_pending_failure(&state)?;
    let mut job = state
        .db
        .duplicate_snapshot(&id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Duplicate scan was not found.".to_string())?
        .job;
    if job.status == DuplicateScanStatus::Running {
        return Err("That duplicate scan is already running.".into());
    }
    let root = canonical_root(&job.root)?;
    let now = crate::now_millis();
    job.root = root;
    job.attempt += 1;
    job.status = DuplicateScanStatus::Running;
    job.phase = Some(DuplicateScanPhase::Collecting);
    job.files_found = 0;
    job.total_files = None;
    job.hashed_files = 0;
    job.hash_total = None;
    job.bytes_processed = 0;
    job.bytes_total = None;
    job.current_path = None;
    job.cancel_requested = false;
    job.result = None;
    job.error = None;
    job.started_at = now;
    job.updated_at = now;
    launch_scan(app, state, job).map(DuplicateJobSnapshot::from_job)
}

#[tauri::command]
pub fn cancel_duplicate_scan(
    id: String,
    attempt: u64,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<DuplicateJobSnapshot>, String> {
    let state = state.inner().clone();
    recover_pending_failure(&state)?;
    let changed = request_active_cancel(&state, &id, attempt)?;
    let job = state.db.duplicate_snapshot(&id).map_err(|error| error.to_string())?;
    if changed {
        if let Some(job) = &job {
            let _ = app.emit(PROGRESS_EVENT, job);
        }
    }
    Ok(job)
}

#[tauri::command]
pub fn duplicate_groups_page(
    job_id: String,
    revision: String,
    cursor: usize,
    limit: usize,
    state: State<'_, Arc<AppState>>,
) -> Result<duplicates::DuplicateGroupsPage, String> {
    state.db.duplicate_groups_page(&job_id, &revision, cursor, limit).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn duplicate_members_page(
    job_id: String,
    revision: String,
    group_id: String,
    cursor: usize,
    limit: usize,
    state: State<'_, Arc<AppState>>,
) -> Result<duplicates::DuplicateMembersPage, String> {
    state
        .db
        .duplicate_members_page(&job_id, &revision, &group_id, cursor, limit)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn reveal_duplicate(
    job_id: String,
    result_revision: String,
    item_id: String,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    run_reviewed_duplicate_command(
        ReviewedDuplicateRequest {
            job_id,
            result_revision,
            item_id,
            writer: false,
            stale_err: "These scan results changed. Scan again before opening the file.",
            join_err_prefix: "Could not send the Explorer request",
        },
        app,
        state.inner().clone(),
        |root, root_identity, mode, file, page_keepers| {
            duplicates::handoff_reviewed_with(
                root,
                root_identity,
                mode,
                file,
                page_keepers,
                |path| tauri_plugin_opener::reveal_item_in_dir(path).map_err(|e| e.to_string()),
            )
        },
    )
    .await
}

#[tauri::command]
pub async fn recycle_duplicate(
    job_id: String,
    result_revision: String,
    item_id: String,
    keeper_item_id: Option<String>,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    run_reviewed_duplicate_command(
        ReviewedDuplicateRequest {
            job_id,
            result_revision,
            item_id,
            writer: true,
            stale_err: "These scan results changed. Scan again before recycling.",
            join_err_prefix: "Could not move file to Recycle Bin",
        },
        app,
        state.inner().clone(),
        move |root, root_identity, mode, file, page_keepers| {
            duplicates::recycle_reviewed_with(
                root,
                root_identity,
                mode,
                file,
                keeper_item_id.as_deref(),
                page_keepers,
                |path| trash::delete(path).map_err(|e| e.to_string()),
            )
        },
    )
    .await
}
