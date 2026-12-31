use std::path::Path;

use crate::hashing;

use super::scan::{candidate_abs_path, fingerprint, identity};
use super::{DuplicateFile, DuplicateMatchMode, DuplicateMembersPage};

/// Validate the reviewed item and (for exact matches) a still-matching keeper,
/// holding no-follow handles until the non-mutating handoff has been requested.
#[allow(clippy::too_many_arguments)]
fn run_reviewed_with<F, P>(
    root_path: &Path,
    root_identity: &str,
    mode: DuplicateMatchMode,
    file: &DuplicateFile,
    keeper_item_id: Option<&str>,
    release_target_locks_before_act: bool,
    stale_verb: &str,
    action_err_prefix: &str,
    mut page_keepers: P,
    mut act: F,
) -> Result<(), String>
where
    F: FnMut(&Path) -> Result<(), String>,
    P: FnMut(usize) -> Result<DuplicateMembersPage, String>,
{
    let stale = |reason: String| {
        format!(
            "This file or its matching keeper changed. Scan again before {stale_verb}. ({reason})"
        )
    };
    validate_relative_path(&file.relative_path).map_err(stale)?;
    let root = root_path.canonicalize().map_err(|e| stale(e.to_string()))?;
    let path = candidate_abs_path(&root, &file.relative_path);
    let locks = lock_ancestors(&root, &path).map_err(stale)?;
    if identity(&root).ok().as_deref() != Some(root_identity) {
        return Err(stale("folder identity changed".into()));
    }
    let target = lock_file(&path).map_err(stale)?;
    validate_file(&root, &path, file).map_err(stale)?;
    if mode == DuplicateMatchMode::Hash {
        let hash =
            file.hash.as_deref().ok_or_else(|| stale("reviewed hash is unavailable".into()))?;
        if hashing::hash_file(&path).map_err(|e| stale(e.to_string()))? != hash {
            return Err(stale("file contents changed".into()));
        }
        let mut cursor = 0;
        loop {
            let page = page_keepers(cursor).map_err(stale)?;
            for keeper in page.files {
                if keeper.id == file.id {
                    continue;
                }
                if let Some(required_id) = keeper_item_id {
                    if keeper.id.as_deref() != Some(required_id) {
                        continue;
                    }
                }
                if validate_relative_path(&keeper.relative_path).is_err() {
                    continue;
                }
                let candidate = candidate_abs_path(&root, &keeper.relative_path);
                if let (Ok(_keeper_locks), Ok(_keeper)) =
                    (lock_ancestors(&root, &candidate), lock_file(&candidate))
                {
                    if validate_file(&root, &candidate, &keeper).is_ok()
                        && keeper.hash.as_deref() == Some(hash)
                        && hashing::hash_file(&candidate).ok().as_deref() == Some(hash)
                    {
                        validate_file(&root, &path, file).map_err(stale)?;
                        if release_target_locks_before_act {
                            // Release handles on the target before invoking the OS Recycle Bin
                            // operation, while keeping the verified Keeper handle locked.
                            drop(target);
                            drop(locks);
                        }
                        return act(&path).map_err(|e| format!("{action_err_prefix}: {e}"));
                    }
                }
            }
            match page.next_cursor {
                Some(next) if next > cursor => cursor = next,
                _ => break,
            }
        }
        Err(stale("no reviewed matching keeper remains".into()))
    } else {
        act(&path).map_err(|e| format!("{action_err_prefix}: {e}"))
    }
}

pub(crate) fn handoff_reviewed_with<F, P>(
    root_path: &Path,
    root_identity: &str,
    mode: DuplicateMatchMode,
    file: &DuplicateFile,
    page_keepers: P,
    reveal: F,
) -> Result<(), String>
where
    F: FnMut(&Path) -> Result<(), String>,
    P: FnMut(usize) -> Result<DuplicateMembersPage, String>,
{
    run_reviewed_with(
        root_path,
        root_identity,
        mode,
        file,
        None,
        false,
        "opening it",
        "Could not send the Explorer request",
        page_keepers,
        reveal,
    )
}

