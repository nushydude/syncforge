use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use globset::{Glob, GlobSet, GlobSetBuilder};
use jwalk::WalkDir;

use crate::models::{ConflictPolicy, FileEntry, Filters, SyncAction, SyncBaseline, SyncMode};
use crate::path_normalization;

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

/// Side whose on-disk casing should be renamed to match the opposite side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseRenameSide {
    Left,
    Right,
}

/// Planned case-only rename that aligns one side's on-disk spelling with the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseRename {
    pub side: CaseRenameSide,
    /// Projected path just before this rename executes (after any ancestor renames).
    pub from: String,
    /// Projected path after this rename executes.
    pub to: String,
    /// Original scanned relative path on disk prior to any ancestor renames.
    pub original_from: String,
    pub is_dir: bool,
}

/// Result of reconciling case-only aliases and validating unscanned name collisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciledMapping<'a> {
    pub renames: Vec<CaseRename>,
    pub left_entries: Cow<'a, [FileEntry]>,
    pub right_entries: Cow<'a, [FileEntry]>,
    /// Maps projected relative path -> original scanned relative path on disk.
    pub left_disk_paths: HashMap<String, String>,
    /// Maps projected relative path -> original scanned relative path on disk.
    pub right_disk_paths: HashMap<String, String>,
}

/// Projects `path` through an ordered list of shallowest-first `(from, to)` renames.
pub fn apply_renames_to_path(path: &str, renames: &[(String, String)]) -> String {
    let mut current = path.to_string();
    for (from, to) in renames {
        if current == *from {
            current = to.clone();
        } else if current.len() > from.len()
            && current.starts_with(from.as_str())
            && current.as_bytes()[from.len()] == b'/'
        {
            current = format!("{to}/{}", &current[from.len() + 1..]);
        }
    }
    current
}

/// Maps a projected `path` back to its pre-rename spelling (deepest-to-shallowest).
pub fn invert_renames_on_path(path: &str, renames: &[(String, String)]) -> String {
    let mut current = path.to_string();
    for (from, to) in renames.iter().rev() {
        if current == *to {
            current = from.clone();
        } else if current.len() > to.len()
            && current.starts_with(to.as_str())
            && current.as_bytes()[to.len()] == b'/'
        {
            current = format!("{from}/{}", &current[to.len() + 1..]);
        }
    }
    current
}

/// Extracts ordered `(from, path)` rename pairs for the requested side from a sync plan.
pub fn rename_pairs_for_side(actions: &[SyncAction], left_side: bool) -> Vec<(String, String)> {
    actions
        .iter()
        .filter_map(|action| match (left_side, action) {
            (true, SyncAction::RenameLeft { from, path })
            | (false, SyncAction::RenameRight { from, path }) => Some((from.clone(), path.clone())),
            _ => None,
        })
        .collect()
}

fn path_depth(path: &str) -> usize {
    path.bytes().filter(|&b| b == b'/').count() + 1
}

fn join_relative(base: &Path, relative: &str) -> std::path::PathBuf {
    crate::engine::join_relative(base, relative)
}

#[cfg(test)]
pub fn validate_name_mapping<'a>(
    left_root: &Path,
    right_root: &Path,
    left: &'a [FileEntry],
    right: &'a [FileEntry],
) -> Result<ReconciledMapping<'a>, String> {
    reconcile_name_mapping_cancellable(
        left_root,
        right_root,
        left,
        right,
        SyncMode::Echo,
        ConflictPolicy::Left,
        &Filters::default(),
        None,
        &NEVER_CANCEL,
    )
}

