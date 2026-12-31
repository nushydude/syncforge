use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::hashing;
use crate::models::{
    ConflictPolicy, ConflictResolution, FileEntry, SyncAction, SyncBaseline, SyncMode, SyncPlan,
};
use crate::scanner::ScanIntegrity;

/// Reports `(files hashed, latest path)` while planning reads file contents.
pub type HashProgress<'a> = Box<dyn FnMut(u64, &str) + 'a>;

/// Options for comparing file entries during sync planning.
pub struct DiffOptions<'a> {
    pub left_root: Option<PathBuf>,
    pub right_root: Option<PathBuf>,
    /// Hash file contents when size and modification time already match.
    ///
    /// Off by default. Once the scanner records nanosecond timestamps, an exact
    /// size + mtime match is taken as identical: hashing would only catch a file
    /// changed without altering either, and it costs a full read of both copies
    /// of every matching file — minutes of disk I/O on a large in-sync pair.
    pub content_hash_compare: bool,
    /// Maximum file size (bytes) eligible for content hashing (exclusive upper bound).
    pub content_hash_max_bytes: u64,
    /// Stops content hashing when set. Planning a large pair reads a lot of file
    /// data, so a cancel must be honoured here and not only during the walk.
    pub cancel: Option<&'a AtomicBool>,
    /// Called as files are hashed. Without it a long planning pass looks frozen,
    /// because the walk counters have already stopped moving by then.
    pub hash_progress: Option<HashProgress<'a>>,
    /// Maps projected relative path -> actual pre-rename on-disk relative path (left side).
    pub left_disk_paths: Option<&'a HashMap<String, String>>,
    /// Maps projected relative path -> actual pre-rename on-disk relative path (right side).
    pub right_disk_paths: Option<&'a HashMap<String, String>>,
    /// Planned case-only renames `(from, to)` on the left side, used to project deleted baseline entries.
    pub left_renames: Option<&'a [(String, String)]>,
    /// Planned case-only renames `(from, to)` on the right side, used to project deleted baseline entries.
    pub right_renames: Option<&'a [(String, String)]>,
}

impl std::fmt::Debug for DiffOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffOptions")
            .field("left_root", &self.left_root)
            .field("right_root", &self.right_root)
            .field("content_hash_compare", &self.content_hash_compare)
            .field("content_hash_max_bytes", &self.content_hash_max_bytes)
            .field("cancel", &self.cancel)
            .field("hash_progress", &self.hash_progress.is_some())
            .field("left_disk_paths", &self.left_disk_paths.map(HashMap::len))
            .field("right_disk_paths", &self.right_disk_paths.map(HashMap::len))
            .finish()
    }
}

impl Default for DiffOptions<'_> {
    fn default() -> Self {
        Self {
            left_root: None,
            right_root: None,
            content_hash_compare: false,
            content_hash_max_bytes: 50 * 1024 * 1024,
            cancel: None,
            hash_progress: None,
            left_disk_paths: None,
            right_disk_paths: None,
            left_renames: None,
            right_renames: None,
        }
    }
}

impl DiffOptions<'_> {
    /// True when a caller asked to stop; planning reads file data, so callers
    /// must be able to interrupt it.
    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum EntrySide {
    Left,
    Right,
    Snapshot,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct HashKey {
    side: EntrySide,
    relative_path: String,
    size: u64,
    modified_secs: i64,
    modified_nanos: u32,
}

struct DiffContext<'a> {
    options: &'a DiffOptions<'a>,
    hashes: RefCell<HashMap<HashKey, Result<String, String>>>,
    hash_warnings: RefCell<Vec<String>>,
    hashed_files: std::cell::Cell<u64>,
    hash_progress: RefCell<Option<HashProgress<'a>>>,
}