/// Validate an exact-content duplicate and its live keeper, then move the target to the Recycle Bin.
/// Heuristic modes (`Size`, `Filename`) are refused; use Explorer handoff for them.
pub(crate) fn recycle_reviewed_with<F, P>(
    root_path: &Path,
    root_identity: &str,
    mode: DuplicateMatchMode,
    file: &DuplicateFile,
    keeper_item_id: Option<&str>,
    page_keepers: P,
    recycle: F,
) -> Result<(), String>
where
    F: FnMut(&Path) -> Result<(), String>,
    P: FnMut(usize) -> Result<DuplicateMembersPage, String>,
{
    if mode != DuplicateMatchMode::Hash {
        return Err(
            "In-app Recycle Bin is only available for Exact content (hash) scans. Use Open in Explorer for heuristic matches."
                .into(),
        );
    }
    if let (Some(keeper_id), Some(target_id)) = (keeper_item_id, file.id.as_deref()) {
        if keeper_id == target_id {
            return Err("The protected Keeper copy cannot be moved to the Recycle Bin.".into());
        }
    }
    run_reviewed_with(
        root_path,
        root_identity,
        mode,
        file,
        keeper_item_id,
        true,
        "recycling",
        "Could not move file to Recycle Bin",
        page_keepers,
        recycle,
    )
}

fn validate_relative_path(path: &str) -> Result<(), String> {
    use std::path::Component;
    if Path::new(path).components().any(|c| !matches!(c, Component::Normal(_))) || path.is_empty() {
        return Err("invalid relative path".into());
    }
    Ok(())
}
fn validate_file(root: &Path, path: &Path, file: &DuplicateFile) -> Result<(), String> {
    validate_relative_path(&file.relative_path)?;
    let relative = Path::new(&file.relative_path);
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        let meta = std::fs::symlink_metadata(&current).map_err(|e| e.to_string())?;
        if is_link(&meta) {
            return Err("path contains a link or reparse point; scan again".into());
        }
    }
    let canonical = path.canonicalize().map_err(|e| e.to_string())?;
    if !canonical.starts_with(root) {
        return Err("path is outside the selected folder".into());
    }
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() != file.size {
        return Err("file size changed; scan again".into());
    }
    let expected = file.fingerprint.as_deref().ok_or("file identity unavailable; scan again")?;
    if fingerprint(path).ok().as_deref() != Some(expected) {
        return Err("file changed or disappeared; scan again".into());
    }
    Ok(())
}
#[cfg(windows)]
pub(super) fn is_cloud_placeholder(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    m.file_attributes()
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}
#[cfg(not(windows))]
pub(super) fn is_cloud_placeholder(_m: &std::fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
pub(super) fn is_link(m: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}
#[cfg(not(windows))]
pub(super) fn is_link(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

#[cfg(windows)]
fn lock_ancestors(root: &Path, path: &Path) -> Result<Vec<std::fs::File>, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let mut ancestors = Vec::new();
    let mut current = path.parent();
    let mut found_root = false;
    while let Some(parent) = current {
        ancestors.push(parent.to_path_buf());
        if parent == root {
            found_root = true;
            break;
        }
        current = parent.parent();
    }
    if !found_root {
        return Err("path is outside the selected folder".into());
    }
    // Lock top-down from root to immediate parent to prevent ancestor swaps.
    ancestors.reverse();
    let mut handles = Vec::with_capacity(ancestors.len());
    for parent in ancestors {
        let handle = std::fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(&parent)
            .map_err(|e| e.to_string())?;
        if is_link(&handle.metadata().map_err(|e| e.to_string())?) {
            return Err("ancestor is a link or reparse point".into());
        }
        handles.push(handle);
    }
    Ok(handles)
}
#[cfg(not(windows))]
fn lock_ancestors(_root: &Path, _path: &Path) -> Result<Vec<std::fs::File>, String> {
    Err("Opening in Explorer is available on Windows.".into())
}

#[cfg(windows)]
fn lock_file(path: &Path) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::GENERIC_READ;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let file = std::fs::OpenOptions::new()
        .access_mode(GENERIC_READ)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| e.to_string())?;
    if is_link(&file.metadata().map_err(|e| e.to_string())?) {
        return Err("file is a reparse point".into());
    }
    Ok(file)
}
#[cfg(not(windows))]
fn lock_file(_path: &Path) -> Result<std::fs::File, String> {
    Err("Opening in Explorer is available on Windows.".into())
}
