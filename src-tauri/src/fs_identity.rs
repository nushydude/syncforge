//! Platform-specific filesystem identity, canonical root keys, and safe Win32 handle helpers.

use std::path::{Path, PathBuf};

use crate::path_normalization::pair_roots_nested;

fn canonicalize_separate_roots(left: &Path, right: &Path) -> Result<(PathBuf, PathBuf), String> {
    let left_canon = std::fs::canonicalize(left)
        .map_err(|e| format!("Invalid folder pair: cannot resolve left folder: {e}"))?;
    let right_canon = std::fs::canonicalize(right)
        .map_err(|e| format!("Invalid folder pair: cannot resolve right folder: {e}"))?;
    if pair_roots_nested(&left_canon.to_string_lossy(), &right_canon.to_string_lossy()) {
        return Err("Invalid folder pair: choose separate folders; the sync roots must not be the same or nested.".into());
    }
    Ok((left_canon, right_canon))
}

/// Resolve both execution roots before scanning or writing. Canonicalization rejects
/// unresolved paths and resolves ordinary aliases and dot components.
pub fn validate_pair_roots(left: &Path, right: &Path) -> Result<(), String> {
    canonicalize_separate_roots(left, right).map(|_| ())
}

/// Ordered canonical root identities used to bind planning and execution.
pub fn pair_root_keys(left: &Path, right: &Path) -> Result<[String; 2], String> {
    let (left_canon, right_canon) = canonicalize_separate_roots(left, right)?;
    let key = |canon: &Path| -> Result<String, String> {
        let raw = canon.to_string_lossy();
        #[cfg(windows)]
        let value = raw.to_lowercase();
        #[cfg(not(windows))]
        let value = raw.into_owned();
        let identity =
            root_identity(canon).map_err(|e| format!("Cannot identify sync root: {e}"))?;
        Ok(format!("{value}|{identity}"))
    };
    Ok([key(&left_canon)?, key(&right_canon)?])
}

/// Encodes a path as a NUL-terminated UTF-16 buffer for Win32 wide-string APIs.
#[cfg(windows)]
pub(crate) fn to_wide_nul(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(unix)]
pub(crate) fn root_identity(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path)?;
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub(crate) fn windows_handle_identity(file: &std::fs::File) -> std::io::Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(format!("{}:{}:{}", info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow))
}

/// Returns `(volume_serial, 128-bit file_id)` via `FileIdInfo`, falling back to
/// `BY_HANDLE_FILE_INFORMATION` when non-zero.
#[cfg(windows)]
pub(crate) fn windows_file_id_raw(file: &std::fs::File) -> Option<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO,
    };
    let mut id_info = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut id_info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0
        && id_info.FileId.Identifier.iter().any(|&b| b != 0)
    {
        return Some((id_info.VolumeSerialNumber, id_info.FileId.Identifier));
    }
    let mut basic = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut basic) } != 0
        && (basic.nFileIndexHigh != 0 || basic.nFileIndexLow != 0)
    {
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&basic.nFileIndexHigh.to_le_bytes());
        bytes[4..8].copy_from_slice(&basic.nFileIndexLow.to_le_bytes());
        return Some((basic.dwVolumeSerialNumber as u64, bytes));
    }
    None
}

/// Formats a stable Windows handle file identifier preserving 128-bit `FileIdInfo`
/// when available and falling back to 64-bit `BY_HANDLE_FILE_INFORMATION`.
#[cfg(windows)]
pub(crate) fn windows_file_id_string(file: &std::fs::File) -> std::io::Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO,
    };
    let mut info = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } != 0
    {
        return Ok(format!("{:x}:{:02x?}", info.VolumeSerialNumber, info.FileId.Identifier));
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(format!(
        "{:x}:{:08x}{:08x}",
        info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
    ))
}

#[cfg(windows)]
pub(crate) fn rename_handle_no_replace(handle: &std::fs::File, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileRenameInfo, SetFileInformationByHandle, FILE_RENAME_INFO,
    };
    // Win32 path conversion requires a trailing NUL even though FileNameLength excludes it.
    let d = to_wide_nul(dest);
    let length = std::mem::offset_of!(FILE_RENAME_INFO, FileName) + d.len() * 2;
    let mut storage = vec![0usize; length.div_ceil(std::mem::size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    unsafe {
        (*info).Anonymous.ReplaceIfExists = false;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = ((d.len() - 1) * 2) as u32;
        std::ptr::copy_nonoverlapping(d.as_ptr(), (*info).FileName.as_mut_ptr(), d.len());
    }
    if unsafe {
        SetFileInformationByHandle(
            handle.as_raw_handle() as _,
            FileRenameInfo,
            info.cast(),
            length as u32,
        )
    } != 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
pub(crate) fn root_identity(path: &Path) -> std::io::Result<String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    windows_handle_identity(&file)
}

#[cfg(unix)]
pub(crate) fn file_identity(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::other("path is a symbolic link"));
    }
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

#[cfg(windows)]
pub(crate) fn file_identity(path: &Path) -> std::io::Result<String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let meta = std::fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::other("path is a symbolic link"));
    }
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    windows_handle_identity(&file)
}

/// Returns `Ok(true)` when both paths exist, are not symlinks, and identify the same filesystem entry.
pub(crate) fn same_file_identity(a: &Path, b: &Path) -> std::io::Result<bool> {
    for path in [a, b] {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(false),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(err),
        }
    }
    Ok(file_identity(a)? == file_identity(b)?)
}

/// Recovers the actual on-disk relative path spelling under `root` for diagnostics.
pub(crate) fn actual_disk_relative_path(root: &Path, relative_path: &str) -> Option<String> {
    let target = crate::engine::join_relative(root, relative_path);
    let meta = std::fs::symlink_metadata(&target).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let root_canon = std::fs::canonicalize(root).ok()?;
    let target_canon = std::fs::canonicalize(&target).ok()?;
    let stripped = target_canon.strip_prefix(&root_canon).ok()?;
    Some(
        stripped
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_pair_roots_rejects_same_and_nested_canonical_roots() {
        let root = tempfile::tempdir().unwrap();
        let left = root.path().join("left");
        let nested = left.join("child");
        let right = root.path().join("right");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        assert!(validate_pair_roots(&left, &left).is_err());
        assert!(validate_pair_roots(&left, &nested).is_err());
        assert!(validate_pair_roots(&nested, &left).is_err());
        assert!(validate_pair_roots(&left, &right).is_ok());
    }
}
