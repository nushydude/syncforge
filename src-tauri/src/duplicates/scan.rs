use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use jwalk::WalkDir;

use crate::hashing;

use super::reviewed::{is_cloud_placeholder, is_link};
use super::{
    DuplicateFile, DuplicateGroup, DuplicateMatchMode, DuplicateScanPhase, DuplicateScanResult,
};

const MAX_WARNINGS: usize = 50;

#[derive(Debug, Clone)]
pub(crate) struct CandidateFile {
    pub(crate) relative_path: String,
    pub(crate) size: u64,
    pub(crate) fingerprint: Option<String>,
}

fn candidate_name(relative_path: &str) -> &str {
    relative_path.rsplit('/').next().unwrap_or(relative_path)
}

pub(super) fn candidate_abs_path(root: &Path, relative_path: &str) -> PathBuf {
    crate::engine::join_relative(root, relative_path)
}

// Older results without native identity remain visible and require a fresh scan
// before a handoff.
#[cfg(windows)]
pub(super) fn identity(path: &Path) -> std::io::Result<String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    windows_file_id(&file)
}

#[cfg(windows)]
fn windows_file_id(file: &std::fs::File) -> std::io::Result<String> {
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
        // Preserve the full identifier on volumes that provide 128-bit file IDs.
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
#[cfg(unix)]
pub(super) fn identity(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path)?;
    Ok(format!("{}:{}", m.dev(), m.ino()))
}
#[cfg(windows)]
pub(super) fn fingerprint(path: &Path) -> std::io::Result<String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut basic = FILE_BASIC_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&mut basic as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(format!(
        "{}:{}:{}:{}",
        windows_file_id(&file)?,
        meta.len(),
        basic.LastWriteTime,
        basic.ChangeTime
    ))
}
#[cfg(unix)]
pub(super) fn fingerprint(path: &Path) -> std::io::Result<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(format!(
        "{}:{}:{}:{}:{}:{}:{}",
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    ))
}

fn warning(warnings: &mut Vec<String>, path: &Path, reason: impl std::fmt::Display) {
    if warnings.len() < MAX_WARNINGS {
        warnings.push(format!("{}: {reason}", path.display()));
    }
}

fn relative_path(path: &Path, root: &Path) -> Option<String> {
    path.strip_prefix(root).ok().map(|relative| {
        relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    })
}

enum CandidateBucket {
    Single(String, u64),
    Multiple(Vec<CandidateFile>),
}

fn make_candidate(relative_path: String, size: u64) -> CandidateFile {
    CandidateFile { relative_path, size, fingerprint: None }
}