#[allow(clippy::too_many_arguments)]
pub fn build_sync_plan(
    pair_id: &str,
    mode: SyncMode,
    conflict_policy: ConflictPolicy,
    left: &[FileEntry],
    right: &[FileEntry],
    baseline: Option<&SyncBaseline>,
    scan: ScanIntegrity,
    mut diff_options: DiffOptions<'_>,
) -> SyncPlan {
    let hash_progress = diff_options.hash_progress.take();
    let ctx = DiffContext {
        options: &diff_options,
        hashes: RefCell::new(HashMap::new()),
        hash_warnings: RefCell::new(Vec::new()),
        hashed_files: std::cell::Cell::new(0),
        hash_progress: RefCell::new(hash_progress),
    };
    let mut actions = Vec::new();
    let mut evidence: HashMap<String, &(FileEntry, FileEntry)> = HashMap::new();
    let orig_to_proj_left: HashMap<&str, &str> = diff_options
        .left_disk_paths
        .map(|m| m.iter().map(|(proj, orig)| (orig.as_str(), proj.as_str())).collect())
        .unwrap_or_default();
    let orig_to_proj_right: HashMap<&str, &str> = diff_options
        .right_disk_paths
        .map(|m| m.iter().map(|(proj, orig)| (orig.as_str(), proj.as_str())).collect())
        .unwrap_or_default();
    let left_renames = diff_options.left_renames.unwrap_or(&[]);
    let right_renames = diff_options.right_renames.unwrap_or(&[]);
    if let Some(baseline) = baseline {
        for entry in &baseline.entries {
            if ctx.options.cancelled() {
                break;
            }
            evidence.insert(entry.0.relative_path.clone(), entry);
            if let Some(&proj) = orig_to_proj_left.get(entry.0.relative_path.as_str()) {
                evidence.entry(proj.to_string()).or_insert(entry);
            }
            if let Some(&proj) = orig_to_proj_right.get(entry.1.relative_path.as_str()) {
                evidence.entry(proj.to_string()).or_insert(entry);
            }
            // Project baseline entries through planned folder/file renames even when one
            // side deleted the child file, so deletion detection and conflict checks still
            // find the baseline record under the new casing.
            if !left_renames.is_empty() {
                let proj =
                    crate::scanner::apply_renames_to_path(&entry.0.relative_path, left_renames);
                if proj != entry.0.relative_path {
                    evidence.entry(proj).or_insert(entry);
                }
            }
            if !right_renames.is_empty() {
                let proj =
                    crate::scanner::apply_renames_to_path(&entry.1.relative_path, right_renames);
                if proj != entry.1.relative_path {
                    evidence.entry(proj).or_insert(entry);
                }
            }
        }
    }

    for (path, l, r, _) in ThreeWayMerge::new(left, right, &[]) {
        if ctx.options.cancelled() {
            break;
        }
        match mode {
            SyncMode::Echo => {
                // Echo mirrors left → right; snapshot is not used for planning.
                plan_echo(&mut actions, path, l, r, &ctx);
            }
            SyncMode::Contribute => {
                plan_contribute(&mut actions, path, l, r, &ctx);
            }
            SyncMode::Synchronize => {
                plan_synchronize(
                    &mut actions,
                    path,
                    l,
                    r,
                    evidence.get(path).copied(),
                    conflict_policy,
                    &ctx,
                );
            }
        }
    }

    if !ctx.options.cancelled() {
        ensure_parent_dirs(&mut actions, mode, left, right, ctx.options);
    }
    // A filtered scan cannot establish complete membership of a physical tree.
    // Retain directories explicitly while allowing eligible file deletions.
    for action in &mut actions {
        if ctx.options.cancelled() {
            break;
        }
        let blocked = match action {
            SyncAction::DeleteLeft { path } => contains_directory(left, path),
            SyncAction::DeleteRight { path } => contains_directory(right, path),
            _ => false,
        };
        if blocked {
            *action = SyncAction::Skip {
                path: action.path().to_string(),
                reason: "directory retained because it may contain excluded or unplanned files"
                    .into(),
            };
        }
    }
    if !ctx.options.cancelled() {
        sort_actions(&mut actions);
    }

    let hash_warnings = ctx.hash_warnings.borrow().clone();
    SyncPlan {
        pair_id: pair_id.to_string(),
        actions,
        scanned_left: left.len() as u32,
        scanned_right: right.len() as u32,
        scan_skipped_left: scan.skipped_left,
        scan_skipped_right: scan.skipped_right,
        scan_warnings: scan.warnings.into_iter().chain(hash_warnings.iter().cloned()).collect(),
        requires_attention: scan.requires_attention || !hash_warnings.is_empty(),
        preview_file_errors: Default::default(),
    }
}

