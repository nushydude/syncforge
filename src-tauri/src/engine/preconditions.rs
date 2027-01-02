use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use jwalk::WalkDir;

use crate::models::{FileEntry, SyncAction, SyncPlan};
use crate::scanner::{
    apply_renames_to_path, invert_renames_on_path, rename_pairs_for_side, CaseRename,
    CaseRenameSide,
};

use super::{join_relative, PlanPreconditions};

pub(super) fn preview_file_error<'a>(plan: &'a SyncPlan, action: &SyncAction) -> Option<&'a str> {
    let errors = &plan.preview_file_errors;
    if errors.is_empty() {
        return None;
    }
    let path = action.path();
    if let Some(error) = errors.get(path) {
        return Some(error);
    }
    if matches!(action, SyncAction::DeleteLeft { .. } | SyncAction::DeleteRight { .. }) {
        let prefix = format!("{path}/");
        return errors
            .range(prefix.clone()..)
            .next()
            .and_then(|(path, error)| path.starts_with(&prefix).then_some(error.as_str()));
    }
    None
}

pub(super) fn expected_renames_match(
    plan_actions: &[SyncAction],
    reconciled: &[CaseRename],
) -> bool {
    let mut expected: Vec<(u8, &str, &str)> = plan_actions
        .iter()
        .filter_map(|action| match action {
            SyncAction::RenameLeft { from, path } => Some((0u8, from.as_str(), path.as_str())),
            SyncAction::RenameRight { from, path } => Some((1u8, from.as_str(), path.as_str())),
            _ => None,
        })
        .collect();
    let mut actual: Vec<(u8, &str, &str)> = reconciled
        .iter()
        .map(|r| {
            let side = match r.side {
                CaseRenameSide::Left => 0u8,
                CaseRenameSide::Right => 1u8,
            };
            (side, r.from.as_str(), r.to.as_str())
        })
        .collect();
    expected.sort_unstable();
    actual.sort_unstable();
    expected == actual
}

#[cfg(test)]
pub(super) fn validate_plan_preconditions(
    plan: &SyncPlan,
    left_root: &Path,
    right_root: &Path,
    preconditions: &PlanPreconditions,
) -> Result<(), String> {
    let index = PreconditionIndex::new_with_actions(preconditions, &plan.actions);
    let mut budget = ValidationBudget::default();
    for action in &plan.actions {
        validate_action_precondition_in_phase(
            action,
            left_root,
            right_root,
            &index,
            PreconditionPhase::BeforeExecution,
            &mut budget,
        )
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum PreconditionPhase {
    BeforeExecution,
    AtExecution,
}

pub(super) struct PreconditionIndex<'a> {
    pub(super) left: HashMap<Cow<'a, str>, &'a FileEntry>,
    pub(super) right: HashMap<Cow<'a, str>, &'a FileEntry>,
    left_ordered: Vec<(Cow<'a, str>, &'a FileEntry)>,
    right_ordered: Vec<(Cow<'a, str>, &'a FileEntry)>,
    left_renames: Vec<(String, String)>,
    right_renames: Vec<(String, String)>,
}

pub(super) struct ValidationBudget<'a> {
    pub(super) cancel: Option<&'a AtomicBool>,
    pub(super) verify_content_hash: bool,
    pub(super) verify_readable_only: bool,
}

impl Default for ValidationBudget<'_> {
    fn default() -> Self {
        Self { cancel: None, verify_content_hash: true, verify_readable_only: false }
    }
}

impl ValidationBudget<'_> {
    fn check_cancel(&self) -> Result<(), PreconditionError> {
        if self.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(PreconditionError::Cancelled);
        }
        Ok(())
    }
}

impl<'a> PreconditionIndex<'a> {
    #[cfg(test)]
    pub(super) fn new(preconditions: &'a PlanPreconditions) -> Self {
        Self::new_with_actions(preconditions, &[])
    }

    #[cfg(test)]
    pub(super) fn new_with_actions(
        preconditions: &'a PlanPreconditions,
        actions: &[SyncAction],
    ) -> Self {
        Self::new_cancellable_with_actions(preconditions, actions, &AtomicBool::new(false)).unwrap()
    }

    #[cfg(test)]
    pub(super) fn new_cancellable(
        preconditions: &'a PlanPreconditions,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        Self::new_cancellable_with_actions(preconditions, &[], cancel)
    }

