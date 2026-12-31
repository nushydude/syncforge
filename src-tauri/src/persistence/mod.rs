mod baselines;
mod duplicates;
mod pairs;
mod runs;
mod schema;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::duplicates::{self as dup, DuplicateScanJob};
use crate::models::{FileEntry, FolderPair, RunItem, RunReport, RunStatus, SyncBaselineView};

#[cfg(test)]
use crate::models::{ConflictPolicy, SyncMode};
pub use pairs::new_pair_id;
#[cfg(test)]
use uuid::Uuid;

#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
thread_local! {
    static RUN_ITEM_BATCH_INSERTS: Cell<usize> = const { Cell::new(0) };
    static FAIL_NEXT_RUN_ITEM_BATCH: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub fn reset_run_item_batch_counter() {
    RUN_ITEM_BATCH_INSERTS.with(|count| count.set(0));
}

#[cfg(test)]
pub fn run_item_batch_insert_count() -> usize {
    RUN_ITEM_BATCH_INSERTS.with(Cell::get)
}

#[cfg(test)]
pub fn fail_next_run_item_batch() {
    FAIL_NEXT_RUN_ITEM_BATCH.with(|fail| fail.set(true));
}

#[derive(Debug, thiserror::Error)]
pub enum PersistenceError {
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("pair not found: {0}")]
    PairNotFound(String),
}

pub type Result<T> = std::result::Result<T, PersistenceError>;

/// Maximum terminal run reports retained per folder pair.
const RUN_RETAIN_PER_PAIR: i64 = 200;
/// Soft global cap on retained `run_items` rows across historical runs.
/// Running runs and the newest terminal run per pair are always preserved.
const RUN_ITEMS_RETAIN_MAX: i64 = 500_000;
/// Maximum terminal duplicate scans retained in the primary database.
const DUPLICATE_SCAN_RETAIN_COUNT: i64 = 3;
/// Maximum persistent read-only SQLite connections pooled by `DatabaseManager`.
const MAX_READ_POOL: usize = 2;
/// Schema version stored in `PRAGMA user_version` to skip redundant startup DDL.
const SCHEMA_VERSION: i64 = 2;
/// Largest database file size (256 MiB) eligible for automatic one-time `VACUUM`
/// when upgrading `auto_vacuum` from `NONE` to `INCREMENTAL` on startup.
const AUTO_VACUUM_MIGRATION_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Default page budget per incremental reclamation pass (8,192 × 4 KiB = 32 MiB).
const RECLAIM_PAGE_BUDGET: usize = 8_192;
/// Larger page budget used during startup migration and idle reclamation (64 MiB).
const IDLE_RECLAIM_PAGE_BUDGET: usize = 16_384;

/// Default cap for history list queries (newest runs first).
const HISTORY_RUNS_LIMIT: i64 = 100;
pub const RUN_ITEMS_PAGE_MAX: usize = 200;

pub struct Database {
    conn: Connection,
}

/// Database access facade used by the application. Writes share one short-lived
/// serialized connection, while reads reuse a bounded pool of read-only WAL connections.
pub struct DatabaseManager {
    path: PathBuf,
    writer: Mutex<Database>,
    readers: Mutex<Vec<Connection>>,
}

/// Small compatibility surface for synchronous engine code and unit tests.
/// Implementations must keep filesystem work and JSON processing outside their
/// own database critical section where possible.
pub trait DatabaseHandle {
    fn load_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
    ) -> Result<SyncBaselineView>;
    fn save_sync_baseline_and_run(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
        report: &RunReport,
    ) -> Result<bool>;
    fn save_run(&self, report: &RunReport) -> Result<()>;
    fn insert_run_items(&self, items: &[RunItem]) -> Result<()>;
}