fn plan_echo(
    actions: &mut Vec<SyncAction>,
    path: &str,
    left: Option<&FileEntry>,
    right: Option<&FileEntry>,
    ctx: &DiffContext<'_>,
) {
    match (left, right) {
        (Some(l), None) if l.is_dir => {
            actions.push(SyncAction::CreateDirRight { path: path.to_string() });
        }
        (Some(l), None) if !l.is_dir => {
            actions.push(SyncAction::CopyLeftToRight { path: path.to_string() });
        }
        (Some(l), Some(r))
            if entries_differ(l, EntrySide::Left, r, EntrySide::Right, ctx) && !l.is_dir =>
        {
            actions.push(SyncAction::CopyLeftToRight { path: path.to_string() });
        }
        (Some(l), Some(r)) if l.is_dir && !r.is_dir => {
            actions.push(SyncAction::Skip {
                path: path.to_string(),
                reason: "folder on left conflicts with file on right; rename or remove one side"
                    .into(),
            });
        }
        (None, Some(_)) => {
            actions.push(SyncAction::DeleteRight { path: path.to_string() });
        }
        _ => {}
    }
}

fn plan_contribute(
    actions: &mut Vec<SyncAction>,
    path: &str,
    left: Option<&FileEntry>,
    right: Option<&FileEntry>,
    ctx: &DiffContext<'_>,
) {
    match (left, right) {
        (Some(l), None) if l.is_dir => {
            actions.push(SyncAction::CreateDirRight { path: path.to_string() });
        }
        (Some(l), None) if !l.is_dir => {
            actions.push(SyncAction::CopyLeftToRight { path: path.to_string() });
        }
        (Some(l), Some(r))
            if entries_differ(l, EntrySide::Left, r, EntrySide::Right, ctx) && !l.is_dir =>
        {
            actions.push(SyncAction::CopyLeftToRight { path: path.to_string() });
        }
        (Some(l), Some(r)) if l.is_dir && !r.is_dir => {
            actions.push(SyncAction::Skip {
                path: path.to_string(),
                reason: "folder on left conflicts with file on right; rename or remove one side"
                    .into(),
            });
        }
        (None, Some(_)) => {
            actions.push(SyncAction::Skip {
                path: path.to_string(),
                reason: "contribute mode does not delete".into(),
            });
        }
        _ => {}
    }
}

