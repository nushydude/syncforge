use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const COPY_BUFFER_BYTES: usize = 256 * 1024;

thread_local! {
    static COPY_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(vec![0u8; COPY_BUFFER_BYTES]);
}
const MAX_REPORT_ERRORS: usize = 500;

fn push_report_error(errors: &mut Vec<String>, message: String) {
    if errors.len() < MAX_REPORT_ERRORS {
        errors.push(message);
    } else if errors.len() == MAX_REPORT_ERRORS {
        errors.push(format!(
            "Additional errors omitted after {MAX_REPORT_ERRORS} entries; see run items for full details"
        ));
    }
}

use jwalk::WalkDir;
use uuid::Uuid;

use crate::diff::apply_conflict_resolutions;
use crate::hashing;
use crate::models::{
    ConflictResolution, FileEntry, FolderPair, RunItem, RunReport, RunStatus, SyncAction, SyncPlan,
};
use crate::path_normalization;
use crate::persistence::DatabaseHandle;
use crate::scanner::{
    apply_renames_to_path, assert_destructive_scan_allowed, invert_renames_on_path,
    reconcile_name_mapping_cancellable, rename_pairs_for_side, scan_directory_cancellable,
    CaseRename, CaseRenameSide,
};

#[cfg(test)]
use crate::scanner::scan_directory;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;

#[cfg(test)]
static PROGRESS_EMITS: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static MAX_RUN_ITEM_BUFFER: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub fn reset_progress_emit_counter() {
    PROGRESS_EMITS.store(0, Ordering::Relaxed);
    MAX_RUN_ITEM_BUFFER.store(0, Ordering::Relaxed);
}

#[cfg(test)]
pub fn progress_emit_count() -> usize {
    PROGRESS_EMITS.load(Ordering::Relaxed)
}

#[cfg(test)]
pub fn max_run_item_buffer() -> usize {
    MAX_RUN_ITEM_BUFFER.load(Ordering::Relaxed)
}

#[cfg(test)]
const TEMP_SUFFIX: &str = ".syncforge.tmp";
/// Bounds run-item memory and SQLite transaction duration during large runs.
pub const RUN_ITEM_BATCH_SIZE: usize = 1_000;

#[derive(Debug, Clone)]
pub struct PlanPreconditions {
    pub left: Vec<FileEntry>,
    pub right: Vec<FileEntry>,
}

#[derive(Debug, Clone)]
pub struct PreparedPlan {
    pub plan: SyncPlan,
    pub preconditions: PlanPreconditions,
    pub root_keys: [String; 2],
    pub baseline_generation: Option<String>,
    pub baseline_revision: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub verify_hashes: bool,
    pub use_recycle_bin: bool,
    pub conflict_resolutions: HashMap<String, ConflictResolution>,
    /// Overrides the folder pair's error handling for this run.
    pub stop_on_error: Option<bool>,
    /// Precomputed plan from preview; skips the initial left/right directory scan when set.
    pub prepared: Option<PreparedPlan>,
    /// True when `prepared` was built on-the-fly for a fresh (non-reviewed) run.
    pub prebuilt_fresh: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            verify_hashes: false,
            use_recycle_bin: true,
            conflict_resolutions: HashMap::new(),
            stop_on_error: None,
            prepared: None,
            prebuilt_fresh: false,
        }
    }
}

fn format_count(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

pub(crate) fn format_scan_progress_message(phase: &str, count: u64) -> String {
    match phase {
        "left" => {
            if count > 0 {
                format!("Scanning left folder ({} entries)", format_count(count))
            } else {
                "Scanning left folder".into()
            }
        }
        "right" => {
            if count > 0 {
                format!("Scanning right folder ({} entries)", format_count(count))
            } else {
                "Scanning right folder".into()
            }
        }
        "reconciling" => "Checking folder names".into(),
        "comparing" => {
            if count > 0 {
                format!("Comparing contents ({} files)", format_count(count))
            } else {
                "Comparing folders".into()
            }
        }
        "hashing left" => format!("Verifying left contents ({} files)", format_count(count)),
        "hashing right" => format!("Verifying right contents ({} files)", format_count(count)),
        _ => "Scanning folders".into(),
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub run_id: String,
    pub pair_id: String,
    pub phase: String,
    pub current: u32,
    pub total: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<RunReport>,
}

/// Borrowed progress fields used before the bridge sink decides to deliver an event.
pub struct ProgressUpdate<'a> {
    pub run_id: &'a str,
    pub pair_id: &'a str,
    pub phase: &'a str,
    pub current: u32,
    pub total: u32,
    pub path: Option<&'a str>,
    pub message: Option<&'a str>,
}

pub enum ProgressEvent<'a> {
    Update(ProgressUpdate<'a>),
    Owned(SyncProgress),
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

#[cfg(test)]
fn temp_copy_path(dest: &Path) -> PathBuf {
    let name =
        dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    dest.with_file_name(format!("{name}{TEMP_SUFFIX}"))
}

pub fn action_kind(action: &SyncAction) -> &'static str {
    action.kind()
}

fn now_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn ensure_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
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
            use std::os::windows::ffi::OsStrExt;
            let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
            let dest_wide: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
            let moved = unsafe {
                windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                    temp_wide.as_ptr(),
                    dest_wide.as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
                )
            };
            return if moved != 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
        }
        #[cfg(not(windows))]
        {
            match fs::hard_link(temp, dest) {
                Ok(()) => {
                    let _ = fs::remove_file(temp);
                    return Ok(());
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => return Err(err),
                Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                    // Filesystem does not support hard links (e.g. FAT/exFAT); re-check absence.
                    if fs::symlink_metadata(dest).is_ok() {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "destination appeared during copy staging",
                        ));
                    }
                    return fs::rename(temp, dest);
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
        use std::os::windows::ffi::OsStrExt;
        let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let dest_wide: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
        let replaced = unsafe {
            windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                temp_wide.as_ptr(),
                dest_wide.as_ptr(),
                windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                    | windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
            )
        };
        if replaced != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    })
}

