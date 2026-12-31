use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const HASH_BUFFER_BYTES: usize = 256 * 1024;
const PARTIAL_HASH_WINDOW: u64 = 16 * 1024;

thread_local! {
    static HASH_SCRATCH: std::cell::RefCell<Vec<u8>> =
        std::cell::RefCell::new(vec![0u8; HASH_BUFFER_BYTES]);
}

#[cfg(test)]
thread_local! {
    static HASH_INVOCATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub fn hash_invocation_count() -> usize {
    HASH_INVOCATIONS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub fn reset_hash_invocations() {
    HASH_INVOCATIONS.with(|count| count.set(0));
}

/// Returns a lowercase hex BLAKE3 digest of the file at `path`.
pub fn hash_file(path: &Path) -> io::Result<String> {
    let mut noop = |_: u64, _: u64| true;
    hash_file_with_progress(path, &mut noop)
}

/// Opens a regular file without following symbolic links or Windows name-surrogate reparse points.
fn open_regular_file_no_follow(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::other("refusing to hash symbolic link"));
        }
        // Reject Windows name-surrogate reparse points (symlinks/junctions) while
        // permitting cloud placeholder files (e.g. OneDrive / Google Drive).
        if meta.file_attributes() & 0x400 != 0 && crate::scanner::is_reparse_link(path, &meta) {
            return Err(io::Error::other("refusing to hash reparse point link"));
        }
        if !meta.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        Ok(file)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let link_meta = std::fs::symlink_metadata(path)?;
        if link_meta.file_type().is_symlink() || !link_meta.is_file() {
            return Err(io::Error::other("refusing to hash non-regular file or symlink"));
        }
        let file = File::open(path)?;
        let meta = file.metadata()?;
        if meta.file_type().is_symlink()
            || !meta.is_file()
            || meta.dev() != link_meta.dev()
            || meta.ino() != link_meta.ino()
        {
            return Err(io::Error::other("refusing to hash changed or symlinked file"));
        }
        Ok(file)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(io::Error::other("refusing to hash non-regular file or symlink"));
        }
        File::open(path)
    }
}

pub fn hash_file_with_progress(
    path: &Path,
    mut on_progress: impl FnMut(u64, u64) -> bool,
) -> io::Result<String> {
    #[cfg(test)]
    HASH_INVOCATIONS.with(|count| count.set(count.get() + 1));
    if !on_progress(0, 0) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let mut file = open_regular_file_no_follow(path)?;
    let mut hasher = blake3::Hasher::new();
    let total = file.metadata()?.len();
    let mut processed = 0;
    let mut hash_with_buf = |buffer: &mut [u8]| -> io::Result<String> {
        loop {
            let read = file.read(buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            processed += read as u64;
            if !on_progress(processed, total) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        Ok(hasher.finalize().to_hex().to_string())
    };
    HASH_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut buf) => hash_with_buf(&mut buf),
        Err(_) => {
            let mut fallback = vec![0u8; HASH_BUFFER_BYTES];
            hash_with_buf(&mut fallback)
        }
    })
}

/// Fast partial BLAKE3 digest (first 16 KiB + last 16 KiB) used to prune
/// same-size duplicate candidates before committing to a full-file hash.
pub fn hash_file_partial(
    path: &Path,
    _expected_size: u64,
    mut on_progress: impl FnMut() -> bool,
) -> io::Result<String> {
    if !on_progress() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let mut file = open_regular_file_no_follow(path)?;
    let size = file.metadata()?.len();
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; PARTIAL_HASH_WINDOW as usize];
    if size <= PARTIAL_HASH_WINDOW * 2 {
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            if !on_progress() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        return Ok(hasher.finalize().to_hex().to_string());
    }

    let mut remaining = PARTIAL_HASH_WINDOW as usize;
    while remaining > 0 {
        let read = file.read(&mut buffer[..remaining])?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        remaining -= read;
    }
    if !on_progress() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    file.seek(SeekFrom::Start(size - PARTIAL_HASH_WINDOW))?;
    let mut tail_remaining = PARTIAL_HASH_WINDOW as usize;
    while tail_remaining > 0 {
        let read = file.read(&mut buffer[..tail_remaining])?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        tail_remaining -= read;
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Returns a lowercase hex BLAKE3 digest of `data` (used in unit tests).
#[cfg(test)]
pub fn hash_bytes(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn hash_bytes_is_deterministic() {
        let a = hash_bytes(b"hello");
        let b = hash_bytes(b"hello");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn hash_file_matches_hash_bytes() {
        let mut file = NamedTempFile::new().expect("temp file");
        file.write_all(b"syncforge").expect("write");
        file.flush().expect("flush");
        let path = file.path();
        assert_eq!(hash_file(path).expect("hash file"), hash_bytes(b"syncforge"));
    }
    #[test]
    fn hash_cancels_before_open_and_between_chunks() {
        let missing = Path::new("missing-cancellation-test-file");
        assert_eq!(
            hash_file_with_progress(missing, |_, _| false).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(&vec![7; 128 * 1024]).unwrap();
        let mut calls = 0;
        let result = hash_file_with_progress(file.path(), |_, _| {
            calls += 1;
            calls < 2
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(calls, 2);
    }
}
