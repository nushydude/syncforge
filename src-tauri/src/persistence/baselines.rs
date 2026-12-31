use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::models::{FileEntry, FolderPair, RunReport, RunStatus, SyncBaseline, SyncBaselineView};

use super::pairs::same_sync_scope;
use super::{Database, RawBaselineRow, Result, RECLAIM_PAGE_BUDGET};

impl Database {
    pub(super) fn try_read_sync_baseline_raw(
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

    pub(super) fn load_sync_baseline_raw(
        &self,
        pair: &FolderPair,
        roots: &str,
    ) -> Result<Option<RawBaselineRow>> {
        let tx = self.immediate_tx()?;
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

    pub(super) fn decode_sync_baseline(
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

    #[cfg(test)]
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

    #[cfg(test)]
    fn save_sync_baseline_json(
        &self,
        pair: &FolderPair,
        roots: &str,
        expected_generation: &str,
        expected_revision: Option<&str>,
        json: &str,
    ) -> Result<bool> {
        let tx = self.immediate_tx()?;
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
    pub(super) fn save_sync_baseline_and_run_json(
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
        let tx = self.immediate_tx()?;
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
}