fn plan_synchronize(
    actions: &mut Vec<SyncAction>,
    path: &str,
    left: Option<&FileEntry>,
    right: Option<&FileEntry>,
    baseline: Option<&(FileEntry, FileEntry)>,
    conflict_policy: ConflictPolicy,
    ctx: &DiffContext<'_>,
) {
    match (left, right) {
        (Some(l), None) if l.is_dir => {
            actions.push(SyncAction::CreateDirRight { path: path.into() })
        }
        (None, Some(r)) if r.is_dir => {
            actions.push(SyncAction::CreateDirLeft { path: path.into() })
        }
        (Some(l), None) => {
            plan_one_sided_file(actions, path, l, true, baseline, conflict_policy, ctx)
        }
        (None, Some(r)) => {
            plan_one_sided_file(actions, path, r, false, baseline, conflict_policy, ctx)
        }
        (Some(l), Some(r)) if l.is_dir && r.is_dir => {}
        (Some(l), Some(r)) if !l.is_dir && !r.is_dir => {
            // Fast path: when a verified baseline already proves both sides matched and
            // neither side's size or nanosecond mtime changed since that baseline, skip
            // re-reading 100% of both trees unless explicit content hashing is requested
            // or either file's mtime falls within a 2-second racy-clean window of now
            // (guarding rapid same-size edits on coarse-timestamp volumes like FAT32/exFAT).
            if !ctx.options.content_hash_compare {
                if let Some((old_l, old_r)) = baseline.filter(|(a, b)| trusted_pair(a, b)) {
                    let l_meta_same = l.size == old_l.size
                        && l.modified_secs == old_l.modified_secs
                        && l.modified_nanos == old_l.modified_nanos;
                    let r_meta_same = r.size == old_r.size
                        && r.modified_secs == old_r.modified_secs
                        && r.modified_nanos == old_r.modified_nanos;
                    let now_secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_secs() as i64);
                    let racy_clean = now_secs.is_some_and(|now| {
                        now.saturating_sub(l.modified_secs).unsigned_abs() <= 2
                            || now.saturating_sub(r.modified_secs).unsigned_abs() <= 2
                    });
                    if l_meta_same && r_meta_same && !racy_clean {
                        return;
                    }
                }
            }
            let (left_hash, right_hash) =
                match (hash_entry(l, EntrySide::Left, ctx), hash_entry(r, EntrySide::Right, ctx)) {
                    (Some(Ok(left_hash)), Some(Ok(right_hash))) => (left_hash, right_hash),
                    _ => {
                        push_hash_warning(
                            &mut ctx.hash_warnings.borrow_mut(),
                            format!("{path}: live content comparison unavailable"),
                        );
                        actions.push(SyncAction::Skip {
                            path: path.into(),
                            reason: "content comparison unavailable".into(),
                        });
                        return;
                    }
                };
            if left_hash == right_hash {
                return;
            }
            if let Some((old_l, old_r)) = baseline.filter(|(a, b)| trusted_pair(a, b)) {
                let lc = !matches_baseline(l, EntrySide::Left, old_l, ctx);
                let rc = !matches_baseline(r, EntrySide::Right, old_r, ctx);
                match (lc, rc) {
                    (true, false) => {
                        actions.push(SyncAction::CopyLeftToRight { path: path.into() })
                    }
                    (false, true) => {
                        actions.push(SyncAction::CopyRightToLeft { path: path.into() })
                    }
                    // Divergent current content cannot be reconciled by leaving both untouched.
                    _ => apply_conflict_policy(actions, path, l, r, conflict_policy),
                }
            } else {
                apply_conflict_policy(actions, path, l, r, conflict_policy);
            }
        }
        (Some(l), Some(r)) if l.is_dir && !r.is_dir => {
            actions.push(SyncAction::Skip {
                path: path.into(),
                reason: "folder on left conflicts with file on right; rename or remove one side"
                    .into(),
            });
        }
        (Some(l), Some(r)) if !l.is_dir && r.is_dir => {
            actions.push(SyncAction::Skip {
                path: path.into(),
                reason: "file on left conflicts with folder on right; rename or remove one side"
                    .into(),
            });
        }
        _ => {}
    }
}

fn trusted_pair(left: &FileEntry, right: &FileEntry) -> bool {
    !left.is_dir
        && !right.is_dir
        && !left.deleted
        && !right.deleted
        && left.relative_path == right.relative_path
        && left
            .hash
            .as_ref()
            .is_some_and(|hash| !hash.is_empty() && right.hash.as_ref() == Some(hash))
}

