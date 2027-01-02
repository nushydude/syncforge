mod reviewed;
pub(crate) mod runner;
mod scan;

use serde::{Deserialize, Serialize};

pub(crate) use reviewed::{handoff_reviewed_with, recycle_reviewed_with};
#[cfg(test)]
pub use scan::find_duplicates;
#[cfg(all(test, windows))]
use scan::physical_file_identity;
pub(crate) use scan::{find_duplicates_with_progress, CandidateFile};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplicateMatchMode {
    Filename,
    Size,
    Hash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplicateScanStatus {
    Running,
    Completed,
    Cancelled,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplicateScanPhase {
    Collecting,
    Hashing,
    Finalizing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateScanJob {
    #[serde(default)]
    pub attempt: u64,
    #[serde(default)]
    pub sequence: u64,
    pub id: String,
    pub root: String,
    pub mode: DuplicateMatchMode,
    pub status: DuplicateScanStatus,
    pub phase: Option<DuplicateScanPhase>,
    pub files_found: u64,
    pub total_files: Option<u64>,
    pub hashed_files: u64,
    pub hash_total: Option<u64>,
    pub bytes_processed: u64,
    pub bytes_total: Option<u64>,
    pub current_path: Option<String>,
    pub cancel_requested: bool,
    #[serde(skip_serializing)]
    pub result: Option<DuplicateScanResult>,
    pub error: Option<String>,
    pub started_at: i64,
    pub updated_at: i64,
}

impl DuplicateScanJob {
    pub fn compact_copy(&self, sequence: u64) -> Self {
        Self {
            id: self.id.clone(),
            attempt: self.attempt,
            sequence,
            root: self.root.clone(),
            mode: self.mode,
            status: self.status,
            phase: self.phase,
            files_found: self.files_found,
            total_files: self.total_files,
            hashed_files: self.hashed_files,
            hash_total: self.hash_total,
            bytes_processed: self.bytes_processed,
            bytes_total: self.bytes_total,
            current_path: self.current_path.clone(),
            cancel_requested: self.cancel_requested,
            result: None,
            error: self.error.clone(),
            started_at: self.started_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    pub relative_path: String,
    pub name: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub key: String,
    pub files: Vec<DuplicateFile>,
    pub potential_savings_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateScanResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_identity: Option<String>,
    pub root: String,
    pub mode: DuplicateMatchMode,
    pub scanned_files: u32,
    pub hashed_files: u32,
    pub skipped_files: u32,
    pub potential_savings_bytes: u64,
    pub groups: Vec<DuplicateGroup>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateResultSummary {
    pub revision: String,
    pub cleanup_available: bool,
    pub root_identity: Option<String>,
    pub root: String,
    pub mode: DuplicateMatchMode,
    pub scanned_files: u32,
    pub hashed_files: u32,
    pub skipped_files: u32,
    pub potential_savings_bytes: u64,
    pub group_count: usize,
    pub warnings: Vec<String>,
}
impl DuplicateResultSummary {
    pub fn from_result(job_id: &str, r: &DuplicateScanResult) -> Self {
        Self {
            revision: r.revision.clone().unwrap_or_else(|| format!("legacy:{job_id}")),
            cleanup_available: cfg!(windows) && r.revision.is_some() && r.root_identity.is_some(),
            root_identity: r.root_identity.clone(),
            root: r.root.clone(),
            mode: r.mode,
            scanned_files: r.scanned_files,
            hashed_files: r.hashed_files,
            skipped_files: r.skipped_files,
            potential_savings_bytes: r.potential_savings_bytes,
            group_count: r.groups.len(),
            warnings: r.warnings.clone(),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateJobSnapshot {
    #[serde(flatten)]
    pub job: DuplicateScanJob,
    pub summary: Option<DuplicateResultSummary>,
}
impl DuplicateJobSnapshot {
    pub fn from_job(mut job: DuplicateScanJob) -> Self {
        let summary = job.result.as_ref().map(|r| DuplicateResultSummary::from_result(&job.id, r));
        job.result = None;
        Self { job, summary }
    }
}

pub const DUPLICATE_PAGE_LIMIT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroupSummary {
    pub id: String,
    pub key: String,
    pub file_count: u64,
    pub potential_savings_bytes: u64,
    pub first_size: u64,
    #[serde(default)]
    pub sample_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroupsPage {
    pub revision: String,
    pub groups: Vec<DuplicateGroupSummary>,
    pub next_cursor: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateMembersPage {
    pub revision: String,
    pub group_id: String,
    pub files: Vec<DuplicateFile>,
    pub next_cursor: Option<usize>,
}

pub fn mode_to_str(mode: DuplicateMatchMode) -> &'static str {
    match mode {
        DuplicateMatchMode::Filename => "filename",
        DuplicateMatchMode::Size => "size",
        DuplicateMatchMode::Hash => "hash",
    }
}

pub fn mode_from_str(value: &str) -> Result<DuplicateMatchMode, String> {
    match value {
        "filename" => Ok(DuplicateMatchMode::Filename),
        "size" => Ok(DuplicateMatchMode::Size),
        "hash" => Ok(DuplicateMatchMode::Hash),
        other => Err(format!("invalid duplicate match mode: {other}")),
    }
}

pub fn status_to_str(status: DuplicateScanStatus) -> &'static str {
    match status {
        DuplicateScanStatus::Running => "running",
        DuplicateScanStatus::Completed => "completed",
        DuplicateScanStatus::Cancelled => "cancelled",
        DuplicateScanStatus::Interrupted => "interrupted",
        DuplicateScanStatus::Failed => "failed",
    }
}

pub fn status_from_str(value: &str) -> Result<DuplicateScanStatus, String> {
    match value {
        "running" => Ok(DuplicateScanStatus::Running),
        "completed" => Ok(DuplicateScanStatus::Completed),
        "cancelled" => Ok(DuplicateScanStatus::Cancelled),
        "interrupted" => Ok(DuplicateScanStatus::Interrupted),
        "failed" => Ok(DuplicateScanStatus::Failed),
        other => Err(format!("invalid duplicate scan status: {other}")),
    }
}

pub fn phase_to_str(phase: Option<DuplicateScanPhase>) -> Option<&'static str> {
    phase.map(|phase| match phase {
        DuplicateScanPhase::Collecting => "collecting",
        DuplicateScanPhase::Hashing => "hashing",
        DuplicateScanPhase::Finalizing => "finalizing",
    })
}

pub fn phase_from_str(value: Option<String>) -> Result<Option<DuplicateScanPhase>, String> {
    match value.as_deref() {
        None => Ok(None),
        Some("collecting") => Ok(Some(DuplicateScanPhase::Collecting)),
        Some("hashing") => Ok(Some(DuplicateScanPhase::Hashing)),
        Some("finalizing") => Ok(Some(DuplicateScanPhase::Finalizing)),
        Some(other) => Err(format!("invalid duplicate scan phase: {other}")),
    }
}

#[cfg(test)]
#[path = "../duplicates_tests.rs"]
mod tests;
