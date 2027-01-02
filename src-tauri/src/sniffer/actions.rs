use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::params;
use uuid::Uuid;

use crate::state::{HeavyJobKind, WorkCoordinator, WorkRequest};

use super::db::{bytes_path, display, modified_ms, sql_error};
use super::models::{
    ActionResult, ActionReview, PrepareActionRequest, PreparedAction, SnifferError,
};
use super::{SnifferService, ACTION_TTL_MS};

pub(super) fn fingerprint(path: &Path, metadata: &fs::Metadata) -> String {
    let identity = file_identity(path).unwrap_or_default();
    format!(
        "{}:{}:{}:{}",
        identity,
        if metadata.is_dir() { 0 } else { metadata.len() },
        if metadata.is_dir() { 0 } else { modified_ms(metadata).unwrap_or(-1) },
        if metadata.is_dir() { "d" } else { "f" }
    )
}

#[cfg(windows)]
fn open_identity(
    path: &Path,
    exclusive_delete: bool,
    for_rename: bool,
) -> std::io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    const DELETE_ACCESS: u32 = 0x0001_0000;
    let share = if exclusive_delete {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
    };
    fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | if for_rename { DELETE_ACCESS } else { 0 })
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}
#[cfg(windows)]
fn file_identity(path: &Path) -> std::io::Result<String> {
    crate::fs_identity::windows_handle_identity(&open_identity(path, false, false)?)
}
#[cfg(unix)]
fn file_identity(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

fn validate_target(root: &Path, path: &Path, expected: &str) -> Result<(), SnifferError> {
    if path == root || !path.starts_with(root) || expected.starts_with(':') {
        return Err(SnifferError::new(
            "staleTarget",
            "action",
            false,
            "The indexed target identity or root membership cannot be verified.",
        ));
    }
    for ancestor in path.ancestors() {
        let meta = fs::symlink_metadata(ancestor)
            .map_err(|e| SnifferError::new("staleTarget", "action", true, e.to_string()))?;
        if crate::scanner::is_reparse_link(ancestor, &meta) {
            return Err(SnifferError::new(
                "staleTarget",
                "action",
                false,
                "A target or ancestor is now a link or reparse point. Scan again.",
            ));
        }
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| SnifferError::new("staleTarget", "action", true, e.to_string()))?;
    if fingerprint(path, &meta) != expected {
        return Err(SnifferError::new(
            "staleTarget",
            "action",
            true,
            "The item changed since it was indexed. Scan again before reviewing it.",
        ));
    }
    Ok(())
}

impl SnifferService {
    pub fn prepare_action(&self, r: PrepareActionRequest) -> Result<ActionReview, SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("action", e))?;
        let snapshot = self.validate_generation(&r.scan_id, &r.generation_id)?;
        let id = r
            .node_id
            .parse::<i64>()
            .map_err(|_| SnifferError::new("notFound", "action", false, "Invalid node."))?;
        if snapshot.root_node_id.as_deref() == Some(&r.node_id) {
            return Err(SnifferError::new(
                "unsupported",
                "action",
                false,
                "The scan root cannot be changed.",
            ));
        }
        if r.action != "rename" && r.action != "recycle" {
            return Err(SnifferError::new("unsupported", "action", false, "Unsupported action."));
        }
        if !cfg!(windows) {
            return Err(SnifferError::new("unsupported", &r.action, false, "This operation is unavailable because the platform cannot guarantee an identity-bound filesystem operation. Use the operating system file manager."));
        }
        let db = self.db.lock().map_err(|e| sql_error("action", e))?;
        let (parent, native, kind, indexed_fingerprint): (i64, Vec<u8>, String, String) = db
            .query_row(
                "SELECT parent_id,path_native,kind,fingerprint FROM nodes WHERE scan_id=?1 AND id=?2",
                params![r.scan_id, id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .map_err(|_| SnifferError::new("notFound", "action", false, "Node was not found."))?;
        let root_native: Vec<u8> = db
            .query_row("SELECT root_native FROM scans WHERE id=?1", [&r.scan_id], |row| row.get(0))
            .map_err(|e| sql_error("action", e))?;
        drop(db);
        if kind == "link" {
            return Err(SnifferError::new(
                "unsupported",
                "action",
                false,
                "Links and reparse points cannot be changed from Folder Sniffer.",
            ));
        }
        let path = bytes_path(&native);
        let root = bytes_path(&root_native);
        validate_target(&root, &path, &indexed_fingerprint)?;
        let destination = if r.action == "rename" {
            let name = validate_name(r.new_name.as_deref().unwrap_or(""))?;
            Some(
                path.parent()
                    .ok_or_else(|| {
                        SnifferError::new(
                            "unsupported",
                            "rename",
                            false,
                            "Cannot rename this item.",
                        )
                    })?
                    .join(name),
            )
        } else {
            None
        };
        let expires = crate::now_millis() + ACTION_TTL_MS;
        let token = Uuid::new_v4().to_string();
        let review = ActionReview {
            token: token.clone(),
            action: r.action,
            full_path: display(&path),
            kind,
            new_path: destination.as_deref().map(display),
            expires_at: expires,
        };
        let mut actions = self.actions.lock().map_err(|e| sql_error("action", e))?;
        actions.retain(|_, action| action.review.expires_at >= crate::now_millis());
        actions.insert(
            token,
            PreparedAction {
                review: review.clone(),
                scan_id: r.scan_id,
                generation_id: r.generation_id,
                parent_id: parent,
                native_path: native,
                fingerprint: indexed_fingerprint,
                destination,
                root,
            },
        );
        Ok(review)
    }
    pub fn execute_action(
        &self,
        token: &str,
        coordinator: &Arc<WorkCoordinator>,
    ) -> Result<ActionResult, SnifferError> {
        let action =
            self.actions.lock().map_err(|e| sql_error("action", e))?.remove(token).ok_or_else(
                || {
                    SnifferError::new(
                        "expired",
                        "action",
                        false,
                        "Action review expired or was already used.",
                    )
                },
            )?;
        if crate::now_millis() > action.review.expires_at {
            return Err(SnifferError::new("expired", "action", false, "Action review expired."));
        }
        self.validate_generation(&action.scan_id, &action.generation_id)?;
        let path = bytes_path(&action.native_path);
        let _permit = coordinator
            .acquire_manual(WorkRequest::new(
                vec![path.parent().unwrap_or(&path).to_path_buf()],
                true,
                HeavyJobKind::Sniffer,
            ))
            .map_err(|e| sql_error("action", e))?;
        let _publication = self.publication.lock().map_err(|e| sql_error("action", e))?;
        self.validate_generation(&action.scan_id, &action.generation_id)?;
        if crate::now_millis() > action.review.expires_at {
            return Err(SnifferError::new(
                "expired",
                "action",
                false,
                "Action review expired while waiting for other file operations.",
            ));
        }
        let (new_path, action_verb) = if action.review.action == "recycle" {
            validate_target(&action.root, &path, &action.fingerprint)?;
            trash::delete(&path).map_err(|error| {
                SnifferError::new(
                    "ioError",
                    "recycle",
                    false,
                    format!("Could not move item to Recycle Bin: {error}"),
                )
            })?;
            (None, "Move to Recycle Bin")
        } else {
            let dest = action.destination.as_ref().ok_or_else(|| {
                SnifferError::new(
                    "unsupported",
                    "action",
                    false,
                    "No safe destination is available.",
                )
            })?;
            safe_rename(&action.root, &path, dest, &action.fingerprint)?;
            (Some(display(dest)), "Rename")
        };
        // Filesystem success must never be turned into a retryable mutation failure.
        let warning = match self.db.lock() {
            Ok(db) => db.execute(
                "UPDATE scans SET stale=1,revision=revision+1 WHERE id=?1",
                [&action.scan_id],
            ).err().map(|error|format!("{action_verb} succeeded, but the index could not be marked stale: {error}. Refresh before relying on these results.")),
            Err(error) => Some(format!("{action_verb} succeeded, but the index is unavailable: {error}. Refresh before relying on these results.")),
        };
        self.update_job_quiet(&action.scan_id, |s| {
            s.stale = true;
            s.revision += 1;
        });
        Ok(ActionResult {
            action: action.review.action,
            path: action.review.full_path,
            new_path,
            stale_directory_id: action.parent_id.to_string(),
            warning,
        })
    }
    pub fn native_node_info(
        &self,
        scan_id: &str,
        node_id: &str,
    ) -> Result<(PathBuf, String), SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("properties", e))?;
        let id = node_id
            .parse::<i64>()
            .map_err(|_| SnifferError::new("notFound", "properties", false, "Invalid node."))?;
        let (native, kind): (Vec<u8>, String) = self
            .db
            .lock()
            .map_err(|e| sql_error("properties", e))?
            .query_row(
                "SELECT n.path_native, n.kind
                 FROM nodes n
                 JOIN scans s ON s.id = n.scan_id
                 WHERE n.scan_id=?1 AND n.id=?2 AND s.published=1",
                params![scan_id, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| {
                SnifferError::new("notFound", "properties", false, "Node was not found.")
            })?;
        Ok((bytes_path(&native), kind))
    }
    pub fn native_node_path(&self, scan_id: &str, node_id: &str) -> Result<PathBuf, SnifferError> {
        self.native_node_info(scan_id, node_id).map(|(path, _)| path)
    }
}