fn collect_files(
    root: &Path,
    mode: DuplicateMatchMode,
    cancel: &AtomicBool,
    on_file: &mut dyn FnMut(&CandidateFile, u64),
) -> Result<(Vec<CandidateFile>, u32, u32, Vec<String>), String> {
    let mut buckets: HashMap<GroupKey, CandidateBucket> = HashMap::new();
    let mut scanned_files = 0u32;
    let mut skipped_files = 0;
    let mut warnings = Vec::new();

    let walk_threads = std::thread::available_parallelism().map(|n| n.get().min(2)).unwrap_or(2);
    for entry in WalkDir::new(root)
        .follow_links(false)
        .parallelism(jwalk::Parallelism::RayonNewPool(walk_threads))
        .into_iter()
    {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                skipped_files += 1;
                warning(&mut warnings, root, error);
                continue;
            }
        };

        let path = entry.path();
        if path == root {
            continue;
        }

        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                skipped_files += 1;
                warning(&mut warnings, &path, error);
                continue;
            }
        };

        if !metadata.is_file() || is_link(&metadata) || is_cloud_placeholder(&metadata) {
            continue;
        }

        let size = metadata.len();
        let Some(key) = (match mode {
            DuplicateMatchMode::Filename => {
                path.file_name().map(|name| GroupKey::Name(name.to_string_lossy().to_lowercase()))
            }
            DuplicateMatchMode::Size | DuplicateMatchMode::Hash => Some(GroupKey::Size(size)),
        }) else {
            skipped_files += 1;
            warning(&mut warnings, &path, "could not determine filename");
            continue;
        };

        let Some(rel_path) = relative_path(&path, root) else {
            skipped_files += 1;
            warning(&mut warnings, &path, "could not determine relative path");
            continue;
        };
        if path.file_name().is_none() || rel_path.is_empty() {
            skipped_files += 1;
            warning(&mut warnings, &path, "could not determine filename");
            continue;
        }

        scanned_files = scanned_files.saturating_add(1);
        match buckets.entry(key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                let progress_file =
                    CandidateFile { relative_path: String::new(), size, fingerprint: None };
                on_file(&progress_file, u64::from(scanned_files));
                slot.insert(CandidateBucket::Single(rel_path, size));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                let bucket = slot.get_mut();
                match bucket {
                    CandidateBucket::Single(_, _) => {
                        let second = make_candidate(rel_path, size);
                        on_file(&second, u64::from(scanned_files));
                        let old = std::mem::replace(bucket, CandidateBucket::Multiple(Vec::new()));
                        if let CandidateBucket::Single(first_rel, first_size) = old {
                            *bucket = CandidateBucket::Multiple(vec![
                                make_candidate(first_rel, first_size),
                                second,
                            ]);
                        }
                    }
                    CandidateBucket::Multiple(vec) => {
                        let candidate = make_candidate(rel_path, size);
                        on_file(&candidate, u64::from(scanned_files));
                        vec.push(candidate);
                    }
                }
            }
        }
    }

    let mut files = Vec::new();
    for bucket in buckets.into_values() {
        if let CandidateBucket::Multiple(group) = bucket {
            files.extend(group);
        }
    }
    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok((files, scanned_files, skipped_files, warnings))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum GroupKey {
    Name(String),
    Size(u64),
}

impl GroupKey {
    fn into_string(self) -> String {
        match self {
            Self::Name(name) => name,
            Self::Size(size) => size.to_string(),
        }
    }
}

fn group_key(file: &CandidateFile, mode: DuplicateMatchMode) -> GroupKey {
    match mode {
        DuplicateMatchMode::Filename => {
            GroupKey::Name(candidate_name(&file.relative_path).to_lowercase())
        }
        DuplicateMatchMode::Size | DuplicateMatchMode::Hash => GroupKey::Size(file.size),
    }
}

pub(super) fn physical_file_identity(fp: &str) -> Option<&str> {
    // Strip the fixed trailing metadata fields (`:len:mtime:ctime` on Windows,
    // `:len:mtime:mtime_nsec:ctime:ctime_nsec` on Unix) so both 1-colon (`vol:id`)
    // and legacy 2-colon (`vol:high:low`) file IDs preserve the full file identifier.
    #[cfg(windows)]
    const TRAILING_FIELDS: usize = 3;
    #[cfg(not(windows))]
    const TRAILING_FIELDS: usize = 5;

    let mut cut = fp.len();
    for _ in 0..TRAILING_FIELDS {
        cut = fp[..cut].rfind(':')?;
    }
    if cut == 0 || !fp[..cut].contains(':') {
        return None;
    }
    let identity = &fp[..cut];
    // Guard against FAT/older SMB drivers that return an all-zero file ID for every file.
    let (_, file_id_part) = identity.split_once(':')?;
    let all_zero_id = file_id_part == "0"
        || file_id_part == "0:0"
        || file_id_part == "0000000000000000"
        || (file_id_part.starts_with('[')
            && file_id_part.ends_with(']')
            && file_id_part[1..file_id_part.len() - 1]
                .split(',')
                .all(|b| b.trim() == "00" || b.trim() == "0"));
    if all_zero_id {
        return None;
    }
    Some(identity)
}

fn deduplicate_hardlinks<'a>(
    root: &Path,
    candidates: Vec<&'a CandidateFile>,
    cancel: &AtomicBool,
) -> Vec<(&'a CandidateFile, Option<String>)> {
    let mut seen_inodes = std::collections::HashSet::new();
    let mut unique = Vec::with_capacity(candidates.len());
    for file in candidates {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let fp = file
            .fingerprint
            .clone()
            .or_else(|| fingerprint(&candidate_abs_path(root, &file.relative_path)).ok());
        if let Some(ref value) = fp {
            if let Some(inode) = physical_file_identity(value) {
                if !seen_inodes.insert(inode.to_string()) {
                    continue;
                }
            }
        }
        unique.push((file, fp));
    }
    unique
}

