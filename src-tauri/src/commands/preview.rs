use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use tauri::State;

use crate::fs_identity;
use crate::models::{FolderPair, PreviewActionPage, PreviewSummary, SyncAction, SyncPlan};
use crate::path_normalization;
use crate::persistence::DatabaseHandle;
use crate::planner::{admit_preview, build_preview_observed, config_fingerprint};
use crate::state::{canonical_job_roots, AppState, PREVIEW_PAGE_MAX};

#[cfg(test)]
use crate::planner::{build_preview, preview_pair_impl};

fn preview_summary(
    plan: &SyncPlan,
    plan_id: String,
    fingerprint: String,
    created_at: i64,
) -> PreviewSummary {
    let mut action_counts = std::collections::HashMap::new();
    let mut conflict_count = 0;
    for action in &plan.actions {
        let kind = action.kind().to_string();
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
        let root_keys = fs_identity::pair_root_keys(Path::new(&left_long), Path::new(&right_long))?;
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
        let created_at = crate::now_millis();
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
        crate::now_millis(),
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
        crate::now_millis(),
    )
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
