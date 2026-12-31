mod reconcile;

use std::borrow::Cow;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use globset::{Glob, GlobSet, GlobSetBuilder};
use jwalk::WalkDir;

use crate::models::{FileEntry, Filters, SyncMode};

#[cfg(test)]
use crate::models::ConflictPolicy;
pub(crate) use reconcile::has_ancestor_in;
#[cfg(test)]
pub use reconcile::validate_name_mapping;
#[cfg(test)]
use reconcile::verify_no_unscanned_collisions;
pub use reconcile::{
    apply_renames_to_path, invert_renames_on_path, reconcile_name_mapping_cancellable,
    rename_pairs_for_side, CaseRename, CaseRenameSide, ReconciledMapping,
};
#[cfg(all(windows, test))]
use reconcile::{validate_prospective_windows_names, windows_directory_case_sensitive};

/// Maximum path-level warnings returned from a single scan side.
pub const MAX_SCAN_WARNINGS: usize = 50;

/// Extracts whole seconds and subsecond nanoseconds from filesystem metadata.
pub fn metadata_modified(metadata: &std::fs::Metadata) -> (i64, u32) {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
        .unwrap_or((0, 0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOutput {
    pub entries: Vec<FileEntry>,
    pub skipped_entries: u32,
    /// Paths that failed walk/stat, capped at [`MAX_SCAN_WARNINGS`] plus an overflow summary.
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("path not found: {0}")]
    NotFound(String),
    #[error("invalid glob pattern: {0}")]
    InvalidPattern(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("cancelled")]
    Cancelled,
}

pub type ScanResult = std::result::Result<ScanOutput, ScanError>;

fn push_scan_warning(warnings: &mut Vec<String>, root: &Path, path: Option<&Path>, reason: &str) {
    if warnings.len() >= MAX_SCAN_WARNINGS {
        return;
    }
    let display = path
        .and_then(|p| p.strip_prefix(root).ok())
        .map(to_relative_string)
        .or_else(|| path.map(|p| p.display().to_string()))
        .unwrap_or_else(|| "<unknown>".into());
    warnings.push(format!("{display}: {reason}"));
}

fn append_overflow_summary(warnings: &mut Vec<String>, skipped_entries: u32) {
    let recorded = warnings.len();
    if skipped_entries as usize > recorded {
        warnings
            .push(format!("... and {} more skipped path(s)", skipped_entries as usize - recorded));
    }
}

/// Echo and Synchronize treat missing entries as deletions; refuse when the scan is incomplete.
pub fn assert_destructive_scan_allowed(
    mode: SyncMode,
    left: &ScanOutput,
    right: &ScanOutput,
) -> Result<(), String> {
    if !matches!(mode, SyncMode::Echo | SyncMode::Synchronize) {
        return Ok(());
    }
    let total_skipped = left.skipped_entries.saturating_add(right.skipped_entries);
    if total_skipped == 0 {
        return Ok(());
    }
    let mode_label = match mode {
        SyncMode::Echo => "Echo",
        SyncMode::Synchronize => "Synchronize",
        SyncMode::Contribute => "Contribute",
    };
    Err(format!(
        "Cannot run {mode_label} sync: scan skipped {total_skipped} path(s) due to permissions or read errors. \
         Incomplete scans can cause unintended deletions. Fix folder access and preview again."
    ))
}

/// Prefixes per-side scan warnings for inclusion in a sync plan.
pub fn plan_scan_warnings(left: &ScanOutput, right: &ScanOutput) -> Vec<String> {
    let mut warnings = Vec::new();
    for warning in &left.warnings {
        warnings.push(format!("left: {warning}"));
    }
    for warning in &right.warnings {
        warnings.push(format!("right: {warning}"));
    }
    warnings
}

/// Scan integrity metadata passed from directory scans into sync planning.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScanIntegrity {
    pub skipped_left: u32,
    pub skipped_right: u32,
    pub warnings: Vec<String>,
    pub requires_attention: bool,
}

impl ScanIntegrity {
    pub fn from_sides(left: &ScanOutput, right: &ScanOutput) -> Self {
        let skipped_left = left.skipped_entries;
        let skipped_right = right.skipped_entries;
        Self {
            skipped_left,
            skipped_right,
            warnings: plan_scan_warnings(left, right),
            requires_attention: skipped_left > 0 || skipped_right > 0,
        }
    }
}

#[cfg(test)]
mod scan_test_hooks {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    thread_local! {
        static COUNT_SCANS: Cell<bool> = const { Cell::new(false) };
    }

    static SCAN_INVOCATIONS: AtomicUsize = AtomicUsize::new(0);
    static SCAN_COUNTING_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub fn record_scan_invocation() {
        if COUNT_SCANS.with(|c| c.get()) {
            SCAN_INVOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn scan_invocation_count() -> usize {
        SCAN_INVOCATIONS.load(Ordering::Relaxed)
    }

    pub fn reset_scan_invocations() {
        SCAN_INVOCATIONS.store(0, Ordering::Relaxed);
    }

    pub fn is_counting_scans() -> bool {
        COUNT_SCANS.with(|c| c.get())
    }

    pub fn with_inherited_scan_counting<F, R>(counting: bool, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        let prev = COUNT_SCANS.with(|c| c.replace(counting));
        let result = f();
        COUNT_SCANS.with(|c| c.set(prev));
        result
    }

    /// Runs `f` on the current thread while counting [`super::scan_directory`] calls.
    pub fn with_scan_counting<F, R>(f: F) -> (R, usize)
    where
        F: FnOnce() -> R,
    {
        let _guard = SCAN_COUNTING_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        reset_scan_invocations();
        COUNT_SCANS.with(|c| c.set(true));
        let result = f();
        COUNT_SCANS.with(|c| c.set(false));
        (result, scan_invocation_count())
    }
}

#[cfg(test)]
pub use scan_test_hooks::{is_counting_scans, with_inherited_scan_counting, with_scan_counting};

/// How often the walk checks the cancel flag — cheap enough to stay responsive.
const CANCEL_CHECK_INTERVAL: usize = 512;

/// Cancel flag for callers that have nothing to cancel with.
#[cfg(test)]
static NEVER_CANCEL: AtomicBool = AtomicBool::new(false);

/// Scans `root` in parallel and returns filtered entries keyed by relative path.
#[cfg(test)]
pub fn scan_directory(root: &Path, filters: &Filters) -> ScanResult {
    scan_directory_cancellable(root, filters, &NEVER_CANCEL)
}

/// How often the walk reports progress — often enough to look alive.
const PROGRESS_REPORT_INTERVAL: usize = 128;

/// Scans with cancellation and aborts with [`ScanError::Cancelled`] when
/// `cancel` is set. Long scans on spinning disks must be stoppable.
pub fn scan_directory_cancellable(
    root: &Path,
    filters: &Filters,
    cancel: &AtomicBool,
) -> ScanResult {
    scan_directory_observed(root, filters, cancel, &mut |_, _| {})
}

/// Cancellable scan that also reports `(entries seen so far, latest path)` as it
/// walks, so a long scan can show that it is making progress.
pub fn scan_directory_observed(
    root: &Path,
    filters: &Filters,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, &str),
) -> ScanResult {
    #[cfg(test)]
    scan_test_hooks::record_scan_invocation();

    if cancel.load(Ordering::Relaxed) {
        return Err(ScanError::Cancelled);
    }

    let root = root.canonicalize().map_err(|_| ScanError::NotFound(root.display().to_string()))?;

    if !root.is_dir() {
        return Err(ScanError::NotFound(root.display().to_string()));
    }

    let include_set = build_glob_set(&filters.include)?;
    let exclude_set = build_glob_set(&filters.exclude)?;

    let mut entries = Vec::new();
    let mut skipped_entries = 0u32;
    let mut warnings = Vec::new();

    let mut visited = 0usize;
    let walk_threads = std::thread::available_parallelism().map(|n| n.get().min(2)).unwrap_or(2);
    for entry in WalkDir::new(&root)
        .follow_links(false)
        .parallelism(jwalk::Parallelism::RayonNewPool(walk_threads))
        .into_iter()
    {
        visited += 1;
        if visited.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.load(Ordering::Relaxed) {
            return Err(ScanError::Cancelled);
        }
        if visited.is_multiple_of(PROGRESS_REPORT_INTERVAL) {
            let latest = entry
                .as_ref()
                .ok()
                .and_then(|e| e.path().strip_prefix(&root).ok().map(to_relative_string))
                .unwrap_or_default();
            on_progress(visited as u64, &latest);
        }
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                skipped_entries += 1;
                push_scan_warning(&mut warnings, &root, err.path(), "walk failed");
                continue;
            }
        };

        let path = entry.path();
        if path == root {
            continue;
        }

        let Ok(relative) = path.strip_prefix(&root) else {
            continue;
        };
        let relative_path = to_relative_string(relative);
        if relative_path.is_empty() {
            continue;
        }

        if !matches_filters(&relative_path, include_set.as_ref(), exclude_set.as_ref()) {
            continue;
        }

        let metadata = match entry.metadata() {
            Ok(m) => m,
            Err(_) => {
                skipped_entries += 1;
                push_scan_warning(
                    &mut warnings,
                    &root,
                    Some(path.as_path()),
                    "metadata unavailable",
                );
                continue;
            }
        };

        if is_reparse_link(path.as_path(), &metadata) {
            push_scan_warning(
                &mut warnings,
                &root,
                Some(path.as_path()),
                "symbolic link or junction skipped",
            );
            continue;
        }

        let (modified_secs, modified_nanos) = metadata_modified(&metadata);

        if !metadata.is_dir()
            && path.file_name().and_then(|n| n.to_str()).is_some_and(is_syncforge_temp_file)
        {
            continue;
        }

        entries.push(FileEntry {
            relative_path,
            size: if metadata.is_file() { metadata.len() } else { 0 },
            modified_secs,
            modified_nanos,
            is_dir: metadata.is_dir(),
            hash: None,
            deleted: false,
        });
    }

    append_overflow_summary(&mut warnings, skipped_entries);
    on_progress(visited as u64, "");
    entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(ScanOutput { entries, skipped_entries, warnings })
}