/// Reconciles case-only path mismatches between `left` and `right` and verifies
/// that no scanned entry maps to an existing unscanned or linked entry on the opposite volume.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_name_mapping_cancellable<'a>(
    left_root: &Path,
    right_root: &Path,
    left: &'a [FileEntry],
    right: &'a [FileEntry],
    mode: SyncMode,
    conflict_policy: ConflictPolicy,
    filters: &Filters,
    baseline: Option<&SyncBaseline>,
    cancel: &AtomicBool,
) -> Result<ReconciledMapping<'a>, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("scan cancelled".into());
    }
    let left_folded = build_case_folded_order(left, cancel)?;
    let right_folded = build_case_folded_order(right, cancel)?;
    #[cfg(windows)]
    {
        validate_prospective_windows_names_order(
            &left_folded,
            right_root,
            "left",
            "right",
            cancel,
        )?;
        validate_prospective_windows_names_order(
            &right_folded,
            left_root,
            "right",
            "left",
            cancel,
        )?;
    }

    let candidates =
        collect_case_mismatch_candidates(left, right, &left_folded, &right_folded, cancel)?;
    drop(left_folded);
    drop(right_folded);

    let (baseline_left, baseline_right): (HashSet<&str>, HashSet<&str>) = match baseline {
        Some(b) => b
            .entries
            .iter()
            .map(|(bl, br)| (bl.relative_path.as_str(), br.relative_path.as_str()))
            .unzip(),
        None => (HashSet::new(), HashSet::new()),
    };
    let filters_active = !filters.include.is_empty() || !filters.exclude.is_empty();

    let mut renames = Vec::new();
    let mut left_renames: Vec<(String, String)> = Vec::new();
    let mut right_renames: Vec<(String, String)> = Vec::new();

    for (l_idx, r_idx) in candidates {
        if cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        let l = &left[l_idx];
        let r = &right[r_idx];
        let l_proj = apply_renames_to_path(&l.relative_path, &left_renames);
        let r_proj = apply_renames_to_path(&r.relative_path, &right_renames);

        if l_proj == r_proj {
            if l.is_dir != r.is_dir {
                return Err(format_type_collision_error(l, r));
            }
            continue;
        }

        let l_disk = join_relative(left_root, &l.relative_path);
        let r_disk = join_relative(right_root, &r.relative_path);
        let l_on_right = join_relative(right_root, &l.relative_path);
        let r_on_left = join_relative(left_root, &r.relative_path);

        if is_symlink_at(&l_disk, &l.relative_path)?
            && path_exists_or_symlink(&l_on_right, &l.relative_path)?
        {
            return Err(format!(
                "Cannot plan sync: left '{}' maps to an existing link on right. Remove or rename the link and try again.",
                l.relative_path
            ));
        }
        if is_symlink_at(&r_disk, &r.relative_path)?
            && path_exists_or_symlink(&r_on_left, &r.relative_path)?
        {
            return Err(format!(
                "Cannot plan sync: right '{}' maps to an existing link on left. Remove or rename the link and try again.",
                r.relative_path
            ));
        }
        if is_symlink_at(&l_on_right, &l.relative_path)? {
            return Err(format!(
                "Cannot plan sync: left '{}' maps to an existing link on right. Remove or rename the link and try again.",
                l.relative_path
            ));
        }
        if is_symlink_at(&r_on_left, &r.relative_path)? {
            return Err(format!(
                "Cannot plan sync: right '{}' maps to an existing link on left. Remove or rename the link and try again.",
                r.relative_path
            ));
        }

        let right_aliases =
            path_normalization::same_file_identity(&r_disk, &l_on_right).map_err(|e| {
                format!("Cannot plan sync: cannot safely check name '{}': {e}", l.relative_path)
            })?;
        let left_aliases =
            path_normalization::same_file_identity(&l_disk, &r_on_left).map_err(|e| {
                format!("Cannot plan sync: cannot safely check name '{}': {e}", r.relative_path)
            })?;

        if !left_aliases && !right_aliases {
            continue;
        }

        if l.is_dir != r.is_dir {
            return Err(format_type_collision_error(l, r));
        }

        let l_parent = l_proj.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let r_parent = r_proj.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        if l_parent != r_parent {
            let (lp, rp) = first_differing_component(l_parent, r_parent);
            let filter_hint =
                if filters_active { " while filters exclude the parent folder" } else { "" };
            return Err(format!(
                "Cannot plan sync: left '{}' and right '{}' differ in folder casing ('{lp}' vs '{rp}'){filter_hint}. Rename one folder so the casing matches.",
                l.relative_path, r.relative_path
            ));
        }

        let side_to_rename = choose_rename_side(
            mode,
            conflict_policy,
            l,
            r,
            &left_renames,
            &right_renames,
            &baseline_left,
            &baseline_right,
        );

        let (
            losing_root,
            losing_side_label,
            winning_side_label,
            from_proj,
            to_proj,
            original_from,
            losing_renames,
        ) = match side_to_rename {
            CaseRenameSide::Right => (
                right_root,
                "right",
                "left",
                r_proj,
                l_proj,
                r.relative_path.clone(),
                &mut right_renames,
            ),
            CaseRenameSide::Left => (
                left_root,
                "left",
                "right",
                l_proj,
                r_proj,
                l.relative_path.clone(),
                &mut left_renames,
            ),
        };

        let disk_target = invert_renames_on_path(&to_proj, losing_renames);
        let disk_source_path = join_relative(losing_root, &original_from);
        let disk_target_path = join_relative(losing_root, &disk_target);
        match std::fs::symlink_metadata(&disk_target_path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "Cannot plan sync: {winning_side_label} '{to_proj}' maps to an existing link on {losing_side_label}. Remove or rename the link and try again."
                ));
            }
            Ok(_) => {
                let same =
                    path_normalization::same_file_identity(&disk_source_path, &disk_target_path)
                        .map_err(|e| {
                            format!("Cannot plan sync: cannot safely check name '{to_proj}': {e}")
                        })?;
                if !same {
                    let detail =
                        path_normalization::actual_disk_relative_path(losing_root, &disk_target)
                            .unwrap_or(disk_target);
                    return Err(format!(
                        "Cannot plan sync: {winning_side_label} '{to_proj}' maps to an existing unscanned {losing_side_label} entry '{detail}'. Review your filters or rename one side."
                    ));
                }
            }
            Err(err) => {
                return Err(format!(
                    "Cannot plan sync: cannot safely check name '{to_proj}': {err}"
                ));
            }
        }

        renames.push(CaseRename {
            side: side_to_rename,
            from: from_proj.clone(),
            to: to_proj.clone(),
            original_from,
            is_dir: l.is_dir,
        });
        losing_renames.push((from_proj, to_proj));
    }

    let (left_entries, left_disk_paths) = project_entries(left, &left_renames);
    let (right_entries, right_disk_paths) = project_entries(right, &right_renames);

    verify_no_unscanned_collisions(
        "left",
        "right",
        &left_entries,
        &right_entries,
        right_root,
        &right_renames,
        cancel,
    )?;
    verify_no_unscanned_collisions(
        "right",
        "left",
        &right_entries,
        &left_entries,
        left_root,
        &left_renames,
        cancel,
    )?;

    Ok(ReconciledMapping {
        renames,
        left_entries,
        right_entries,
        left_disk_paths,
        right_disk_paths,
    })
}