#[cfg(test)]
pub(crate) fn commit_temp_file(temp: &Path, dest: &Path) -> io::Result<()> {
    commit_temp_file_with_replace(temp, dest, true)
}

fn open_copy_source_no_follow(src: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let file =
            OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(src)?;
        let meta = file.metadata()?;
        if crate::scanner::is_reparse_link(src, &meta) || !meta.is_file() {
            return Err(io::Error::other("source is a link or directory"));
        }
        Ok(file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let link_meta = fs::symlink_metadata(src)?;
        if link_meta.file_type().is_symlink() || !link_meta.is_file() {
            return Err(io::Error::other("source is a link or directory"));
        }
        let file = File::open(src)?;
        let meta = file.metadata()?;
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.dev() != link_meta.dev()
            || meta.ino() != link_meta.ino()
        {
            return Err(io::Error::other("source changed or became a link"));
        }
        Ok(file)
    }
    #[cfg(not(any(windows, unix)))]
    {
        File::open(src)
    }
}

#[cfg(test)]
pub fn safe_copy_file(src: &Path, dest: &Path, verify: bool) -> io::Result<u64> {
    safe_copy_file_cancellable(src, dest, verify, &AtomicBool::new(false))
}

fn safe_copy_file_cancellable(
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
            let identity = path_normalization::file_identity(dest).ok();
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
        let mut src_file = open_copy_source_no_follow(src)?;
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
                        path_normalization::file_identity(dest).ok().as_ref() == Some(id)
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
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(error),
        Err(error) => return Err(error),
    };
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
            if !path_normalization::same_file_identity(from, to)? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination already exists with a different identity",
                ));
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FileRenameInfo, SetFileInformationByHandle, FILE_RENAME_INFO,
        };
        let rename_result = {
            let handle = OpenOptions::new()
                .access_mode(0x10000 | 0x80)
                .share_mode(7)
                .custom_flags(0x0200_0000 | 0x0020_0000)
                .open(from)?;
            let d: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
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
                Err(io::Error::last_os_error())
            }
        };
        match rename_result {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if !path_normalization::same_file_identity(from, to)? {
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

/// Persist a snapshot from fresh scans after a fully successful run.
///
/// Cancelled, failed, partially applied, and explicitly skipped runs retain the
/// previous baseline so the next run can reconcile unresolved paths safely.
#[allow(clippy::too_many_arguments)]
fn save_post_run_snapshot(
    _db: &dyn DatabaseHandle,
    pair: &FolderPair,
    left_root: &Path,
    right_root: &Path,
    root_keys: &[String; 2],
    cancel: &AtomicBool,
) -> Result<Option<Vec<(FileEntry, FileEntry)>>, String> {
    if pair.mode != crate::models::SyncMode::Synchronize {
        return Ok(None);
    }
    #[cfg(test)]
    let counting = crate::scanner::is_counting_scans();
    let (left_res, right_res) = std::thread::scope(|s| {
        let left_handle = s.spawn(move || {
            let run = || scan_directory_cancellable(left_root, &pair.filters, cancel);
            #[cfg(test)]
            {
                crate::scanner::with_inherited_scan_counting(counting, run)
            }
            #[cfg(not(test))]
            {
                run()
            }
        });
        let right_res = scan_directory_cancellable(right_root, &pair.filters, cancel);
        let left_res = left_handle.join().unwrap_or_else(|_| {
            Err(crate::scanner::ScanError::Io(io::Error::other("post-run scan left panicked")))
        });
        (left_res, right_res)
    });
    let left_after = left_res.map_err(|e| format!("post-run scan left failed: {e}"))?;
    let right_after = right_res.map_err(|e| format!("post-run scan right failed: {e}"))?;
    if left_after.skipped_entries != 0 || right_after.skipped_entries != 0 {
        return Err("Post-run verification incomplete; baseline retained".into());
    }
    if left_after.entries.len() != right_after.entries.len() {
        return Err("Post-run folders did not converge; baseline retained".into());
    }
    let mut entries = Vec::with_capacity(left_after.entries.len());
    for (l_ref, r_ref) in left_after.entries.iter().zip(right_after.entries.iter()) {
        let mut l = l_ref.clone();
        let mut r = r_ref.clone();
        if cancel.load(Ordering::Relaxed) {
            return Err("post-run verification cancelled".into());
        }
        if l.relative_path != r.relative_path || l.is_dir != r.is_dir || l.size != r.size {
            return Err("Post-run folders did not converge; baseline retained".into());
        }
        if !l.is_dir {
            let lh = hashing::hash_file_with_progress(
                &join_relative(left_root, &l.relative_path),
                |_, _| !cancel.load(Ordering::Relaxed),
            )
            .map_err(|e| format!("Post-run verification failed: {e}"))?;
            let rh = hashing::hash_file_with_progress(
                &join_relative(right_root, &r.relative_path),
                |_, _| !cancel.load(Ordering::Relaxed),
            )
            .map_err(|e| format!("Post-run verification failed: {e}"))?;
            if lh != rh {
                return Err("Post-run content did not converge; baseline retained".into());
            }
            l.hash = Some(lh);
            r.hash = Some(rh);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("post-run verification cancelled".into());
        }
        // Re-check metadata after hashing to detect concurrent modifications without re-hashing.
        for (root, expected, label) in
            [(left_root, &l, "post-run left"), (right_root, &r, "post-run right")]
        {
            let entry_path = join_relative(root, &expected.relative_path);
            let meta = fs::symlink_metadata(&entry_path)
                .map_err(|e| format!("Post-run verification failed ({label}): {e}"))?;
            if crate::scanner::is_reparse_link(&entry_path, &meta) {
                return Err(format!(
                    "Post-run verification failed: {label} became a link during verification"
                ));
            }
            let (secs, nanos) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
                .unwrap_or((0, 0));
            if meta.is_dir() != expected.is_dir
                || (!expected.is_dir
                    && (meta.len() != expected.size
                        || secs != expected.modified_secs
                        || nanos != expected.modified_nanos))
            {
                return Err(format!(
                    "Post-run verification failed: {label} changed during verification"
                ));
            }
        }
        entries.push((l, r));
    }
    if crate::path_normalization::pair_root_keys(left_root, right_root)? != *root_keys {
        return Err("Post-run roots changed; baseline retained".into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("post-run verification cancelled".into());
    }
    Ok(Some(entries))
}

#[cfg(test)]
fn build_snapshot_entries(left: &[FileEntry], right: &[FileEntry]) -> Vec<FileEntry> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<String, FileEntry> = BTreeMap::new();
    for entry in right {
        map.insert(entry.relative_path.clone(), entry.clone());
    }
    for entry in left {
        map.insert(entry.relative_path.clone(), entry.clone());
    }
    map.into_values().collect()
}

fn with_db<T, F>(db: &dyn DatabaseHandle, f: F) -> Result<T, String>
where
    F: FnOnce(&dyn DatabaseHandle) -> Result<T, String>,
{
    f(db)
}

fn flush_run_items(db: &dyn DatabaseHandle, items: &mut Vec<RunItem>) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    with_db(db, |db| {
        db.insert_run_items(items).map_err(|e| {
            format!("history persistence failed while flushing {} run items: {e}", items.len())
        })
    })?;
    items.clear();
    Ok(())
}

pub fn run_pair_impl<F>(
    db: &dyn DatabaseHandle,
    pair: &FolderPair,
    options: RunOptions,
    cancel: &AtomicBool,
    mut emit: F,
) -> Result<RunReport, String>
where
    F: FnMut(ProgressEvent<'_>),
{
    if pair.id.is_empty() {
        return Err("pair id required for run".into());
    }

    let run_id = Uuid::new_v4().to_string();
    let started_at = now_millis();
    let left_root = PathBuf::from(path_normalization::to_long_path(&pair.left_path));
    let right_root = PathBuf::from(path_normalization::to_long_path(&pair.right_path));

    let mut report = RunReport {
        run_id: run_id.clone(),
        pair_id: pair.id.clone(),
        started_at,
        finished_at: None,
        status: RunStatus::Running,
        files_copied: 0,
        files_deleted: 0,
        bytes_transferred: 0,
        errors: vec![],
    };

    with_db(db, |db| db.save_run(&report).map_err(|e| e.to_string()))?;

    let mut counted_emit = |progress: ProgressEvent<'_>| {
        #[cfg(test)]
        PROGRESS_EMITS.fetch_add(1, Ordering::Relaxed);
        emit(progress);
    };

    let result = path_normalization::validate_pair_roots(&left_root, &right_root).and_then(|()| {
        run_pair_impl_inner(
            db,
            pair,
            options,
            cancel,
            &mut report,
            &mut counted_emit,
            &run_id,
            &left_root,
            &right_root,
        )
    });

    if matches!(&result, Err(error) if error == "scan cancelled") {
        return finish_cancelled(
            db,
            pair,
            &left_root,
            &right_root,
            &mut report,
            &mut counted_emit,
            0,
            0,
            None,
        );
    }
    if let Err(ref error) = result {
        if report.finished_at.is_none() {
            finish_failed(db, &mut report, &mut counted_emit, error)?;
        }
    }

    result
}

#[allow(clippy::too_many_arguments)]
fn run_pair_impl_inner<F>(
    db: &dyn DatabaseHandle,
    pair: &FolderPair,
    options: RunOptions,
    cancel: &AtomicBool,
    report: &mut RunReport,
    emit: &mut F,
    run_id: &str,
    left_root: &Path,
    right_root: &Path,
) -> Result<RunReport, String>
where
    F: FnMut(ProgressEvent<'_>),
{
    let RunOptions {
        verify_hashes,
        use_recycle_bin,
        conflict_resolutions,
        stop_on_error,
        prepared,
        prebuilt_fresh,
    } = options;
    let stop_on_error = stop_on_error.unwrap_or(!pair.continue_on_error);
    let is_reviewed = prepared.is_some() && !prebuilt_fresh;

    let mut progress =
        |phase: &str, current: u32, total: u32, path: Option<&str>, message: Option<&str>| {
            emit(ProgressEvent::Update(ProgressUpdate {
                run_id,
                pair_id: &pair.id,
                phase,
                current,
                total,
                path,
                message,
            }));
        };

    if !prebuilt_fresh {
        progress("scanning", 0, 0, None, Some("Scanning folders"));
    }

    let mut run_items: Vec<RunItem> = Vec::new();

    if cancel.load(Ordering::Relaxed) {
        flush_run_items(db, &mut run_items)?;
        return finish_cancelled(db, pair, left_root, right_root, report, emit, 0, 0, None);
    }

    if !is_reviewed && !conflict_resolutions.is_empty() {
        return Err("Preview needs refreshing: conflict choices require a reviewed plan".into());
    }
    let root_keys = crate::path_normalization::pair_root_keys(left_root, right_root)?;
    let baseline = db.load_sync_baseline(pair, &root_keys).map_err(|e| e.to_string())?;
    let prepared = if let Some(prepared) = prepared {
        if prepared.root_keys != root_keys
            || prepared.baseline_generation != baseline.generation
            || prepared.baseline_revision.as_deref()
                != baseline.baseline.as_ref().map(|b| b.revision.as_str())
            || prepared.plan.pair_id != pair.id
        {
            return Err(if is_reviewed {
                "Preview needs refreshing: roots or baseline changed".into()
            } else {
                "Sync roots or baseline changed before execution".into()
            });
        }
        if prebuilt_fresh {
            prepared
        } else {
            let (left_res, right_res) = crate::commands::preview::scan_pair_observed(
                left_root,
                right_root,
                &pair.filters,
                cancel,
                &mut |side, count, path| {
                    let msg = format_scan_progress_message(side, count);
                    progress("scanning", 0, 0, (!path.is_empty()).then_some(path), Some(&msg));
                },
            );
            let left = left_res.map_err(|e| {
                if matches!(e, crate::scanner::ScanError::Cancelled) {
                    "scan cancelled".into()
                } else {
                    format!("Preview needs refreshing: scan left failed: {e}")
                }
            })?;
            let right = right_res.map_err(|e| {
                if matches!(e, crate::scanner::ScanError::Cancelled) {
                    "scan cancelled".into()
                } else {
                    format!("Preview needs refreshing: scan right failed: {e}")
                }
            })?;
            assert_destructive_scan_allowed(pair.mode, &left, &right)
                .map_err(|e| format!("Preview needs refreshing: {e}"))?;
            let reconciling_msg = format_scan_progress_message("reconciling", 0);
            progress("scanning", 0, 0, None, Some(&reconciling_msg));
            let reconciled = reconcile_name_mapping_cancellable(
                left_root,
                right_root,
                &left.entries,
                &right.entries,
                pair.mode,
                pair.conflict_policy,
                &pair.filters,
                baseline.baseline.as_ref(),
                cancel,
            )
            .map_err(|e| {
                if e == "scan cancelled" {
                    e
                } else {
                    format!("Preview needs refreshing: {e}")
                }
            })?;
            if !expected_renames_match(&prepared.plan.actions, &reconciled.renames) {
                return Err("Preview needs refreshing: case mapping changed".into());
            }
            let check_scope = |observed: &[FileEntry],
                               expected: &[FileEntry]|
             -> Result<(), String> {
                if observed.len() != expected.len() {
                    return Err("Preview needs refreshing: folder contents changed".into());
                }
                let strictly_sorted = |entries: &[FileEntry]| {
                    entries.windows(2).all(|w| w[0].relative_path < w[1].relative_path)
                };
                if strictly_sorted(observed) && strictly_sorted(expected) {
                    for (idx, (entry, old)) in observed.iter().zip(expected.iter()).enumerate() {
                        if idx.is_multiple_of(512) && cancel.load(Ordering::Relaxed) {
                            return Err("scan cancelled".into());
                        }
                        if entry.relative_path != old.relative_path {
                            let missing = expected
                                .binary_search_by(|candidate| {
                                    candidate.relative_path.cmp(&entry.relative_path)
                                })
                                .is_err();
                            let detail_path =
                                if missing { &entry.relative_path } else { &old.relative_path };
                            return Err(format!(
                                "Preview needs refreshing: folder contents changed at {detail_path}"
                            ));
                        }
                        if entry.is_dir != old.is_dir
                            || entry.size != old.size
                            || entry.modified_secs != old.modified_secs
                            || entry.modified_nanos != old.modified_nanos
                        {
                            return Err(format!(
                                "Preview needs refreshing: folder contents changed at {}",
                                entry.relative_path
                            ));
                        }
                    }
                    return Ok(());
                }
                let mut expected_map = HashMap::new();
                for entry in expected {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("scan cancelled".into());
                    }
                    expected_map.insert(entry.relative_path.as_str(), entry);
                }
                let expected = expected_map;
                for entry in observed {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("scan cancelled".into());
                    }
                    let Some(old) = expected.get(entry.relative_path.as_str()) else {
                        return Err(format!(
                            "Preview needs refreshing: folder contents changed at {}",
                            entry.relative_path
                        ));
                    };
                    if entry.is_dir != old.is_dir
                        || entry.size != old.size
                        || entry.modified_secs != old.modified_secs
                        || entry.modified_nanos != old.modified_nanos
                    {
                        return Err(format!(
                            "Preview needs refreshing: folder contents changed at {}",
                            entry.relative_path
                        ));
                    }
                }
                Ok(())
            };
            check_scope(&left.entries, &prepared.preconditions.left)?;
            check_scope(&right.entries, &prepared.preconditions.right)?;
            prepared
        }
    } else {
        let (plan, left, right) = crate::commands::preview::build_fresh_plan_observed(
            pair,
            baseline.baseline.as_ref(),
            cancel,
            &mut |side, count, path| {
                let msg = format_scan_progress_message(side, count);
                progress("scanning", 0, 0, (!path.is_empty()).then_some(path), Some(&msg));
            },
        )
        .map_err(|e| {
            if matches!(
                e.as_str(),
                "scan left failed: cancelled" | "scan right failed: cancelled" | "scan cancelled"
            ) {
                "scan cancelled".into()
            } else {
                e
            }
        })?;
        PreparedPlan {
            plan,
            preconditions: PlanPreconditions { left, right },
            root_keys: root_keys.clone(),
            baseline_generation: baseline.generation.clone(),
            baseline_revision: baseline.baseline.as_ref().map(|b| b.revision.clone()),
        }
    };
    let PreparedPlan { mut plan, preconditions, .. } = prepared;
    if !conflict_resolutions.is_empty() {
        apply_conflict_resolutions(&mut plan.actions, &conflict_resolutions);
    }

    if is_reviewed {
        // Old cached plans may still contain recursive directory deletions.
        for action in &plan.actions {
            if cancel.load(Ordering::Relaxed) {
                return finish_cancelled(db, pair, left_root, right_root, report, emit, 0, 0, None);
            }
            let candidate = match action {
                SyncAction::DeleteLeft { path } => Some((left_root, path.clone())),
                SyncAction::DeleteRight { path } => Some((right_root, path.clone())),
                _ => None,
            };
            if let Some((root, path)) = candidate {
                match fs::symlink_metadata(join_relative(root, &path)) {
                    Ok(metadata) if metadata.is_dir() || metadata.file_type().is_symlink() => {
                        return Err(format!("Preview needs refreshing: planned file changed to a directory or link at {path}"));
                    }
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(format!("Cannot inspect planned deletion: {error}"))
                    }
                    _ => {}
                }
            }
        }
    }

    if plan.requires_attention
        && matches!(pair.mode, crate::models::SyncMode::Echo | crate::models::SyncMode::Synchronize)
    {
        return Err(if is_reviewed {
            "Preview needs refreshing: content verification requires attention. Fix file access and preview again.".into()
        } else {
            "Sync cannot continue: content verification requires attention. Fix file access and try again.".into()
        });
    }

    let precondition_index = Some(PreconditionIndex::new_cancellable_with_actions(
        &preconditions,
        &plan.actions,
        cancel,
    )?);
    if is_reviewed {
        let mut initial_validation_budget = ValidationBudget {
            cancel: Some(cancel),
            verify_content_hash: false,
            verify_readable_only: true,
        };
        let total_actions = plan.actions.len() as u32;
        if let Some(index) = precondition_index.as_ref() {
            for (idx, action) in plan.actions.iter().enumerate() {
                if matches!(action, SyncAction::Skip { .. })
                    || preview_file_error(&plan, action).is_some()
                {
                    continue;
                }
                progress(
                    "scanning",
                    idx as u32 + 1,
                    total_actions,
                    Some(action_path(action)),
                    Some("Verifying planned files"),
                );
                match validate_action_precondition_in_phase(
                    action,
                    left_root,
                    right_root,
                    index,
                    PreconditionPhase::BeforeExecution,
                    &mut initial_validation_budget,
                ) {
                    Ok(()) => {}
                    Err(error) => {
                        if matches!(error, PreconditionError::Cancelled) {
                            return finish_cancelled(
                                db, pair, left_root, right_root, report, emit, 0, 0, None,
                            );
                        }
                        return Err(format!("Preview needs refreshing: {error}"));
                    }
                }
            }
        }
    }

    if plan.actions.iter().any(|action| matches!(action, SyncAction::Conflict { .. })) {
        return Err(
            "Cannot run sync: unresolved conflicts remain. Resolve every conflict and try again."
                .into(),
        );
    }

    let total =
        plan.actions.iter().filter(|a| !matches!(a, SyncAction::Skip { .. })).count() as u32;

    progress("running", 0, total, None, Some("Applying sync actions"));

    for action in &plan.actions {
        if cancel.load(Ordering::Relaxed) {
            flush_run_items(db, &mut run_items)?;
            return finish_cancelled(db, pair, left_root, right_root, report, emit, 0, total, None);
        }
        if let SyncAction::Skip { path, reason } = action {
            run_items.push(RunItem {
                id: Uuid::new_v4().to_string(),
                run_id: run_id.to_string(),
                path: path.clone(),
                action: "skip".into(),
                status: "skipped".into(),
                message: Some(reason.clone()),
                bytes: None,
            });
            if run_items.len() >= RUN_ITEM_BATCH_SIZE {
                flush_run_items(db, &mut run_items)?;
            }
        }
    }

    let mut stopped_on_error = false;
    let mut last_executed_path = None;
    let mut last_current = 0;
    let mut last_root_check = std::time::Instant::now();
    let mut failed_dir_renames_left: Vec<String> = Vec::new();
    let mut failed_dir_renames_right: Vec<String> = Vec::new();
    let mut action_validation_budget = ValidationBudget {
        cancel: Some(cancel),
        verify_content_hash: is_reviewed,
        verify_readable_only: false,
    };
    for (index, action) in
        plan.actions.iter().filter(|a| !matches!(a, SyncAction::Skip { .. })).enumerate()
    {
        if cancel.load(Ordering::Relaxed) {
            flush_run_items(db, &mut run_items)?;
            return finish_cancelled(
                db,
                pair,
                left_root,
                right_root,
                report,
                emit,
                index as u32,
                total,
                last_executed_path.map(str::to_owned),
            );
        }

        let is_high_risk_action = matches!(
            action,
            SyncAction::DeleteLeft { .. }
                | SyncAction::DeleteRight { .. }
                | SyncAction::RenameLeft { .. }
                | SyncAction::RenameRight { .. }
        );
        if index == 0
            || is_high_risk_action
            || index.is_multiple_of(256)
            || last_root_check.elapsed() >= std::time::Duration::from_millis(500)
        {
            match path_normalization::pair_root_keys(left_root, right_root) {
                Ok(current_keys) if current_keys == root_keys => {
                    last_root_check = std::time::Instant::now();
                }
                Ok(_) => {
                    flush_run_items(db, &mut run_items)?;
                    return Err(if is_reviewed {
                        "Preview needs refreshing: sync roots changed during execution".into()
                    } else {
                        "Sync roots changed during execution".into()
                    });
                }
                Err(e) => {
                    flush_run_items(db, &mut run_items)?;
                    return Err(if is_reviewed {
                        format!("Preview needs refreshing: {e}")
                    } else {
                        e
                    });
                }
            }
        }
        let current = index as u32 + 1;
        last_current = current;
        let path = action_path(action);
        progress("running", current, total, Some(path), None);

        let item_id = Uuid::new_v4().to_string();
        let kind = action_kind(action);
        last_executed_path = Some(path);
        let under_failed_dir_rename = {
            let under_prefix = |prefixes: &[String]| {
                prefixes.iter().any(|p| {
                    path.len() > p.len()
                        && path.starts_with(p.as_str())
                        && path.as_bytes()[p.len()] == b'/'
                })
            };
            match action {
                SyncAction::CopyRightToLeft { .. }
                | SyncAction::DeleteLeft { .. }
                | SyncAction::CreateDirLeft { .. }
                | SyncAction::RenameLeft { .. } => under_prefix(&failed_dir_renames_left),
                SyncAction::CopyLeftToRight { .. }
                | SyncAction::DeleteRight { .. }
                | SyncAction::CreateDirRight { .. }
                | SyncAction::RenameRight { .. } => under_prefix(&failed_dir_renames_right),
                _ => false,
            }
        };
        let result = if under_failed_dir_rename {
            Err("skipped because parent folder rename failed".into())
        } else if let Some(error) = preview_file_error(&plan, action) {
            Err(error.to_owned())
        } else {
            let precondition = precondition_index.as_ref().map_or(Ok(()), |index| {
                validate_action_precondition_in_phase(
                    action,
                    left_root,
                    right_root,
                    index,
                    PreconditionPhase::AtExecution,
                    &mut action_validation_budget,
                )
            });
            match precondition {
                Ok(()) => execute_action(
                    action,
                    left_root,
                    right_root,
                    verify_hashes,
                    use_recycle_bin,
                    cancel,
                ),
                Err(error) => {
                    if matches!(error, PreconditionError::Cancelled) {
                        flush_run_items(db, &mut run_items)?;
                        return finish_cancelled(
                            db,
                            pair,
                            left_root,
                            right_root,
                            report,
                            emit,
                            index as u32,
                            total,
                            last_executed_path.map(str::to_owned),
                        );
                    }
                    if is_reviewed {
                        flush_run_items(db, &mut run_items)?;
                        return Err(format!("Preview needs refreshing: {error}"));
                    }
                    Err(format_fresh_precondition_error(&error))
                }
            }
        };
        if result.is_err() {
            match action {
                SyncAction::RenameLeft { path: to, .. } => {
                    if precondition_index
                        .as_ref()
                        .and_then(|idx| idx.left.get(to.as_str()))
                        .is_some_and(|e| e.is_dir)
                    {
                        failed_dir_renames_left.push(to.clone());
                    }
                }
                SyncAction::RenameRight { path: to, .. } => {
                    if precondition_index
                        .as_ref()
                        .and_then(|idx| idx.right.get(to.as_str()))
                        .is_some_and(|e| e.is_dir)
                    {
                        failed_dir_renames_right.push(to.clone());
                    }
                }
                _ => {}
            }
        }

        match result {
            Ok(stats) => {
                report.files_copied += stats.copied;
                report.files_deleted += stats.deleted;
                report.bytes_transferred += stats.bytes;
                let item_message = match action {
                    SyncAction::RenameLeft { from, .. } | SyncAction::RenameRight { from, .. } => {
                        Some(format!("Renamed from {from}"))
                    }
                    _ => None,
                };
                let run_item = RunItem {
                    id: item_id,
                    run_id: run_id.to_string(),
                    path: path.to_string(),
                    action: kind.to_string(),
                    status: "completed".into(),
                    message: item_message,
                    bytes: if stats.bytes > 0 { Some(stats.bytes) } else { None },
                };
                run_items.push(run_item);
                #[cfg(test)]
                MAX_RUN_ITEM_BUFFER.fetch_max(run_items.len(), Ordering::Relaxed);
                if run_items.len() >= RUN_ITEM_BATCH_SIZE {
                    flush_run_items(db, &mut run_items)?;
                }
            }
            Err(e) => {
                if e == "copy verification cancelled" {
                    flush_run_items(db, &mut run_items)?;
                    return finish_cancelled(
                        db,
                        pair,
                        left_root,
                        right_root,
                        report,
                        emit,
                        index as u32,
                        total,
                        last_executed_path.map(str::to_owned),
                    );
                }
                let msg = e.to_string();
                push_report_error(&mut report.errors, format!("{path}: {msg}"));
                let is_conflict = matches!(action, SyncAction::Conflict { .. });
                let run_item = RunItem {
                    id: item_id,
                    run_id: run_id.to_string(),
                    path: path.to_string(),
                    action: kind.to_string(),
                    status: if is_conflict { "skipped".into() } else { "failed".into() },
                    message: Some(msg),
                    bytes: None,
                };
                run_items.push(run_item);
                #[cfg(test)]
                MAX_RUN_ITEM_BUFFER.fetch_max(run_items.len(), Ordering::Relaxed);
                if run_items.len() >= RUN_ITEM_BATCH_SIZE {
                    flush_run_items(db, &mut run_items)?;
                }
                if !is_conflict && stop_on_error {
                    stopped_on_error = true;
                    break;
                }
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        flush_run_items(db, &mut run_items)?;
        return finish_cancelled(
            db,
            pair,
            left_root,
            right_root,
            report,
            emit,
            last_current,
            total,
            last_executed_path.map(str::to_owned),
        );
    }

    flush_run_items(db, &mut run_items)?;

    let can_advance_snapshot = report.errors.is_empty()
        && !plan.actions.iter().any(|action| matches!(action, SyncAction::Skip { .. }));
    let mut verified_entries = None;
    if can_advance_snapshot {
        progress("scanning", total, total, None, Some("Capturing snapshot"));
        let snapshot_result =
            save_post_run_snapshot(db, pair, left_root, right_root, &root_keys, cancel);
        if cancel.load(Ordering::Relaxed) {
            return finish_cancelled(
                db,
                pair,
                left_root,
                right_root,
                report,
                emit,
                last_current,
                total,
                last_executed_path.map(str::to_owned),
            );
        }
        verified_entries = snapshot_result?;
    }

    let mut terminal = report.clone();
    terminal.status = if stopped_on_error {
        RunStatus::Failed
    } else if report.errors.is_empty() {
        RunStatus::Completed
    } else {
        RunStatus::CompletedWithErrors
    };
    terminal.finished_at = Some(now_millis());
    if cancel.load(Ordering::Relaxed) {
        return finish_cancelled(
            db,
            pair,
            left_root,
            right_root,
            report,
            emit,
            last_current,
            total,
            last_executed_path.map(str::to_owned),
        );
    }
    if let (Some(entries), Some(generation)) =
        (verified_entries.as_deref(), baseline.generation.as_deref())
    {
        if path_normalization::pair_root_keys(left_root, right_root)? != root_keys {
            return Err("Post-run roots changed; baseline retained".into());
        }
        if !db
            .save_sync_baseline_and_run(
                pair,
                &root_keys,
                generation,
                baseline.baseline.as_ref().map(|b| b.revision.as_str()),
                entries,
                &terminal,
            )
            .map_err(|e| e.to_string())?
        {
            return Err("Post-run baseline changed; baseline retained".into());
        }
    } else {
        with_db(db, |db| db.save_run(&terminal).map_err(|e| e.to_string()))?;
    }
    *report = terminal;
    let final_path = last_executed_path.map(str::to_owned);

    emit(ProgressEvent::Owned(SyncProgress {
        run_id: run_id.to_string(),
        pair_id: pair.id.clone(),
        phase: match report.status {
            RunStatus::Completed => "completed",
            RunStatus::CompletedWithErrors => "completedWithErrors",
            _ => "failed",
        }
        .into(),
        current: last_current,
        total,
        path: final_path,
        message: None,
        report: Some(report.clone()),
    }));

    Ok(report.clone())
}

fn preview_file_error<'a>(plan: &'a SyncPlan, action: &SyncAction) -> Option<&'a str> {
    let errors = &plan.preview_file_errors;
    if errors.is_empty() {
        return None;
    }
    let path = action_path(action);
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

