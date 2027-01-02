use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::engine::join_relative;
use crate::models::{ConflictPolicy, FileEntry, Filters, SyncAction, SyncBaseline, SyncMode};

use super::CANCEL_CHECK_INTERVAL;
#[cfg(test)]
use super::NEVER_CANCEL;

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

#[cfg(test)]
pub fn validate_name_mapping<'a>(
    left_root: &Path,
    right_root: &Path,
    left: &'a [FileEntry],
    right: &'a [FileEntry],
) -> Result<ReconciledMapping<'a>, String> {
    reconcile_name_mapping_cancellable(
        ReconcileSides { left_root, right_root, left, right },
        SyncMode::Echo,
        ConflictPolicy::Left,
        &Filters::default(),
        None,
        &NEVER_CANCEL,
    )
}

/// Roots and scanned entry slices for both sides of a sync pair.
pub struct ReconcileSides<'r, 'a> {
    pub left_root: &'r Path,
    pub right_root: &'r Path,
    pub left: &'a [FileEntry],
    pub right: &'a [FileEntry],
}

/// Reconciles case-only path mismatches between `left` and `right` and verifies
/// that no scanned entry maps to an existing unscanned or linked entry on the opposite volume.
pub fn reconcile_name_mapping_cancellable<'a>(
    sides: ReconcileSides<'_, 'a>,
    mode: SyncMode,
    conflict_policy: ConflictPolicy,
    filters: &Filters,
    baseline: Option<&SyncBaseline>,
    cancel: &AtomicBool,
) -> Result<ReconciledMapping<'a>, String> {
    let ReconcileSides { left_root, right_root, left, right } = sides;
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
            crate::fs_identity::same_file_identity(&r_disk, &l_on_right).map_err(|e| {
                format!("Cannot plan sync: cannot safely check name '{}': {e}", l.relative_path)
            })?;
        let left_aliases =
            crate::fs_identity::same_file_identity(&l_disk, &r_on_left).map_err(|e| {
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
            &RenameHistory {
                left_renames: &left_renames,
                right_renames: &right_renames,
                baseline_left: &baseline_left,
                baseline_right: &baseline_right,
            },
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
                    crate::fs_identity::same_file_identity(&disk_source_path, &disk_target_path)
                        .map_err(|e| {
                            format!("Cannot plan sync: cannot safely check name '{to_proj}': {e}")
                        })?;
                if !same {
                    let detail =
                        crate::fs_identity::actual_disk_relative_path(losing_root, &disk_target)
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

struct RenameHistory<'a> {
    left_renames: &'a [(String, String)],
    right_renames: &'a [(String, String)],
    baseline_left: &'a HashSet<&'a str>,
    baseline_right: &'a HashSet<&'a str>,
}

fn choose_rename_side(
    mode: SyncMode,
    conflict_policy: ConflictPolicy,
    left: &FileEntry,
    right: &FileEntry,
    history: &RenameHistory<'_>,
) -> CaseRenameSide {
    match mode {
        SyncMode::Echo | SyncMode::Contribute => CaseRenameSide::Right,
        SyncMode::Synchronize => {
            // Check exact baseline paths first; if an ancestor folder was already renamed
            // on one side, also check the path with that ancestor inverted back to its
            // original baseline casing so a child file's own basename change is detected.
            let l_inv = invert_renames_on_path(&left.relative_path, history.right_renames);
            let r_inv = invert_renames_on_path(&right.relative_path, history.left_renames);
            let in_base_l = history.baseline_left.contains(left.relative_path.as_str())
                || history.baseline_left.contains(l_inv.as_str());
            let in_base_r = history.baseline_right.contains(right.relative_path.as_str())
                || history.baseline_right.contains(r_inv.as_str());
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

pub(super) fn verify_no_unscanned_collisions(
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
                        crate::fs_identity::actual_disk_relative_path(other_root, probe)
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
pub(super) fn validate_prospective_windows_names(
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
pub(super) fn windows_directory_case_sensitive(path: &Path) -> Result<bool, String> {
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
