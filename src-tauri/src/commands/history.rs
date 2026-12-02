use std::sync::Arc;

use serde::Serialize;
use tauri::State;

use crate::models::{RunItem, RunReport};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunDetail {
    pub report: RunReport,
    pub items: Vec<RunItem>,
    pub next_cursor: Option<usize>,
}

#[tauri::command]
pub async fn get_history(
    pair_id: Option<String>,
    hide_unchanged: Option<bool>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<RunReport>, String> {
    let db = std::sync::Arc::clone(&state.db);
    let hide = hide_unchanged.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        if hide {
            db.list_runs_filtered(pair_id.as_deref(), true)
                .map(|(runs, _)| runs)
                .map_err(|e| e.to_string())
        } else {
            db.list_runs(pair_id.as_deref()).map_err(|e| e.to_string())
        }
    })
    .await
    .map_err(|e| format!("history task failed: {e}"))?
}

#[tauri::command]
pub async fn get_run_detail(
    run_id: String,
    cursor: Option<usize>,
    limit: Option<usize>,
    action_filter: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<RunDetail>, String> {
    let db = std::sync::Arc::clone(&state.db);
    let cursor = cursor.unwrap_or(0);
    let limit = limit.unwrap_or(crate::persistence::RUN_ITEMS_PAGE_MAX);
    if limit == 0 {
        return Err("history page limit must be greater than zero".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let Some(report) = db.get_run(&run_id).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let (items, has_more) = if action_filter.is_none() {
            db.list_run_items_page(&run_id, cursor, limit)
        } else {
            db.list_run_items_page_filtered(&run_id, cursor, limit, action_filter.as_deref())
        }
        .map_err(|e| e.to_string())?;
        let next_cursor = has_more.then_some(
            cursor.checked_add(items.len()).ok_or_else(|| "history cursor overflow".to_string())?,
        );
        Ok(Some(RunDetail { report, items, next_cursor }))
    })
    .await
    .map_err(|e| format!("history detail task failed: {e}"))?
}

#[tauri::command]
pub async fn export_history_run(
    app: tauri::AppHandle,
    run_id: String,
    format: String,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    use tauri_plugin_dialog::DialogExt;
    if format != "json" && format != "csv" {
        return Err("Unsupported history export format".into());
    }
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let report = db.get_run(&run_id).map_err(|e| e.to_string())?.ok_or("Run not found")?;
        if report.status == crate::models::RunStatus::Running {
            return Err("Wait for the run to finish before exporting".into());
        }
        let filename = format!("syncforge-run-{}.{}", report.run_id, format);
        let Some(path) = app
            .dialog()
            .file()
            .set_file_name(&filename)
            .add_filter(format.to_uppercase(), &[&format])
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let path = path.into_path().map_err(|e| e.to_string())?;
        crate::history_export::export_to_path(&db, &run_id, &format, &path)?;
        Ok(true)
    })
    .await
    .map_err(|e| format!("history export task failed: {e}"))?
}