fn format_type_collision_error(left: &FileEntry, right: &FileEntry) -> String {
    let l_kind = if left.is_dir { "folder" } else { "file" };
    let r_kind = if right.is_dir { "folder" } else { "file" };
    format!(
        "Cannot plan sync: left {l_kind} '{}' collides with right {r_kind} '{}' on a case-insensitive filesystem. Rename or remove one entry and try again.",
        left.relative_path, right.relative_path
    )
}

fn first_differing_component<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    a.split('/').zip(b.split('/')).find(|(pa, pb)| pa != pb).unwrap_or((a, b))
}

fn is_symlink_at(path: &Path, display_rel: &str) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_symlink()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => {
            Err(format!("Cannot plan sync: cannot safely check name '{display_rel}': {err}"))
        }
    }
}

fn path_exists_or_symlink(path: &Path, display_rel: &str) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => {
            Err(format!("Cannot plan sync: cannot safely check name '{display_rel}': {err}"))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn choose_rename_side(
    mode: SyncMode,
    conflict_policy: ConflictPolicy,
    left: &FileEntry,
    right: &FileEntry,
    left_renames: &[(String, String)],
    right_renames: &[(String, String)],
    baseline_left: &HashSet<&str>,
    baseline_right: &HashSet<&str>,
) -> CaseRenameSide {
    match mode {
        SyncMode::Echo | SyncMode::Contribute => CaseRenameSide::Right,
        SyncMode::Synchronize => {
            // Check exact baseline paths first; if an ancestor folder was already renamed
            // on one side, also check the path with that ancestor inverted back to its
            // original baseline casing so a child file's own basename change is detected.
            let l_inv = invert_renames_on_path(&left.relative_path, right_renames);
            let r_inv = invert_renames_on_path(&right.relative_path, left_renames);
            let in_base_l = baseline_left.contains(left.relative_path.as_str())
                || baseline_left.contains(l_inv.as_str());
            let in_base_r = baseline_right.contains(right.relative_path.as_str())
                || baseline_right.contains(r_inv.as_str());
            match (in_base_l, in_base_r) {
                (true, false) => CaseRenameSide::Left,
                (false, true) => CaseRenameSide::Right,
                _ => match conflict_policy {
                    ConflictPolicy::Right => CaseRenameSide::Left,
                    ConflictPolicy::NewerWins => {
                        if (right.modified_secs, right.modified_nanos)
                            > (left.modified_secs, left.modified_nanos)
                        {
                            CaseRenameSide::Left
                        } else {
                            CaseRenameSide::Right
                        }
                    }
                    ConflictPolicy::Left | ConflictPolicy::Ask | ConflictPolicy::KeepBoth => {
                        CaseRenameSide::Right
                    }
                },
            }
        }
    }
}

fn project_entries<'a>(
    entries: &'a [FileEntry],
    renames: &[(String, String)],
) -> (Cow<'a, [FileEntry]>, HashMap<String, String>) {
    if renames.is_empty() {
        return (Cow::Borrowed(entries), HashMap::new());
    }
    let mut projected = Vec::with_capacity(entries.len());
    let mut disk_paths = HashMap::new();
    for entry in entries {
        let mut cloned = entry.clone();
        let next = apply_renames_to_path(&entry.relative_path, renames);
        if next != entry.relative_path {
            disk_paths.insert(next.clone(), entry.relative_path.clone());
            cloned.relative_path = next;
        }
        projected.push(cloned);
    }
    projected.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    (Cow::Owned(projected), disk_paths)
}

pub(crate) fn has_ancestor_in(dirs: &HashSet<&str>, path: &str) -> bool {
    let mut current = path;
    while let Some((parent, _)) = current.rsplit_once('/') {
        if dirs.contains(parent) {
            return true;
        }
        current = parent;
    }
    false
}

fn verify_no_unscanned_collisions(
    side_label: &str,
    other_label: &str,
    entries: &[FileEntry],
    other_entries: &[FileEntry],
    other_root: &Path,
    other_renames: &[(String, String)],
    cancel: &AtomicBool,
) -> Result<(), String> {
    let mut absent_dirs: HashSet<&str> = HashSet::new();
    let track_absent = other_renames.is_empty();
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        if other_entries
            .binary_search_by(|candidate| candidate.relative_path.cmp(&entry.relative_path))
            .is_ok()
        {
            continue;
        }
        if track_absent && has_ancestor_in(&absent_dirs, &entry.relative_path) {
            if entry.is_dir {
                absent_dirs.insert(entry.relative_path.as_str());
            }
            continue;
        }
        let inverted = if other_renames.is_empty() {
            Cow::Borrowed(entry.relative_path.as_str())
        } else {
            Cow::Owned(invert_renames_on_path(&entry.relative_path, other_renames))
        };
        let probes: [&str; 2] = if inverted.as_ref() != entry.relative_path {
            [inverted.as_ref(), &entry.relative_path]
        } else {
            [&entry.relative_path, &entry.relative_path]
        };
        let count = if inverted.as_ref() != entry.relative_path { 2 } else { 1 };
        for probe in &probes[..count] {
            let path = join_relative(other_root, probe);
            match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if track_absent && entry.is_dir {
                        absent_dirs.insert(entry.relative_path.as_str());
                    }
                }
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(format!(
                        "Cannot plan sync: {side_label} '{}' maps to an existing unscanned link on {other_label}. Remove or rename the link and try again.",
                        entry.relative_path
                    ));
                }
                Ok(_) => {
                    if let Some(actual) =
                        path_normalization::actual_disk_relative_path(other_root, probe)
                    {
                        if actual != entry.relative_path {
                            return Err(format!(
                                "Cannot plan sync: {side_label} '{}' maps to an existing unscanned {other_label} entry '{actual}'. Review your filters or rename one side.",
                                entry.relative_path
                            ));
                        }
                    }
                    return Err(format!(
                        "Cannot plan sync: {side_label} '{}' maps to an existing unscanned entry on {other_label}. Review your filters or rename one side.",
                        entry.relative_path
                    ));
                }
                Err(error) => {
                    return Err(format!(
                        "Cannot plan sync: cannot safely check name '{}': {error}",
                        entry.relative_path
                    ));
                }
            }
        }
    }
    Ok(())
}

