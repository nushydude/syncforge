use std::path::Path;

use rusqlite::Connection;

use crate::duplicates;

use super::{
    Database, Result, AUTO_VACUUM_MIGRATION_MAX_BYTES, IDLE_RECLAIM_PAGE_BUDGET,
    RUN_ITEMS_RETAIN_MAX, SCHEMA_VERSION,
};

impl Database {
    /// Reclaim free pages outside any open transaction, then checkpoint WAL.
    /// Routine post-run paths pass `truncate = false` (`PASSIVE`) so they never block
    /// on concurrent export readers; idle/startup reclamation passes `truncate = true` (`TRUNCATE`).
    pub(crate) fn reclaim_sqlite_pages(conn: &Connection, max_pages: usize, truncate: bool) {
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

    /// Converts a database from `auto_vacuum = NONE` to `INCREMENTAL` via one-time `VACUUM`
    /// when its file size is within `AUTO_VACUUM_MIGRATION_MAX_BYTES`.
    /// Returns `Ok(true)` if `auto_vacuum` is incremental (or skipped due to size),
    /// or `Err` if `VACUUM` itself failed.
    pub(crate) fn ensure_incremental_auto_vacuum(
        conn: &Connection,
        db_path: &Path,
    ) -> std::result::Result<(), rusqlite::Error> {
        let auto_vacuum: i64 =
            conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0)).unwrap_or(0);
        if auto_vacuum != 2 {
            let db_bytes = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(u64::MAX);
            if db_bytes <= AUTO_VACUUM_MIGRATION_MAX_BYTES {
                conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")?;
            }
        }
        Ok(())
    }

    fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
        let exists: bool = conn.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1)"),
            [column],
            |r| r.get(0),
        )?;
        if !exists {
            conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), [])?;
        }
        Ok(())
    }

    pub(super) fn migrate(&self, path: &Path) -> Result<()> {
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
            self.migrate_pair_columns()?;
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
            let tx = self.immediate_tx()?;
            Self::delete_stale_duplicate_index(&tx, job_id, revision)?;
            tx.commit()?;
        }
        {
            let tx = self.immediate_tx()?;
            tx.execute(
                "UPDATE duplicate_scans SET result_json = NULL WHERE summary_json IS NOT NULL AND result_json IS NOT NULL",
                [],
            )?;
            Self::prune_duplicate_scans(&tx)?;
            tx.commit()?;
        }
        Self::prune_excess_run_items(&self.conn, RUN_ITEMS_RETAIN_MAX, Some(10))?;

        // Convert small/medium pre-0.16.2 databases from auto_vacuum=NONE to INCREMENTAL
        // *before* advancing user_version=2 so transient VACUUM failures (e.g. low disk)
        // retry cleanly on the next startup while the already-empty deletes stay instant.
        // Databases > 256 MiB intentionally skip startup VACUUM and reclaim via WAL truncation.
        if let Err(err) = Self::ensure_incremental_auto_vacuum(&self.conn, path) {
            eprintln!("SyncForge: deferring v2 auto_vacuum conversion after VACUUM error: {err}");
            Self::reclaim_sqlite_pages(&self.conn, IDLE_RECLAIM_PAGE_BUDGET, true);
            return Ok(());
        }

        self.conn.execute_batch("PRAGMA user_version = 2;")?;
        Self::reclaim_sqlite_pages(&self.conn, IDLE_RECLAIM_PAGE_BUDGET, true);
        Ok(())
    }

    fn migrate_pair_columns(&self) -> Result<()> {
        let tx = self.immediate_tx()?;
        for (column, definition) in [
            ("watch_enabled", "INTEGER NOT NULL DEFAULT 0"),
            ("schedule_enabled", "INTEGER NOT NULL DEFAULT 0"),
            ("schedule_cron", "TEXT"),
            ("continue_on_error", "INTEGER NOT NULL DEFAULT 1"),
        ] {
            Self::ensure_column(&tx, "pairs", column, definition)?;
        }
        tx.commit()?;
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
            Self::ensure_column(&self.conn, "duplicate_scans", column, definition)?;
        }
        Self::ensure_column(&self.conn, "duplicate_member_index", "item_id", "TEXT")?;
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
}
