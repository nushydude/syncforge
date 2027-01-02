use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension};
use tauri::{AppHandle, Emitter};

use crate::state::{HeavyJobKind, WorkCoordinator, WorkRequest};

use super::actions::fingerprint;
use super::db::{
    bytes_path, display, modified_ms, path_bytes, path_key_upper_bound, sql_error, status_text,
    IndexRollback,
};
use super::models::{BatchCounters, BatchIssue, ScanSnapshot, ScanStatus, SnifferError};
use super::{
    ProgressSink, SnifferService, INDEX_BUDGET_BYTES, ISSUE_DETAIL_LIMIT, PROGRESS_EVENT,
    PROGRESS_INTERVAL,
};

#[derive(Clone, Copy)]
pub(super) struct BatchParent<'a> {
    pub(super) scan_id: &'a str,
    pub(super) parent: i64,
    pub(super) depth: i64,
}

#[derive(Clone, Copy)]
struct NodeParent<'a> {
    scan_id: &'a str,
    parent: i64,
    parent_key: &'a str,
    depth: i64,
}

struct NodeRecord<'a> {
    path: &'a Path,
    kind: &'a str,
    size: u64,
    meta: &'a fs::Metadata,
    state: &'a str,
}

impl SnifferService {
    pub(super) fn run_scan(
        self: Arc<Self>,
        id: String,
        root: PathBuf,
        cancel: Arc<AtomicBool>,
        app: AppHandle,
        coordinator: Arc<WorkCoordinator>,
    ) {
        let emit = |snapshot: &ScanSnapshot| {
            let _ = app.emit(PROGRESS_EVENT, snapshot);
        };
        let mut permit = None;
        while permit.is_none() && !cancel.load(Ordering::Acquire) {
            permit = match coordinator.try_acquire(WorkRequest::new(
                Vec::new(),
                false,
                HeavyJobKind::Sniffer,
            )) {
                Ok(permit) => permit,
                Err(error) => {
                    self.finish(&id, ScanStatus::Failed, Some(sql_error("scan", error)), &emit);
                    return;
                }
            };
            if permit.is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        if cancel.load(Ordering::Acquire) {
            self.finish(&id, ScanStatus::Cancelled, None, &emit);
            return;
        }
        self.update_job(&id, &emit, true, |s| {
            s.status = ScanStatus::Scanning;
        });
        let result = self.traverse(&id, &root, &cancel, &emit).and_then(|()| {
            if !cancel.load(Ordering::Acquire) {
                self.publish_refresh(&id, &cancel)?;
            }
            Ok(())
        });
        drop(permit);
        match result {
            Ok(()) if cancel.load(Ordering::Acquire) => {
                self.finish(&id, ScanStatus::Cancelled, None, &emit)
            }
            Ok(()) => self.finish(&id, ScanStatus::Completed, None, &emit),
            Err(_e) if cancel.load(Ordering::Acquire) => {
                self.finish(&id, ScanStatus::Cancelled, None, &emit)
            }
            Err(e) => self.finish(&id, ScanStatus::Failed, Some(e), &emit),
        }
    }

    pub(super) fn publish_refresh(
        &self,
        scan: &str,
        cancel: &AtomicBool,
    ) -> Result<(), SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("refresh", e))?;
        let _rollback = IndexRollback(&self.db);
        let refresh = self
            .jobs
            .lock()
            .map_err(|e| sql_error("refresh", e))?
            .get(scan)
            .and_then(|job| job.refresh.clone());
        let Some((old_scan, old_directory)) = refresh else {
            return Ok(());
        };
        let old = self.get(Some(&old_scan))?.ok_or_else(|| {
            SnifferError::new("expired", "refresh", false, "Previous scan expired.")
        })?;
        let staged =
            self.get(Some(scan))?.ok_or_else(|| sql_error("refresh", "Missing staged scan"))?;
        let staged_root = staged
            .root_node_id
            .as_deref()
            .and_then(|value| value.parse::<i64>().ok())
            .ok_or_else(|| sql_error("refresh", "Missing staged root"))?;
        let db = self.db.lock().map_err(|e| sql_error("refresh", e))?;
        let (old_key, old_parent): (String, Option<i64>) = db
            .query_row(
                "SELECT path_key,parent_id FROM nodes WHERE scan_id=?1 AND id=?2",
                params![old_scan, old_directory],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|e| sql_error("refresh", e))?;
        let offset: i64 = db
            .query_row("SELECT COALESCE(MAX(id),0) FROM nodes", [], |r| r.get(0))
            .map_err(|e| sql_error("refresh", e))?;
        let old_root = old
            .root_node_id
            .as_deref()
            .and_then(|value| value.parse::<i64>().ok())
            .ok_or_else(|| sql_error("refresh", "Missing old root"))?;
        let new_root = if old_parent.is_none() {
            staged_root
        } else {
            offset
                .checked_add(old_root)
                .ok_or_else(|| sql_error("refresh", "Node identity overflow"))?
        };
        let root_native: Vec<u8> = db
            .query_row("SELECT root_native FROM scans WHERE id=?1", [&old_scan], |r| r.get(0))
            .map_err(|e| sql_error("refresh", e))?;
        let staged_retained: i64 = db
            .query_row("SELECT COUNT(*) FROM issues WHERE scan_id=?1", [scan], |r| r.get(0))
            .map_err(|e| sql_error("refresh", e))?;
        if cancel.load(Ordering::Acquire) {
            return Err(SnifferError::new(
                "cancelled",
                "refresh",
                false,
                "Refresh cancelled before publishing.",
            ));
        }
        if self.index_bytes() > INDEX_BUDGET_BYTES {
            return Err(SnifferError::new(
                "resourceLimit",
                "refresh",
                false,
                "Folder Sniffer's index budget was reached before publishing this refresh.",
            ));
        }
        let old_key_upper = path_key_upper_bound(&old_key);
        db.execute_batch("BEGIN IMMEDIATE").map_err(|e| sql_error("refresh", e))?;
        let result = (|| -> Result<(), SnifferError> {
            db.execute("INSERT INTO nodes(id,scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files,folders,modified_at,state,fingerprint,extension,own_incomplete) SELECT id+?1,?2,CASE WHEN parent_id IS NULL THEN NULL ELSE parent_id+?1 END,name_display,path_display,path_native,path_key,depth,kind,size,files,folders,modified_at,state,fingerprint,extension,own_incomplete FROM nodes WHERE scan_id=?3 AND NOT (path_key >= ?4 AND path_key < ?5)",params![offset,scan,old_scan,old_key,old_key_upper]).map_err(|e|sql_error("refresh",e))?;
            db.execute(
                "UPDATE nodes SET parent_id=?2 WHERE id=?1",
                params![staged_root, old_parent.map(|parent| parent + offset)],
            )
            .map_err(|e| sql_error("refresh", e))?;
            db.execute("WITH RECURSIVE tree(id,key,depth) AS (SELECT id,'/',0 FROM nodes WHERE scan_id=?1 AND parent_id IS NULL UNION ALL SELECT n.id,tree.key||n.id||'/',tree.depth+1 FROM nodes n JOIN tree ON n.parent_id=tree.id WHERE n.scan_id=?1) UPDATE nodes SET path_key=(SELECT key FROM tree WHERE tree.id=nodes.id),depth=(SELECT depth FROM tree WHERE tree.id=nodes.id) WHERE scan_id=?1",[scan]).map_err(|e|sql_error("refresh",e))?;
            db.execute("INSERT INTO issues(scan_id,node_id,category,path_display,code,message) SELECT ?1,CASE WHEN i.node_id IS NULL THEN NULL ELSE i.node_id+?2 END,i.category,i.path_display,i.code,i.message FROM issues i LEFT JOIN nodes n ON n.id=i.node_id WHERE i.scan_id=?3 AND (i.node_id IS NULL OR NOT (n.path_key >= ?4 AND n.path_key < ?5))",params![scan,offset,old_scan,old_key,old_key_upper]).map_err(|e|sql_error("refresh",e))?;
            db.execute(
                "UPDATE scans SET root_display=?2,root_native=?3,root_node_id=?4,published=1 WHERE id=?1",
                params![scan, old.root, root_native, new_root],
            )
            .map_err(|e| sql_error("refresh", e))?;
            if cancel.load(Ordering::Acquire) {
                return Err(SnifferError::new(
                    "cancelled",
                    "refresh",
                    false,
                    "Refresh cancelled before publishing.",
                ));
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = db.execute_batch("ROLLBACK");
            return result;
        }
        drop(db);
        if let Err(error) = self.aggregate_ancestors(scan, staged_root) {
            let _ = self.db.lock().map(|db| db.execute_batch("ROLLBACK"));
            return Err(error);
        }
        let db = self.db.lock().map_err(|e| sql_error("refresh", e))?;
        let (bytes, files, folders, root_state): (i64, i64, i64, String) = db
            .query_row("SELECT size,files,folders,state FROM nodes WHERE id=?1", [new_root], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map_err(|e| sql_error("refresh", e))?;
        let merged_retained: i64 = db
            .query_row("SELECT COUNT(*) FROM issues WHERE scan_id=?1", [scan], |r| r.get(0))
            .map_err(|e| sql_error("refresh", e))?;
        let staged_total = staged.issue_count.parse::<i64>().unwrap_or(staged_retained);
        let issues = merged_retained
            .checked_add(staged_total.saturating_sub(staged_retained))
            .ok_or_else(|| sql_error("refresh", "Issue counter overflow"))?;
        db.execute(
            "DELETE FROM issues WHERE scan_id=?1 AND id NOT IN (SELECT id FROM issues WHERE scan_id=?1 ORDER BY id LIMIT ?2)",
            params![scan, ISSUE_DETAIL_LIMIT],
        )
        .map_err(|e| sql_error("refresh", e))?;
        if cancel.load(Ordering::Acquire) {
            let _ = db.execute_batch("ROLLBACK");
            return Err(SnifferError::new(
                "cancelled",
                "refresh",
                false,
                "Refresh cancelled before publishing.",
            ));
        }
        db.execute_batch("COMMIT").map_err(|e| sql_error("refresh", e))?;
        drop(db);
        self.update_job_quiet(scan, |snapshot| {
            snapshot.root = old.root;
            snapshot.root_node_id = Some(new_root.to_string());
            snapshot.refreshed_directory_id = Some(staged_root.to_string());
            snapshot.logical_bytes = bytes.to_string();
            snapshot.files_visited = files.to_string();
            snapshot.folders_visited = folders.to_string();
            snapshot.issue_count = issues.to_string();
            snapshot.coverage_complete = root_state == "complete";
            snapshot.stale |= old.stale && old_parent.is_some();
            snapshot.revision += 1;
        });
        Ok(())
    }

    pub(super) fn traverse(
        &self,
        scan_id: &str,
        root: &Path,
        cancel: &AtomicBool,
        app: ProgressSink<'_>,
    ) -> Result<(), SnifferError> {
        let root_meta = fs::symlink_metadata(root)
            .map_err(|e| SnifferError::new("permissionDenied", "scan", true, e.to_string()))?;
        let root_id = {
            let db = self.db.lock().map_err(|e| sql_error("scan", e))?;
            db.execute("INSERT INTO nodes(scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,modified_at,fingerprint,state) VALUES(?1,NULL,?2,?3,?4,'/',0,'directory',?5,?6,'scanning')",params![scan_id,root.file_name().unwrap_or(root.as_os_str()).to_string_lossy(),display(root),path_bytes(root),modified_ms(&root_meta),fingerprint(root, &root_meta)]).map_err(|e|sql_error("scan",e))?;
            let node = db.last_insert_rowid();
            db.execute("UPDATE scans SET root_node_id=?2 WHERE id=?1", params![scan_id, node])
                .map_err(|e| sql_error("scan", e))?;
            db.execute(
                "INSERT INTO pending_directories VALUES(?1,?2,?3,0)",
                params![scan_id, node, path_bytes(root)],
            )
            .map_err(|e| sql_error("scan", e))?;
            node
        };
        self.update_job(scan_id, app, true, |s| {
            s.root_node_id = Some(root_id.to_string());
        });
        let mut last = Instant::now() - PROGRESS_INTERVAL;
        loop {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            if self.index_bytes() > INDEX_BUDGET_BYTES {
                self.add_issue(
                    scan_id,
                    None,
                    "resourceLimit",
                    root,
                    &std::io::Error::other("Folder Sniffer's 2 GiB index budget was reached"),
                )?;
                return Err(SnifferError::new(
                    "resourceLimit",
                    "scan",
                    false,
                    "Folder Sniffer's index budget was reached. Committed partial results were retained.",
                ));
            }
            let pending: Option<(i64, Vec<u8>, i64)> = {
                let db = self.db.lock().map_err(|e| sql_error("scan", e))?;
                db.query_row("SELECT node_id,path_native,depth FROM pending_directories WHERE scan_id=?1 ORDER BY depth DESC,node_id DESC LIMIT 1",[scan_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(|e|sql_error("scan",e))?
            };
            let Some((parent_id, native, depth)) = pending else {
                break;
            };
            let dir = bytes_path(&native);
            self.update_job(scan_id, app, last.elapsed() >= PROGRESS_INTERVAL, |s| {
                s.current_directory = Some(display(&dir))
            });
            if last.elapsed() >= PROGRESS_INTERVAL {
                last = Instant::now();
            }
            // A queued directory may have been replaced since indexing it.
            let entries = fs::symlink_metadata(&dir).and_then(|metadata| {
                if crate::scanner::is_reparse_link(&dir, &metadata) {
                    Err(std::io::Error::other(
                        "Directory became a link or reparse point and was not followed",
                    ))
                } else {
                    fs::read_dir(&dir)
                }
            });
            match entries {
                Ok(entries) => {
                    let mut batch = Vec::with_capacity(1000);
                    for child in entries {
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        batch.push(child.map(|entry| entry.path()));
                        if batch.len() >= 1000 || last.elapsed() >= PROGRESS_INTERVAL {
                            self.publish_batch(
                                BatchParent { scan_id, parent: parent_id, depth: depth + 1 },
                                &dir,
                                &mut batch,
                                cancel,
                                app,
                            )?;
                            last = Instant::now();
                        }
                    }
                    self.publish_batch(
                        BatchParent { scan_id, parent: parent_id, depth: depth + 1 },
                        &dir,
                        &mut batch,
                        cancel,
                        app,
                    )?;
                }
                Err(e) => self.add_issue(
                    scan_id,
                    Some(parent_id),
                    if e.kind() == std::io::ErrorKind::PermissionDenied {
                        "permissionDenied"
                    } else {
                        "unreadableDirectory"
                    },
                    &dir,
                    &e,
                )?,
            }
            let _publication = self.publication.lock().map_err(|e| sql_error("scan", e))?;
            self.update_job_quiet(scan_id, |s| s.revision += 1);
            let snapshot = self.get(Some(scan_id))?;
            {
                let db = self.db.lock().map_err(|e| sql_error("scan", e))?;
                db.execute_batch("BEGIN IMMEDIATE").map_err(|e| sql_error("scan", e))?;
                let commit_result = (|| -> Result<(), SnifferError> {
                    if !cancel.load(Ordering::Acquire) {
                        db.execute(
                            "DELETE FROM pending_directories WHERE scan_id=?1 AND node_id=?2",
                            params![scan_id, parent_id],
                        )
                        .map_err(|e| sql_error("scan", e))?;
                    }
                    Self::aggregate_ancestors_conn(&db, scan_id, parent_id)?;
                    if let Some(snapshot) = snapshot.as_ref() {
                        Self::persist_snapshot_conn(&db, snapshot)?;
                    }
                    Ok(())
                })();
                if commit_result.is_ok() {
                    db.execute_batch("COMMIT").map_err(|e| sql_error("scan", e))?;
                } else {
                    let _ = db.execute_batch("ROLLBACK");
                }
                commit_result?;
            }
            self.emit_progress_due(scan_id, app);
        }
        Ok(())
    }

    pub(super) fn publish_batch(
        &self,
        target: BatchParent<'_>,
        dir: &Path,
        batch: &mut Vec<std::io::Result<PathBuf>>,
        cancel: &AtomicBool,
        app: ProgressSink<'_>,
    ) -> Result<(), SnifferError> {
        let BatchParent { scan_id: scan, parent, depth } = target;
        if batch.is_empty() {
            return Ok(());
        }
        let _publication = self.publication.lock().map_err(|e| sql_error("scan", e))?;
        let _rollback = IndexRollback(&self.db);
        let previous = self.get(Some(scan))?.ok_or_else(|| sql_error("scan", "Missing job"))?;
        self.db
            .lock()
            .map_err(|e| sql_error("scan", e))?
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| sql_error("scan", e))?;
        let result = (|| {
            if self.index_bytes() > INDEX_BUDGET_BYTES {
                return Err(SnifferError::new("resourceLimit", "scan", false, "Folder Sniffer's index budget was reached. Committed partial results were retained."));
            }
            let mut batch_counters = BatchCounters::default();
            let mut batch_issues: Vec<BatchIssue> = Vec::new();
            {
                let db = self.db.lock().map_err(|e| sql_error("scan", e))?;
                let parent_key: String = db
                    .query_row("SELECT path_key FROM nodes WHERE id=?1", [parent], |r| r.get(0))
                    .map_err(|e| sql_error("scan", e))?;
                let node_parent =
                    NodeParent { scan_id: scan, parent, parent_key: &parent_key, depth };
                for child in batch.drain(..) {
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    match child {
                        Ok(path) => Self::index_child_in_batch(
                            &db,
                            node_parent,
                            &path,
                            &mut batch_counters,
                            &mut batch_issues,
                        )?,
                        Err(error) => batch_issues.push(BatchIssue::from_io(
                            Some(parent),
                            "unreadableDirectory",
                            dir.to_path_buf(),
                            &error,
                        )),
                    }
                }
            }
            self.apply_batch_counters(scan, batch_counters)?;
            if !batch_issues.is_empty() {
                self.record_batch_issues(scan, &batch_issues)?;
            }
            self.aggregate_ancestors(scan, parent)?;
            if cancel.load(Ordering::Acquire) {
                return Err(SnifferError::new(
                    "cancelled",
                    "scan",
                    false,
                    "Scan cancelled before committing this batch.",
                ));
            }
            // The revision is published with the rows, never ahead of them.
            self.update_job_quiet(scan, |snapshot| snapshot.revision += 1);
            let snapshot = self.get(Some(scan))?.ok_or_else(|| sql_error("scan", "Missing job"))?;
            self.persist_snapshot(&snapshot)?;
            self.db
                .lock()
                .map_err(|e| sql_error("scan", e))?
                .execute_batch("COMMIT")
                .map_err(|e| sql_error("scan", e))?;
            self.emit_progress_due(scan, app);
            Ok(())
        })();
        if result.is_err() {
            if let Ok(db) = self.db.lock() {
                let _ = db.execute_batch("ROLLBACK");
            }
            self.update_job_quiet(scan, |snapshot| {
                let status = snapshot.status.clone();
                let revision = snapshot.revision.max(previous.revision);
                *snapshot = previous;
                snapshot.status = status;
                snapshot.revision = revision;
            });
        }
        result
    }

    pub(super) fn aggregate_ancestors(&self, scan: &str, node: i64) -> Result<(), SnifferError> {
        let db = self.db.lock().map_err(|e| sql_error("scan", e))?;
        Self::aggregate_ancestors_conn(&db, scan, node)
    }

    fn aggregate_ancestors_conn(
        db: &Connection,
        scan: &str,
        mut node: i64,
    ) -> Result<(), SnifferError> {
        loop {
            db.execute("UPDATE nodes AS n SET size=COALESCE((SELECT SUM(c.size) FROM nodes c WHERE c.scan_id=n.scan_id AND c.parent_id=n.id),0),files=COALESCE((SELECT SUM(c.files) FROM nodes c WHERE c.scan_id=n.scan_id AND c.parent_id=n.id),0),folders=COALESCE((SELECT SUM(c.folders+CASE WHEN c.kind='directory' THEN 1 ELSE 0 END) FROM nodes c WHERE c.scan_id=n.scan_id AND c.parent_id=n.id),0),state=CASE WHEN n.own_incomplete=1 OR EXISTS(SELECT 1 FROM nodes c WHERE c.scan_id=n.scan_id AND c.parent_id=n.id AND c.state='unreadable') THEN 'unreadable' WHEN EXISTS(SELECT 1 FROM pending_directories p WHERE p.scan_id=n.scan_id AND p.node_id=n.id) OR EXISTS(SELECT 1 FROM nodes c WHERE c.scan_id=n.scan_id AND c.parent_id=n.id AND c.state='scanning') THEN 'scanning' WHEN n.state='partial' OR EXISTS(SELECT 1 FROM nodes c WHERE c.scan_id=n.scan_id AND c.parent_id=n.id AND c.state='partial') THEN 'partial' ELSE 'complete' END WHERE n.scan_id=?1 AND n.id=?2", params![scan,node]).map_err(|e|sql_error("scan",e))?;
            let parent: Option<i64> = db
                .query_row("SELECT parent_id FROM nodes WHERE id=?1", [node], |r| r.get(0))
                .map_err(|e| sql_error("scan", e))?;
            match parent {
                Some(parent) => node = parent,
                None => break,
            }
        }
        Ok(())
    }

    fn index_bytes(&self) -> u64 {
        let main = fs::metadata(&self.db_path).map(|metadata| metadata.len()).unwrap_or(0);
        let wal = fs::metadata(format!("{}-wal", self.db_path.display()))
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        main.saturating_add(wal)
    }

    fn index_child_in_batch(
        db: &Connection,
        parent: NodeParent<'_>,
        path: &Path,
        counters: &mut BatchCounters,
        issues: &mut Vec<BatchIssue>,
    ) -> Result<(), SnifferError> {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                issues.push(BatchIssue::from_io(
                    Some(parent.parent),
                    "unreadableMetadata",
                    path.to_path_buf(),
                    &e,
                ));
                return Ok(());
            }
        };
        if crate::scanner::is_reparse_link(path, &meta) {
            Self::insert_node_in_batch(
                db,
                parent,
                NodeRecord { path, kind: "link", size: 0, meta: &meta, state: "excluded" },
                counters,
            )?;
            issues.push(BatchIssue {
                node: Some(parent.parent),
                category: "skippedLink",
                path: path.to_path_buf(),
                code: None,
                message: "Filesystem link was not followed".into(),
            });
            return Ok(());
        }
        let kind = if meta.is_dir() {
            "directory"
        } else if meta.is_file() {
            "file"
        } else {
            "unsupported"
        };
        let size = if meta.is_file() { meta.len() } else { 0 };
        let node = Self::insert_node_in_batch(
            db,
            parent,
            NodeRecord {
                path,
                kind,
                size,
                meta: &meta,
                state: if kind == "unsupported" { "excluded" } else { "complete" },
            },
            counters,
        )?;
        if kind == "directory" {
            let mut pending_stmt = db
                .prepare_cached("INSERT INTO pending_directories VALUES(?1,?2,?3,?4)")
                .map_err(|e| sql_error("scan", e))?;
            pending_stmt
                .execute(params![parent.scan_id, node, path_bytes(path), parent.depth])
                .map_err(|e| sql_error("scan", e))?;
        }
        if kind == "unsupported" {
            issues.push(BatchIssue {
                node: Some(node),
                category: "unsupportedType",
                path: path.to_path_buf(),
                code: None,
                message: "Unsupported filesystem entry".into(),
            });
        }
        Ok(())
    }

    fn insert_node_in_batch(
        db: &Connection,
        parent: NodeParent<'_>,
        record: NodeRecord<'_>,
        counters: &mut BatchCounters,
    ) -> Result<i64, SnifferError> {
        let NodeParent { scan_id, parent, parent_key, depth } = parent;
        let NodeRecord { path, kind, size, meta, state } = record;
        let indexed_size = i64::try_from(size).map_err(|_| {
            SnifferError::new(
                "resourceLimit",
                "scan",
                false,
                "An item was too large for the Folder Sniffer index.",
            )
        })?;
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        let ext = if kind == "file" {
            path.extension().and_then(OsStr::to_str).map(str::to_lowercase)
        } else {
            None
        };
        let mut insert_stmt = db
            .prepare_cached(
                "INSERT INTO nodes(scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files,modified_at,state,fingerprint,extension) VALUES(?1,?2,?3,?4,?5,'',?6,?7,?8,?9,?10,?11,?12,?13)",
            )
            .map_err(|e| sql_error("scan", e))?;
        insert_stmt
            .execute(params![
                scan_id,
                parent,
                name,
                display(path),
                path_bytes(path),
                depth,
                kind,
                indexed_size,
                if kind == "file" { 1 } else { 0 },
                modified_ms(meta),
                if kind == "directory" { "scanning" } else { state },
                fingerprint(path, meta),
                ext
            ])
            .map_err(|e| sql_error("scan", e))?;
        let id = db.last_insert_rowid();
        let mut key_stmt = db
            .prepare_cached("UPDATE nodes SET path_key=?2 WHERE id=?1")
            .map_err(|e| sql_error("scan", e))?;
        key_stmt
            .execute(params![id, format!("{}{}/", parent_key, id)])
            .map_err(|e| sql_error("scan", e))?;
        if kind == "file" {
            counters.files = counters.files.checked_add(1).ok_or_else(|| {
                SnifferError::new("resourceLimit", "scan", false, "File counter overflowed.")
            })?;
            counters.bytes = counters.bytes.checked_add(size).ok_or_else(|| {
                SnifferError::new("resourceLimit", "scan", false, "Logical byte total overflowed.")
            })?;
        } else if kind == "directory" {
            counters.folders = counters.folders.checked_add(1).ok_or_else(|| {
                SnifferError::new("resourceLimit", "scan", false, "Folder counter overflowed.")
            })?;
        }
        Ok(id)
    }

    fn apply_batch_counters(
        &self,
        scan_id: &str,
        counters: BatchCounters,
    ) -> Result<(), SnifferError> {
        if counters.files == 0 && counters.folders == 0 && counters.bytes == 0 {
            return Ok(());
        }
        let mut jobs = self.jobs.lock().map_err(|e| sql_error("scan", e))?;
        let snapshot =
            &mut jobs.get_mut(scan_id).ok_or_else(|| sql_error("scan", "missing job"))?.snapshot;
        if counters.files > 0 {
            let files = snapshot.files_visited.parse::<u64>().unwrap_or(0);
            let bytes = snapshot.logical_bytes.parse::<u64>().unwrap_or(0);
            snapshot.files_visited = files
                .checked_add(counters.files)
                .ok_or_else(|| {
                    SnifferError::new("resourceLimit", "scan", false, "File counter overflowed.")
                })?
                .to_string();
            snapshot.logical_bytes = bytes
                .checked_add(counters.bytes)
                .ok_or_else(|| {
                    SnifferError::new(
                        "resourceLimit",
                        "scan",
                        false,
                        "Logical byte total overflowed.",
                    )
                })?
                .to_string();
        }
        if counters.folders > 0 {
            let folders = snapshot.folders_visited.parse::<u64>().unwrap_or(0);
            snapshot.folders_visited = folders
                .checked_add(counters.folders)
                .ok_or_else(|| {
                    SnifferError::new("resourceLimit", "scan", false, "Folder counter overflowed.")
                })?
                .to_string();
        }
        Ok(())
    }

    fn record_batch_issues(
        &self,
        scan_id: &str,
        issues: &[BatchIssue],
    ) -> Result<(), SnifferError> {
        let mut issue_counts = Vec::with_capacity(issues.len());
        {
            let mut jobs = self.jobs.lock().map_err(|e| sql_error("scan", e))?;
            let job = jobs.get_mut(scan_id).ok_or_else(|| sql_error("scan", "missing job"))?;
            let mut count = job.snapshot.issue_count.parse::<u64>().unwrap_or(0);
            for issue in issues {
                count = count.checked_add(1).ok_or_else(|| {
                    SnifferError::new("resourceLimit", "scan", false, "Issue counter overflowed.")
                })?;
                if issue.category != "skippedLink" {
                    job.snapshot.coverage_complete = false;
                }
                issue_counts.push(count as i64);
            }
            job.snapshot.issue_count = count.to_string();
        }
        let db = self.db.lock().map_err(|e| sql_error("scan", e))?;
        for (issue, count) in issues.iter().zip(issue_counts) {
            if issue.category != "skippedLink" {
                db.prepare_cached(
                    "UPDATE nodes SET state='unreadable',own_incomplete=1 WHERE scan_id=?1 AND id=?2",
                )
                .map_err(|e| sql_error("scan", e))?
                .execute(params![scan_id, issue.node])
                .map_err(|e| sql_error("scan", e))?;
            }
            if count <= ISSUE_DETAIL_LIMIT {
                db.prepare_cached(
                    "INSERT INTO issues(scan_id,node_id,category,path_display,code,message)VALUES(?1,?2,?3,?4,?5,?6)",
                )
                .map_err(|e| sql_error("scan", e))?
                .execute(params![
                    scan_id,
                    issue.node,
                    issue.category,
                    display(&issue.path),
                    issue.code,
                    issue.message
                ])
                .map_err(|e| sql_error("scan", e))?;
            }
        }
        Ok(())
    }
    fn add_issue(
        &self,
        scan_id: &str,
        node: Option<i64>,
        category: &'static str,
        path: &Path,
        error: &std::io::Error,
    ) -> Result<(), SnifferError> {
        self.record_batch_issues(
            scan_id,
            &[BatchIssue::from_io(node, category, path.to_path_buf(), error)],
        )
    }

    pub(super) fn update_job_quiet(&self, id: &str, f: impl FnOnce(&mut ScanSnapshot)) {
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(j) = jobs.get_mut(id) {
                f(&mut j.snapshot);
            }
        }
    }
    fn emit_progress_due(&self, id: &str, app: ProgressSink<'_>) {
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(job) = jobs.get_mut(id) {
                if job.last_emitted.elapsed() >= PROGRESS_INTERVAL {
                    job.last_emitted = Instant::now();
                    app(&job.snapshot);
                }
            }
        }
    }
    fn update_job(
        &self,
        id: &str,
        app: ProgressSink<'_>,
        emit: bool,
        f: impl FnOnce(&mut ScanSnapshot),
    ) {
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(j) = jobs.get_mut(id) {
                f(&mut j.snapshot);
                if emit {
                    j.last_emitted = Instant::now();
                    j.snapshot.revision += 1;
                    let _ = self.persist_snapshot(&j.snapshot);
                    app(&j.snapshot);
                }
            }
        }
    }
    pub(super) fn finish(
        &self,
        id: &str,
        status: ScanStatus,
        error: Option<SnifferError>,
        app: ProgressSink<'_>,
    ) {
        let _publication = self.publication.lock().unwrap_or_else(|e| e.into_inner());
        self.publication.clear_poison();
        {
            let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
            self.jobs.clear_poison();
            if let Some(j) = jobs.get_mut(id) {
                if j.snapshot.status == ScanStatus::Cancelling && status == ScanStatus::Completed {
                    j.snapshot.status = ScanStatus::Cancelled
                } else {
                    j.snapshot.status = status
                }
                j.snapshot.finished_at = Some(crate::now_millis());
                if j.snapshot.status != ScanStatus::Completed {
                    j.snapshot.coverage_complete = false;
                }
                j.snapshot.current_directory = None;
                j.snapshot.error = error;
                j.snapshot.revision += 1;
                let _ = self.persist_snapshot(&j.snapshot);
                app(&j.snapshot);
            }
        }
        if let Ok(mut active) = self.active.lock() {
            if active.as_deref() == Some(id) {
                *active = None;
            }
        }
        if let Ok(db) = self.db.lock() {
            let _ = db.execute(
                "UPDATE nodes SET state='partial' WHERE scan_id=?1 AND state='scanning'",
                [id],
            );
            let _ = db.execute("DELETE FROM pending_directories WHERE scan_id=?1", [id]);
        }
    }
    fn persist_snapshot(&self, s: &ScanSnapshot) -> Result<(), SnifferError> {
        let db = self.db.lock().map_err(|e| sql_error("scan", e))?;
        Self::persist_snapshot_conn(&db, s)
    }

    pub(super) fn persist_snapshot_conn(
        db: &Connection,
        s: &ScanSnapshot,
    ) -> Result<(), SnifferError> {
        db.execute("UPDATE scans SET root_node_id=?2,status=?3,revision=?4,files=?5,folders=?6,bytes=?7,issues=?8,coverage=?9,stale=?10,current_directory=?11,finished_at=?12,error=?13,last_accessed=?14 WHERE id=?1",params![s.id,s.root_node_id.as_deref().and_then(|v|v.parse::<i64>().ok()),status_text(&s.status),s.revision as i64,s.files_visited.parse::<i64>().unwrap_or(i64::MAX),s.folders_visited.parse::<i64>().unwrap_or(i64::MAX),s.logical_bytes.parse::<i64>().unwrap_or(i64::MAX),s.issue_count.parse::<i64>().unwrap_or(i64::MAX),s.coverage_complete,s.stale,s.current_directory,s.finished_at,s.error.as_ref().map(|e|e.message.clone()),crate::now_millis()]).map_err(|e|sql_error("scan",e))?;
        Ok(())
    }
}
