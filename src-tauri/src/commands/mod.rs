pub mod dialog;
pub mod duplicates;
pub mod history;
pub mod pairs;
pub mod preview;
pub mod run;
pub mod sniffer;

pub(crate) async fn run_blocking<T, F>(label: &'static str, task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|e| format!("{label} task failed: {e}"))?
}