fn expected_renames_match(plan_actions: &[SyncAction], reconciled: &[CaseRename]) -> bool {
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
fn validate_plan_preconditions(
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
enum PreconditionPhase {
    BeforeExecution,
    AtExecution,
}

struct PreconditionIndex<'a> {
    left: HashMap<Cow<'a, str>, &'a FileEntry>,
    right: HashMap<Cow<'a, str>, &'a FileEntry>,
    left_ordered: Vec<(Cow<'a, str>, &'a FileEntry)>,
    right_ordered: Vec<(Cow<'a, str>, &'a FileEntry)>,
    left_renames: Vec<(String, String)>,
    right_renames: Vec<(String, String)>,
}

struct ValidationBudget<'a> {
    cancel: Option<&'a AtomicBool>,
    verify_content_hash: bool,
    verify_readable_only: bool,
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

fn has_ancestor_in(prefixes: &HashSet<&str>, path: &str) -> bool {
    let mut current = path;
    while let Some((parent, _)) = current.rsplit_once('/') {
        if prefixes.contains(parent) {
            return true;
        }
        current = parent;
    }
    false
}

impl<'a> PreconditionIndex<'a> {
    #[cfg(test)]
    fn new(preconditions: &'a PlanPreconditions) -> Self {
        Self::new_with_actions(preconditions, &[])
    }

    #[cfg(test)]
    fn new_with_actions(preconditions: &'a PlanPreconditions, actions: &[SyncAction]) -> Self {
        Self::new_cancellable_with_actions(preconditions, actions, &AtomicBool::new(false)).unwrap()
    }

    #[cfg(test)]
    fn new_cancellable(
        preconditions: &'a PlanPreconditions,
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        Self::new_cancellable_with_actions(preconditions, &[], cancel)
    }

    fn new_cancellable_with_actions(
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
            let path = action_path(action);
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
                let under_delete =
                    !delete_paths.is_empty() && has_ancestor_in(delete_paths, projected.as_ref());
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
enum PreconditionFailureKind {
    Changed,
    Disappeared,
    ContentChanged,
    Symlink,
}

#[derive(Debug, thiserror::Error)]
enum PreconditionError {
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

    fn file_access_at(path: &str, detail: impl ToString) -> Self {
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

fn format_fresh_precondition_error(error: &PreconditionError) -> String {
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
fn validate_action_precondition(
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

fn validate_action_precondition_in_phase(
    action: &SyncAction,
    left_root: &Path,
    right_root: &Path,
    index: &PreconditionIndex<'_>,
    phase: PreconditionPhase,
    budget: &mut ValidationBudget<'_>,
) -> Result<(), PreconditionError> {
    budget.check_cancel()?;
    let path = action_path(action);
    match action {
        SyncAction::CopyLeftToRight { .. } => {
            let left_expected = index.left.get(path).copied();
            let left_disk =
                disk_path_for_validation(path, left_expected, &index.left_renames, phase, None);
            validate_precondition_at_disk_path(
                left_root,
                left_expected,
                &left_disk,
                path,
                "source",
                budget,
            )?;
            let right_expected = index.right.get(path).copied();
            let right_disk =
                disk_path_for_validation(path, right_expected, &index.right_renames, phase, None);
            validate_precondition_at_disk_path(
                right_root,
                right_expected,
                &right_disk,
                path,
                "target",
                budget,
            )?;
        }
        SyncAction::CopyRightToLeft { .. } => {
            let right_expected = index.right.get(path).copied();
            let right_disk =
                disk_path_for_validation(path, right_expected, &index.right_renames, phase, None);
            validate_precondition_at_disk_path(
                right_root,
                right_expected,
                &right_disk,
                path,
                "source",
                budget,
            )?;
            let left_expected = index.left.get(path).copied();
            let left_disk =
                disk_path_for_validation(path, left_expected, &index.left_renames, phase, None);
            validate_precondition_at_disk_path(
                left_root,
                left_expected,
                &left_disk,
                path,
                "target",
                budget,
            )?;
        }
        SyncAction::DeleteLeft { .. } => {
            let expected = index.left.get(path).copied();
            let left_disk =
                disk_path_for_validation(path, expected, &index.left_renames, phase, None);
            validate_precondition_at_disk_path(
                left_root,
                expected,
                &left_disk,
                path,
                "delete target",
                budget,
            )?;
            let opposite = index.right.get(path).copied();
            let right_disk =
                disk_path_for_validation(path, opposite, &index.right_renames, phase, None);
            validate_precondition_at_disk_path(
                right_root,
                opposite,
                &right_disk,
                path,
                "opposite side",
                budget,
            )?;
            if expected.is_some_and(|entry| entry.is_dir) {
                validate_subtree(
                    left_root,
                    &index.left_ordered,
                    &index.left_renames,
                    phase,
                    path,
                    "delete target",
                    budget,
                )?;
            }
        }
        SyncAction::DeleteRight { .. } => {
            let expected = index.right.get(path).copied();
            let right_disk =
                disk_path_for_validation(path, expected, &index.right_renames, phase, None);
            validate_precondition_at_disk_path(
                right_root,
                expected,
                &right_disk,
                path,
                "delete target",
                budget,
            )?;
            let opposite = index.left.get(path).copied();
            let left_disk =
                disk_path_for_validation(path, opposite, &index.left_renames, phase, None);
            validate_precondition_at_disk_path(
                left_root,
                opposite,
                &left_disk,
                path,
                "opposite side",
                budget,
            )?;
            if expected.is_some_and(|entry| entry.is_dir) {
                validate_subtree(
                    right_root,
                    &index.right_ordered,
                    &index.right_renames,
                    phase,
                    path,
                    "delete target",
                    budget,
                )?;
            }
        }
        SyncAction::CreateDirLeft { .. } => {
            let left_disk = disk_path_for_validation(path, None, &index.left_renames, phase, None);
            validate_precondition_at_disk_path(
                left_root,
                None,
                &left_disk,
                path,
                "directory target",
                budget,
            )?;
        }
        SyncAction::CreateDirRight { .. } => {
            let right_disk =
                disk_path_for_validation(path, None, &index.right_renames, phase, None);
            validate_precondition_at_disk_path(
                right_root,
                None,
                &right_disk,
                path,
                "directory target",
                budget,
            )?;
        }
        SyncAction::RenameLeft { from, path } => {
            let expected = index.left.get(path.as_str()).copied();
            let left_disk = disk_path_for_validation(
                path,
                expected,
                &index.left_renames,
                phase,
                Some(from.as_str()),
            );
            validate_precondition_at_disk_path(
                left_root,
                expected,
                &left_disk,
                path,
                "rename source",
                budget,
            )?;
        }
        SyncAction::RenameRight { from, path } => {
            let expected = index.right.get(path.as_str()).copied();
            let right_disk = disk_path_for_validation(
                path,
                expected,
                &index.right_renames,
                phase,
                Some(from.as_str()),
            );
            validate_precondition_at_disk_path(
                right_root,
                expected,
                &right_disk,
                path,
                "rename source",
                budget,
            )?;
        }
        SyncAction::Conflict { .. } => {
            let left_expected = index.left.get(path).copied();
            let left_disk =
                disk_path_for_validation(path, left_expected, &index.left_renames, phase, None);
            validate_precondition_at_disk_path(
                left_root,
                left_expected,
                &left_disk,
                path,
                "conflict source",
                budget,
            )?;
            let right_expected = index.right.get(path).copied();
            let right_disk =
                disk_path_for_validation(path, right_expected, &index.right_renames, phase, None);
            validate_precondition_at_disk_path(
                right_root,
                right_expected,
                &right_disk,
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
fn validate_precondition(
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

struct ActionStats {
    copied: u32,
    deleted: u32,
    bytes: u64,
}

fn execute_action(
    action: &SyncAction,
    left_root: &Path,
    right_root: &Path,
    verify_hashes: bool,
    use_recycle_bin: bool,
    cancel: &AtomicBool,
) -> Result<ActionStats, String> {
    match action {
        SyncAction::CreateDirLeft { path } => {
            create_directory(&join_relative(left_root, path)).map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 0, bytes: 0 })
        }
        SyncAction::CreateDirRight { path } => {
            create_directory(&join_relative(right_root, path)).map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 0, bytes: 0 })
        }
        SyncAction::RenameLeft { from, path } => {
            rename_case_only(&join_relative(left_root, from), &join_relative(left_root, path))
                .map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 0, bytes: 0 })
        }
        SyncAction::RenameRight { from, path } => {
            rename_case_only(&join_relative(right_root, from), &join_relative(right_root, path))
                .map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 0, bytes: 0 })
        }
        SyncAction::CopyLeftToRight { path } => {
            let src = join_relative(left_root, path);
            let dest = join_relative(right_root, path);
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
        SyncAction::CopyRightToLeft { path } => {
            let src = join_relative(right_root, path);
            let dest = join_relative(left_root, path);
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
        SyncAction::DeleteLeft { path } => {
            delete_path(&join_relative(left_root, path), use_recycle_bin)
                .map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 1, bytes: 0 })
        }
        SyncAction::DeleteRight { path } => {
            delete_path(&join_relative(right_root, path), use_recycle_bin)
                .map_err(|e| e.to_string())?;
            Ok(ActionStats { copied: 0, deleted: 1, bytes: 0 })
        }
        SyncAction::Conflict { path, .. } => {
            Err(format!("unresolved conflict at {path} (resolve in a future story)"))
        }
        SyncAction::Skip { path, reason } => Err(format!("skipped {path}: {reason}")),
    }
}

fn action_path(action: &SyncAction) -> &str {
    action.path()
}

fn finish_failed<F>(
    db: &dyn DatabaseHandle,
    report: &mut RunReport,
    emit: &mut F,
    error: &str,
) -> Result<(), String>
where
    F: FnMut(ProgressEvent<'_>),
{
    if !report.errors.iter().any(|e| e == error) {
        // Always record fatal run errors even if per-item errors reached MAX_REPORT_ERRORS.
        report.errors.push(error.to_string());
    }
    report.status = RunStatus::Failed;
    report.finished_at = Some(now_millis());
    with_db(db, |db| db.save_run(report).map_err(|e| e.to_string()))?;
    emit(ProgressEvent::Owned(SyncProgress {
        run_id: report.run_id.clone(),
        pair_id: report.pair_id.clone(),
        phase: "failed".into(),
        current: 0,
        total: 0,
        path: None,
        message: Some(error.to_string()),
        report: Some(report.clone()),
    }));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn finish_cancelled<F>(
    db: &dyn DatabaseHandle,
    _pair: &FolderPair,
    _left_root: &Path,
    _right_root: &Path,
    report: &mut RunReport,
    emit: &mut F,
    current: u32,
    total: u32,
    path: Option<String>,
) -> Result<RunReport, String>
where
    F: FnMut(ProgressEvent<'_>),
{
    report.status = RunStatus::Cancelled;
    report.finished_at = Some(now_millis());
    with_db(db, |db| db.save_run(report).map_err(|e| e.to_string()))?;
    emit(ProgressEvent::Owned(SyncProgress {
        run_id: report.run_id.clone(),
        pair_id: report.pair_id.clone(),
        phase: "cancelled".into(),
        current,
        total,
        path,
        message: Some("Run cancelled".into()),
        report: Some(report.clone()),
    }));
    Ok(report.clone())
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
