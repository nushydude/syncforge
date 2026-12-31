use std::ffi::{OsStr, OsString};
use std::fs;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

use rusqlite::Connection;

use super::models::{EntryRow, ScanSnapshot, ScanStatus, SnifferError};

pub(super) struct SnifferDb {
    pub(super) path: PathBuf,
    pub(super) conn: Mutex<Option<Connection>>,
}

pub(super) struct SnifferDbGuard<'a>(MutexGuard<'a, Option<Connection>>);

impl Deref for SnifferDbGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("sniffer db connection initialized by lock")
    }
}

impl DerefMut for SnifferDbGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.as_mut().expect("sniffer db connection initialized by lock")
    }
}

pub(super) fn configure_sniffer_connection(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA journal_size_limit=67108864;
         PRAGMA synchronous=NORMAL;
         PRAGMA temp_store=MEMORY;
         PRAGMA foreign_keys=ON;
         PRAGMA cache_size=-2000;
         PRAGMA busy_timeout=5000;",
    )
}

impl SnifferDb {
    pub(super) fn new(path: PathBuf, conn: Option<Connection>) -> Self {
        Self { path, conn: Mutex::new(conn) }
    }

    pub(super) fn lock(&self) -> Result<SnifferDbGuard<'_>, String> {
        let mut guard = self.conn.lock().map_err(|e| e.to_string())?;
        if guard.is_none() {
            let conn = Connection::open(&self.path).map_err(|e| e.to_string())?;
            configure_sniffer_connection(&conn).map_err(|e| e.to_string())?;
            *guard = Some(conn);
        }
        Ok(SnifferDbGuard(guard))
    }

    pub(super) fn close_if_open(&self) {
        if let Ok(mut guard) = self.conn.lock() {
            if let Some(conn) = guard.take() {
                let _ = conn.execute_batch("PRAGMA shrink_memory;");
            }
        }
    }

    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.conn.lock().map(|guard| guard.is_some()).unwrap_or(false)
    }

    pub(super) fn clear_poison(&self) {
        self.conn.clear_poison();
    }
}

pub(super) struct IndexRollback<'a>(pub(super) &'a SnifferDb);
impl Drop for IndexRollback<'_> {
    fn drop(&mut self) {
        let guard = self.0.conn.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(db) = guard.as_ref() {
            if !db.is_autocommit() {
                let _ = db.execute_batch("ROLLBACK");
            }
        }
        drop(guard);
        self.0.clear_poison();
    }
}

pub(super) fn sql_error(operation: &str, error: impl std::fmt::Display) -> SnifferError {
    SnifferError::new("internal", operation, true, error.to_string())
}

pub(super) fn path_key_upper_bound(prefix: &str) -> String {
    let mut upper = prefix.to_string();
    if upper.ends_with('/') {
        upper.pop();
        upper.push('0');
    } else {
        upper.push('\u{10FFFF}');
    }
    upper
}

#[cfg(windows)]
pub(super) fn os_bytes(value: &OsStr) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().flat_map(u16::to_le_bytes).collect()
}
#[cfg(windows)]
pub(super) fn bytes_os(value: &[u8]) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(
        &value.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect::<Vec<_>>(),
    )
}
#[cfg(unix)]
pub(super) fn os_bytes(value: &OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    value.as_bytes().to_vec()
}
#[cfg(unix)]
pub(super) fn bytes_os(value: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(value.to_vec())
}
pub(super) fn path_bytes(path: &Path) -> Vec<u8> {
    os_bytes(path.as_os_str())
}
pub(super) fn bytes_path(value: &[u8]) -> PathBuf {
    PathBuf::from(bytes_os(value))
}
pub(super) fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
pub(super) fn modified_ms(metadata: &fs::Metadata) -> Option<i64> {
    metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as i64)
}

pub(super) fn status_text(s: &ScanStatus) -> &'static str {
    match s {
        ScanStatus::Queued => "queued",
        ScanStatus::Scanning => "scanning",
        ScanStatus::Cancelling => "cancelling",
        ScanStatus::Completed => "completed",
        ScanStatus::Cancelled => "cancelled",
        ScanStatus::Failed => "failed",
    }
}
pub(super) fn row_snapshot(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScanSnapshot> {
    let status: String = r.get(4)?;
    Ok(ScanSnapshot {
        id: r.get(0)?,
        generation_id: r.get(1)?,
        root: r.get(2)?,
        root_node_id: r.get::<_, Option<i64>>(3)?.map(|v| v.to_string()),
        status: match status.as_str() {
            "queued" => ScanStatus::Queued,
            "scanning" => ScanStatus::Scanning,
            "cancelling" => ScanStatus::Cancelling,
            "completed" => ScanStatus::Completed,
            "cancelled" => ScanStatus::Cancelled,
            _ => ScanStatus::Failed,
        },
        revision: r.get::<_, i64>(5)? as u64,
        files_visited: r.get::<_, i64>(6)?.to_string(),
        folders_visited: r.get::<_, i64>(7)?.to_string(),
        logical_bytes: r.get::<_, i64>(8)?.to_string(),
        issue_count: r.get::<_, i64>(9)?.to_string(),
        coverage_complete: r.get(10)?,
        stale: r.get(11)?,
        current_directory: r.get(12)?,
        started_at: r.get(13)?,
        finished_at: r.get(14)?,
        error: r
            .get::<_, Option<String>>(15)?
            .map(|m| SnifferError::new("failed", "scan", true, m)),
        refreshed_directory_id: None,
    })
}
pub(super) fn encode_cursor(scan: &str, revision: u64, signature: &str, offset: usize) -> String {
    serde_json::to_string(&(scan, revision, signature, offset)).unwrap_or_default()
}
pub(super) fn decode_cursor(
    cursor: Option<&str>,
    scan: &str,
    revision: u64,
    signature: &str,
) -> Result<usize, SnifferError> {
    let Some(c) = cursor else { return Ok(0) };
    let (cs, cr, cq, o): (String, u64, String, usize) = serde_json::from_str(c)
        .map_err(|_| SnifferError::new("staleCursor", "query", true, "Invalid result cursor."))?;
    if cs != scan || cr != revision || cq != signature {
        return Err(SnifferError::new(
            "staleCursor",
            "query",
            true,
            "Results changed. Refresh this page.",
        ));
    }
    Ok(o)
}

pub(super) fn row_to_entry(
    row: &rusqlite::Row<'_>,
    root_prefix: Option<&str>,
) -> rusqlite::Result<EntryRow> {
    let path: String = row.get(3)?;
    let relative_path = match root_prefix {
        Some(root) => {
            path.strip_prefix(root).unwrap_or(&path).trim_start_matches(['\\', '/']).to_string()
        }
        None => String::new(),
    };
    Ok(EntryRow {
        node_id: row.get::<_, i64>(0)?.to_string(),
        parent_id: row.get::<_, Option<i64>>(1)?.map(|value| value.to_string()),
        name: row.get(2)?,
        relative_path,
        full_path: path,
        kind: row.get(4)?,
        logical_size: row.get::<_, i64>(5)?.max(0).to_string(),
        files: Some(row.get::<_, i64>(6)?.max(0).to_string()),
        folders: Some(row.get::<_, i64>(7)?.max(0).to_string()),
        modified_at: row.get(8)?,
        status: row.get(9)?,
    })
}