// Historical metadata is side-specific; content is checked even when optional
// content comparison is disabled. An absent or failed hash is never evidence.
fn matches_baseline(
    current: &FileEntry,
    side: EntrySide,
    old: &FileEntry,
    ctx: &DiffContext<'_>,
) -> bool {
    current.is_dir == old.is_dir
        && current.size == old.size
        && current.modified_secs == old.modified_secs
        && current.modified_nanos == old.modified_nanos
        && match (hash_entry(current, side, ctx), old.hash.as_ref()) {
            (Some(Ok(current_hash)), Some(old_hash)) => current_hash == *old_hash,
            _ => false,
        }
}

fn plan_one_sided_file(
    actions: &mut Vec<SyncAction>,
    path: &str,
    present: &FileEntry,
    present_is_left: bool,
    baseline: Option<&(FileEntry, FileEntry)>,
    conflict_policy: ConflictPolicy,
    ctx: &DiffContext<'_>,
) {
    if let Some((old_l, old_r)) = baseline.filter(|(a, b)| trusted_pair(a, b)) {
        let (old_present, old_missing, side) = if present_is_left {
            (old_l, old_r, EntrySide::Left)
        } else {
            (old_r, old_l, EntrySide::Right)
        };
        if present.size == old_present.size
            && present.modified_secs == old_present.modified_secs
            && present.modified_nanos == old_present.modified_nanos
            && !matches!(hash_entry(present, side, ctx), Some(Ok(_)))
        {
            ctx.hash_warnings
                .borrow_mut()
                .push(format!("{path}: trusted baseline comparison unavailable"));
            actions.push(SyncAction::Skip {
                path: path.into(),
                reason: "baseline comparison unavailable".into(),
            });
        } else if matches_baseline(present, side, old_present, ctx) {
            actions.push(if present_is_left {
                SyncAction::DeleteLeft { path: path.into() }
            } else {
                SyncAction::DeleteRight { path: path.into() }
            });
        } else {
            let mut deleted = old_missing.clone();
            deleted.deleted = true;
            let (left, right) = if present_is_left {
                (present.clone(), deleted)
            } else {
                (deleted, present.clone())
            };
            apply_conflict_policy(actions, path, &left, &right, conflict_policy);
        }
    } else {
        actions.push(if present_is_left {
            SyncAction::CopyLeftToRight { path: path.into() }
        } else {
            SyncAction::CopyRightToLeft { path: path.into() }
        });
    }
}

fn apply_conflict_policy(
    actions: &mut Vec<SyncAction>,
    path: &str,
    left: &FileEntry,
    right: &FileEntry,
    policy: ConflictPolicy,
) {
    match policy {
        ConflictPolicy::Ask => {
            actions.push(SyncAction::Conflict {
                path: path.to_string(),
                left: Box::new(left.clone()),
                right: Box::new(right.clone()),
            });
        }
        ConflictPolicy::NewerWins => {
            if left.deleted {
                // A tombstone has no trustworthy deletion timestamp. Preserve
                // the live file rather than allowing a historical snapshot
                // time to delete a newer surviving copy.
                actions.push(SyncAction::CopyRightToLeft { path: path.to_string() });
            } else if right.deleted {
                actions.push(SyncAction::CopyLeftToRight { path: path.to_string() });
            } else {
                push_newer_wins_copy(actions, path, left, right);
            }
        }
        ConflictPolicy::Left => {
            actions.push(resolve_conflict_action(ConflictResolution::Left, path, left, right));
        }
        ConflictPolicy::Right => {
            actions.push(resolve_conflict_action(ConflictResolution::Right, path, left, right));
        }
        ConflictPolicy::KeepBoth => {
            actions.push(SyncAction::Skip {
                path: path.to_string(),
                reason: "keep both (conflict policy)".into(),
            });
        }
    }
}

fn push_newer_wins_copy(
    actions: &mut Vec<SyncAction>,
    path: &str,
    left: &FileEntry,
    right: &FileEntry,
) {
    match compare_newer(left, right) {
        Some(true) => {
            actions.push(SyncAction::CopyLeftToRight { path: path.to_string() });
        }
        Some(false) => {
            actions.push(SyncAction::CopyRightToLeft { path: path.to_string() });
        }
        None => {
            // Equal mtime (sec + nanos) and hash tie: prefer left.
            actions.push(SyncAction::CopyLeftToRight { path: path.to_string() });
        }
    }
}