type RawBaselineRow = (String, Option<String>, Option<String>);

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Self::open_connection(path)?;
        let db = Self { conn };
        db.migrate(path)?;
        Ok(db)
    }

    fn open_connection(path: &Path) -> Result<Connection> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = WAL;
             PRAGMA journal_size_limit = 67108864;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -4000;
             PRAGMA mmap_size = 8388608;",
        )?;
        Ok(conn)
    }

    fn open_reader_connection(path: &Path) -> Result<Connection> {
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -2000;
             PRAGMA mmap_size = 0;",
        )?;
        Ok(conn)
    }

    fn immediate_tx(&self) -> Result<rusqlite::Transaction<'_>> {
        rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(Into::into)
    }
}

impl std::convert::From<std::io::Error> for PersistenceError {
    fn from(value: std::io::Error) -> Self {
        PersistenceError::Database(rusqlite::Error::ToSqlConversionFailure(Box::new(value)))
    }
}

impl DatabaseManager {
    pub fn open(path: &Path) -> Result<Self> {
        let path = path.to_path_buf();
        let writer = Database::open(&path)?;
        Ok(Self { path, writer: Mutex::new(writer), readers: Mutex::new(Vec::new()) })
    }

    fn read<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Database) -> Result<T>,
    {
        let conn = {
            let mut pool = self.readers.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            pool.pop()
        };
        let conn = match conn {
            Some(c) => c,
            None => Database::open_reader_connection(&self.path)?,
        };
        let db = Database { conn };
        let result = f(&db);
        if db.conn.is_autocommit() {
            if let Ok(mut pool) = self.readers.lock() {
                if pool.len() < MAX_READ_POOL {
                    pool.push(db.conn);
                }
            }
        }
        result
    }

    pub fn release_idle_memory(&self) {
        if let Ok(mut pool) = self.readers.lock() {
            pool.clear();
        }
        if let Ok(db) = self.writer.lock() {
            Database::reclaim_sqlite_pages(&db.conn, IDLE_RECLAIM_PAGE_BUDGET, true);
        }
    }

    fn write<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Database) -> Result<T>,
    {
        let db = self.writer.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
        f(&db)
    }

    pub fn list_pairs(&self) -> Result<Vec<FolderPair>> {
        self.read(Database::list_pairs)
    }
    pub fn last_synced_at_by_pair(&self) -> Result<HashMap<String, i64>> {
        self.read(Database::last_synced_at_by_pair)
    }
    pub fn save_pair(&self, pair: &FolderPair) -> Result<FolderPair> {
        self.write(|db| db.save_pair(pair))
    }
    pub fn delete_pair(&self, id: &str) -> Result<()> {
        self.write(|db| db.delete_pair(id))
    }
    pub fn get_pair(&self, id: &str) -> Result<Option<FolderPair>> {
        self.read(|db| db.get_pair(id))
    }
    pub fn save_duplicate_scan(&self, job: &DuplicateScanJob) -> Result<()> {
        let result_json = job.result.as_ref().map(serde_json::to_string).transpose()?;
        self.write(|db| db.save_duplicate_scan_json(job, result_json.as_deref())).map(|_| ())
    }
    pub fn save_duplicate_terminal(
        &self,
        job: &DuplicateScanJob,
    ) -> Result<dup::DuplicateJobSnapshot> {
        let sequence = self.write(|db| db.save_duplicate_scan_json(job, None))?;
        let summary =
            job.result.as_ref().map(|r| dup::DuplicateResultSummary::from_result(&job.id, r));
        Ok(dup::DuplicateJobSnapshot { job: job.compact_copy(sequence), summary })
    }
    pub fn latest_duplicate_snapshot(&self) -> Result<Option<dup::DuplicateJobSnapshot>> {
        let Some(id) = self.read(Database::latest_duplicate_id)? else {
            return Ok(None);
        };
        if self.read(|db| db.needs_duplicate_index(&id))? {
            self.write(|db| db.ensure_duplicate_index(&id))?;
        }
        self.read(|db| db.duplicate_snapshot(&id))
    }
    pub fn duplicate_snapshot(&self, id: &str) -> Result<Option<dup::DuplicateJobSnapshot>> {
        if self.read(|db| db.needs_duplicate_index(id))? {
            self.write(|db| db.ensure_duplicate_index(id))?;
        }
        self.read(|db| db.duplicate_snapshot(id))
    }
    pub fn interrupt_abandoned_duplicate(&self, id: &str, attempt: u64) -> Result<()> {
        self.write(|db| db.interrupt_abandoned_duplicate(id, attempt))
    }
    pub fn request_duplicate_cancel(&self, id: &str, attempt: u64) -> Result<bool> {
        self.write(|db| db.request_duplicate_cancel(id, attempt))
    }
    pub fn ensure_duplicate_index(&self, id: &str) -> Result<Option<String>> {
        self.write(|db| db.ensure_duplicate_index(id))
    }
    pub fn duplicate_groups_page(
        &self,
        id: &str,
        revision: &str,
        cursor: usize,
        limit: usize,
    ) -> Result<dup::DuplicateGroupsPage> {
        self.read(|db| db.duplicate_groups_page(id, revision, cursor, limit))
    }
    pub fn duplicate_member_by_id(
        &self,
        id: &str,
        revision: &str,
        item: &str,
    ) -> Result<Option<(String, dup::DuplicateFile)>> {
        self.read(|db| db.duplicate_member_by_id(id, revision, item))
    }
    pub fn duplicate_members_page(
        &self,
        id: &str,
        revision: &str,
        group: &str,
        cursor: usize,
        limit: usize,
    ) -> Result<dup::DuplicateMembersPage> {
        self.read(|db| db.duplicate_members_page(id, revision, group, cursor, limit))
    }
    pub fn get_duplicate_scan(&self, id: &str) -> Result<Option<DuplicateScanJob>> {
        self.read(|db| db.get_duplicate_scan(id))
    }
    pub fn mark_duplicate_scans_interrupted(&self) -> Result<()> {
        self.write(Database::mark_duplicate_scans_interrupted)
    }
    pub fn mark_sync_runs_interrupted(&self) -> Result<()> {
        self.write(Database::mark_sync_runs_interrupted)
    }
    pub fn list_runs(&self, pair_id: Option<&str>) -> Result<Vec<RunReport>> {
        let json = self.read(|db| db.list_run_json(pair_id))?;
        json.into_iter().map(|value| serde_json::from_str(&value).map_err(Into::into)).collect()
    }
    pub fn list_runs_hiding_unchanged(&self, pair_id: Option<&str>) -> Result<Vec<RunReport>> {
        self.read(|db| db.list_run_json_filtered(pair_id))
    }
    pub fn get_run_detail_snapshot(
        &self,
        run_id: &str,
        cursor: usize,
        limit: usize,
        action_filter: Option<&str>,
    ) -> Result<Option<(RunReport, Vec<RunItem>, bool)>> {
        self.read(|db| {
            db.conn.execute_batch("BEGIN DEFERRED")?;
            let result = (|| -> Result<Option<(RunReport, Vec<RunItem>, bool)>> {
                let Some(json) = db.get_run_json(run_id)? else {
                    return Ok(None);
                };
                let report: RunReport = serde_json::from_str(&json)?;
                let (items, has_more) =
                    db.list_run_items_page_filtered(run_id, cursor, limit, action_filter)?;
                Ok(Some((report, items, has_more)))
            })();
            if db.conn.execute_batch("COMMIT").is_err() {
                let _ = db.conn.execute_batch("ROLLBACK");
            }
            result
        })
    }
    pub fn get_run(&self, run_id: &str) -> Result<Option<RunReport>> {
        self.read(|db| db.get_run_json(run_id))?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }
    pub fn latest_run(&self) -> Result<Option<RunReport>> {
        self.read(Database::latest_run_json)?
            .map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }
    /// Visit one immutable report in browse order without materializing its rows.
    /// The dedicated read-only connection keeps a single SQLite snapshot and index cursor
    /// and explicitly ends its transaction on exit so WAL checkpoints are not blocked.
    pub fn visit_run_items(
        &self,
        expected: &RunReport,
        mut visit: impl FnMut(RunItem) -> std::result::Result<(), String>,
    ) -> std::result::Result<(), String> {
        let conn = Database::open_reader_connection(&self.path).map_err(|e| e.to_string())?;
        conn.execute_batch("BEGIN DEFERRED").map_err(|e| e.to_string())?;
        let outcome = (|| -> std::result::Result<(), String> {
            let summary: Option<String> = conn
                .query_row(
                    "SELECT summary_json FROM runs WHERE id = ?1",
                    params![expected.run_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let actual: RunReport =
                serde_json::from_str(summary.as_deref().ok_or("Run no longer exists")?)
                    .map_err(|e| e.to_string())?;
            if actual != *expected || actual.status == RunStatus::Running {
                return Err(
                    "Run changed while preparing export; try again after it finishes".into()
                );
            }
            let mut stmt = conn
                .prepare(
                    "SELECT id, run_id, path, action, status, message, bytes
                 FROM run_items INDEXED BY idx_run_items_run_path WHERE run_id = ?1
                 ORDER BY path COLLATE NOCASE, id",
                )
                .map_err(|e| e.to_string())?;
            let mut rows = stmt.query(params![expected.run_id]).map_err(|e| e.to_string())?;
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                let item = Database::row_to_run_item(row).map_err(|e| e.to_string())?;
                visit(item)?;
            }
            Ok(())
        })();
        if conn.execute_batch("COMMIT").is_err() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        outcome
    }
}