pub(super) fn validate_name(name: &str) -> Result<&str, SnifferError> {
    let n = name.trim();
    if n != name
        || n.is_empty()
        || n == "."
        || n == ".."
        || n.contains(['\\', '/', '\0'])
        || n.ends_with(['.', ' '])
    {
        return Err(SnifferError::new(
            "unsupported",
            "rename",
            false,
            "Enter a valid filename without path separators, trailing spaces, or trailing dots.",
        ));
    }
    #[cfg(windows)]
    {
        if n.chars().any(|character| character < ' ' || "<>:\"|?*".contains(character)) {
            return Err(SnifferError::new(
                "unsupported",
                "rename",
                false,
                "That filename contains a character forbidden by Windows.",
            ));
        }
        let stem = n.split('.').next().unwrap_or("").to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return Err(SnifferError::new(
                "unsupported",
                "rename",
                false,
                "That name is reserved by Windows.",
            ));
        }
    }
    Ok(n)
}
#[cfg(windows)]
pub(super) fn safe_rename(
    root: &Path,
    source: &Path,
    dest: &Path,
    expected: &str,
) -> Result<(), SnifferError> {
    if source.parent() != dest.parent() {
        return Err(SnifferError::new(
            "unsupported",
            "rename",
            false,
            "Rename must remain in the indexed parent.",
        ));
    }
    // Deny deletion/renaming of every ancestor while resolving the target. Opening
    // each component no-follow also prevents a replacement junction redirect.
    let mut ancestors = source.ancestors().skip(1).collect::<Vec<_>>();
    ancestors.reverse();
    let mut locks = Vec::with_capacity(ancestors.len());
    for ancestor in ancestors {
        let handle = open_identity(ancestor, true, false)
            .map_err(|e| SnifferError::new("staleTarget", "rename", true, e.to_string()))?;
        let meta = handle.metadata().map_err(|e| sql_error("rename", e))?;
        if crate::scanner::is_reparse_link(ancestor, &meta) {
            return Err(SnifferError::new(
                "staleTarget",
                "rename",
                false,
                "An ancestor is a link or reparse point.",
            ));
        }
        locks.push(handle);
    }
    let target = open_identity(source, true, true)
        .map_err(|e| SnifferError::new("staleTarget", "rename", true, e.to_string()))?;
    validate_target(root, source, expected)?;
    if let Err(e) = crate::fs_identity::rename_handle_no_replace(&target, dest) {
        return Err(SnifferError::new(
            if e.kind() == std::io::ErrorKind::AlreadyExists { "nameCollision" } else { "failed" },
            "rename",
            true,
            e.to_string(),
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn safe_rename(
    _root: &Path,
    _source: &Path,
    _dest: &Path,
    _expected: &str,
) -> Result<(), SnifferError> {
    Err(SnifferError::new(
        "unsupported",
        "rename",
        false,
        "Identity-bound no-replace rename is unavailable on this platform.",
    ))
}