/// Returns `Some(true)` when left is newer, `Some(false)` when right is newer, `None` on tie.
fn compare_newer(left: &FileEntry, right: &FileEntry) -> Option<bool> {
    if left.modified_secs > right.modified_secs {
        return Some(true);
    }
    if right.modified_secs > left.modified_secs {
        return Some(false);
    }
    if left.modified_nanos > right.modified_nanos {
        return Some(true);
    }
    if right.modified_nanos > left.modified_nanos {
        return Some(false);
    }
    if left.size != right.size {
        // Same second but different size: legacy tie-break (prefer left).
        return Some(true);
    }
    if let (Some(lh), Some(rh)) = (&left.hash, &right.hash) {
        if lh != rh {
            return None;
        }
    }
    None
}

fn ensure_parent_dirs(
    actions: &mut Vec<SyncAction>,
    mode: SyncMode,
    left: &[FileEntry],
    right: &[FileEntry],
    options: &DiffOptions<'_>,
) {
    let mut planned_right: HashSet<String> = actions
        .iter()
        .filter_map(|action| match action {
            SyncAction::CreateDirRight { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    let mut planned_left: HashSet<String> = actions
        .iter()
        .filter_map(|action| match action {
            SyncAction::CreateDirLeft { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    let mut additions = Vec::new();

    for action in actions.iter() {
        if options.cancelled() {
            return;
        }
        match action {
            SyncAction::CopyLeftToRight { path } | SyncAction::CreateDirRight { path } => {
                for parent in parent_paths(path) {
                    if !contains_entry(right, &parent)
                        && contains_directory(left, &parent)
                        && planned_right.insert(parent.clone())
                    {
                        additions.push(SyncAction::CreateDirRight { path: parent });
                    }
                }
            }
            SyncAction::CopyRightToLeft { path } | SyncAction::CreateDirLeft { path } => {
                for parent in parent_paths(path) {
                    if !contains_entry(left, &parent)
                        && contains_directory(right, &parent)
                        && planned_left.insert(parent.clone())
                    {
                        additions.push(SyncAction::CreateDirLeft { path: parent });
                    }
                }
            }
            _ => {}
        }
    }

    if mode == SyncMode::Synchronize {
        actions.extend(additions);
    } else {
        actions.extend(
            additions
                .into_iter()
                .filter(|action| matches!(action, SyncAction::CreateDirRight { .. })),
        );
    }
}

fn contains_entry(entries: &[FileEntry], path: &str) -> bool {
    entries.binary_search_by(|entry| entry.relative_path.as_str().cmp(path)).is_ok()
}

fn contains_directory(entries: &[FileEntry], path: &str) -> bool {
    entries
        .binary_search_by(|entry| entry.relative_path.as_str().cmp(path))
        .ok()
        .is_some_and(|index| entries[index].is_dir)
}

fn parent_paths(path: &str) -> Vec<String> {
    let mut parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= 1 {
        return vec![];
    }
    parts.pop();
    let mut parents = Vec::new();
    for i in 1..=parts.len() {
        parents.push(parts[..i].join("/"));
    }
    parents
}

/// Orders plan actions deterministically, placing case-only renames shallowest-first ahead of all other operations.
pub fn sort_actions(actions: &mut [SyncAction]) {
    fn is_rename(action: &SyncAction) -> bool {
        matches!(action, SyncAction::RenameLeft { .. } | SyncAction::RenameRight { .. })
    }
    fn depth(path: &str) -> usize {
        path.bytes().filter(|&b| b == b'/').count() + 1
    }
    actions.sort_by(|a, b| {
        let a_ren = is_rename(a);
        let b_ren = is_rename(b);
        match (a_ren, b_ren) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (true, true) => depth(a.path())
                .cmp(&depth(b.path()))
                .then_with(|| a.path().cmp(b.path()))
                .then_with(|| a.kind().cmp(b.kind())),
            (false, false) => a.path().cmp(b.path()),
        }
    });
}

struct ThreeWayMerge<'a> {
    left: &'a [FileEntry],
    right: &'a [FileEntry],
    snapshot: &'a [FileEntry],
    left_index: usize,
    right_index: usize,
    snapshot_index: usize,
}

impl<'a> ThreeWayMerge<'a> {
    fn new(left: &'a [FileEntry], right: &'a [FileEntry], snapshot: &'a [FileEntry]) -> Self {
        Self { left, right, snapshot, left_index: 0, right_index: 0, snapshot_index: 0 }
    }
}

impl<'a> Iterator for ThreeWayMerge<'a> {
    type Item = (&'a str, Option<&'a FileEntry>, Option<&'a FileEntry>, Option<&'a FileEntry>);

    fn next(&mut self) -> Option<Self::Item> {
        let path = [
            self.left.get(self.left_index),
            self.right.get(self.right_index),
            self.snapshot.get(self.snapshot_index),
        ]
        .into_iter()
        .flatten()
        .map(|entry| entry.relative_path.as_str())
        .min()?;

        let left = self.left.get(self.left_index).filter(|entry| entry.relative_path == path);
        let right = self.right.get(self.right_index).filter(|entry| entry.relative_path == path);
        let snapshot =
            self.snapshot.get(self.snapshot_index).filter(|entry| entry.relative_path == path);
        if left.is_some() {
            self.left_index += 1;
        }
        if right.is_some() {
            self.right_index += 1;
        }
        if snapshot.is_some() {
            self.snapshot_index += 1;
        }
        Some((path, left, right, snapshot))
    }
}

fn entries_differ(
    a: &FileEntry,
    a_side: EntrySide,
    b: &FileEntry,
    b_side: EntrySide,
    ctx: &DiffContext<'_>,
) -> bool {
    if a.is_dir != b.is_dir {
        return true;
    }
    if a.size != b.size {
        return true;
    }
    if a.modified_secs != b.modified_secs {
        return true;
    }
    if a.modified_nanos != b.modified_nanos {
        return true;
    }
    if a.is_dir {
        return false;
    }
    if a.size == 0 {
        return false;
    }
    content_differs_if_enabled(a, a_side, b, b_side, ctx)
}

fn content_differs_if_enabled(
    a: &FileEntry,
    a_side: EntrySide,
    b: &FileEntry,
    b_side: EntrySide,
    ctx: &DiffContext<'_>,
) -> bool {
    let opts = ctx.options;
    if !opts.content_hash_compare || a.size >= opts.content_hash_max_bytes {
        return false;
    }
    // Metadata-only snapshots have no physical path or content hash. Metadata is
    // the documented comparison semantics; never infer a snapshot path.
    if (a_side == EntrySide::Snapshot && a.hash.is_none())
        || (b_side == EntrySide::Snapshot && b.hash.is_none())
    {
        return false;
    }
    let left_hash = hash_entry(a, a_side, ctx);
    let right_hash = hash_entry(b, b_side, ctx);
    match (left_hash, right_hash) {
        (Some(Ok(lh)), Some(Ok(rh))) => lh != rh,
        (Some(Err(_)), _) | (_, Some(Err(_))) => true,
        (Some(Ok(_)), None) | (None, Some(Ok(_))) | (None, None) => false,
    }
}

fn hash_entry(
    entry: &FileEntry,
    side: EntrySide,
    ctx: &DiffContext<'_>,
) -> Option<Result<String, String>> {
    if let Some(hash) = &entry.hash {
        return Some(Ok(hash.clone()));
    }
    let root = match side {
        EntrySide::Left => ctx.options.left_root.as_ref(),
        EntrySide::Right => ctx.options.right_root.as_ref(),
        EntrySide::Snapshot => return None,
    }?;
    let key = HashKey {
        side,
        relative_path: entry.relative_path.clone(),
        size: entry.size,
        modified_secs: entry.modified_secs,
        modified_nanos: entry.modified_nanos,
    };
    if let Some(cached) = ctx.hashes.borrow().get(&key) {
        return Some(cached.clone());
    }
    // Stop reading file data as soon as the caller cancels; the partial plan is
    // discarded by the caller's own cancel check.
    if ctx.options.cancelled() {
        return None;
    }
    let hashed = ctx.hashed_files.get() + 1;
    ctx.hashed_files.set(hashed);
    if let Some(report) = ctx.hash_progress.borrow_mut().as_mut() {
        report(hashed, &entry.relative_path);
    }
    let disk_rel = match side {
        EntrySide::Left => ctx.options.left_disk_paths.and_then(|m| m.get(&entry.relative_path)),
        EntrySide::Right => ctx.options.right_disk_paths.and_then(|m| m.get(&entry.relative_path)),
        EntrySide::Snapshot => None,
    }
    .map(String::as_str)
    .unwrap_or(&entry.relative_path);
    let path = join_relative(root, disk_rel);
    let result = hashing::hash_file_with_progress(&path, |_, _| !ctx.options.cancelled())
        .map_err(|error| format!("{}: content hash failed: {error}", entry.relative_path));
    if let Err(error) = &result {
        push_hash_warning(&mut ctx.hash_warnings.borrow_mut(), error.clone());
    }
    ctx.hashes.borrow_mut().insert(key, result.clone());
    Some(result)
}

const MAX_HASH_WARNINGS: usize = 50;

fn push_hash_warning(warnings: &mut Vec<String>, message: String) {
    if warnings.len() < MAX_HASH_WARNINGS {
        warnings.push(message);
    } else if warnings.len() == MAX_HASH_WARNINGS {
        warnings
            .push(format!("Additional hash warnings omitted after {MAX_HASH_WARNINGS} entries"));
    }
}

fn join_relative(base: &std::path::Path, relative: &str) -> PathBuf {
    crate::engine::join_relative(base, relative)
}

pub fn resolve_conflict_action(
    resolution: ConflictResolution,
    path: &str,
    left: &FileEntry,
    right: &FileEntry,
) -> SyncAction {
    match resolution {
        ConflictResolution::Left if left.deleted => {
            SyncAction::DeleteRight { path: path.to_string() }
        }
        ConflictResolution::Left if right.deleted => {
            SyncAction::CopyLeftToRight { path: path.to_string() }
        }
        ConflictResolution::Left => SyncAction::CopyLeftToRight { path: path.to_string() },
        ConflictResolution::Right if right.deleted => {
            SyncAction::DeleteLeft { path: path.to_string() }
        }
        ConflictResolution::Right if left.deleted => {
            SyncAction::CopyRightToLeft { path: path.to_string() }
        }
        ConflictResolution::Right => SyncAction::CopyRightToLeft { path: path.to_string() },
        ConflictResolution::KeepBoth => {
            SyncAction::Skip { path: path.to_string(), reason: "keep both (user choice)".into() }
        }
        ConflictResolution::Skip => {
            SyncAction::Skip { path: path.to_string(), reason: "skipped by user".into() }
        }
    }
}

pub fn apply_conflict_resolutions(
    actions: &mut [SyncAction],
    resolutions: &std::collections::HashMap<String, ConflictResolution>,
) {
    for action in actions.iter_mut() {
        if let SyncAction::Conflict { path, left, right } = action {
            if let Some(resolution) = resolutions.get(path) {
                *action = resolve_conflict_action(*resolution, path, left, right);
            }
        }
    }
}

#[cfg(test)]
#[path = "diff_tests.rs"]
mod tests;