impl DatabaseHandle for Database {
    fn load_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
    ) -> Result<SyncBaselineView> {
        Database::load_sync_baseline(self, pair, root_keys)
    }
    fn save_sync_baseline_and_run(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
        report: &RunReport,
    ) -> Result<bool> {
        Database::save_sync_baseline_and_run(
            self,
            pair,
            root_keys,
            expected_generation,
            expected_revision,
            entries,
            report,
        )
    }
    fn save_run(&self, report: &RunReport) -> Result<()> {
        Database::save_run(self, report)
    }
    fn insert_run_items(&self, items: &[RunItem]) -> Result<()> {
        Database::insert_run_items(self, items)
    }
}

impl DatabaseHandle for DatabaseManager {
    fn load_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
    ) -> Result<SyncBaselineView> {
        let roots = serde_json::to_string(root_keys)?;
        if let Some((generation, revision, entries)) =
            self.read(|db| db.try_read_sync_baseline_raw(pair, &roots))?
        {
            return Database::decode_sync_baseline(generation, revision, entries);
        }
        match self.write(|db| db.load_sync_baseline_raw(pair, &roots))? {
            Some((generation, revision, entries)) => {
                Database::decode_sync_baseline(generation, revision, entries)
            }
            None => Ok(SyncBaselineView { generation: None, baseline: None }),
        }
    }
    fn save_sync_baseline_and_run(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
        report: &RunReport,
    ) -> Result<bool> {
        let roots = serde_json::to_string(root_keys)?;
        let json = serde_json::to_string(entries)?;
        let summary_json = serde_json::to_string(report)?;
        self.write(|db| {
            db.save_sync_baseline_and_run_json(
                pair,
                &roots,
                expected_generation,
                expected_revision,
                &json,
                report,
                &summary_json,
            )
        })
    }
    fn save_run(&self, report: &RunReport) -> Result<()> {
        let summary_json = serde_json::to_string(report)?;
        self.write(|db| db.save_run_json(report, &summary_json))
    }
    fn insert_run_items(&self, items: &[RunItem]) -> Result<()> {
        self.write(|db| db.insert_run_items(items))
    }
}

#[cfg(test)]
impl DatabaseHandle for Mutex<Database> {
    fn load_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
    ) -> Result<SyncBaselineView> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.load_sync_baseline(pair, root_keys)
    }
    fn save_sync_baseline_and_run(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
        report: &RunReport,
    ) -> Result<bool> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.save_sync_baseline_and_run(
            pair,
            root_keys,
            expected_generation,
            expected_revision,
            entries,
            report,
        )
    }
    fn save_run(&self, report: &RunReport) -> Result<()> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.save_run(report)
    }
    fn insert_run_items(&self, items: &[RunItem]) -> Result<()> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.insert_run_items(items)
    }
}

#[cfg(test)]
#[path = "../persistence_tests.rs"]
mod tests;