fn collect_case_mismatch_candidates(
    left: &[FileEntry],
    right: &[FileEntry],
    left_folded: &CaseFoldedOrder<'_>,
    right_folded: &CaseFoldedOrder<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<(usize, usize)>, String> {
    if left.is_empty() || right.is_empty() {
        return Ok(Vec::new());
    }

    let mut candidates = Vec::new();
    let mut li = 0usize;
    let mut ri = 0usize;
    while li < left_folded.items.len() && ri < right_folded.items.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        let l_head = &left_folded.items[li];
        let r_head = &right_folded.items[ri];

        let mut l_end = li + 1;
        while l_end < left_folded.items.len()
            && compare_case_folded_slices(
                left_folded,
                l_head,
                left_folded,
                &left_folded.items[l_end],
            )? == std::cmp::Ordering::Equal
        {
            l_end += 1;
        }
        let mut r_end = ri + 1;
        while r_end < right_folded.items.len()
            && compare_case_folded_slices(
                right_folded,
                r_head,
                right_folded,
                &right_folded.items[r_end],
            )? == std::cmp::Ordering::Equal
        {
            r_end += 1;
        }

        match compare_case_folded_slices(left_folded, l_head, right_folded, r_head)? {
            std::cmp::Ordering::Less => li = l_end,
            std::cmp::Ordering::Greater => ri = r_end,
            std::cmp::Ordering::Equal => {
                let l_group = &left_folded.items[li..l_end];
                let r_group = &right_folded.items[ri..r_end];
                if l_group.len() == 1 && r_group.len() == 1 {
                    let l_idx = l_group[0].index;
                    let r_idx = r_group[0].index;
                    if left[l_idx].relative_path != right[r_idx].relative_path {
                        candidates.push((l_idx, r_idx));
                    }
                } else {
                    for l_item in l_group {
                        let l_path = &left[l_item.index].relative_path;
                        let exact_on_right = r_group
                            .iter()
                            .any(|r_item| right[r_item.index].relative_path == *l_path);
                        if exact_on_right {
                            continue;
                        }
                        for r_item in r_group {
                            let r_path = &right[r_item.index].relative_path;
                            let exact_on_left = l_group
                                .iter()
                                .any(|other| left[other.index].relative_path == *r_path);
                            if !exact_on_left {
                                candidates.push((l_item.index, r_item.index));
                            }
                        }
                    }
                }
                li = l_end;
                ri = r_end;
            }
        }
    }

    candidates.sort_by(|(la, _), (lb, _)| {
        let pa = &left[*la].relative_path;
        let pb = &left[*lb].relative_path;
        path_depth(pa).cmp(&path_depth(pb)).then_with(|| pa.cmp(pb))
    });
    Ok(candidates)
}

#[cfg(windows)]
struct CaseFoldedItem<'a> {
    index: usize,
    raw: &'a str,
    wide_offset: usize,
    wide_len: u32,
}

#[cfg(windows)]
struct CaseFoldedOrder<'a> {
    items: Vec<CaseFoldedItem<'a>>,
    wide: Vec<u16>,
}

#[cfg(windows)]
impl<'a> CaseFoldedOrder<'a> {
    fn slice(&self, item: &CaseFoldedItem<'_>) -> &[u16] {
        &self.wide[item.wide_offset..item.wide_offset + item.wide_len as usize]
    }
}

#[cfg(not(windows))]
struct CaseFoldedItem<'a> {
    index: usize,
    raw: &'a str,
    lower: String,
}

#[cfg(not(windows))]
struct CaseFoldedOrder<'a> {
    items: Vec<CaseFoldedItem<'a>>,
}

#[cfg(windows)]
fn build_case_folded_order<'a>(
    entries: &'a [FileEntry],
    cancel: &AtomicBool,
) -> Result<CaseFoldedOrder<'a>, String> {
    use std::os::windows::ffi::OsStrExt;
    if entries.is_empty() {
        return Ok(CaseFoldedOrder { items: Vec::new(), wide: Vec::new() });
    }
    let total_units: usize = entries.iter().map(|entry| entry.relative_path.len()).sum();
    let mut wide = Vec::with_capacity(total_units);
    let mut items = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        if index.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        let wide_offset = wide.len();
        wide.extend(std::ffi::OsStr::new(&entry.relative_path).encode_wide());
        let wide_len = u32::try_from(wide.len() - wide_offset)
            .map_err(|_| "Cannot safely compare a long file name".to_string())?;
        items.push(CaseFoldedItem {
            index,
            raw: entry.relative_path.as_str(),
            wide_offset,
            wide_len,
        });
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("scan cancelled".into());
    }
    let mut failed = false;
    items.sort_by(|a, b| {
        let a_wide = &wide[a.wide_offset..a.wide_offset + a.wide_len as usize];
        let b_wide = &wide[b.wide_offset..b.wide_offset + b.wide_len as usize];
        match compare_windows_ordinal(a_wide, b_wide) {
            Ok(std::cmp::Ordering::Equal) => a.raw.cmp(b.raw),
            Ok(ord) => ord,
            Err(_) => {
                failed = true;
                std::cmp::Ordering::Equal
            }
        }
    });
    if failed {
        return Err("Cannot safely compare file names on this Windows filesystem".into());
    }
    Ok(CaseFoldedOrder { items, wide })
}

