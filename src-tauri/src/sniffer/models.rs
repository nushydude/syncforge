use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use rusqlite::types::Value;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum ScanStatus {
    Queued,
    Scanning,
    Cancelling,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanSnapshot {
    pub id: String,
    pub generation_id: String,
    pub root: String,
    pub root_node_id: Option<String>,
    pub status: ScanStatus,
    pub revision: u64,
    pub files_visited: String,
    pub folders_visited: String,
    pub logical_bytes: String,
    pub issue_count: String,
    pub coverage_complete: bool,
    pub stale: bool,
    pub current_directory: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<SnifferError>,
    /// The replacement subtree's root, for preserving the refresh location.
    #[serde(default)]
    pub refreshed_directory_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnifferError {
    pub code: String,
    pub operation: String,
    pub retryable: bool,
    pub message: String,
}

impl SnifferError {
    pub fn new(code: &str, operation: &str, retryable: bool, message: impl Into<String>) -> Self {
        Self { code: code.into(), operation: operation.into(), retryable, message: message.into() }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QueryRequest {
    pub scan_id: String,
    pub generation_id: String,
    pub directory_id: String,
    pub scope: String,
    pub sort_by: String,
    pub sort_direction: String,
    pub search: String,
    pub extension: Option<String>,
    pub min_size: Option<String>,
    pub max_size: Option<String>,
    pub modified_from: Option<i64>,
    pub modified_to: Option<i64>,
    pub item_kind: Option<String>,
    pub cursor: Option<String>,
    pub limit: u32,
}

impl Default for QueryRequest {
    fn default() -> Self {
        Self {
            scan_id: String::new(),
            generation_id: String::new(),
            directory_id: String::new(),
            scope: "children".into(),
            sort_by: "size".into(),
            sort_direction: "desc".into(),
            search: String::new(),
            extension: None,
            min_size: None,
            max_size: None,
            modified_from: None,
            modified_to: None,
            item_kind: None,
            cursor: None,
            limit: 100,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryRow {
    pub node_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub full_path: String,
    pub relative_path: String,
    pub kind: String,
    pub logical_size: String,
    pub files: Option<String>,
    pub folders: Option<String>,
    pub modified_at: Option<i64>,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryPage {
    pub rows: Vec<EntryRow>,
    pub next_cursor: Option<String>,
    pub match_count: String,
    pub matched_bytes: String,
    pub directory_bytes: String,
    pub revision: u64,
    pub coverage_complete: bool,
    pub stale: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapTile {
    pub kind: String,
    pub node_id: Option<String>,
    pub name: String,
    pub logical_size: String,
    pub item_count: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub directory: EntryRow,
    pub logical_bytes: String,
    pub files: String,
    pub folders: String,
    pub zero_size_count: String,
    pub tiles: Vec<MapTile>,
    pub revision: u64,
    pub coverage_complete: bool,
    pub stale: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueRow {
    pub id: String,
    pub node_id: Option<String>,
    pub category: String,
    pub path: String,
    pub code: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuePage {
    pub rows: Vec<IssueRow>,
    pub next_cursor: Option<String>,
    pub total: String,
    pub omitted_details: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareActionRequest {
    pub scan_id: String,
    pub generation_id: String,
    pub node_id: String,
    pub action: String,
    pub new_name: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionReview {
    pub token: String,
    pub action: String,
    pub full_path: String,
    pub kind: String,
    pub new_path: Option<String>,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionResult {
    pub action: String,
    pub path: String,
    pub new_path: Option<String>,
    pub stale_directory_id: String,
    pub warning: Option<String>,
}

#[derive(Clone)]
pub(super) struct JobControl {
    pub(super) snapshot: ScanSnapshot,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) last_emitted: Instant,
    pub(super) refresh: Option<(String, i64)>,
}
pub(super) struct PreparedAction {
    pub(super) review: ActionReview,
    pub(super) scan_id: String,
    pub(super) generation_id: String,
    pub(super) parent_id: i64,
    pub(super) native_path: Vec<u8>,
    pub(super) fingerprint: String,
    pub(super) destination: Option<PathBuf>,
    pub(super) root: PathBuf,
}

#[derive(Clone, Copy)]
pub(super) struct QueryAggregate {
    pub(super) count: i64,
    pub(super) bytes: i64,
    pub(super) empty: i64,
}

pub(super) struct CachedAggregate {
    pub(super) generation: String,
    pub(super) revision: u64,
    pub(super) filters: String,
    pub(super) values: Vec<Value>,
    pub(super) aggregate: QueryAggregate,
}

#[derive(Default)]
pub(super) struct BatchCounters {
    pub(super) files: u64,
    pub(super) folders: u64,
    pub(super) bytes: u64,
}

pub(super) struct BatchIssue {
    pub(super) node: Option<i64>,
    pub(super) category: &'static str,
    pub(super) path: PathBuf,
    pub(super) code: Option<String>,
    pub(super) message: String,
}

impl BatchIssue {
    pub(super) fn from_io(
        node: Option<i64>,
        category: &'static str,
        path: PathBuf,
        error: &std::io::Error,
    ) -> Self {
        Self {
            node,
            category,
            path,
            code: error.raw_os_error().map(|v| v.to_string()),
            message: error.to_string(),
        }
    }
}
