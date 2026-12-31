use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

use crate::duplicates::{self, DuplicateScanJob};

use super::{Database, Result, DUPLICATE_SCAN_RETAIN_COUNT, RECLAIM_PAGE_BUDGET};

impl Database {
    pub(super) fn delete_stale_duplicate_index(
        conn: &Connection,
        job_id: &str,
        keep_revision: &str,
    ) -> Result<()> {
        conn.execute(
            "DELETE FROM duplicate_member_index WHERE job_id = ?1 AND revision <> ?2",
            params![job_id, keep_revision],
        )?;
        conn.execute(
            "DELETE FROM duplicate_group_index WHERE job_id = ?1 AND revision <> ?2",
            params![job_id, keep_revision],
        )?;
        conn.execute(
            "DELETE FROM duplicate_result_index WHERE job_id = ?1 AND revision <> ?2",
            params![job_id, keep_revision],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub fn save_duplicate_scan(&self, job: &DuplicateScanJob) -> Result<()> {
        let result_json = job.result.as_ref().map(serde_json::to_string).transpose()?;
        self.save_duplicate_scan_json(job, result_json.as_deref()).map(|_| ())
    }

    pub(super) fn save_duplicate_scan_json(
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

    pub(super) fn prune_duplicate_scans(tx: &rusqlite::Transaction<'_>) -> Result<bool> {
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
        let tx = self.immediate_tx()?;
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
        Self::delete_stale_duplicate_index(tx, job_id, &revision)?;
        let summary = duplicates::DuplicateResultSummary::from_result(job_id, result);
        tx.execute(
            "UPDATE duplicate_scans SET summary_json=?1, result_json=NULL WHERE id=?2",
            params![serde_json::to_string(&summary)?, job_id],
        )?;
        Ok(revision)
    }

    pub(super) fn ensure_duplicate_index(&self, job_id: &str) -> Result<Option<String>> {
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

    pub(super) fn duplicate_groups_page(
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

    pub(super) fn duplicate_member_by_id(
        &self,
        job_id: &str,
        revision: &str,
        item_id: &str,
    ) -> Result<Option<(String, duplicates::DuplicateFile)>> {
        self.validate_duplicate_revision(job_id, revision)?;
        let row: Option<(String,String)> = self.conn.query_row("SELECT group_id,file_json FROM duplicate_member_index WHERE job_id=?1 AND revision=?2 AND item_id=?3", params![job_id,revision,item_id], |r| Ok((r.get(0)?,r.get(1)?))).optional()?;
        row.map(|(id, json)| Ok((id, serde_json::from_str(&json)?))).transpose()
    }

    pub(super) fn duplicate_members_page(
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

    pub(super) fn duplicate_snapshot(
        &self,
        id: &str,
    ) -> Result<Option<duplicates::DuplicateJobSnapshot>> {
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
    pub(super) fn latest_duplicate_id(&self) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT id FROM duplicate_scans ORDER BY sequence DESC,updated_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub(super) fn interrupt_abandoned_duplicate(&self, id: &str, attempt: u64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE duplicate_sequence SET value=value+1 WHERE id=1", [])?;
        tx.execute("UPDATE duplicate_scans SET status='interrupted',phase=NULL,cancel_requested=0,error='Scan stopped before its results could be saved. Scan again.',sequence=(SELECT value FROM duplicate_sequence WHERE id=1) WHERE id=?1 AND attempt=?2 AND status='running'", params![id,attempt as i64])?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn request_duplicate_cancel(&self, id: &str, attempt: u64) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE duplicate_sequence SET value=value+1 WHERE id=1", [])?;
        let changed = tx.execute("UPDATE duplicate_scans SET cancel_requested=1, sequence=(SELECT value FROM duplicate_sequence WHERE id=1) WHERE id=?1 AND attempt=?2 AND status='running' AND cancel_requested=0", params![id,attempt as i64])?;
        tx.commit()?;
        Ok(changed == 1)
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

    pub(super) fn needs_duplicate_index(&self, id: &str) -> Result<bool> {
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
