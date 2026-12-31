use std::collections::HashMap;

use rusqlite::params;
use uuid::Uuid;

use crate::models::{ConflictPolicy, FolderPair, SyncMode};

use super::{Database, PersistenceError, Result, RECLAIM_PAGE_BUDGET};

impl Database {
    const PAIR_COLUMNS: &'static str =
        "id, name, left_path, right_path, mode, filters_json, conflict_policy,
        enabled, watch_enabled, schedule_enabled, schedule_cron, created_at, updated_at,
        continue_on_error";

    pub fn list_pairs(&self) -> Result<Vec<FolderPair>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM pairs ORDER BY name COLLATE NOCASE",
            Self::PAIR_COLUMNS
        ))?;
        let mut rows = stmt.query([])?;
        let mut pairs = Vec::new();
        while let Some(row) = rows.next()? {
            pairs.push(row_to_pair(row)?);
        }
        Ok(pairs)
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

    pub fn save_pair(&self, pair: &FolderPair) -> Result<FolderPair> {
        let filters_json = serde_json::to_string(&pair.filters)?;
        let mode = sync_mode_to_str(pair.mode);
        let conflict_policy = conflict_policy_to_str(pair.conflict_policy);

        let tx = self.immediate_tx()?;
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

    pub fn delete_pair(&self, id: &str) -> Result<()> {
        let changed = self.conn.execute("DELETE FROM pairs WHERE id = ?1", params![id])?;
        if changed == 0 {
            return Err(PersistenceError::PairNotFound(id.to_string()));
        }
        Self::reclaim_sqlite_pages(&self.conn, RECLAIM_PAGE_BUDGET, false);
        Ok(())
    }

    pub fn get_pair(&self, id: &str) -> Result<Option<FolderPair>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {} FROM pairs WHERE id = ?1", Self::PAIR_COLUMNS))?;
        let mut rows = stmt.query(params![id])?;
        rows.next()?.map(row_to_pair).transpose()
    }
}

pub(super) fn same_sync_scope(a: &FolderPair, b: &FolderPair) -> bool {
    a.left_path == b.left_path
        && a.right_path == b.right_path
        && a.mode == b.mode
        && a.filters == b.filters
}

pub fn new_pair_id() -> String {
    Uuid::new_v4().to_string()
}

fn row_to_pair(row: &rusqlite::Row<'_>) -> Result<FolderPair> {
    let mode: String = row.get(4)?;
    let filters_json: String = row.get(5)?;
    let conflict_policy: String = row.get(6)?;
    Ok(FolderPair {
        id: row.get(0)?,
        name: row.get(1)?,
        left_path: row.get(2)?,
        right_path: row.get(3)?,
        mode: str_to_sync_mode(&mode)?,
        filters: serde_json::from_str(&filters_json)?,
        conflict_policy: str_to_conflict_policy(&conflict_policy)?,
        enabled: row.get::<_, i64>(7)? != 0,
        watch_enabled: row.get::<_, i64>(8)? != 0,
        schedule_enabled: row.get::<_, i64>(9)? != 0,
        schedule_cron: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
        continue_on_error: row.get::<_, i64>(13)? != 0,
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
