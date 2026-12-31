use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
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

use crate::duplicates::{self, DuplicateScanJob};
use crate::models::{
    ConflictPolicy, FileEntry, FolderPair, RunItem, RunReport, RunStatus, Snapshot, SyncBaseline,
    SyncBaselineView, SyncMode,
};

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

/// Maximum snapshot rows retained per folder pair (newest by `captured_at`).
#[allow(dead_code)]
const SNAPSHOT_RETAIN_COUNT: usize = 3;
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
    #[allow(dead_code)] // Retained for legacy baseline callers and tests.
    fn save_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
    ) -> Result<bool>;
    fn save_sync_baseline_and_run(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
        report: &RunReport,
    ) -> Result<bool>;
    #[allow(dead_code)] // Retained for legacy history consumers.
    fn latest_snapshot(&self, pair_id: &str) -> Result<Option<Snapshot>>;
    #[allow(dead_code)] // Retained for legacy snapshot tests.
    fn save_snapshot(&self, snapshot: &Snapshot) -> Result<()>;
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

    /// Reclaim free pages outside any open transaction, then checkpoint WAL.
    /// Routine post-run paths pass `truncate = false` (`PASSIVE`) so they never block
    /// on concurrent export readers; idle/startup reclamation passes `truncate = true` (`TRUNCATE`).
    fn reclaim_sqlite_pages(conn: &Connection, max_pages: usize, truncate: bool) {
        if !conn.is_autocommit() {
            return;
        }
        let freelist: i64 =
            conn.query_row("PRAGMA freelist_count", [], |row| row.get(0)).unwrap_or(0);
        if freelist > 0 && max_pages > 0 {
            if let Ok(mut stmt) = conn.prepare("PRAGMA incremental_vacuum") {
                if let Ok(mut rows) = stmt.query([]) {
                    for _ in 0..max_pages {
                        match rows.next() {
                            Ok(Some(_)) => {}
                            _ => break,
                        }
                    }
                }
            }
        }
        let checkpoint = if truncate {
            "PRAGMA wal_checkpoint(TRUNCATE); PRAGMA shrink_memory;"
        } else {
            "PRAGMA wal_checkpoint(PASSIVE); PRAGMA shrink_memory;"
        };
        let _ = conn.execute_batch(checkpoint);
    }

    fn migrate(&self, path: &Path) -> Result<()> {
        let current_version: i64 =
            self.conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if current_version >= SCHEMA_VERSION {
            return Ok(());
        }

        if current_version < 1 {
            let initialized: bool = self
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'pairs'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| count > 0)
                .unwrap_or(false);

            if !initialized {
                self.conn.execute_batch(
                    r"
                    CREATE TABLE IF NOT EXISTS pairs (
                        id TEXT PRIMARY KEY NOT NULL,
                        name TEXT NOT NULL,
                        left_path TEXT NOT NULL,
                        right_path TEXT NOT NULL,
                        mode TEXT NOT NULL,
                        filters_json TEXT NOT NULL,
                        conflict_policy TEXT NOT NULL,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        continue_on_error INTEGER NOT NULL DEFAULT 1,
                        watch_enabled INTEGER NOT NULL DEFAULT 0,
                        schedule_enabled INTEGER NOT NULL DEFAULT 0,
                        schedule_cron TEXT,
                        created_at INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL
                    );

                    CREATE TABLE IF NOT EXISTS snapshots (
                        id TEXT PRIMARY KEY NOT NULL,
                        pair_id TEXT NOT NULL,
                        captured_at INTEGER NOT NULL,
                        entries_json TEXT NOT NULL,
                        FOREIGN KEY (pair_id) REFERENCES pairs(id) ON DELETE CASCADE
                    );

                    CREATE TABLE IF NOT EXISTS runs (
                        id TEXT PRIMARY KEY NOT NULL,
                        pair_id TEXT NOT NULL,
                        started_at INTEGER NOT NULL,
                        finished_at INTEGER,
                        status TEXT NOT NULL,
                        summary_json TEXT NOT NULL,
                        FOREIGN KEY (pair_id) REFERENCES pairs(id) ON DELETE CASCADE
                    );

                    CREATE TABLE IF NOT EXISTS run_items (
                        id TEXT PRIMARY KEY NOT NULL,
                        run_id TEXT NOT NULL,
                        path TEXT NOT NULL,
                        action TEXT NOT NULL,
                        status TEXT NOT NULL,
                        message TEXT,
                        bytes INTEGER,
                        FOREIGN KEY (run_id) REFERENCES runs(id) ON DELETE CASCADE
                    );

                    CREATE INDEX IF NOT EXISTS idx_snapshots_pair_id ON snapshots(pair_id);
                    CREATE INDEX IF NOT EXISTS idx_snapshots_pair_captured
                        ON snapshots(pair_id, captured_at DESC);
                    CREATE INDEX IF NOT EXISTS idx_runs_pair_id ON runs(pair_id);
                    CREATE INDEX IF NOT EXISTS idx_runs_started_at ON runs(started_at DESC);
                    CREATE INDEX IF NOT EXISTS idx_runs_pair_started
                        ON runs(pair_id, started_at DESC);
                    CREATE INDEX IF NOT EXISTS idx_run_items_run_id ON run_items(run_id);
                    CREATE INDEX IF NOT EXISTS idx_run_items_run_path
                        ON run_items(run_id, path COLLATE NOCASE, id);
                    ",
                )?;
            }

            self.conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_snapshots_pair_captured
                     ON snapshots(pair_id, captured_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_runs_started_at ON runs(started_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_runs_pair_started
                     ON runs(pair_id, started_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_run_items_run_path
                     ON run_items(run_id, path COLLATE NOCASE, id);
                 CREATE INDEX IF NOT EXISTS idx_run_items_run_action_path
                     ON run_items(run_id, action, path COLLATE NOCASE, id);",
            )?;

            self.conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS sync_baselines (
                pair_id TEXT PRIMARY KEY NOT NULL REFERENCES pairs(id) ON DELETE CASCADE,
                generation TEXT NOT NULL, root_keys_json TEXT, revision TEXT, entries_json TEXT
            );",
            )?;
            self.migrate_watch_enabled()?;
            self.migrate_schedule_fields()?;
            self.migrate_continue_on_error()?;
            self.migrate_duplicate_scans()?;
        }

        if current_version < 2 {
            self.migrate_v2_storage_hygiene(path)?;
        }

        Ok(())
    }

    fn delete_in_batches(&self, sql: &str) -> Result<()> {
        let mut batches = 0usize;
        loop {
            let deleted = self.conn.execute(sql, [])?;
            if deleted == 0 {
                break;
            }
            batches += 1;
            if batches.is_multiple_of(4) {
                let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            }
        }
        Ok(())
    }

    fn prune_excess_run_items_chunked(&self, max_items: i64) -> Result<bool> {
        let total: i64 = self.conn.query_row("SELECT COUNT(*) FROM run_items", [], |r| r.get(0))?;
        if total <= max_items {
            return Ok(false);
        }
        let candidates: Vec<(String, i64)> = {
            let mut stmt = self.conn.prepare(
                "SELECT r.id, COUNT(i.id) AS item_count
                 FROM runs r
                 JOIN run_items i ON i.run_id = r.id
                 WHERE r.status <> 'running'
                   AND r.id NOT IN (
                       SELECT id FROM (
                           SELECT id, ROW_NUMBER() OVER (PARTITION BY pair_id ORDER BY started_at DESC) AS rn
                           FROM runs
                           WHERE status <> 'running'
                       ) WHERE rn = 1
                   )
                 GROUP BY r.id
                 ORDER BY r.started_at ASC",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut remaining = total;
        let mut pruned = false;
        let mut runs_pruned = 0usize;
        let mut del_stmt = self.conn.prepare_cached("DELETE FROM run_items WHERE run_id = ?1")?;
        for (run_id, count) in candidates {
            if remaining <= max_items {
                break;
            }
            let removed = del_stmt.execute(params![run_id])?;
            if removed > 0 {
                pruned = true;
                runs_pruned += 1;
                remaining = remaining.saturating_sub(count);
                if runs_pruned.is_multiple_of(10) {
                    let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
                }
            }
        }
        Ok(pruned)
    }

    fn migrate_v2_storage_hygiene(&self, path: &Path) -> Result<()> {
        // Run bulk cleanups in bounded, resumable commits so multi-GiB legacy DBs
        // never hold a giant WAL transaction or lose progress if interrupted.
        self.delete_in_batches(
            "DELETE FROM snapshots WHERE rowid IN (SELECT rowid FROM snapshots LIMIT 5000)",
        )?;
        self.delete_in_batches(
            "DELETE FROM duplicate_member_index WHERE rowid IN (
                SELECT rowid FROM duplicate_member_index
                WHERE job_id NOT IN (SELECT id FROM duplicate_scans)
                LIMIT 5000
             )",
        )?;
        self.delete_in_batches(
            "DELETE FROM duplicate_group_index WHERE rowid IN (
                SELECT rowid FROM duplicate_group_index
                WHERE job_id NOT IN (SELECT id FROM duplicate_scans)
                LIMIT 5000
             )",
        )?;
        self.delete_in_batches(
            "DELETE FROM duplicate_result_index WHERE rowid IN (
                SELECT rowid FROM duplicate_result_index
                WHERE job_id NOT IN (SELECT id FROM duplicate_scans)
                LIMIT 5000
             )",
        )?;

        let active_revisions: Vec<(String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, summary_json FROM duplicate_scans WHERE summary_json IS NOT NULL",
            )?;
            let rows =
                stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
            let mut list = Vec::new();
            for row in rows {
                let (id, summary_json) = row?;
                if let Ok(summary) =
                    serde_json::from_str::<duplicates::DuplicateResultSummary>(&summary_json)
                {
                    list.push((id, summary.revision));
                }
            }
            list
        };
        for (job_id, revision) in &active_revisions {
            let tx = rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            tx.execute(
                "DELETE FROM duplicate_member_index WHERE job_id = ?1 AND revision <> ?2",
                params![job_id, revision],
            )?;
            tx.execute(
                "DELETE FROM duplicate_group_index WHERE job_id = ?1 AND revision <> ?2",
                params![job_id, revision],
            )?;
            tx.execute(
                "DELETE FROM duplicate_result_index WHERE job_id = ?1 AND revision <> ?2",
                params![job_id, revision],
            )?;
            tx.commit()?;
        }
        {
            let tx = rusqlite::Transaction::new_unchecked(
                &self.conn,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            tx.execute(
                "UPDATE duplicate_scans SET result_json = NULL WHERE summary_json IS NOT NULL AND result_json IS NOT NULL",
                [],
            )?;
            Self::prune_duplicate_scans(&tx)?;
            tx.commit()?;
        }
        self.prune_excess_run_items_chunked(RUN_ITEMS_RETAIN_MAX)?;

        // Convert small/medium pre-0.16.2 databases from auto_vacuum=NONE to INCREMENTAL
        // *before* advancing user_version=2 so transient VACUUM failures (e.g. low disk)
        // retry cleanly on the next startup while the already-empty deletes stay instant.
        // Databases > 256 MiB intentionally skip startup VACUUM and reclaim via WAL truncation.
        let auto_vacuum: i64 =
            self.conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0)).unwrap_or(0);
        if auto_vacuum != 2 {
            let db_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(u64::MAX);
            if db_bytes <= AUTO_VACUUM_MIGRATION_MAX_BYTES {
                if let Err(err) =
                    self.conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")
                {
                    eprintln!(
                        "SyncForge: deferring v2 auto_vacuum conversion after VACUUM error: {err}"
                    );
                    Self::reclaim_sqlite_pages(&self.conn, IDLE_RECLAIM_PAGE_BUDGET, true);
                    return Ok(());
                }
            }
        }

        self.conn.execute_batch("PRAGMA user_version = 2;")?;
        Self::reclaim_sqlite_pages(&self.conn, IDLE_RECLAIM_PAGE_BUDGET, true);
        Ok(())
    }

    fn migrate_watch_enabled(&self) -> Result<()> {
        let has_column: bool = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('pairs') WHERE name = 'watch_enabled'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .unwrap_or(false);

        if !has_column {
            self.conn.execute(
                "ALTER TABLE pairs ADD COLUMN watch_enabled INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        Ok(())
    }

    fn migrate_schedule_fields(&self) -> Result<()> {
        let has_enabled: bool = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('pairs') WHERE name = 'schedule_enabled'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .unwrap_or(false);

        if !has_enabled {
            self.conn.execute(
                "ALTER TABLE pairs ADD COLUMN schedule_enabled INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        let has_cron: bool = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('pairs') WHERE name = 'schedule_cron'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count > 0)
            .unwrap_or(false);

        if !has_cron {
            self.conn.execute("ALTER TABLE pairs ADD COLUMN schedule_cron TEXT", [])?;
        }

        Ok(())
    }

    fn migrate_continue_on_error(&self) -> Result<()> {
        let transaction = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let has_column: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pairs') WHERE name = 'continue_on_error')",
            [],
            |row| row.get(0),
        )?;
        if !has_column {
            transaction.execute(
                "ALTER TABLE pairs ADD COLUMN continue_on_error INTEGER NOT NULL DEFAULT 1",
                [],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    fn migrate_duplicate_scans(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS duplicate_scans (
                id TEXT PRIMARY KEY NOT NULL,
                root TEXT NOT NULL,
                mode TEXT NOT NULL,
                status TEXT NOT NULL,
                phase TEXT,
                files_found INTEGER NOT NULL DEFAULT 0,
                total_files INTEGER,
                hashed_files INTEGER NOT NULL DEFAULT 0,
                hash_total INTEGER,
                bytes_processed INTEGER NOT NULL DEFAULT 0,
                bytes_total INTEGER,
                current_path TEXT,
                cancel_requested INTEGER NOT NULL DEFAULT 0,
                result_json TEXT,
                error TEXT,
                started_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_duplicate_scans_updated_at
                ON duplicate_scans(updated_at DESC);
            CREATE TABLE IF NOT EXISTS duplicate_result_index (
                job_id TEXT NOT NULL, revision TEXT NOT NULL,
                PRIMARY KEY(job_id, revision)
            );
            CREATE TABLE IF NOT EXISTS duplicate_group_index (
                job_id TEXT NOT NULL, revision TEXT NOT NULL, ordinal INTEGER NOT NULL,
                group_id TEXT NOT NULL, key TEXT NOT NULL, file_count INTEGER NOT NULL,
                potential_savings INTEGER NOT NULL, first_size INTEGER NOT NULL,
                PRIMARY KEY(job_id, revision, ordinal),
                UNIQUE(job_id, revision, group_id)
            );
            CREATE TABLE IF NOT EXISTS duplicate_member_index (
                job_id TEXT NOT NULL, revision TEXT NOT NULL, group_id TEXT NOT NULL,
                ordinal INTEGER NOT NULL, file_json TEXT NOT NULL, item_id TEXT,
                PRIMARY KEY(job_id, revision, group_id, ordinal)
            );",
        )?;
        for (column, definition) in [
            ("attempt", "INTEGER NOT NULL DEFAULT 1"),
            ("sequence", "INTEGER NOT NULL DEFAULT 0"),
            ("summary_json", "TEXT"),
        ] {
            let exists: bool = self.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('duplicate_scans') WHERE name=?1)",
                [column],
                |r| r.get(0),
            )?;
            if !exists {
                self.conn.execute(
                    &format!("ALTER TABLE duplicate_scans ADD COLUMN {column} {definition}"),
                    [],
                )?;
            }
        }
        let has_item_id: bool = self.conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('duplicate_member_index') WHERE name='item_id')", [], |r| r.get(0))?;
        if !has_item_id {
            self.conn.execute("ALTER TABLE duplicate_member_index ADD COLUMN item_id TEXT", [])?;
        }
        self.conn.execute("CREATE UNIQUE INDEX IF NOT EXISTS duplicate_member_id ON duplicate_member_index(job_id,revision,item_id) WHERE item_id IS NOT NULL", [])?;
        self.conn.execute("CREATE INDEX IF NOT EXISTS idx_duplicate_scans_sequence ON duplicate_scans(sequence DESC)", [])?;
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS duplicate_sequence (id INTEGER PRIMARY KEY CHECK(id=1), value INTEGER NOT NULL);
             INSERT OR IGNORE INTO duplicate_sequence(id,value) VALUES(1,0);
             DROP INDEX IF EXISTS idx_snapshots_pair_id;
             DROP INDEX IF EXISTS idx_runs_pair_id;
             DROP INDEX IF EXISTS idx_run_items_run_id;
             CREATE INDEX IF NOT EXISTS idx_runs_pair_completed_finished
                 ON runs(pair_id, finished_at DESC)
                 WHERE status = 'completed' AND finished_at IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_runs_running
                 ON runs(id)
                 WHERE status = 'running';
             CREATE INDEX IF NOT EXISTS idx_duplicate_scans_running
                 ON duplicate_scans(id)
                 WHERE status = 'running';
             PRAGMA user_version = 1;",
        )?;
        Ok(())
    }

    pub fn list_pairs(&self) -> Result<Vec<FolderPair>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, left_path, right_path, mode, filters_json, conflict_policy,
                    enabled, watch_enabled, schedule_enabled, schedule_cron, created_at, updated_at,
                    continue_on_error
             FROM pairs
             ORDER BY name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, i64>(11)?,
                row.get::<_, i64>(12)?,
                row.get::<_, i64>(13)?,
            ))
        })?;

        rows.map(|row| {
            let (
                id,
                name,
                left_path,
                right_path,
                mode,
                filters_json,
                conflict_policy,
                enabled,
                watch_enabled,
                schedule_enabled,
                schedule_cron,
                created_at,
                updated_at,
                continue_on_error,
            ) = row?;
            row_to_pair(
                id,
                name,
                left_path,
                right_path,
                mode,
                filters_json,
                conflict_policy,
                enabled,
                watch_enabled,
                schedule_enabled,
                schedule_cron,
                created_at,
                updated_at,
                continue_on_error,
            )
        })
        .collect()
    }

    pub fn last_synced_at_by_pair(&self) -> Result<HashMap<String, i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT pair_id, MAX(finished_at)
             FROM runs
             WHERE status = 'completed' AND finished_at IS NOT NULL
             GROUP BY pair_id",
        )?;
        let rows =
            stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
        rows.collect::<std::result::Result<HashMap<_, _>, rusqlite::Error>>().map_err(Into::into)
    }

    #[allow(dead_code)]
    pub fn save_duplicate_scan(&self, job: &DuplicateScanJob) -> Result<()> {
        let result_json = job.result.as_ref().map(serde_json::to_string).transpose()?;
        self.save_duplicate_scan_json(job, result_json.as_deref()).map(|_| ())
    }

    fn save_duplicate_scan_json(
        &self,
        job: &DuplicateScanJob,
        result_json: Option<&str>,
    ) -> Result<u64> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE duplicate_sequence SET value=value+1 WHERE id=1", [])?;
        let sequence: i64 =
            tx.query_row("SELECT value FROM duplicate_sequence WHERE id=1", [], |row| row.get(0))?;
        let changed = tx.execute(
            "INSERT INTO duplicate_scans (
                id, root, mode, status, phase, files_found, total_files,
                hashed_files, hash_total, bytes_processed, bytes_total,
                current_path, cancel_requested, result_json, error, started_at, updated_at, attempt, sequence
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT(id) DO UPDATE SET
                root = excluded.root,
                mode = excluded.mode,
                status = excluded.status,
                phase = excluded.phase,
                files_found = excluded.files_found,
                total_files = excluded.total_files,
                hashed_files = excluded.hashed_files,
                hash_total = excluded.hash_total,
                bytes_processed = excluded.bytes_processed,
                bytes_total = excluded.bytes_total,
                current_path = excluded.current_path,
                cancel_requested = CASE WHEN excluded.attempt = duplicate_scans.attempt AND excluded.status = 'running' THEN MAX(duplicate_scans.cancel_requested,excluded.cancel_requested) ELSE excluded.cancel_requested END,
                attempt = excluded.attempt,
                sequence = excluded.sequence,
                summary_json = CASE WHEN excluded.status = 'running' AND excluded.attempt != duplicate_scans.attempt THEN NULL ELSE duplicate_scans.summary_json END,
                result_json = excluded.result_json,
                error = excluded.error,
                started_at = excluded.started_at,
                updated_at = excluded.updated_at
             WHERE (duplicate_scans.status = 'running' AND excluded.attempt = duplicate_scans.attempt)
                OR (duplicate_scans.status != 'running' AND excluded.status = 'running' AND excluded.attempt = duplicate_scans.attempt + 1)",
            rusqlite::params![
                job.id,
                job.root,
                duplicates::mode_to_str(job.mode),
                duplicates::status_to_str(job.status),
                duplicates::phase_to_str(job.phase),
                job.files_found as i64,
                job.total_files.map(|value| value as i64),
                job.hashed_files as i64,
                job.hash_total.map(|value| value as i64),
                job.bytes_processed as i64,
                job.bytes_total.map(|value| value as i64),
                job.current_path,
                job.cancel_requested as i64,
                result_json,
                job.error,
                job.started_at,
                job.updated_at,
                job.attempt as i64,
                sequence,
            ],
        )?;
        if changed != 1 {
            return Err(rusqlite::Error::InvalidQuery.into());
        }
        if let Some(result) = &job.result {
            Self::write_duplicate_index(&tx, &job.id, result)?;
        }
        let pruned_dups = if job.status != duplicates::DuplicateScanStatus::Running {
            Self::prune_duplicate_scans(&tx)?
        } else {
            false
        };
        tx.commit()?;
        if pruned_dups {
            Self::reclaim_sqlite_pages(&self.conn, RECLAIM_PAGE_BUDGET, false);
        }
        Ok(sequence as u64)
    }

    fn prune_duplicate_scans(tx: &rusqlite::Transaction<'_>) -> Result<bool> {
        let doomed: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM duplicate_scans
                 WHERE status <> 'running'
                 ORDER BY sequence DESC
                 LIMIT -1 OFFSET ?1",
            )?;
            let rows = stmt.query_map(params![DUPLICATE_SCAN_RETAIN_COUNT], |row| row.get(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if doomed.is_empty() {
            return Ok(false);
        }
        let mut del_members =
            tx.prepare_cached("DELETE FROM duplicate_member_index WHERE job_id = ?1")?;
        let mut del_groups =
            tx.prepare_cached("DELETE FROM duplicate_group_index WHERE job_id = ?1")?;
        let mut del_results =
            tx.prepare_cached("DELETE FROM duplicate_result_index WHERE job_id = ?1")?;
        let mut del_scan = tx.prepare_cached("DELETE FROM duplicate_scans WHERE id = ?1")?;
        for id in &doomed {
            del_members.execute(params![id])?;
            del_groups.execute(params![id])?;
            del_results.execute(params![id])?;
            del_scan.execute(params![id])?;
        }
        Ok(true)
    }

    /// Build an additive index exactly once, including for historical JSON rows.
    /// Original JSON is retained for the reviewed cleanup contract and recovery.
    fn index_duplicate_result(
        &self,
        job_id: &str,
        result: &duplicates::DuplicateScanResult,
    ) -> Result<String> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let revision = Self::write_duplicate_index(&tx, job_id, result)?;
        tx.commit()?;
        Ok(revision)
    }

    fn write_duplicate_index(
        tx: &rusqlite::Transaction<'_>,
        job_id: &str,
        result: &duplicates::DuplicateScanResult,
    ) -> Result<String> {
        let revision = result.revision.clone().unwrap_or_else(|| format!("legacy:{job_id}"));
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM duplicate_result_index WHERE job_id=?1 AND revision=?2)",
            params![job_id, revision],
            |r| r.get(0),
        )?;
        if !exists {
            let mut group_stmt = tx.prepare_cached(
                "INSERT INTO duplicate_group_index(job_id,revision,ordinal,group_id,key,file_count,potential_savings,first_size) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            )?;
            let mut member_stmt = tx.prepare_cached(
                "INSERT INTO duplicate_member_index(job_id,revision,group_id,ordinal,file_json,item_id) VALUES(?1,?2,?3,?4,?5,?6)",
            )?;
            for (ordinal, group) in result.groups.iter().enumerate() {
                let id = group.id.clone().unwrap_or_else(|| format!("legacy-group:{ordinal}"));
                group_stmt.execute(params![
                    job_id,
                    revision,
                    ordinal as i64,
                    id,
                    group.key,
                    group.files.len() as i64,
                    group.potential_savings_bytes as i64,
                    group.files.first().map_or(0, |f| f.size) as i64
                ])?;
                for (member_ordinal, file) in group.files.iter().enumerate() {
                    member_stmt.execute(params![
                        job_id,
                        revision,
                        id,
                        member_ordinal as i64,
                        serde_json::to_string(file)?,
                        file.id
                    ])?;
                }
            }
            tx.execute(
                "INSERT INTO duplicate_result_index(job_id,revision) VALUES(?1,?2)",
                params![job_id, revision],
            )?;
        }
        tx.execute(
            "DELETE FROM duplicate_member_index WHERE job_id = ?1 AND revision <> ?2",
            params![job_id, revision],
        )?;
        tx.execute(
            "DELETE FROM duplicate_group_index WHERE job_id = ?1 AND revision <> ?2",
            params![job_id, revision],
        )?;
        tx.execute(
            "DELETE FROM duplicate_result_index WHERE job_id = ?1 AND revision <> ?2",
            params![job_id, revision],
        )?;
        let summary = duplicates::DuplicateResultSummary::from_result(job_id, result);
        tx.execute(
            "UPDATE duplicate_scans SET summary_json=?1, result_json=NULL WHERE id=?2",
            params![serde_json::to_string(&summary)?, job_id],
        )?;
        Ok(revision)
    }

    fn ensure_duplicate_index(&self, job_id: &str) -> Result<Option<String>> {
        let summary: Option<Option<String>> = self
            .conn
            .query_row("SELECT summary_json FROM duplicate_scans WHERE id=?1", [job_id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(Some(summary)) = summary {
            let parsed: duplicates::DuplicateResultSummary = serde_json::from_str(&summary)?;
            return Ok(Some(parsed.revision));
        }
        let job = match self.get_duplicate_scan(job_id)? {
            Some(job) => job,
            None => return Ok(None),
        };
        let result = match job.result {
            Some(result) => result,
            None => return Ok(None),
        };
        self.index_duplicate_result(job_id, &result).map(Some)
    }

    fn validate_duplicate_revision(&self, job_id: &str, revision: &str) -> Result<()> {
        let row: Option<(String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT status,summary_json FROM duplicate_scans WHERE id=?1",
                [job_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (status, summary) = row.ok_or(rusqlite::Error::InvalidQuery)?;
        let summary: duplicates::DuplicateResultSummary =
            serde_json::from_str(&summary.ok_or(rusqlite::Error::InvalidQuery)?)?;
        if status != "completed" || summary.revision != revision {
            return Err(rusqlite::Error::InvalidQuery.into());
        }
        Ok(())
    }

    fn duplicate_groups_page(
        &self,
        job_id: &str,
        revision: &str,
        cursor: usize,
        limit: usize,
    ) -> Result<duplicates::DuplicateGroupsPage> {
        self.validate_duplicate_revision(job_id, revision)?;
        let limit = limit.clamp(1, duplicates::DUPLICATE_PAGE_LIMIT);
        let cursor_i64 = i64::try_from(cursor).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let next_cursor_val = cursor.checked_add(limit).ok_or(rusqlite::Error::InvalidQuery)?;
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM duplicate_result_index WHERE job_id=?1 AND revision=?2)",
            params![job_id, revision],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(rusqlite::Error::InvalidQuery.into());
        }
        let mut stmt = self.conn.prepare(
            "SELECT g.group_id,g.key,g.file_count,g.potential_savings,g.first_size,
                    (SELECT m.file_json FROM duplicate_member_index m
                     WHERE m.job_id=g.job_id AND m.revision=g.revision AND m.group_id=g.group_id
                     ORDER BY m.ordinal LIMIT 1)
             FROM duplicate_group_index g
             WHERE g.job_id=?1 AND g.revision=?2 AND g.ordinal>=?3
             ORDER BY g.ordinal LIMIT ?4",
        )?;
        let rows = stmt
            .query_map(params![job_id, revision, cursor_i64, (limit + 1) as i64], |r| {
                let sample_json: Option<String> = r.get(5)?;
                let sample_name = sample_json
                    .and_then(|json| serde_json::from_str::<duplicates::DuplicateFile>(&json).ok())
                    .and_then(|f| {
                        Path::new(&f.relative_path)
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    });
                Ok(duplicates::DuplicateGroupSummary {
                    id: r.get(0)?,
                    key: r.get(1)?,
                    file_count: r.get::<_, i64>(2)? as u64,
                    potential_savings_bytes: r.get::<_, i64>(3)? as u64,
                    first_size: r.get::<_, i64>(4)? as u64,
                    sample_name,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let more = rows.len() > limit;
        Ok(duplicates::DuplicateGroupsPage {
            revision: revision.into(),
            groups: rows.into_iter().take(limit).collect(),
            next_cursor: more.then_some(next_cursor_val),
        })
    }

    fn duplicate_member_by_id(
        &self,
        job_id: &str,
        revision: &str,
        item_id: &str,
    ) -> Result<Option<(String, duplicates::DuplicateFile)>> {
        self.validate_duplicate_revision(job_id, revision)?;
        let row: Option<(String,String)> = self.conn.query_row("SELECT group_id,file_json FROM duplicate_member_index WHERE job_id=?1 AND revision=?2 AND item_id=?3", params![job_id,revision,item_id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        row.map(|(id, json)| Ok((id, serde_json::from_str(&json)?))).transpose()
    }

    fn duplicate_members_page(
        &self,
        job_id: &str,
        revision: &str,
        group_id: &str,
        cursor: usize,
        limit: usize,
    ) -> Result<duplicates::DuplicateMembersPage> {
        self.validate_duplicate_revision(job_id, revision)?;
        let limit = limit.clamp(1, duplicates::DUPLICATE_PAGE_LIMIT);
        let cursor_i64 = i64::try_from(cursor).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let next_cursor_val = cursor.checked_add(limit).ok_or(rusqlite::Error::InvalidQuery)?;
        let exists: bool = self.conn.query_row("SELECT EXISTS(SELECT 1 FROM duplicate_group_index WHERE job_id=?1 AND revision=?2 AND group_id=?3)", params![job_id,revision,group_id], |r| r.get(0))?;
        if !exists {
            return Err(rusqlite::Error::InvalidQuery.into());
        }
        let mut stmt = self.conn.prepare("SELECT file_json FROM duplicate_member_index WHERE job_id=?1 AND revision=?2 AND group_id=?3 AND ordinal>=?4 ORDER BY ordinal LIMIT ?5")?;
        let json = stmt
            .query_map(params![job_id, revision, group_id, cursor_i64, (limit + 1) as i64], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let more = json.len() > limit;
        let files = json
            .into_iter()
            .take(limit)
            .map(|v| serde_json::from_str(&v))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(duplicates::DuplicateMembersPage {
            revision: revision.into(),
            group_id: group_id.into(),
            files,
            next_cursor: more.then_some(next_cursor_val),
        })
    }

    fn duplicate_snapshot(&self, id: &str) -> Result<Option<duplicates::DuplicateJobSnapshot>> {
        let mut stmt = self.conn.prepare("SELECT id,root,mode,status,phase,files_found,total_files,hashed_files,hash_total,bytes_processed,bytes_total,current_path,cancel_requested,NULL,error,started_at,updated_at,attempt,sequence,summary_json FROM duplicate_scans WHERE id=?1")?;
        let mut rows = stmt.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let job = row_to_duplicate_scan(row)?;
        let summary: Option<String> = row.get(19)?;
        Ok(Some(duplicates::DuplicateJobSnapshot {
            job,
            summary: summary.map(|s| serde_json::from_str(&s)).transpose()?,
        }))
    }
    fn latest_duplicate_id(&self) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT id FROM duplicate_scans ORDER BY sequence DESC,updated_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    fn interrupt_abandoned_duplicate(&self, id: &str, attempt: u64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE duplicate_sequence SET value=value+1 WHERE id=1", [])?;
        tx.execute("UPDATE duplicate_scans SET status='interrupted',phase=NULL,cancel_requested=0,error='Scan stopped before its results could be saved. Scan again.',sequence=(SELECT value FROM duplicate_sequence WHERE id=1) WHERE id=?1 AND attempt=?2 AND status='running'", params![id,attempt as i64])?;
        tx.commit()?;
        Ok(())
    }

    fn request_duplicate_cancel(&self, id: &str, attempt: u64) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE duplicate_sequence SET value=value+1 WHERE id=1", [])?;
        let changed = tx.execute("UPDATE duplicate_scans SET cancel_requested=1, sequence=(SELECT value FROM duplicate_sequence WHERE id=1) WHERE id=?1 AND attempt=?2 AND status='running' AND cancel_requested=0", params![id,attempt as i64])?;
        tx.commit()?;
        Ok(changed == 1)
    }

    #[allow(dead_code)]
    fn save_snapshot_json(&self, snapshot: &Snapshot, entries_json: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO snapshots (id, pair_id, captured_at, entries_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET pair_id = excluded.pair_id,
                captured_at = excluded.captured_at, entries_json = excluded.entries_json",
            params![snapshot.id, snapshot.pair_id, snapshot.captured_at, entries_json],
        )?;
        Self::prune_snapshots_for_pair(&tx, &snapshot.pair_id)?;
        tx.commit()?;
        Ok(())
    }

    fn save_run_in_tx(conn: &Connection, report: &RunReport, summary_json: &str) -> Result<bool> {
        conn.execute(
            "INSERT INTO runs (id, pair_id, started_at, finished_at, status, summary_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET finished_at = excluded.finished_at,
                status = excluded.status, summary_json = excluded.summary_json",
            params![
                report.run_id,
                report.pair_id,
                report.started_at,
                report.finished_at,
                run_status_to_str(report.status),
                summary_json
            ],
        )?;
        if report.status != RunStatus::Running {
            let deleted = conn.execute(
                "DELETE FROM runs
                 WHERE pair_id = ?1
                   AND status <> 'running'
                   AND id IN (
                       SELECT id FROM runs
                       WHERE pair_id = ?1 AND status <> 'running'
                       ORDER BY started_at DESC
                       LIMIT -1 OFFSET ?2
                   )",
                params![report.pair_id, RUN_RETAIN_PER_PAIR],
            )?;
            let trimmed_items = Self::prune_excess_run_items_in_tx(conn, RUN_ITEMS_RETAIN_MAX)?;
            return Ok(deleted > 0 || trimmed_items);
        }
        Ok(false)
    }

    /// Prunes `run_items` from the oldest non-running runs when total rows exceed
    /// `max_items`, always keeping `run_items` for running runs and each pair's newest
    /// terminal run, and always keeping the `runs` summary rows intact.
    fn prune_excess_run_items_in_tx(conn: &Connection, max_items: i64) -> Result<bool> {
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM run_items", [], |r| r.get(0))?;
        if total <= max_items {
            return Ok(false);
        }
        // Protect every running run and the newest terminal run per pair.
        let candidates: Vec<(String, i64)> = {
            let mut stmt = conn.prepare(
                "SELECT r.id, COUNT(i.id) AS item_count
                 FROM runs r
                 JOIN run_items i ON i.run_id = r.id
                 WHERE r.status <> 'running'
                   AND r.id NOT IN (
                       SELECT id FROM (
                           SELECT id, ROW_NUMBER() OVER (PARTITION BY pair_id ORDER BY started_at DESC) AS rn
                           FROM runs
                           WHERE status <> 'running'
                       ) WHERE rn = 1
                   )
                 GROUP BY r.id
                 ORDER BY r.started_at ASC",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut remaining = total;
        let mut pruned = false;
        let mut del_stmt = conn.prepare_cached("DELETE FROM run_items WHERE run_id = ?1")?;
        for (run_id, count) in candidates {
            if remaining <= max_items {
                break;
            }
            let removed = del_stmt.execute(params![run_id])?;
            if removed > 0 {
                pruned = true;
                remaining = remaining.saturating_sub(count);
            }
        }
        Ok(pruned)
    }

    fn save_run_json(&self, report: &RunReport, summary_json: &str) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let pruned = Self::save_run_in_tx(&tx, report, summary_json)?;
        tx.commit()?;
        if pruned && self.conn.is_autocommit() {
            Self::reclaim_sqlite_pages(&self.conn, RECLAIM_PAGE_BUDGET, false);
        }
        Ok(())
    }

    pub fn get_duplicate_scan(&self, id: &str) -> Result<Option<DuplicateScanJob>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, root, mode, status, phase, files_found, total_files,
                    hashed_files, hash_total, bytes_processed, bytes_total,
                    current_path, cancel_requested, result_json, error, started_at, updated_at, attempt, sequence
             FROM duplicate_scans WHERE id = ?1",
        )?;
        let mut rows = stmt.query(rusqlite::params![id])?;
        rows.next()?.map(row_to_duplicate_scan).transpose()
    }

    pub fn mark_duplicate_scans_interrupted(&self) -> Result<()> {
        self.conn.execute("UPDATE duplicate_scans SET status='interrupted',phase=NULL,cancel_requested=0,error='The previous scan was interrupted. Resume it to continue.' WHERE status='running'", [])?;
        Ok(())
    }

    pub fn save_pair(&self, pair: &FolderPair) -> Result<FolderPair> {
        let filters_json = serde_json::to_string(&pair.filters)?;
        let mode = sync_mode_to_str(pair.mode);
        let conflict_policy = conflict_policy_to_str(pair.conflict_policy);

        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let previous = self.get_pair(&pair.id)?;
        let scope_changed = previous.as_ref().is_none_or(|old| !same_sync_scope(old, pair));
        tx.execute(
            "INSERT INTO pairs (
                id, name, left_path, right_path, mode, filters_json, conflict_policy,
                enabled, watch_enabled, schedule_enabled, schedule_cron, created_at, updated_at,
                continue_on_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                left_path = excluded.left_path,
                right_path = excluded.right_path,
                mode = excluded.mode,
                filters_json = excluded.filters_json,
                conflict_policy = excluded.conflict_policy,
                enabled = excluded.enabled,
                continue_on_error = excluded.continue_on_error,
                watch_enabled = excluded.watch_enabled,
                schedule_enabled = excluded.schedule_enabled,
                schedule_cron = excluded.schedule_cron,
                updated_at = excluded.updated_at",
            params![
                pair.id,
                pair.name,
                pair.left_path,
                pair.right_path,
                mode,
                filters_json,
                conflict_policy,
                pair.enabled as i64,
                pair.watch_enabled as i64,
                pair.schedule_enabled as i64,
                pair.schedule_cron,
                pair.created_at,
                pair.updated_at,
                pair.continue_on_error as i64,
            ],
        )?;

        if scope_changed {
            tx.execute(
                "INSERT INTO sync_baselines (pair_id, generation) VALUES (?1, ?2)
                ON CONFLICT(pair_id) DO UPDATE SET generation = excluded.generation,
                root_keys_json = NULL, revision = NULL, entries_json = NULL",
                params![pair.id, Uuid::new_v4().to_string()],
            )?;
        }
        tx.commit()?;
        self.get_pair(&pair.id)?.ok_or_else(|| PersistenceError::PairNotFound(pair.id.clone()))
    }

    fn try_read_sync_baseline_raw(
        &self,
        pair: &FolderPair,
        roots_json: &str,
    ) -> Result<Option<RawBaselineRow>> {
        if !self.get_pair(&pair.id)?.as_ref().is_some_and(|saved| same_sync_scope(saved, pair)) {
            return Ok(None);
        }
        type BaselineRow = (String, Option<String>, Option<String>, Option<String>);
        let row: Option<BaselineRow> = self
            .conn
            .query_row(
                "SELECT generation, root_keys_json, revision, entries_json FROM sync_baselines WHERE pair_id = ?1",
                params![pair.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        match row {
            Some((generation, Some(old_roots), revision, entries)) if old_roots == roots_json => {
                Ok(Some((generation, revision, entries)))
            }
            _ => Ok(None),
        }
    }

    pub fn load_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
    ) -> Result<SyncBaselineView> {
        let roots = serde_json::to_string(root_keys)?;
        let (generation, revision, entries) = match self.load_sync_baseline_raw(pair, &roots)? {
            Some(row) => row,
            None => return Ok(SyncBaselineView { generation: None, baseline: None }),
        };
        Self::decode_sync_baseline(generation, revision, entries)
    }

    fn load_sync_baseline_raw(
        &self,
        pair: &FolderPair,
        roots: &str,
    ) -> Result<Option<RawBaselineRow>> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if !self.get_pair(&pair.id)?.as_ref().is_some_and(|saved| same_sync_scope(saved, pair)) {
            tx.commit()?;
            return Ok(None);
        }
        type BaselineRow = (String, Option<String>, Option<String>, Option<String>);
        let row: Option<BaselineRow> = tx
            .query_row(
                "SELECT generation, root_keys_json, revision, entries_json FROM sync_baselines WHERE pair_id = ?1",
                params![pair.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let result = match row {
            Some((generation, Some(old_roots), revision, entries)) if old_roots == roots => {
                (generation, revision, entries)
            }
            other => {
                let generation = match other {
                    Some((generation, None, _, _)) => generation,
                    _ => Uuid::new_v4().to_string(),
                };
                tx.execute(
                    "INSERT INTO sync_baselines (pair_id, generation, root_keys_json) VALUES (?1, ?2, ?3)
                     ON CONFLICT(pair_id) DO UPDATE SET generation=excluded.generation, root_keys_json=excluded.root_keys_json, revision=NULL, entries_json=NULL",
                    params![pair.id, generation, roots],
                )?;
                (generation, None, None)
            }
        };
        tx.commit()?;
        Ok(Some(result))
    }

    fn decode_sync_baseline(
        generation: String,
        revision: Option<String>,
        entries: Option<String>,
    ) -> Result<SyncBaselineView> {
        let baseline = match (revision, entries) {
            (Some(revision), Some(entries)) => {
                Some(SyncBaseline { revision, entries: serde_json::from_str(&entries)? })
            }
            _ => None,
        };
        Ok(SyncBaselineView { generation: Some(generation), baseline })
    }

    fn update_baseline_if_changed_in_tx(
        tx: &rusqlite::Transaction<'_>,
        pair_id: &str,
        expected_generation: &str,
        roots: &str,
        expected_revision: Option<&str>,
        json: &str,
    ) -> Result<bool> {
        // Select only `revision` (avoiding copying a multi-MB `entries_json` blob into Rust heap),
        // then let SQLite skip the UPDATE when revision is already set and entries_json is identical.
        let existing: Option<Option<String>> = tx
            .query_row(
                "SELECT revision FROM sync_baselines
                 WHERE pair_id = ?1 AND generation = ?2 AND root_keys_json = ?3",
                params![pair_id, expected_generation, roots],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current_rev) = existing else {
            return Ok(false);
        };
        if current_rev.as_deref() != expected_revision {
            return Ok(false);
        }
        tx.execute(
            "UPDATE sync_baselines SET revision = ?1, entries_json = ?2
             WHERE pair_id = ?3 AND generation = ?4 AND root_keys_json = ?5 AND revision IS ?6
               AND (revision IS NULL OR entries_json IS NOT ?2)",
            params![
                Uuid::new_v4().to_string(),
                json,
                pair_id,
                expected_generation,
                roots,
                expected_revision
            ],
        )?;
        Ok(true)
    }

    pub fn save_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
    ) -> Result<bool> {
        let roots = serde_json::to_string(root_keys)?;
        let json = serde_json::to_string(entries)?;
        self.save_sync_baseline_json(pair, &roots, expected_generation, expected_revision, &json)
    }

    fn save_sync_baseline_json(
        &self,
        pair: &FolderPair,
        roots: &str,
        expected_generation: &str,
        expected_revision: Option<&str>,
        json: &str,
    ) -> Result<bool> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if !self.get_pair(&pair.id)?.as_ref().is_some_and(|saved| same_sync_scope(saved, pair)) {
            tx.commit()?;
            return Ok(false);
        }
        let updated = Self::update_baseline_if_changed_in_tx(
            &tx,
            &pair.id,
            expected_generation,
            roots,
            expected_revision,
            json,
        )?;
        tx.commit()?;
        Ok(updated)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_sync_baseline_and_run(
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
        self.save_sync_baseline_and_run_json(
            pair,
            &roots,
            expected_generation,
            expected_revision,
            &json,
            report,
            &summary_json,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn save_sync_baseline_and_run_json(
        &self,
        pair: &FolderPair,
        roots: &str,
        expected_generation: &str,
        expected_revision: Option<&str>,
        json: &str,
        report: &RunReport,
        summary_json: &str,
    ) -> Result<bool> {
        if report.pair_id != pair.id
            || report.status != RunStatus::Completed
            || report.finished_at.is_none()
        {
            return Err(rusqlite::Error::InvalidQuery.into());
        }
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if !self.get_pair(&pair.id)?.as_ref().is_some_and(|saved| same_sync_scope(saved, pair)) {
            tx.commit()?;
            return Ok(false);
        }
        if !Self::update_baseline_if_changed_in_tx(
            &tx,
            &pair.id,
            expected_generation,
            roots,
            expected_revision,
            json,
        )? {
            tx.commit()?;
            return Ok(false);
        }
        let pruned = Self::save_run_in_tx(&tx, report, summary_json)?;
        tx.commit()?;
        if pruned {
            Self::reclaim_sqlite_pages(&self.conn, RECLAIM_PAGE_BUDGET, false);
        }
        Ok(true)
    }

    pub fn delete_pair(&self, id: &str) -> Result<()> {
        let changed = self.conn.execute("DELETE FROM pairs WHERE id = ?1", params![id])?;
        if changed == 0 {
            return Err(PersistenceError::PairNotFound(id.to_string()));
        }
        Self::reclaim_sqlite_pages(&self.conn, RECLAIM_PAGE_BUDGET, false);
        Ok(())
    }

    pub fn get_pair(&self, id: &str) -> Result<Option<FolderPair>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, left_path, right_path, mode, filters_json, conflict_policy,
                    enabled, watch_enabled, schedule_enabled, schedule_cron, created_at, updated_at,
                    continue_on_error
             FROM pairs WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            let pair = row_to_pair(
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
                row.get(10)?,
                row.get(11)?,
                row.get(12)?,
                row.get(13)?,
            )?;
            return Ok(Some(pair));
        }
        Ok(None)
    }

    #[allow(dead_code)]
    pub fn save_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        let entries_json = serde_json::to_string(&snapshot.entries)?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO snapshots (id, pair_id, captured_at, entries_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                pair_id = excluded.pair_id,
                captured_at = excluded.captured_at,
                entries_json = excluded.entries_json",
            params![snapshot.id, snapshot.pair_id, snapshot.captured_at, entries_json],
        )?;
        Self::prune_snapshots_for_pair(&tx, &snapshot.pair_id)?;
        tx.commit()?;
        Ok(())
    }

    #[allow(dead_code)]
    fn prune_snapshots_for_pair(conn: &Connection, pair_id: &str) -> Result<()> {
        let retain = SNAPSHOT_RETAIN_COUNT as i64;
        conn.execute(
            "DELETE FROM snapshots
             WHERE pair_id = ?1
               AND id NOT IN (
                 SELECT id FROM snapshots
                 WHERE pair_id = ?1
                 ORDER BY captured_at DESC
                 LIMIT ?2
               )",
            params![pair_id, retain],
        )?;
        Ok(())
    }

    pub fn latest_snapshot(&self, pair_id: &str) -> Result<Option<Snapshot>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, pair_id, captured_at, entries_json
             FROM snapshots
             WHERE pair_id = ?1
             ORDER BY captured_at DESC
             LIMIT 1",
        )?;
        let mut rows = stmt.query(params![pair_id])?;
        if let Some(row) = rows.next()? {
            let entries: Vec<FileEntry> = serde_json::from_str(&row.get::<_, String>(3)?)?;
            return Ok(Some(Snapshot {
                id: row.get(0)?,
                pair_id: row.get(1)?,
                captured_at: row.get(2)?,
                entries,
            }));
        }
        Ok(None)
    }

    #[allow(dead_code)] // Supports the retained legacy history facade.
    fn latest_snapshot_json(&self, pair_id: &str) -> Result<Option<(String, String, i64, String)>> {
        self.conn
            .query_row(
                "SELECT id, pair_id, captured_at, entries_json FROM snapshots
                 WHERE pair_id = ?1 ORDER BY captured_at DESC LIMIT 1",
                params![pair_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn save_run(&self, report: &RunReport) -> Result<()> {
        let summary_json = serde_json::to_string(report)?;
        self.save_run_json(report, &summary_json)
    }

    /// Runs left as `running` after an app/process interruption are not active anymore.
    pub fn mark_sync_runs_interrupted(&self) -> Result<()> {
        self.conn.execute(
            "UPDATE runs
             SET status = 'interrupted',
                 finished_at = COALESCE(finished_at, CAST(strftime('%s','now') AS INTEGER) * 1000),
                 summary_json = json_set(
                     summary_json,
                     '$.status', 'interrupted',
                     '$.finishedAt', COALESCE(finished_at, CAST(strftime('%s','now') AS INTEGER) * 1000)
                 )
             WHERE status = 'running'",
            [],
        )?;
        Ok(())
    }

    /// Convenience wrapper around [`Self::insert_run_items`].
    #[allow(dead_code)]
    pub fn insert_run_item(&self, item: &RunItem) -> Result<()> {
        self.insert_run_items(std::slice::from_ref(item))
    }

    pub fn insert_run_items(&self, items: &[RunItem]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        {
            if FAIL_NEXT_RUN_ITEM_BATCH.with(|fail| fail.replace(false)) {
                return Err(rusqlite::Error::InvalidQuery.into());
            }
            RUN_ITEM_BATCH_INSERTS.with(|count| count.set(count.get() + 1));
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO run_items (id, run_id, path, action, status, message, bytes)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for item in items {
                stmt.execute(params![
                    item.id,
                    item.run_id,
                    item.path,
                    item.action,
                    item.status,
                    item.message,
                    item.bytes.map(|b| b as i64),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Past runs, newest first. When `pair_id` is set, only runs for that pair.
    #[allow(dead_code)]
    pub fn list_runs(&self, pair_id: Option<&str>) -> Result<Vec<RunReport>> {
        let mut reports = Vec::new();
        match pair_id {
            Some(id) => {
                let mut stmt = self.conn.prepare(
                    "SELECT summary_json FROM runs
                     WHERE pair_id = ?1
                     ORDER BY started_at DESC
                     LIMIT ?2",
                )?;
                let rows =
                    stmt.query_map(params![id, HISTORY_RUNS_LIMIT], |row| row.get::<_, String>(0))?;
                for json in rows {
                    reports.push(serde_json::from_str(&json?)?);
                }
            }
            None => {
                let mut stmt = self
                    .conn
                    .prepare("SELECT summary_json FROM runs ORDER BY started_at DESC LIMIT ?1")?;
                let rows =
                    stmt.query_map(params![HISTORY_RUNS_LIMIT], |row| row.get::<_, String>(0))?;
                for json in rows {
                    reports.push(serde_json::from_str(&json?)?);
                }
            }
        }
        Ok(reports)
    }

    fn list_run_json_filtered(
        &self,
        pair_id: Option<&str>,
        hide_unchanged: bool,
        count_all_hidden: bool,
    ) -> Result<(Vec<RunReport>, u64)> {
        let mut stmt = match pair_id {
            Some(_) => self.conn.prepare(
                "SELECT summary_json FROM runs WHERE pair_id = ?1 ORDER BY started_at DESC",
            )?,
            None => self.conn.prepare("SELECT summary_json FROM runs ORDER BY started_at DESC")?,
        };
        let mut reports = Vec::new();
        let mut hidden_unchanged = 0u64;
        let limit = HISTORY_RUNS_LIMIT as usize;
        let mut push_row = |json: String| -> Result<bool> {
            let report: RunReport = serde_json::from_str(&json)?;
            let is_unchanged = report.status == crate::models::RunStatus::Completed
                && report.files_copied == 0
                && report.files_deleted == 0;
            if hide_unchanged && is_unchanged {
                hidden_unchanged += 1;
                return Ok(false);
            }
            if reports.len() < limit {
                reports.push(report);
            }
            Ok((!hide_unchanged || !count_all_hidden) && reports.len() >= limit)
        };
        match pair_id {
            Some(id) => {
                for row in stmt.query_map(params![id], |row| row.get::<_, String>(0))? {
                    if push_row(row?)? {
                        break;
                    }
                }
            }
            None => {
                for row in stmt.query_map([], |row| row.get::<_, String>(0))? {
                    if push_row(row?)? {
                        break;
                    }
                }
            }
        }
        Ok((reports, hidden_unchanged))
    }

    fn list_run_json(&self, pair_id: Option<&str>) -> Result<Vec<String>> {
        let mut stmt = match pair_id {
            Some(_) => self.conn.prepare(
                "SELECT summary_json FROM runs WHERE pair_id = ?1
                 ORDER BY started_at DESC LIMIT ?2",
            )?,
            None => self
                .conn
                .prepare("SELECT summary_json FROM runs ORDER BY started_at DESC LIMIT ?1")?,
        };
        let mut values = Vec::new();
        match pair_id {
            Some(id) => {
                for row in stmt.query_map(params![id, HISTORY_RUNS_LIMIT], |row| row.get(0))? {
                    values.push(row?);
                }
            }
            None => {
                for row in stmt.query_map(params![HISTORY_RUNS_LIMIT], |row| row.get(0))? {
                    values.push(row?);
                }
            }
        }
        Ok(values)
    }

    fn get_run_json(&self, run_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT summary_json FROM runs WHERE id = ?1", params![run_id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(Into::into)
    }

    fn latest_run_json(&self) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT summary_json FROM runs ORDER BY started_at DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    #[allow(dead_code)]
    pub fn get_run(&self, run_id: &str) -> Result<Option<RunReport>> {
        let mut stmt = self.conn.prepare("SELECT summary_json FROM runs WHERE id = ?1")?;
        let mut rows = stmt.query(params![run_id])?;
        if let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            return Ok(Some(serde_json::from_str(&json)?));
        }
        Ok(None)
    }

    #[allow(dead_code)]
    pub fn list_run_items(&self, run_id: &str) -> Result<Vec<RunItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, run_id, path, action, status, message, bytes
             FROM run_items
             WHERE run_id = ?1
             ORDER BY path COLLATE NOCASE",
        )?;
        let mut items = Vec::new();
        let mut rows = stmt.query(params![run_id])?;
        while let Some(row) = rows.next()? {
            let bytes: Option<i64> = row.get(6)?;
            items.push(RunItem {
                id: row.get(0)?,
                run_id: row.get(1)?,
                path: row.get(2)?,
                action: row.get(3)?,
                status: row.get(4)?,
                message: row.get(5)?,
                bytes: bytes.map(|b| b as u64),
            });
        }
        Ok(items)
    }

    pub fn list_run_items_page_filtered(
        &self,
        run_id: &str,
        cursor: usize,
        limit: usize,
        action_filter: Option<&str>,
    ) -> Result<(Vec<RunItem>, bool)> {
        let limit = limit.min(RUN_ITEMS_PAGE_MAX);
        if limit == 0 {
            return Err(rusqlite::Error::InvalidQuery.into());
        }
        let cursor = i64::try_from(cursor).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let query_limit = i64::try_from(limit + 1).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let query = match action_filter {
            None => {
                "SELECT id, run_id, path, action, status, message, bytes
                     FROM run_items WHERE run_id = ?1
                     ORDER BY path COLLATE NOCASE, id LIMIT ?2 OFFSET ?3"
            }
            Some("deletions") => {
                // Search the two action ranges instead of walking every path in a large run.
                "SELECT id, run_id, path, action, status, message, bytes
                     FROM run_items INDEXED BY idx_run_items_run_action_path
                     WHERE run_id = ?1 AND action IN ('deleteLeft', 'deleteRight')
                     ORDER BY path COLLATE NOCASE, id LIMIT ?2 OFFSET ?3"
            }
            Some(_) => {
                "SELECT id, run_id, path, action, status, message, bytes
                     FROM run_items WHERE run_id = ?1 AND action = ?4
                     ORDER BY path COLLATE NOCASE, id LIMIT ?2 OFFSET ?3"
            }
        };
        let mut stmt = self.conn.prepare(query)?;
        let mut items = Vec::new();
        let mut rows = if let Some(filter) = action_filter.filter(|filter| *filter != "deletions") {
            stmt.query(params![run_id, query_limit, cursor, filter])?
        } else {
            stmt.query(params![run_id, query_limit, cursor])?
        };
        while let Some(row) = rows.next()? {
            let bytes: Option<i64> = row.get(6)?;
            items.push(RunItem {
                id: row.get(0)?,
                run_id: row.get(1)?,
                path: row.get(2)?,
                action: row.get(3)?,
                status: row.get(4)?,
                message: row.get(5)?,
                bytes: bytes.map(|b| b as u64),
            });
        }
        let has_more = items.len() > limit;
        items.truncate(limit);
        Ok((items, has_more))
    }

    fn needs_duplicate_index(&self, id: &str) -> Result<bool> {
        let needs: Option<bool> = self
            .conn
            .query_row(
                "SELECT (summary_json IS NULL AND result_json IS NOT NULL)
                 FROM duplicate_scans WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(needs.unwrap_or(false))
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
    #[allow(dead_code)] // Retained for legacy history consumers.
    pub fn latest_snapshot(&self, pair_id: &str) -> Result<Option<Snapshot>> {
        let raw = self.read(|db| db.latest_snapshot_json(pair_id))?;
        raw.map(|(id, pair_id, captured_at, entries_json)| {
            Ok(Snapshot { id, pair_id, captured_at, entries: serde_json::from_str(&entries_json)? })
        })
        .transpose()
    }
    pub fn save_duplicate_scan(&self, job: &DuplicateScanJob) -> Result<()> {
        let result_json = job.result.as_ref().map(serde_json::to_string).transpose()?;
        self.write(|db| db.save_duplicate_scan_json(job, result_json.as_deref())).map(|_| ())
    }
    pub fn save_duplicate_terminal(
        &self,
        job: &DuplicateScanJob,
    ) -> Result<duplicates::DuplicateJobSnapshot> {
        let sequence = self.write(|db| db.save_duplicate_scan_json(job, None))?;
        let summary = job
            .result
            .as_ref()
            .map(|r| duplicates::DuplicateResultSummary::from_result(&job.id, r));
        Ok(duplicates::DuplicateJobSnapshot { job: job.compact_copy(sequence), summary })
    }
    pub fn latest_duplicate_snapshot(&self) -> Result<Option<duplicates::DuplicateJobSnapshot>> {
        let Some(id) = self.read(Database::latest_duplicate_id)? else {
            return Ok(None);
        };
        if self.read(|db| db.needs_duplicate_index(&id))? {
            self.write(|db| db.ensure_duplicate_index(&id))?;
        }
        self.read(|db| db.duplicate_snapshot(&id))
    }
    pub fn duplicate_snapshot(&self, id: &str) -> Result<Option<duplicates::DuplicateJobSnapshot>> {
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
    ) -> Result<duplicates::DuplicateGroupsPage> {
        self.read(|db| db.duplicate_groups_page(id, revision, cursor, limit))
    }
    pub fn duplicate_member_by_id(
        &self,
        id: &str,
        revision: &str,
        item: &str,
    ) -> Result<Option<(String, duplicates::DuplicateFile)>> {
        self.read(|db| db.duplicate_member_by_id(id, revision, item))
    }
    pub fn duplicate_members_page(
        &self,
        id: &str,
        revision: &str,
        group: &str,
        cursor: usize,
        limit: usize,
    ) -> Result<duplicates::DuplicateMembersPage> {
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
    #[allow(dead_code)]
    pub fn list_runs_filtered(
        &self,
        pair_id: Option<&str>,
        hide_unchanged: bool,
    ) -> Result<(Vec<RunReport>, u64)> {
        self.read(|db| db.list_run_json_filtered(pair_id, hide_unchanged, true))
    }
    pub fn list_runs_filtered_only(
        &self,
        pair_id: Option<&str>,
        hide_unchanged: bool,
    ) -> Result<Vec<RunReport>> {
        self.read(|db| db.list_run_json_filtered(pair_id, hide_unchanged, false))
            .map(|(runs, _)| runs)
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
                let bytes: Option<i64> = row.get(6).map_err(|e| e.to_string())?;
                let item = RunItem {
                    id: row.get(0).map_err(|e| e.to_string())?,
                    run_id: row.get(1).map_err(|e| e.to_string())?,
                    path: row.get(2).map_err(|e| e.to_string())?,
                    action: row.get(3).map_err(|e| e.to_string())?,
                    status: row.get(4).map_err(|e| e.to_string())?,
                    message: row.get(5).map_err(|e| e.to_string())?,
                    bytes: bytes.map(|b| b as u64),
                };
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

fn same_sync_scope(a: &FolderPair, b: &FolderPair) -> bool {
    a.left_path == b.left_path
        && a.right_path == b.right_path
        && a.mode == b.mode
        && a.filters == b.filters
}

impl DatabaseHandle for Database {
    fn load_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
    ) -> Result<SyncBaselineView> {
        Database::load_sync_baseline(self, pair, root_keys)
    }
    fn save_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
    ) -> Result<bool> {
        Database::save_sync_baseline(
            self,
            pair,
            root_keys,
            expected_generation,
            expected_revision,
            entries,
        )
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
    fn latest_snapshot(&self, pair_id: &str) -> Result<Option<Snapshot>> {
        Database::latest_snapshot(self, pair_id)
    }
    fn save_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        Database::save_snapshot(self, snapshot)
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
    fn save_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
    ) -> Result<bool> {
        let roots = serde_json::to_string(root_keys)?;
        let json = serde_json::to_string(entries)?;
        self.write(|db| {
            db.save_sync_baseline_json(pair, &roots, expected_generation, expected_revision, &json)
        })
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
    fn latest_snapshot(&self, pair_id: &str) -> Result<Option<Snapshot>> {
        self.latest_snapshot(pair_id)
    }
    fn save_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        let entries_json = serde_json::to_string(&snapshot.entries)?;
        self.write(|db| db.save_snapshot_json(snapshot, &entries_json))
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
    fn save_sync_baseline(
        &self,
        pair: &FolderPair,
        root_keys: &[String; 2],
        expected_generation: &str,
        expected_revision: Option<&str>,
        entries: &[(FileEntry, FileEntry)],
    ) -> Result<bool> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.save_sync_baseline(
            pair,
            root_keys,
            expected_generation,
            expected_revision,
            entries,
        )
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
    fn latest_snapshot(&self, pair_id: &str) -> Result<Option<Snapshot>> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.latest_snapshot(pair_id)
    }
    fn save_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.save_snapshot(snapshot)
    }
    fn save_run(&self, report: &RunReport) -> Result<()> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.save_run(report)
    }
    fn insert_run_items(&self, items: &[RunItem]) -> Result<()> {
        self.lock().map_err(|_| rusqlite::Error::InvalidQuery)?.insert_run_items(items)
    }
}

pub fn new_pair_id() -> String {
    Uuid::new_v4().to_string()
}

#[allow(clippy::too_many_arguments)]
fn row_to_pair(
    id: String,
    name: String,
    left_path: String,
    right_path: String,
    mode: String,
    filters_json: String,
    conflict_policy: String,
    enabled: i64,
    watch_enabled: i64,
    schedule_enabled: i64,
    schedule_cron: Option<String>,
    created_at: i64,
    updated_at: i64,
    continue_on_error: i64,
) -> Result<FolderPair> {
    Ok(FolderPair {
        id,
        name,
        left_path,
        right_path,
        mode: str_to_sync_mode(&mode)?,
        filters: serde_json::from_str(&filters_json)?,
        conflict_policy: str_to_conflict_policy(&conflict_policy)?,
        enabled: enabled != 0,
        continue_on_error: continue_on_error != 0,
        watch_enabled: watch_enabled != 0,
        schedule_enabled: schedule_enabled != 0,
        schedule_cron,
        created_at,
        updated_at,
    })
}

fn row_to_duplicate_scan(row: &rusqlite::Row<'_>) -> Result<DuplicateScanJob> {
    let mode: String = row.get(2)?;
    let status: String = row.get(3)?;
    let phase: Option<String> = row.get(4)?;
    let result_json: Option<String> = row.get(13)?;
    let mode = duplicates::mode_from_str(&mode).map_err(rusqlite::Error::InvalidParameterName)?;
    let status =
        duplicates::status_from_str(&status).map_err(rusqlite::Error::InvalidParameterName)?;
    let phase = duplicates::phase_from_str(phase).map_err(rusqlite::Error::InvalidParameterName)?;
    let result = result_json.map(|json| serde_json::from_str(&json)).transpose()?;

    Ok(DuplicateScanJob {
        id: row.get(0)?,
        attempt: row.get::<_, i64>(17)? as u64,
        sequence: row.get::<_, i64>(18)? as u64,
        root: row.get(1)?,
        mode,
        status,
        phase,
        files_found: row.get::<_, i64>(5)? as u64,
        total_files: row.get::<_, Option<i64>>(6)?.map(|value| value as u64),
        hashed_files: row.get::<_, i64>(7)? as u64,
        hash_total: row.get::<_, Option<i64>>(8)?.map(|value| value as u64),
        bytes_processed: row.get::<_, i64>(9)? as u64,
        bytes_total: row.get::<_, Option<i64>>(10)?.map(|value| value as u64),
        current_path: row.get(11)?,
        cancel_requested: row.get::<_, i64>(12)? != 0,
        result,
        error: row.get(14)?,
        started_at: row.get(15)?,
        updated_at: row.get(16)?,
    })
}

fn sync_mode_to_str(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::Synchronize => "synchronize",
        SyncMode::Echo => "echo",
        SyncMode::Contribute => "contribute",
    }
}

fn str_to_sync_mode(value: &str) -> Result<SyncMode> {
    match value {
        "synchronize" => Ok(SyncMode::Synchronize),
        "echo" => Ok(SyncMode::Echo),
        "contribute" => Ok(SyncMode::Contribute),
        other => {
            Err(PersistenceError::Database(rusqlite::Error::InvalidParameterName(other.into())))
        }
    }
}

fn conflict_policy_to_str(policy: ConflictPolicy) -> &'static str {
    match policy {
        ConflictPolicy::NewerWins => "newerWins",
        ConflictPolicy::Left => "left",
        ConflictPolicy::Right => "right",
        ConflictPolicy::KeepBoth => "keepBoth",
        ConflictPolicy::Ask => "ask",
    }
}

fn str_to_conflict_policy(value: &str) -> Result<ConflictPolicy> {
    match value {
        "newerWins" => Ok(ConflictPolicy::NewerWins),
        "left" => Ok(ConflictPolicy::Left),
        "right" => Ok(ConflictPolicy::Right),
        "keepBoth" => Ok(ConflictPolicy::KeepBoth),
        "ask" => Ok(ConflictPolicy::Ask),
        other => {
            Err(PersistenceError::Database(rusqlite::Error::InvalidParameterName(other.into())))
        }
    }
}

fn run_status_to_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::CompletedWithErrors => "completedWithErrors",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
        RunStatus::Interrupted => "interrupted",
    }
}

#[cfg(test)]
#[path = "persistence_tests.rs"]
mod tests;