fn to_duplicate_file(
    root: &Path,
    file: &CandidateFile,
    observed_fingerprint: Option<String>,
    hash: Option<String>,
) -> DuplicateFile {
    let fp = observed_fingerprint
        .or_else(|| file.fingerprint.clone())
        .or_else(|| fingerprint(&candidate_abs_path(root, &file.relative_path)).ok());
    DuplicateFile {
        id: Some(uuid::Uuid::new_v4().to_string()),
        fingerprint: fp,
        relative_path: file.relative_path.clone(),
        name: candidate_name(&file.relative_path).to_string(),
        size: file.size,
        hash,
    }
}

fn make_group(
    root: &Path,
    key: String,
    files: Vec<(&CandidateFile, Option<String>)>,
    hash: Option<String>,
) -> DuplicateGroup {
    let files: Vec<DuplicateFile> = files
        .into_iter()
        .map(|(file, fp)| to_duplicate_file(root, file, fp, hash.clone()))
        .collect();
    let potential_savings_bytes = files.iter().skip(1).map(|file| file.size).sum();

    DuplicateGroup {
        id: Some(uuid::Uuid::new_v4().to_string()),
        key,
        files,
        potential_savings_bytes,
    }
}

const HASH_PROGRESS_STRIDE: u64 = 4 * 1024 * 1024;
const PARTIAL_HASH_THRESHOLD: u64 = 32 * 1024;

fn build_groups(
    root: &Path,
    files: &[CandidateFile],
    mode: DuplicateMatchMode,
    warnings: &mut Vec<String>,
    cancel: &AtomicBool,
    on_hash_progress: &mut dyn FnMut(&CandidateFile, u64, u64, bool),
) -> (Vec<DuplicateGroup>, u32) {
    let mut candidates: HashMap<GroupKey, Vec<&CandidateFile>> = HashMap::new();
    for file in files {
        candidates.entry(group_key(file, mode)).or_default().push(file);
    }

    let mut hashed_files = 0;
    let mut groups = Vec::new();

    for (key, bucket) in candidates {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if bucket.len() < 2 {
            continue;
        }

        let unique = deduplicate_hardlinks(root, bucket, cancel);
        if unique.len() < 2 {
            continue;
        }

        if mode == DuplicateMatchMode::Hash {
            // Short-circuit 0-byte files: all empty files share the empty BLAKE3 digest.
            if unique[0].0.size == 0 {
                let empty_hash = blake3::hash(&[]).to_hex().to_string();
                let mut empty_group = Vec::with_capacity(unique.len());
                for (file, fp) in unique {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    hashed_files += 1;
                    on_hash_progress(file, 0, 0, true);
                    empty_group.push((file, fp));
                }
                if empty_group.len() >= 2 {
                    groups.push(make_group(
                        root,
                        empty_hash.clone(),
                        empty_group,
                        Some(empty_hash),
                    ));
                }
                continue;
            }
            let needs_partial = unique[0].0.size > PARTIAL_HASH_THRESHOLD;
            let partial_buckets: Vec<Vec<(&CandidateFile, Option<String>)>> = if needs_partial {
                let mut by_partial: HashMap<String, Vec<(&CandidateFile, Option<String>)>> =
                    HashMap::new();
                for (file, fp) in unique {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    on_hash_progress(file, 0, file.size, false);
                    let abs_path = candidate_abs_path(root, &file.relative_path);
                    match hashing::hash_file_partial(&abs_path, file.size, || {
                        !cancel.load(Ordering::Relaxed)
                    }) {
                        Ok(partial) => by_partial.entry(partial).or_default().push((file, fp)),
                        Err(error) => warning(warnings, &abs_path, error),
                    }
                }
                let mut survivors = Vec::new();
                for bucket in by_partial.into_values() {
                    if bucket.len() >= 2 {
                        survivors.push(bucket);
                    } else if let Some((pruned_file, _)) = bucket.first() {
                        // Advance UI progress and result count for candidates pruned by partial
                        // hash so large same-size unique sets do not stall at 0% and live
                        // progress matches the final DuplicateScanResult.hashed_files total.
                        hashed_files += 1;
                        on_hash_progress(pruned_file, pruned_file.size, pruned_file.size, true);
                    }
                }
                survivors
            } else {
                vec![unique]
            };

            let mut by_hash: HashMap<String, Vec<(&CandidateFile, Option<String>)>> =
                HashMap::new();
            for sub_bucket in partial_buckets {
                for (file, fp) in sub_bucket {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut file_bytes = 0;
                    let mut last_reported = 0;
                    let abs_path = candidate_abs_path(root, &file.relative_path);
                    match hashing::hash_file_with_progress(&abs_path, |processed, total| {
                        file_bytes = processed;
                        if processed == 0
                            || processed.saturating_sub(last_reported) >= HASH_PROGRESS_STRIDE
                        {
                            last_reported = processed;
                            on_hash_progress(file, processed, total, false);
                        }
                        !cancel.load(Ordering::Relaxed)
                    }) {
                        Ok(hash) => {
                            hashed_files += 1;
                            on_hash_progress(file, file_bytes, file.size, true);
                            by_hash.entry(hash).or_default().push((file, fp));
                        }
                        Err(error) => warning(warnings, &abs_path, error),
                    }
                }
            }

            for (hash, hash_files) in by_hash {
                if hash_files.len() >= 2 {
                    groups.push(make_group(root, hash.clone(), hash_files, Some(hash)));
                }
            }
        } else {
            groups.push(make_group(root, key.into_string(), unique, None));
        }
    }

    groups.sort_by(|a, b| a.files[0].relative_path.cmp(&b.files[0].relative_path));
    (groups, hashed_files)
}