#[cfg(not(windows))]
fn build_case_folded_order<'a>(
    entries: &'a [FileEntry],
    cancel: &AtomicBool,
) -> Result<CaseFoldedOrder<'a>, String> {
    if entries.is_empty() {
        return Ok(CaseFoldedOrder { items: Vec::new() });
    }
    let mut items = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        if index.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        items.push(CaseFoldedItem {
            index,
            raw: entry.relative_path.as_str(),
            lower: entry.relative_path.to_lowercase(),
        });
    }
    items.sort_by(|a, b| a.lower.cmp(&b.lower).then_with(|| a.raw.cmp(b.raw)));
    Ok(CaseFoldedOrder { items })
}

#[cfg(windows)]
fn compare_case_folded_slices(
    a_order: &CaseFoldedOrder<'_>,
    a: &CaseFoldedItem<'_>,
    b_order: &CaseFoldedOrder<'_>,
    b: &CaseFoldedItem<'_>,
) -> Result<std::cmp::Ordering, String> {
    compare_windows_ordinal(a_order.slice(a), b_order.slice(b))
}

#[cfg(not(windows))]
fn compare_case_folded_slices(
    _a_order: &CaseFoldedOrder<'_>,
    a: &CaseFoldedItem<'_>,
    _b_order: &CaseFoldedOrder<'_>,
    b: &CaseFoldedItem<'_>,
) -> Result<std::cmp::Ordering, String> {
    Ok(a.lower.cmp(&b.lower))
}

#[cfg(windows)]
fn compare_windows_ordinal(a: &[u16], b: &[u16]) -> Result<std::cmp::Ordering, String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn CompareStringOrdinal(
            a: *const u16,
            a_len: i32,
            b: *const u16,
            b_len: i32,
            ignore_case: i32,
        ) -> i32;
    }
    let a_len =
        i32::try_from(a.len()).map_err(|_| "Cannot safely compare a long file name".to_string())?;
    let b_len =
        i32::try_from(b.len()).map_err(|_| "Cannot safely compare a long file name".to_string())?;
    match unsafe { CompareStringOrdinal(a.as_ptr(), a_len, b.as_ptr(), b_len, 1) } {
        1 => Ok(std::cmp::Ordering::Less),
        2 => Ok(std::cmp::Ordering::Equal),
        3 => Ok(std::cmp::Ordering::Greater),
        _ => Err("Cannot safely compare file names on this Windows filesystem".into()),
    }
}

// Windows ordinal comparison reflects the platform's case mapping. A pair of
// distinct incoming spellings may collide even while both targets are absent.
// Until destination directory semantics are known, reject that ambiguity.
#[cfg(all(windows, test))]
fn validate_prospective_windows_names(
    entries: &[FileEntry],
    target_root: &Path,
    side_label: &str,
    other_label: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if entries.len() < 2 {
        return Ok(());
    }
    let names = build_case_folded_order(entries, cancel)?;
    validate_prospective_windows_names_order(&names, target_root, side_label, other_label, cancel)
}

