use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

use crate::fs_identity;
use crate::hashing;
use crate::models::SyncAction;
#[cfg(windows)]
use crate::path_normalization;

const COPY_BUFFER_BYTES: usize = 256 * 1024;

thread_local! {
    static COPY_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(vec![0u8; COPY_BUFFER_BYTES]);
}

pub fn join_relative(base: &Path, relative: &str) -> PathBuf {
    let rel = relative.replace('/', std::path::MAIN_SEPARATOR_STR);
    let joined = base.join(rel);
    #[cfg(windows)]
    {
        if let Some(s) = joined.to_str() {
            let needs_verbatim = s.len() >= 248
                || relative.split('/').any(|seg| seg.ends_with('.') || seg.ends_with(' '));
            if needs_verbatim && !s.starts_with(r"\\?\") {
                return PathBuf::from(path_normalization::to_long_path(s));
            }
        }
    }
    joined
}

fn ensure_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn move_file_ex(temp: &Path, dest: &Path, flags: u32) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let dest_wide: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    let moved = unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(
            temp_wide.as_ptr(),
            dest_wide.as_ptr(),
            flags,
        )
    };
    if moved != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Commit a verified sibling stage without truncating the current destination.
/// When `allow_replace` is false (target was absent before staging), publication fails
/// atomically if another writer created `dest` concurrently.
pub(crate) fn commit_temp_file_with_replace(
    temp: &Path,
    dest: &Path,
    allow_replace: bool,
) -> io::Result<()> {
    if !allow_replace {
        #[cfg(windows)]
        {
            return move_file_ex(
                temp,
                dest,
                windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
            );
        }
        #[cfg(not(windows))]
        {
            match fs::hard_link(temp, dest) {
                Ok(()) => {
                    let _ = fs::remove_file(temp);
                    return Ok(());
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Err(err),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    // Some filesystems (FAT32/exFAT/SMB/FUSE on Linux) return EOPNOTSUPP or EPERM
                    // for hard_link; only fall back to rename when dest is confirmed absent.
                    match fs::symlink_metadata(dest) {
                        Ok(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "destination appeared during copy staging",
                            ));
                        }
                        Err(meta_err) if meta_err.kind() == io::ErrorKind::NotFound => {
                            return fs::rename(temp, dest);
                        }
                        Err(_) => return Err(err),
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }
    let renamed = fs::rename(temp, dest);
    #[cfg(not(windows))]
    {
        renamed
    }
    #[cfg(windows)]
    renamed.or_else(|_| {
        move_file_ex(
            temp,
            dest,
            windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                | windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
        )
    })
}

#[cfg(all(test, windows))]
pub(crate) fn commit_temp_file(temp: &Path, dest: &Path) -> io::Result<()> {
    commit_temp_file_with_replace(temp, dest, true)
}

#[cfg(test)]
pub fn safe_copy_file(src: &Path, dest: &Path, verify: bool) -> io::Result<u64> {
    safe_copy_file_cancellable(src, dest, verify, &AtomicBool::new(false))
}

pub(super) fn safe_copy_file_cancellable(
    src: &Path,
    dest: &Path,
    verify: bool,
    cancel: &AtomicBool,
) -> io::Result<u64> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    ensure_parent(dest)?;
    let src_before = fs::symlink_metadata(src)?;
    if crate::scanner::is_reparse_link(src, &src_before) || !src_before.is_file() {
        return Err(io::Error::other("source is a link or directory"));
    }
    let dest_before = match fs::symlink_metadata(dest) {
        Ok(meta) => {
            if crate::scanner::is_reparse_link(dest, &meta) || meta.is_dir() {
                return Err(io::Error::other("destination is a link or directory"));
            }
            let identity = fs_identity::file_identity(dest).ok();
            Some((meta.len(), meta.modified().ok(), identity))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let (temp, mut dest_file) = loop {
        let candidate = parent.join(format!(".syncforge-{}.tmp", Uuid::new_v4()));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        let mut src_file = crate::hashing::open_regular_file_no_follow(src)?;
        let src_meta = src_file.metadata()?;
        if src_meta.len() != src_before.len()
            || src_meta.modified().ok() != src_before.modified().ok()
        {
            return Err(io::Error::other("source changed during copy staging"));
        }
        let mut hasher = verify.then(blake3::Hasher::new);
        let mut bytes: u64 = 0;
        let mut copy_with_buf = |buffer: &mut [u8]| -> io::Result<()> {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                let read = src_file.read(buffer)?;
                if read == 0 {
                    break;
                }
                if let Some(ref mut h) = hasher {
                    h.update(&buffer[..read]);
                }
                dest_file.write_all(&buffer[..read])?;
                bytes += read as u64;
            }
            Ok(())
        };
        COPY_SCRATCH.with(|cell| match cell.try_borrow_mut() {
            Ok(mut buf) => copy_with_buf(&mut buf),
            Err(_) => {
                let mut fallback = vec![0u8; COPY_BUFFER_BYTES];
                copy_with_buf(&mut fallback)
            }
        })?;
        if bytes != src_meta.len() {
            return Err(io::Error::other("source changed during copy staging"));
        }
        dest_file.flush()?;
        if let Ok(modified) = src_meta.modified() {
            let _ = dest_file.set_modified(modified);
        }
        drop(dest_file);
        if let Some(h) = hasher {
            let src_hash = h.finalize().to_hex().to_string();
            let dest_hash =
                hashing::hash_file_with_progress(&temp, |_, _| !cancel.load(Ordering::Relaxed))?;
            if src_hash != dest_hash {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("hash mismatch after copy: {src:?} -> {dest:?}"),
                ));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let src_now = fs::symlink_metadata(src)?;
        if crate::scanner::is_reparse_link(src, &src_now)
            || !src_now.is_file()
            || src_now.len() != src_meta.len()
            || src_now.modified().ok() != src_meta.modified().ok()
        {
            return Err(io::Error::other("source changed during copy staging"));
        }
        match (&dest_before, fs::symlink_metadata(dest)) {
            (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => {}
            (Some((len, modified, expected_id)), Ok(now))
                if !crate::scanner::is_reparse_link(dest, &now)
                    && !now.is_dir()
                    && now.len() == *len
                    && now.modified().ok() == *modified
                    && expected_id.as_ref().is_none_or(|id| {
                        fs_identity::file_identity(dest).ok().as_ref() == Some(id)
                    }) => {}
            _ => {
                return Err(io::Error::other("destination changed during copy staging"));
            }
        }
        commit_temp_file_with_replace(&temp, dest, dest_before.is_some())?;
        Ok(bytes)
    })();
    if result.is_err() {
        #[cfg(windows)]
        if let Ok(metadata) = fs::metadata(&temp) {
            let mut permissions = metadata.permissions();
            // Windows readonly is an attribute, not Unix permission bits.
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(&temp, permissions);
        }
        let _ = fs::remove_file(&temp);
    }
    result
}

pub fn delete_path(path: &Path, use_recycle_bin: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::other("symbolic link removal blocked"));
    }
    if metadata.is_dir() {
        // A plan never proves membership of an entire physical subtree. In particular,
        // filters and files added after scanning must not be removed recursively.
        return Err(io::Error::other(
            "directory removal blocked: contents may include protected or unplanned files",
        ));
    } else if use_recycle_bin {
        trash::delete(path).map_err(|e| io::Error::other(e.to_string()))?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn create_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

/// Renames `from` to `to` when only letter casing differs (or when `to` does not exist).
/// Refuses to overwrite an entry with a different filesystem identity or follow symlinks.
pub fn rename_case_only(from: &Path, to: &Path) -> io::Result<()> {
    if from == to {
        return Ok(());
    }
    if from.parent() != to.parent() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "case-only rename must remain in the same parent directory",
        ));
    }
    let from_meta = fs::symlink_metadata(from)?;
    if from_meta.file_type().is_symlink() {
        return Err(io::Error::other("source is a symbolic link"));
    }
    match fs::symlink_metadata(to) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(io::Error::other("destination is a symbolic link"));
            }
            if !fs_identity::same_file_identity(from, to)? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination already exists with a different identity",
                ));
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let rename_result = {
            let handle = OpenOptions::new()
                .access_mode(0x10000 | 0x80)
                .share_mode(7)
                .custom_flags(0x0200_0000 | 0x0020_0000)
                .open(from)?;
            fs_identity::rename_handle_no_replace(&handle, to)
        };
        match rename_result {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if !fs_identity::same_file_identity(from, to)? {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "destination already exists with a different identity",
                    ));
                }
                let parent = from.parent().unwrap_or_else(|| Path::new("."));
                let temp = loop {
                    let candidate = parent.join(format!(".syncforge-case-{}.tmp", Uuid::new_v4()));
                    match fs::symlink_metadata(&candidate) {
                        Err(e) if e.kind() == io::ErrorKind::NotFound => break candidate,
                        Ok(_) => continue,
                        Err(e) => return Err(e),
                    }
                };
                fs::rename(from, &temp)?;
                if let Err(err) = commit_temp_file_with_replace(&temp, to, false) {
                    let _ = fs::rename(&temp, from);
                    return Err(err);
                }
                Ok(())
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

