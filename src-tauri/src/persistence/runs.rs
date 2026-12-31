use rusqlite::{params, Connection, OptionalExtension};

use crate::models::{RunItem, RunReport, RunStatus};

use super::{
    Database, Result, HISTORY_RUNS_LIMIT, RECLAIM_PAGE_BUDGET, RUN_ITEMS_PAGE_MAX,
    RUN_ITEMS_RETAIN_MAX, RUN_RETAIN_PER_PAIR,
};
#[cfg(test)]
use super::{FAIL_NEXT_RUN_ITEM_BATCH, RUN_ITEM_BATCH_INSERTS};

impl Database {
    pub(super) fn prune_excess_run_items(
        conn: &Connection,
        max_items: i64,
        checkpoint_every: Option<usize>,
    ) -> Result<bool> {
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
        let mut runs_pruned = 0usize;
        let mut del_stmt = conn.prepare_cached("DELETE FROM run_items WHERE run_id = ?1")?;
        for (run_id, count) in candidates {
            if remaining <= max_items {
                break;
            }
            let removed = del_stmt.execute(params![run_id])?;
            if removed > 0 {
                pruned = true;
                runs_pruned += 1;
                remaining = remaining.saturating_sub(count);
                if let Some(interval) = checkpoint_every {
                    if runs_pruned.is_multiple_of(interval) {
                        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
                    }
                }
            }
        }
        Ok(pruned)
    }

    pub(super) fn row_to_run_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunItem> {
        let bytes: Option<i64> = row.get(6)?;
        Ok(RunItem {
            id: row.get(0)?,
            run_id: row.get(1)?,
            path: row.get(2)?,
            action: row.get(3)?,
            status: row.get(4)?,
            message: row.get(5)?,
            bytes: bytes.map(|b| b as u64),
        })
    }

    pub(super) fn save_run_in_tx(
        conn: &Connection,
        report: &RunReport,
        summary_json: &str,
    ) -> Result<bool> {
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
            let trimmed_items = Self::prune_excess_run_items(conn, RUN_ITEMS_RETAIN_MAX, None)?;
            return Ok(deleted > 0 || trimmed_items);
        }
        Ok(false)
    }

    pub(super) fn save_run_json(&self, report: &RunReport, summary_json: &str) -> Result<()> {
        let tx = self.immediate_tx()?;
        let pruned = Self::save_run_in_tx(&tx, report, summary_json)?;
        tx.commit()?;
        if pruned && self.conn.is_autocommit() {
            Self::reclaim_sqlite_pages(&self.conn, RECLAIM_PAGE_BUDGET, false);
        }
        Ok(())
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
    #[cfg(test)]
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
    #[cfg(test)]
    pub fn list_runs(&self, pair_id: Option<&str>) -> Result<Vec<RunReport>> {
        self.list_run_json(pair_id)?
            .into_iter()
            .map(|json| serde_json::from_str(&json).map_err(Into::into))
            .collect()
    }

    pub(super) fn list_run_json_filtered(&self, pair_id: Option<&str>) -> Result<Vec<RunReport>> {
        let mut stmt = match pair_id {
            Some(_) => self.conn.prepare(
                "SELECT summary_json FROM runs WHERE pair_id = ?1 ORDER BY started_at DESC",
            )?,
            None => self.conn.prepare("SELECT summary_json FROM runs ORDER BY started_at DESC")?,
        };
        let mut reports = Vec::new();
        let limit = HISTORY_RUNS_LIMIT as usize;
        let mut push_row = |json: String| -> Result<bool> {
            let report: RunReport = serde_json::from_str(&json)?;
            let is_unchanged = report.status == crate::models::RunStatus::Completed
                && report.files_copied == 0
                && report.files_deleted == 0;
            if is_unchanged {
                return Ok(false);
            }
            reports.push(report);
            Ok(reports.len() >= limit)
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
        Ok(reports)
    }

    pub(super) fn list_run_json(&self, pair_id: Option<&str>) -> Result<Vec<String>> {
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

    pub(super) fn get_run_json(&self, run_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT summary_json FROM runs WHERE id = ?1", params![run_id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(Into::into)
    }

    pub(super) fn latest_run_json(&self) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT summary_json FROM runs ORDER BY started_at DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    #[cfg(test)]
    pub fn get_run(&self, run_id: &str) -> Result<Option<RunReport>> {
        self.get_run_json(run_id)?
            .map(|json| serde_json::from_str(&json).map_err(Into::into))
            .transpose()
    }

    #[cfg(test)]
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
            items.push(Self::row_to_run_item(row)?);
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
            items.push(Self::row_to_run_item(row)?);
        }
        let has_more = items.len() > limit;
        items.truncate(limit);
        Ok((items, has_more))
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