#[cfg(test)]
pub fn find_duplicates(
    root: &Path,
    mode: DuplicateMatchMode,
) -> Result<DuplicateScanResult, String> {
    let cancel = AtomicBool::new(false);
    find_duplicates_with_progress(
        root,
        mode,
        &cancel,
        &mut |_, _| {},
        &mut |_, _, _, _| {},
        &mut |_, _, _, _| {},
    )
}

pub(crate) fn find_duplicates_with_progress(
    root: &Path,
    mode: DuplicateMatchMode,
    cancel: &AtomicBool,
    on_file: &mut dyn FnMut(&CandidateFile, u64),
    on_phase: &mut dyn FnMut(DuplicateScanPhase, Option<u64>, Option<u64>, Option<u64>),
    on_hash_progress: &mut dyn FnMut(&CandidateFile, u64, u64, bool),
) -> Result<DuplicateScanResult, String> {
    let root = root.canonicalize().map_err(|error| format!("could not open folder: {error}"))?;
    if !root.is_dir() {
        return Err(format!("not a folder: {}", root.display()));
    }

    let root_identity = identity(&root).map_err(|e| format!("could not identify folder: {e}"))?;
    let (files, scanned_files, skipped_files, mut warnings) =
        collect_files(&root, mode, cancel, on_file)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let (hash_total_files, hash_total_bytes) = if mode == DuplicateMatchMode::Hash {
        let candidate_files = files.len() as u64;
        let candidate_bytes: u64 = files.iter().map(|f| f.size).sum();
        (Some(candidate_files), Some(candidate_bytes))
    } else {
        (None, None)
    };
    if mode == DuplicateMatchMode::Hash {
        on_phase(
            DuplicateScanPhase::Hashing,
            Some(u64::from(scanned_files)),
            hash_total_files,
            hash_total_bytes,
        );
    } else {
        on_phase(DuplicateScanPhase::Finalizing, Some(u64::from(scanned_files)), None, None);
    }
    let (groups, hashed_files) =
        build_groups(&root, &files, mode, &mut warnings, cancel, on_hash_progress);
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let potential_savings_bytes = groups.iter().map(|group| group.potential_savings_bytes).sum();

    if identity(&root).ok().as_deref() != Some(root_identity.as_str()) {
        return Err("Folder changed during scan. Scan again.".into());
    }
    Ok(DuplicateScanResult {
        revision: Some(uuid::Uuid::new_v4().to_string()),
        root_identity: Some(root_identity),
        root: root.display().to_string(),
        mode,
        scanned_files,
        hashed_files,
        skipped_files,
        potential_savings_bytes,
        groups,
        warnings,
    })
}
