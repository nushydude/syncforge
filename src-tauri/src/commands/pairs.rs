use std::collections::HashMap;
use std::sync::Arc;

use tauri::{AppHandle, State};

use crate::models::FolderPair;
use crate::path_normalization;
use crate::persistence::{new_pair_id, PersistenceError};
use crate::scheduler::refresh_schedule_service;
use crate::state::AppState;
use crate::watcher::refresh_watch_service;

fn validate_pair_paths(left: &str, right: &str) -> Result<(), String> {
    let left = left.trim();
    let right = right.trim();
    if left.is_empty() || right.is_empty() {
        return Ok(());
    }
    if path_normalization::paths_equal(left, right) {
        return Err("Invalid folder pair: left and right folders must be different".into());
    }
    if path_normalization::pair_roots_nested(left, right) {
        return Err(
            "Invalid folder pair: folder pair roots cannot be nested: one path must not be inside the other".into()
        );
    }
    Ok(())
}

#[tauri::command]
pub async fn list_pairs(state: State<'_, Arc<AppState>>) -> Result<Vec<FolderPair>, String> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || state.db.list_pairs().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("list_pairs task failed: {e}"))?
}

#[tauri::command]
pub async fn get_last_synced_at_by_pair(
    state: State<'_, Arc<AppState>>,
) -> Result<HashMap<String, i64>, String> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        state.db.last_synced_at_by_pair().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("get_last_synced_at_by_pair task failed: {e}"))?
}

#[tauri::command]
pub async fn save_pair(
    pair: FolderPair,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<FolderPair, String> {
    let mut pair = pair;
    if pair.id.trim().is_empty() {
        pair.id = new_pair_id();
    }
    let now = current_millis();
    if pair.created_at == 0 {
        pair.created_at = now;
    }
    pair.updated_at = now;

    validate_pair_paths(&pair.left_path, &pair.right_path)?;
    // Validate filters atomically before persisting so invalid globs never save.
    crate::scanner::build_glob_set(&pair.filters.include)
        .map_err(|e| format!("Invalid include filter: {e}"))?;
    crate::scanner::build_glob_set(&pair.filters.exclude)
        .map_err(|e| format!("Invalid exclude filter: {e}"))?;
    // Normalize and validate schedule atomically inside save_pair.
    if pair.schedule_enabled {
        let cron = pair.schedule_cron.as_deref().map(str::trim).unwrap_or("");
        crate::scheduler::validate_cron_expression(cron)?;
        pair.schedule_cron = Some(cron.to_string());
    } else {
        pair.schedule_cron = pair
            .schedule_cron
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }

    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let saved = state.db.save_pair(&pair).map_err(|e| e.to_string())?;
        let _ = refresh_watch_service(&app, &state);
        refresh_schedule_service(&app, &state)?;
        crate::tray::refresh_tray(&app);
        Ok(saved)
    })
    .await
    .map_err(|e| format!("save_pair task failed: {e}"))?
}

#[tauri::command]
pub async fn delete_pair(
    id: String,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        state.db.delete_pair(&id).map_err(|e| {
            if matches!(e, PersistenceError::PairNotFound(_)) {
                format!("pair not found: {id}")
            } else {
                e.to_string()
            }
        })?;
        if let Ok(mut fingerprints) = state.watch_failed_fingerprints.lock() {
            fingerprints.remove(&id);
        }
        if let Ok(mut plans) = state.preview_plans.lock() {
            plans.remove_pair(&id);
        }
        let _ = refresh_watch_service(&app, &state);
        refresh_schedule_service(&app, &state)?;
        crate::tray::refresh_tray(&app);
        Ok(())
    })
    .await
    .map_err(|e| format!("delete_pair task failed: {e}"))?
}

fn current_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_pair_paths_rejects_nested_roots() {
        let err = validate_pair_paths(r"C:\Data\Projects", r"C:\Data").expect_err("nested");
        assert!(err.contains("nested"));
    }

    #[test]
    fn validate_pair_paths_rejects_identical_paths() {
        let err = validate_pair_paths(r"C:\Data", r"C:\Data").expect_err("same");
        assert!(err.contains("different"));
    }

    #[test]
    fn validate_pair_paths_accepts_siblings() {
        validate_pair_paths(r"C:\Data\Left", r"C:\Data\Right").expect("siblings ok");
    }
}