    pub(super) fn new_cancellable_with_actions(
        preconditions: &'a PlanPreconditions,
        actions: &[SyncAction],
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        let left_renames = rename_pairs_for_side(actions, true);
        let right_renames = rename_pairs_for_side(actions, false);
        let mut left = HashMap::new();
        let mut right = HashMap::new();
        let mut left_ordered = Vec::new();
        let mut right_ordered = Vec::new();

        if actions.is_empty() {
            left.reserve(preconditions.left.len());
            right.reserve(preconditions.right.len());
            left_ordered.reserve(preconditions.left.len());
            right_ordered.reserve(preconditions.right.len());
            for (entries, renames, map, ordered) in [
                (&preconditions.left, &left_renames, &mut left, &mut left_ordered),
                (&preconditions.right, &right_renames, &mut right, &mut right_ordered),
            ] {
                for (idx, entry) in entries.iter().enumerate() {
                    if idx.is_multiple_of(512) && cancel.load(Ordering::Relaxed) {
                        return Err("scan cancelled".into());
                    }
                    let projected = if renames.is_empty() {
                        Cow::Borrowed(entry.relative_path.as_str())
                    } else {
                        Cow::Owned(apply_renames_to_path(&entry.relative_path, renames))
                    };
                    map.insert(projected.clone(), entry);
                    ordered.push((projected, entry));
                }
            }
            left_ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            if cancel.load(Ordering::Relaxed) {
                return Err("scan cancelled".into());
            }
            right_ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            if cancel.load(Ordering::Relaxed) {
                return Err("scan cancelled".into());
            }
            return Ok(Self {
                left,
                right,
                left_ordered,
                right_ordered,
                left_renames,
                right_renames,
            });
        }

        let mut action_paths: HashSet<&str> = HashSet::new();
        let mut delete_left_paths: HashSet<&str> = HashSet::new();
        let mut delete_right_paths: HashSet<&str> = HashSet::new();
        for (idx, action) in actions.iter().enumerate() {
            if idx.is_multiple_of(512) && cancel.load(Ordering::Relaxed) {
                return Err("scan cancelled".into());
            }
            if matches!(action, SyncAction::Skip { .. }) {
                continue;
            }
            let path = action.path();
            action_paths.insert(path);
            match action {
                SyncAction::DeleteLeft { .. } => {
                    delete_left_paths.insert(path);
                }
                SyncAction::DeleteRight { .. } => {
                    delete_right_paths.insert(path);
                }
                _ => {}
            }
        }

        for (entries, renames, delete_paths, map, ordered) in [
            (&preconditions.left, &left_renames, &delete_left_paths, &mut left, &mut left_ordered),
            (
                &preconditions.right,
                &right_renames,
                &delete_right_paths,
                &mut right,
                &mut right_ordered,
            ),
        ] {
            let mut need_ordered = false;
            for (idx, entry) in entries.iter().enumerate() {
                if idx.is_multiple_of(512) && cancel.load(Ordering::Relaxed) {
                    return Err("scan cancelled".into());
                }
                let projected = if renames.is_empty() {
                    Cow::Borrowed(entry.relative_path.as_str())
                } else {
                    Cow::Owned(apply_renames_to_path(&entry.relative_path, renames))
                };
                let in_action = action_paths.contains(projected.as_ref());
                let under_delete = !delete_paths.is_empty()
                    && crate::scanner::has_ancestor_in(delete_paths, projected.as_ref());
                if entry.is_dir && delete_paths.contains(projected.as_ref()) {
                    need_ordered = true;
                }
                if in_action || under_delete {
                    map.insert(projected.clone(), entry);
                    if !delete_paths.is_empty()
                        && (under_delete || delete_paths.contains(projected.as_ref()))
                    {
                        ordered.push((projected, entry));
                    }
                }
            }
            if !need_ordered {
                ordered.clear();
            } else {
                ordered.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("scan cancelled".into());
        }
        Ok(Self { left, right, left_ordered, right_ordered, left_renames, right_renames })
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum PreconditionFailureKind {
    Changed,
    Disappeared,
    ContentChanged,
    Symlink,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum PreconditionError {
    #[error("validation cancelled")]
    Cancelled,
    #[error("Preview validation failed {context}: {detail}")]
    FileAccess { context: String, detail: String, action_scoped: bool },
    #[error("Preview is stale: {}", .message)]
    UnsafePlan { label: String, path: String, kind: PreconditionFailureKind, message: String },
}

impl PreconditionError {
    fn unsafe_plan(
        label: impl Into<String>,
        path: impl Into<String>,
        kind: PreconditionFailureKind,
    ) -> Self {
        let label = label.into();
        let path = path.into();
        let message = match kind {
            PreconditionFailureKind::Changed => format!("{label} changed at {path}"),
            PreconditionFailureKind::Disappeared => format!("{label} disappeared at {path}"),
            PreconditionFailureKind::ContentChanged => {
                format!("{label} content changed at {path}")
            }
            PreconditionFailureKind::Symlink => format!("{label} is a symbolic link at {path}"),
        };
        Self::UnsafePlan { label, path, kind, message }
    }

    pub(super) fn file_access_at(path: &str, detail: impl ToString) -> Self {
        Self::FileAccess {
            context: format!("at {path}"),
            detail: detail.to_string(),
            action_scoped: true,
        }
    }

    fn file_access_subtree(directory: &str, detail: impl ToString) -> Self {
        Self::FileAccess {
            context: format!("while scanning {directory}"),
            detail: detail.to_string(),
            action_scoped: false,
        }
    }
}

pub(super) fn format_fresh_precondition_error(error: &PreconditionError) -> String {
    match error {
        PreconditionError::Cancelled => "run cancelled".into(),
        PreconditionError::UnsafePlan { label, path, kind, .. } => match kind {
            PreconditionFailureKind::Changed => format!("{label} changed after scan at {path}"),
            PreconditionFailureKind::Disappeared => {
                format!("{label} disappeared after scan at {path}")
            }
            PreconditionFailureKind::ContentChanged => {
                format!("{label} content changed after scan at {path}")
            }
            PreconditionFailureKind::Symlink => format!("{label} is a symbolic link at {path}"),
        },
        PreconditionError::FileAccess { context, detail, action_scoped } => {
            if *action_scoped {
                detail.clone()
            } else {
                format!("{context}: {detail}")
            }
        }
    }
}

fn disk_path_for_validation(
    projected_path: &str,
    expected: Option<&FileEntry>,
    renames: &[(String, String)],
    phase: PreconditionPhase,
    rename_from: Option<&str>,
) -> String {
    match phase {
        PreconditionPhase::BeforeExecution => match expected {
            Some(entry) => entry.relative_path.clone(),
            None => invert_renames_on_path(projected_path, renames),
        },
        PreconditionPhase::AtExecution => match rename_from {
            Some(from) => from.to_string(),
            None => projected_path.to_string(),
        },
    }
}

#[cfg(test)]
pub(super) fn validate_action_precondition(
    action: &SyncAction,
    left_root: &Path,
    right_root: &Path,
    index: &PreconditionIndex<'_>,
    budget: &mut ValidationBudget<'_>,
) -> Result<(), PreconditionError> {
    validate_action_precondition_in_phase(
        action,
        left_root,
        right_root,
        index,
        PreconditionPhase::BeforeExecution,
        budget,
    )
}

struct SideCheck<'a> {
    root: &'a Path,
    expected: Option<&'a FileEntry>,
    renames: &'a [(String, String)],
    explicit_disk: Option<&'a str>,
}

fn validate_side_precondition(
    side: SideCheck<'_>,
    phase: PreconditionPhase,
    path: &str,
    label: &str,
    budget: &mut ValidationBudget<'_>,
) -> Result<(), PreconditionError> {
    let disk =
        disk_path_for_validation(path, side.expected, side.renames, phase, side.explicit_disk);
    validate_precondition_at_disk_path(side.root, side.expected, &disk, path, label, budget)
}

pub(super) fn validate_action_precondition_in_phase(
    action: &SyncAction,
    left_root: &Path,
    right_root: &Path,
    index: &PreconditionIndex<'_>,
    phase: PreconditionPhase,
    budget: &mut ValidationBudget<'_>,
) -> Result<(), PreconditionError> {
    budget.check_cancel()?;
    let path = action.path();
    match action {
        SyncAction::CopyLeftToRight { .. } | SyncAction::CopyRightToLeft { .. } => {
            let left_src = matches!(action, SyncAction::CopyLeftToRight { .. });
            let (src_root, src_map, src_renames, dst_root, dst_map, dst_renames) = if left_src {
                (
                    left_root,
                    &index.left,
                    &index.left_renames,
                    right_root,
                    &index.right,
                    &index.right_renames,
                )
            } else {
                (
                    right_root,
                    &index.right,
                    &index.right_renames,
                    left_root,
                    &index.left,
                    &index.left_renames,
                )
            };
            validate_side_precondition(
                SideCheck {
                    root: src_root,
                    expected: src_map.get(path).copied(),
                    renames: src_renames,
                    explicit_disk: None,
                },
                phase,
                path,
                "source",
                budget,
            )?;
            validate_side_precondition(
                SideCheck {
                    root: dst_root,
                    expected: dst_map.get(path).copied(),
                    renames: dst_renames,
                    explicit_disk: None,
                },
                phase,
                path,
                "target",
                budget,
            )?;
        }
        SyncAction::DeleteLeft { .. } | SyncAction::DeleteRight { .. } => {
            let delete_left = matches!(action, SyncAction::DeleteLeft { .. });
            let (del_root, del_map, del_ordered, del_renames, opp_root, opp_map, opp_renames) =
                if delete_left {
                    (
                        left_root,
                        &index.left,
                        &index.left_ordered,
                        &index.left_renames,
                        right_root,
                        &index.right,
                        &index.right_renames,
                    )
                } else {
                    (
                        right_root,
                        &index.right,
                        &index.right_ordered,
                        &index.right_renames,
                        left_root,
                        &index.left,
                        &index.left_renames,
                    )
                };
            let expected = del_map.get(path).copied();
            validate_side_precondition(
                SideCheck { root: del_root, expected, renames: del_renames, explicit_disk: None },
                phase,
                path,
                "delete target",
                budget,
            )?;
            validate_side_precondition(
                SideCheck {
                    root: opp_root,
                    expected: opp_map.get(path).copied(),
                    renames: opp_renames,
                    explicit_disk: None,
                },
                phase,
                path,
                "opposite side",
                budget,
            )?;
            if expected.is_some_and(|entry| entry.is_dir) {
                validate_subtree(
                    del_root,
                    del_ordered,
                    del_renames,
                    phase,
                    path,
                    "delete target",
                    budget,
                )?;
            }
        }
        SyncAction::CreateDirLeft { .. } | SyncAction::CreateDirRight { .. } => {
            let (root, renames) = if matches!(action, SyncAction::CreateDirLeft { .. }) {
                (left_root, &index.left_renames)
            } else {
                (right_root, &index.right_renames)
            };
            validate_side_precondition(
                SideCheck { root, expected: None, renames, explicit_disk: None },
                phase,
                path,
                "directory target",
                budget,
            )?;
        }
        SyncAction::RenameLeft { from, path } | SyncAction::RenameRight { from, path } => {
            let (root, map, renames) = if matches!(action, SyncAction::RenameLeft { .. }) {
                (left_root, &index.left, &index.left_renames)
            } else {
                (right_root, &index.right, &index.right_renames)
            };
            validate_side_precondition(
                SideCheck {
                    root,
                    expected: map.get(path.as_str()).copied(),
                    renames,
                    explicit_disk: Some(from.as_str()),
                },
                phase,
                path,
                "rename source",
                budget,
            )?;
        }
        SyncAction::Conflict { .. } => {
            validate_side_precondition(
                SideCheck {
                    root: left_root,
                    expected: index.left.get(path).copied(),
                    renames: &index.left_renames,
                    explicit_disk: None,
                },
                phase,
                path,
                "conflict source",
                budget,
            )?;
            validate_side_precondition(
                SideCheck {
                    root: right_root,
                    expected: index.right.get(path).copied(),
                    renames: &index.right_renames,
                    explicit_disk: None,
                },
                phase,
                path,
                "conflict source",
                budget,
            )?;
        }
        SyncAction::Skip { .. } => {}
    }
    Ok(())
}

fn validate_subtree(
    root: &Path,
    entries: &[(Cow<'_, str>, &FileEntry)],
    renames: &[(String, String)],
    phase: PreconditionPhase,
    directory: &str,
    label: &str,
    budget: &mut ValidationBudget<'_>,
) -> Result<(), PreconditionError> {
    let prefix = format!("{directory}/");
    let dir_disk = match phase {
        PreconditionPhase::BeforeExecution => invert_renames_on_path(directory, renames),
        PreconditionPhase::AtExecution => directory.to_string(),
    };
    let subtree_root = join_relative(root, &dir_disk);
    for entry_result in WalkDir::new(&subtree_root)
        .follow_links(false)
        .parallelism(jwalk::Parallelism::RayonNewPool(
            std::thread::available_parallelism().map(|n| n.get().min(4)).unwrap_or(4),
        ))
        .into_iter()
    {
        budget.check_cancel()?;
        let entry = entry_result
            .map_err(|error| PreconditionError::file_access_subtree(directory, error))?;
        let entry_path = entry.path();
        let Ok(relative) = entry_path.strip_prefix(root) else {
            continue;
        };
        let raw_relative = relative.to_string_lossy().replace('\\', "/");
        let projected_relative = match phase {
            PreconditionPhase::BeforeExecution if !renames.is_empty() => {
                apply_renames_to_path(&raw_relative, renames)
            }
            _ => raw_relative,
        };
        if projected_relative != directory
            && entries.binary_search_by(|(proj, _)| proj.as_ref().cmp(&projected_relative)).is_err()
        {
            return Err(PreconditionError::unsafe_plan(
                label,
                projected_relative,
                PreconditionFailureKind::Changed,
            ));
        }
    }
    let start = entries.partition_point(|(proj, _)| proj.as_ref() < prefix.as_str());
    for (proj_path, expected) in entries.iter().skip(start) {
        if !proj_path.starts_with(&prefix) {
            break;
        }
        let disk_rel = disk_path_for_validation(proj_path, Some(expected), renames, phase, None);
        validate_precondition_at_disk_path(
            root,
            Some(expected),
            &disk_rel,
            proj_path,
            label,
            budget,
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn validate_precondition(
    root: &Path,
    expected: Option<&FileEntry>,
    relative_path: &str,
    label: &str,
    budget: &mut ValidationBudget<'_>,
) -> Result<(), PreconditionError> {
    validate_precondition_at_disk_path(root, expected, relative_path, relative_path, label, budget)
}

fn validate_precondition_at_disk_path(
    root: &Path,
    expected: Option<&FileEntry>,
    disk_relative_path: &str,
    display_relative_path: &str,
    label: &str,
    budget: &mut ValidationBudget<'_>,
) -> Result<(), PreconditionError> {
    budget.check_cancel()?;
    let path = join_relative(root, disk_relative_path);
    let actual = match fs::symlink_metadata(&path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(PreconditionError::file_access_at(display_relative_path, error));
        }
    };
    if actual.as_ref().is_some_and(|meta| meta.file_type().is_symlink()) {
        return Err(PreconditionError::unsafe_plan(
            label,
            display_relative_path,
            PreconditionFailureKind::Symlink,
        ));
    }
    match (expected, actual) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(PreconditionError::unsafe_plan(
            label,
            display_relative_path,
            PreconditionFailureKind::Changed,
        )),
        (Some(_), None) => Err(PreconditionError::unsafe_plan(
            label,
            display_relative_path,
            PreconditionFailureKind::Disappeared,
        )),
        (Some(expected), Some(actual)) => {
            let (modified_secs, modified_nanos) = crate::scanner::metadata_modified(&actual);
            if expected.is_dir != actual.is_dir()
                || expected.size != if actual.is_file() { actual.len() } else { 0 }
                || expected.modified_secs != modified_secs
                || expected.modified_nanos != modified_nanos
            {
                return Err(PreconditionError::unsafe_plan(
                    label,
                    display_relative_path,
                    PreconditionFailureKind::Changed,
                ));
            }
            // Scans intentionally avoid storing hashes for every entry. Reviewed runs
            // rehash regular files immediately before execution so same-metadata
            // edits cannot bypass a reusable preview's stale-plan guard.
            if !expected.is_dir && expected.size > 0 {
                if budget.verify_content_hash {
                    let actual_hash = crate::hashing::hash_file_with_progress(&path, |_, _| {
                        budget.cancel.is_none_or(|flag| !flag.load(Ordering::Relaxed))
                    })
                    .map_err(|error| {
                        if error.kind() == io::ErrorKind::Interrupted
                            && budget.cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
                        {
                            PreconditionError::Cancelled
                        } else if error.kind() == io::ErrorKind::NotFound {
                            PreconditionError::unsafe_plan(
                                label,
                                display_relative_path,
                                PreconditionFailureKind::Disappeared,
                            )
                        } else {
                            PreconditionError::file_access_at(display_relative_path, error)
                        }
                    })?;
                    if expected.hash.as_deref() != Some(actual_hash.as_str()) {
                        return Err(PreconditionError::unsafe_plan(
                            label,
                            display_relative_path,
                            PreconditionFailureKind::ContentChanged,
                        ));
                    }
                } else if budget.verify_readable_only {
                    if expected.hash.is_none() {
                        return Err(PreconditionError::unsafe_plan(
                            label,
                            display_relative_path,
                            PreconditionFailureKind::ContentChanged,
                        ));
                    }
                    if let Err(error) = File::open(&path) {
                        return Err(if error.kind() == io::ErrorKind::NotFound {
                            PreconditionError::unsafe_plan(
                                label,
                                display_relative_path,
                                PreconditionFailureKind::Disappeared,
                            )
                        } else {
                            PreconditionError::file_access_at(display_relative_path, error)
                        });
                    }
                }
            }
            Ok(())
        }
    }
}