#[cfg(windows)]
fn validate_prospective_windows_names_order(
    names: &CaseFoldedOrder<'_>,
    target_root: &Path,
    side_label: &str,
    other_label: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if names.items.len() < 2 {
        return Ok(());
    }
    for (idx, pair) in names.items.windows(2).enumerate() {
        if idx.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        if pair[0].raw != pair[1].raw
            && compare_windows_ordinal(names.slice(&pair[0]), names.slice(&pair[1]))?
                == std::cmp::Ordering::Equal
        {
            let mut parent = target_root.to_path_buf();
            for (a, b) in pair[0].raw.split('/').zip(pair[1].raw.split('/')) {
                if a != b {
                    break;
                }
                parent.push(a);
            }
            // Walk up to the nearest existing ancestor inside target_root so absent
            // subdirectories inherit their parent directory's case-sensitivity policy.
            while !parent.exists() && parent != target_root {
                if !parent.pop() {
                    break;
                }
            }
            if !windows_directory_case_sensitive(&parent)? {
                return Err(format!(
                    "Cannot plan sync: {side_label} contains both '{}' and '{}', which map to the same destination on {other_label}. Rename one of them.",
                    pair[0].raw, pair[1].raw
                ));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn windows_directory_case_sensitive(path: &Path) -> Result<bool, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileCaseSensitiveInfo, GetFileInformationByHandleEx, FILE_FLAG_BACKUP_SEMANTICS,
    };
    let dir = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|e| {
            format!("Cannot establish destination case sensitivity for '{}': {e}", path.display())
        })?;
    let mut flags: u32 = 0;
    let ok = unsafe {
        GetFileInformationByHandleEx(
            dir.as_raw_handle() as _,
            FileCaseSensitiveInfo,
            (&mut flags as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        // FAT32, exFAT, and some SMB/NAS shares do not support FileCaseSensitiveInfo
        // (ERROR_INVALID_FUNCTION=1, ERROR_NOT_SUPPORTED=50, ERROR_INVALID_PARAMETER=87);
        // treat them as standard case-insensitive Windows volumes.
        if matches!(err.raw_os_error(), Some(1 | 50 | 87)) {
            return Ok(false);
        }
        return Err(format!(
            "Cannot establish destination case sensitivity for '{}': {err}",
            path.display(),
        ));
    }
    Ok(flags & 1 != 0)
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
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn matches_filter_rules(relative_path: &str, filters: &Filters) -> bool {
        let include = build_glob_set(&filters.include).ok().flatten();
        let exclude = build_glob_set(&filters.exclude).ok().flatten();
        matches_filters(relative_path, include.as_ref(), exclude.as_ref())
    }

    #[test]
    fn matches_include_and_exclude() {
        let filters = Filters { include: vec!["*.txt".into()], exclude: vec!["*.tmp".into()] };
        assert!(matches_filter_rules("notes.txt", &filters));
        assert!(matches_filter_rules("sub/notes.txt", &filters));
        assert!(!matches_filter_rules("notes.tmp", &filters));
        assert!(!matches_filter_rules("image.png", &filters));
    }

    #[cfg(windows)]
    #[test]
    fn prospective_case_aliases_follow_destination_parent_semantics() {
        let root = tempfile::TempDir::new().unwrap();
        let seed = root.path().join("seed");
        std::fs::write(&seed, b"a").unwrap();
        let mut entry = scan_directory(root.path(), &Filters::default()).unwrap().entries.remove(0);
        entry.relative_path = "Name".into();
        let mut other = entry.clone();
        other.relative_path = "name".into();
        let sensitive = windows_directory_case_sensitive(root.path()).unwrap();
        assert_eq!(
            validate_prospective_windows_names(
                &[entry.clone(), other.clone()],
                root.path(),
                "left",
                "right",
                &NEVER_CANCEL
            )
            .is_ok(),
            sensitive
        );
        assert_eq!(
            validate_prospective_windows_names(
                &[other, entry],
                root.path(),
                "left",
                "right",
                &NEVER_CANCEL
            )
            .is_ok(),
            sensitive
        );
    }

    #[cfg(unix)]
    #[test]
    fn name_mapping_rejects_dangling_symlink_without_modifying_it() {
        use std::os::unix::fs::symlink;
        let root = tempfile::TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("name"), b"source").unwrap();
        let link = right.join("name");
        symlink("missing-target", &link).unwrap();
        let entries = scan_directory(&left, &Filters::default()).unwrap().entries;
        assert!(validate_name_mapping(&left, &right, &entries, &[]).is_err());
        assert_eq!(std::fs::read_link(&link).unwrap(), std::path::PathBuf::from("missing-target"));
    }

    #[test]
    fn name_mapping_uses_destination_filesystem_rules() {
        let root = tempfile::TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("Name"), b"a").unwrap();
        std::fs::write(right.join("name"), b"b").unwrap();
        let l = scan_directory(&left, &Filters::default()).unwrap();
        let r = scan_directory(&right, &Filters::default()).unwrap();
        let reconciled = validate_name_mapping(&left, &right, &l.entries, &r.entries).unwrap();
        if right.join("Name").exists() {
            assert_eq!(
                reconciled.renames,
                vec![CaseRename {
                    side: CaseRenameSide::Right,
                    from: "name".into(),
                    to: "Name".into(),
                    original_from: "name".into(),
                    is_dir: false,
                }]
            );
        } else {
            assert!(reconciled.renames.is_empty());
        }
    }

    #[test]
    fn empty_include_matches_all_non_excluded() {
        let filters = Filters { include: vec![], exclude: vec!["*.tmp".into()] };
        assert!(matches_filter_rules("any.bin", &filters));
        assert!(!matches_filter_rules("skip.tmp", &filters));
    }

    #[test]
    fn cancelled_scan_stops_before_walking() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("a.txt"), "hello").expect("write");

        let cancel = AtomicBool::new(true);
        let error = scan_directory_cancellable(root, &Filters::default(), &cancel)
            .expect_err("cancelled scan");

        assert!(matches!(error, ScanError::Cancelled));
        assert_eq!(error.to_string(), "cancelled");
    }

    #[test]
    fn uncancelled_scan_still_returns_entries() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("a.txt"), "hello").expect("write");

        let cancel = AtomicBool::new(false);
        let output = scan_directory_cancellable(root, &Filters::default(), &cancel).expect("scan");

        assert_eq!(output.entries.len(), 1);
    }

    #[test]
    fn scan_directory_collects_files_and_dirs() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("sub")).expect("mkdir");
        fs::write(root.join("a.txt"), "hello").expect("write");
        fs::write(root.join("sub/b.txt"), "world").expect("write");
        fs::write(root.join("skip.tmp"), "x").expect("write");

        let filters = Filters { include: vec![], exclude: vec!["*.tmp".into()] };
        let output = scan_directory(root, &filters).expect("scan");
        let paths: Vec<_> = output.entries.iter().map(|e| e.relative_path.as_str()).collect();
        assert!(paths.contains(&"a.txt"));
        assert!(paths.contains(&"sub"));
        assert!(paths.contains(&"sub/b.txt"));
        assert!(!paths.contains(&"skip.tmp"));
        assert_eq!(output.skipped_entries, 0);
        assert!(output.warnings.is_empty());
    }

    #[test]
    #[cfg(all(unix, not(target_os = "linux")))]
    fn scan_directory_records_warning_for_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("readable.txt"), "ok").expect("write");
        let secret = root.join("secret.txt");
        fs::write(&secret, "hidden").expect("write");
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).expect("chmod");

        let output = scan_directory(root, &Filters::default()).expect("scan");
        assert!(output.skipped_entries >= 1);
        assert!(output.warnings.iter().any(|w| w.contains("secret.txt")));

        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).expect("restore");
    }

    #[test]
    fn scan_warning_list_is_capped() {
        let mut warnings = Vec::new();
        let root = Path::new("/tmp/root");
        for i in 0..60 {
            let path = format!("/tmp/root/file{i}.txt");
            push_scan_warning(&mut warnings, root, Some(Path::new(&path)), "walk failed");
        }
        append_overflow_summary(&mut warnings, 60);
        assert_eq!(warnings.len(), MAX_SCAN_WARNINGS + 1);
        assert!(warnings.last().unwrap().contains("10 more skipped"));
    }

    #[test]
    fn destructive_scan_guard_blocks_echo_when_skips_present() {
        let left = ScanOutput {
            entries: vec![],
            skipped_entries: 1,
            warnings: vec!["secret.txt: metadata unavailable".into()],
        };
        let right = ScanOutput { entries: vec![], skipped_entries: 0, warnings: vec![] };
        assert!(assert_destructive_scan_allowed(SyncMode::Echo, &left, &right).is_err());
        assert!(assert_destructive_scan_allowed(SyncMode::Contribute, &left, &right).is_ok());
    }

    #[test]
    fn scan_populates_modified_nanos_from_metadata() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        fs::write(root.join("a.txt"), "hello").expect("write");

        let output = scan_directory(root, &Filters::default()).expect("scan");
        let entry = output.entries.iter().find(|e| e.relative_path == "a.txt").expect("entry");

        let meta = fs::metadata(root.join("a.txt")).expect("metadata");
        let (secs, nanos) = metadata_modified(&meta);
        assert_eq!(entry.modified_secs, secs);
        assert_eq!(entry.modified_nanos, nanos);
    }

    #[test]
    fn scan_skips_syncforge_temp_files_but_keeps_user_files() {
        let copy_tmp = format!(".syncforge-{}.tmp", uuid::Uuid::new_v4());
        let export_tmp = format!(".syncforge-export-{}.tmp", uuid::Uuid::new_v4());
        assert!(is_syncforge_temp_file(&copy_tmp));
        assert!(is_syncforge_temp_file(&export_tmp));
        assert!(!is_syncforge_temp_file(".syncforge-notes.txt"));
        assert!(!is_syncforge_temp_file("normal.txt"));

        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        fs::write(root.join(&copy_tmp), "partial").expect("write");
        fs::write(root.join(&export_tmp), "export").expect("write");
        fs::write(root.join("normal.txt"), "data").expect("write");

        let output = scan_directory(root, &Filters::default()).expect("scan");
        let names: Vec<_> = output.entries.iter().map(|e| e.relative_path.as_str()).collect();
        assert!(!names.contains(&copy_tmp.as_str()));
        assert!(!names.contains(&export_tmp.as_str()));
        assert!(names.contains(&"normal.txt"));
    }

    #[test]
    fn reconcile_folder_case_mismatch_emits_single_folder_rename_and_projects_children() {
        let root = TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        fs::create_dir_all(left.join("done")).unwrap();
        fs::create_dir_all(right.join("Done")).unwrap();
        fs::write(left.join("done/a.txt"), b"same").unwrap();
        fs::write(left.join("done/b.txt"), b"same2").unwrap();
        fs::write(right.join("Done/a.txt"), b"same").unwrap();
        fs::write(right.join("Done/b.txt"), b"same2").unwrap();

        let l = scan_directory(&left, &Filters::default()).unwrap();
        let r = scan_directory(&right, &Filters::default()).unwrap();
        let reconciled = reconcile_name_mapping_cancellable(
            &left,
            &right,
            &l.entries,
            &r.entries,
            SyncMode::Echo,
            ConflictPolicy::Left,
            &Filters::default(),
            None,
            &NEVER_CANCEL,
        )
        .unwrap();

        if right.join("done").exists() {
            assert_eq!(
                reconciled.renames,
                vec![CaseRename {
                    side: CaseRenameSide::Right,
                    from: "Done".into(),
                    to: "done".into(),
                    original_from: "Done".into(),
                    is_dir: true,
                }]
            );
            assert_eq!(
                reconciled.right_disk_paths.get("done/a.txt").map(String::as_str),
                Some("Done/a.txt")
            );
            assert!(reconciled.right_entries.iter().any(|e| e.relative_path == "done/b.txt"));
        } else {
            assert!(reconciled.renames.is_empty());
        }
    }

    #[test]
    fn reconcile_nested_multilevel_case_mismatch_orders_shallowest_first() {
        let root = TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        fs::create_dir_all(left.join("A/B")).unwrap();
        fs::create_dir_all(right.join("a/b")).unwrap();
        fs::write(left.join("A/B/file.txt"), b"hello").unwrap();
        fs::write(right.join("a/b/File.txt"), b"hello").unwrap();

        let l = scan_directory(&left, &Filters::default()).unwrap();
        let r = scan_directory(&right, &Filters::default()).unwrap();
        let reconciled = reconcile_name_mapping_cancellable(
            &left,
            &right,
            &l.entries,
            &r.entries,
            SyncMode::Echo,
            ConflictPolicy::Left,
            &Filters::default(),
            None,
            &NEVER_CANCEL,
        )
        .unwrap();

        if right.join("A").exists() {
            assert_eq!(
                reconciled.renames,
                vec![
                    CaseRename {
                        side: CaseRenameSide::Right,
                        from: "a".into(),
                        to: "A".into(),
                        original_from: "a".into(),
                        is_dir: true,
                    },
                    CaseRename {
                        side: CaseRenameSide::Right,
                        from: "A/b".into(),
                        to: "A/B".into(),
                        original_from: "a/b".into(),
                        is_dir: true,
                    },
                    CaseRename {
                        side: CaseRenameSide::Right,
                        from: "A/B/File.txt".into(),
                        to: "A/B/file.txt".into(),
                        original_from: "a/b/File.txt".into(),
                        is_dir: false,
                    },
                ]
            );
            assert_eq!(
                reconciled.right_disk_paths.get("A/B/file.txt").map(String::as_str),
                Some("a/b/File.txt")
            );
        } else {
            assert!(reconciled.renames.is_empty());
        }
    }

    #[test]
    fn reconcile_file_vs_folder_case_collision_returns_clear_error() {
        let root = TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(right.join("Done")).unwrap();
        fs::write(left.join("done"), b"file").unwrap();

        let l = scan_directory(&left, &Filters::default()).unwrap();
        let r = scan_directory(&right, &Filters::default()).unwrap();
        let res = reconcile_name_mapping_cancellable(
            &left,
            &right,
            &l.entries,
            &r.entries,
            SyncMode::Echo,
            ConflictPolicy::Left,
            &Filters::default(),
            None,
            &NEVER_CANCEL,
        );
        if right.join("done").exists() {
            let err = res.unwrap_err();
            assert!(err.contains("left file 'done'"), "{err}");
            assert!(err.contains("right folder 'Done'"), "{err}");
        } else {
            assert!(res.is_ok());
        }
    }

    #[test]
    fn reconcile_unscanned_filtered_collision_reports_side_and_disk_spelling() {
        let root = TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        fs::create_dir_all(left.join("done")).unwrap();
        fs::create_dir_all(right.join("Done")).unwrap();
        fs::write(left.join("done/item.txt"), b"a").unwrap();
        fs::write(right.join("Done/item.txt"), b"b").unwrap();

        let l = scan_directory(&left, &Filters::default()).unwrap();
        let right_filters =
            Filters { include: vec![], exclude: vec!["Done".into(), "Done/**".into()] };
        let r = scan_directory(&right, &right_filters).unwrap();
        assert!(r.entries.is_empty());

        let res = reconcile_name_mapping_cancellable(
            &left,
            &right,
            &l.entries,
            &r.entries,
            SyncMode::Echo,
            ConflictPolicy::Left,
            &right_filters,
            None,
            &NEVER_CANCEL,
        );
        if right.join("done").exists() {
            let err = res.unwrap_err();
            assert!(err.contains("left 'done'"), "{err}");
            assert!(err.contains("right entry 'Done'"), "{err}");
        } else {
            assert!(res.is_ok());
        }
    }

    #[test]
    fn reconcile_borrows_entries_when_no_renames_needed() {
        let root = TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        fs::create_dir_all(left.join("sub")).unwrap();
        fs::create_dir_all(&right).unwrap();
        fs::write(left.join("sub/file.txt"), b"hello").unwrap();

        let l = scan_directory(&left, &Filters::default()).unwrap();
        let r = scan_directory(&right, &Filters::default()).unwrap();
        let reconciled = reconcile_name_mapping_cancellable(
            &left,
            &right,
            &l.entries,
            &r.entries,
            SyncMode::Echo,
            ConflictPolicy::Left,
            &Filters::default(),
            None,
            &NEVER_CANCEL,
        )
        .unwrap();

        assert!(reconciled.renames.is_empty());
        assert!(matches!(reconciled.left_entries, Cow::Borrowed(_)));
        assert!(matches!(reconciled.right_entries, Cow::Borrowed(_)));
    }

    #[test]
    fn verify_no_unscanned_collisions_skips_absent_subtrees_and_detects_filtered_files() {
        let root = TempDir::new().unwrap();
        let left = root.path().join("left");
        let right = root.path().join("right");
        fs::create_dir_all(left.join("absent/nested/deep")).unwrap();
        fs::write(left.join("absent/nested/deep/a.txt"), b"a").unwrap();
        fs::create_dir_all(left.join("present")).unwrap();
        fs::write(left.join("present/ok.txt"), b"ok").unwrap();

        fs::create_dir_all(right.join("present")).unwrap();

        let l = scan_directory(&left, &Filters::default()).unwrap();
        let r = scan_directory(&right, &Filters::default()).unwrap();
        verify_no_unscanned_collisions(
            "left",
            "right",
            &l.entries,
            &r.entries,
            &right,
            &[],
            &NEVER_CANCEL,
        )
        .unwrap();

        // An unscanned file inside an existing folder must still be detected.
        fs::write(right.join("present/ok.txt"), b"filtered-on-right").unwrap();
        let err = verify_no_unscanned_collisions(
            "left",
            "right",
            &l.entries,
            &r.entries,
            &right,
            &[],
            &NEVER_CANCEL,
        )
        .unwrap_err();
        assert!(err.contains("present/ok.txt"), "{err}");
    }
}