pub(super) struct ActionStats {
    pub(super) copied: u32,
    pub(super) deleted: u32,
    pub(super) bytes: u64,
}

pub(super) fn execute_action(
    action: &SyncAction,
    left_root: &Path,
    right_root: &Path,
    verify_hashes: bool,
    use_recycle_bin: bool,
    cancel: &AtomicBool,
) -> Result<ActionStats, String> {
    match action {
        SyncAction::CreateDirLeft { path } | SyncAction::CreateDirRight { path } => {
            let root = if matches!(action, SyncAction::CreateDirLeft { .. }) {
                left_root
            } else {
                right_root
            };
            create_directory(&join_relative(root, path)).map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 0, bytes: 0 })
        }
        SyncAction::RenameLeft { from, path } | SyncAction::RenameRight { from, path } => {
            let root = if matches!(action, SyncAction::RenameLeft { .. }) {
                left_root
            } else {
                right_root
            };
            rename_case_only(&join_relative(root, from), &join_relative(root, path))
                .map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 0, bytes: 0 })
        }
        SyncAction::CopyLeftToRight { path } | SyncAction::CopyRightToLeft { path } => {
            let (src_root, dst_root) = if matches!(action, SyncAction::CopyLeftToRight { .. }) {
                (left_root, right_root)
            } else {
                (right_root, left_root)
            };
            let src = join_relative(src_root, path);
            let dest = join_relative(dst_root, path);
            let bytes =
                safe_copy_file_cancellable(&src, &dest, verify_hashes, cancel).map_err(|e| {
                    if e.kind() == io::ErrorKind::Interrupted && cancel.load(Ordering::Relaxed) {
                        "copy verification cancelled".into()
                    } else {
                        e.to_string()
                    }
                })?;
            Ok(ActionStats { copied: 1, deleted: 0, bytes })
        }
        SyncAction::DeleteLeft { path } | SyncAction::DeleteRight { path } => {
            let root = if matches!(action, SyncAction::DeleteLeft { .. }) {
                left_root
            } else {
                right_root
            };
            delete_path(&join_relative(root, path), use_recycle_bin).map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 1, bytes: 0 })
        }
        SyncAction::Conflict { path, .. } => {
            Err(format!("unresolved conflict at {path} (resolve in a future story)"))
        }
        SyncAction::Skip { path, reason } => Err(format!("skipped {path}: {reason}")),
    }
}