#[cfg(windows)]
fn windows_reparse_tag(path: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    unsafe { FindClose(handle) };
    Some(data.dwReserved0)
}

/// Returns true for symbolic links and Windows name-surrogate reparse points
/// (symlinks/junctions), while permitting non-surrogate cloud placeholder files.
pub(crate) fn is_reparse_link(path: &Path, metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
            && windows_reparse_tag(path)
                .map(|tag| tag & 0x2000_0000 != 0)
                .unwrap_or(metadata.is_dir())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Returns true when `name` is an application-owned staging or export temp file.
pub(crate) fn is_syncforge_temp_file(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".tmp") else {
        return false;
    };
    let uuid_part = stem
        .strip_prefix(".syncforge-export-")
        .or_else(|| stem.strip_prefix(".syncforge-case-"))
        .or_else(|| stem.strip_prefix(".syncforge-"));
    uuid_part.is_some_and(|raw| uuid::Uuid::parse_str(raw).is_ok())
}

/// Returns true when `relative_path` passes include/exclude glob rules.
pub fn matches_filters(
    relative_path: &str,
    include: Option<&GlobSet>,
    exclude: Option<&GlobSet>,
) -> bool {
    if include.is_none() && exclude.is_none() {
        return true;
    }
    let path: Cow<'_, str> = if relative_path.contains('\\') {
        Cow::Owned(relative_path.replace('\\', "/"))
    } else {
        Cow::Borrowed(relative_path)
    };

    if let Some(include) = include {
        if !include.is_match(path.as_ref()) {
            return false;
        }
    }

    if let Some(exclude) = exclude {
        if exclude.is_match(path.as_ref()) {
            return false;
        }
    }

    true
}

pub(crate) fn build_glob_set(
    patterns: &[String],
) -> std::result::Result<Option<globset::GlobSet>, ScanError> {
    if patterns.is_empty() {
        return Ok(None);
    }

    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let normalized = normalize_pattern(pattern);
        let glob = Glob::new(&normalized)
            .map_err(|e| ScanError::InvalidPattern(format!("{pattern}: {e}")))?;
        builder.add(glob);
    }
    Ok(Some(builder.build().map_err(|e| ScanError::InvalidPattern(e.to_string()))?))
}

fn normalize_pattern(pattern: &str) -> String {
    let trimmed = pattern.trim();
    if trimmed.contains('/') || trimmed.contains('\\') {
        trimmed.replace('\\', "/")
    } else {
        format!("**/{}", trimmed)
    }
}

pub(crate) fn to_relative_string(relative: &Path) -> String {
    let mut out = String::with_capacity(relative.as_os_str().len());
    for component in relative.components() {
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(&component.as_os_str().to_string_lossy());
    }
    out
}

#[cfg(test)]
#[path = "../scanner_tests.rs"]
mod tests;
