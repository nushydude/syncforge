mod actions;
mod db;
mod models;
mod query;
mod scan;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{params, Connection, OptionalExtension};
use tauri::{AppHandle, Emitter};
use uuid::Uuid;

use crate::run_coordinator::retry_pending_syncs;
use crate::state::AppState;

#[cfg(all(test, windows))]
use actions::safe_rename;
#[cfg(test)]
use actions::{fingerprint, validate_name};
use db::{
    bytes_path, configure_sniffer_connection, display, path_bytes, row_snapshot, sql_error,
    SnifferDb,
};
pub use models::{
    ActionResult, ActionReview, EntryPage, EntryRow, IssuePage, PrepareActionRequest, QueryRequest,
    ScanSnapshot, ScanStatus, SnifferError, Summary,
};
use models::{CachedAggregate, JobControl, PreparedAction};

pub const PROGRESS_EVENT: &str = "syncforge://sniffer-progress";
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);
const PAGE_MAX: u32 = 200;
const AGGREGATE_CACHE_CAPACITY: usize = 16;
const MAX_AGGREGATE_KEY_BYTES: usize = 16 * 1024;
const ISSUE_DETAIL_LIMIT: i64 = 10_000;
const ACTION_TTL_MS: i64 = 2 * 60 * 1000;
const RETENTION_MS: i64 = 24 * 60 * 60 * 1000;
const INDEX_BUDGET_BYTES: u64 = 2 * 1024 * 1024 * 1024;
type ProgressSink<'a> = &'a dyn Fn(&ScanSnapshot);

pub struct SnifferService {
    db_path: PathBuf,
    db: SnifferDb,
    has_scans: AtomicBool,
    jobs: Mutex<HashMap<String, JobControl>>,
    active: Mutex<Option<String>>,
    actions: Mutex<HashMap<String, PreparedAction>>,
    // Serializes publication and reads across the small SQLite transactions.
    publication: Mutex<()>,
    displayed: Mutex<Option<String>>,
    aggregates: Mutex<VecDeque<CachedAggregate>>,
    #[cfg(test)]
    aggregate_reads: std::sync::atomic::AtomicUsize,
    #[cfg(not(test))]
    event_app: Mutex<Option<AppHandle>>,
}

impl SnifferService {
    pub fn open(cache_dir: &Path) -> Result<Self, rusqlite::Error> {
        fs::create_dir_all(cache_dir)
            .map_err(|_| rusqlite::Error::InvalidPath(cache_dir.into()))?;
        let db_path = cache_dir.join("index.sqlite3");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
        configure_sniffer_connection(&conn)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS scans(id TEXT PRIMARY KEY,generation_id TEXT NOT NULL,root_display TEXT NOT NULL,root_native BLOB NOT NULL,root_node_id INTEGER,status TEXT NOT NULL,revision INTEGER NOT NULL,files INTEGER NOT NULL DEFAULT 0,folders INTEGER NOT NULL DEFAULT 0,bytes INTEGER NOT NULL DEFAULT 0,issues INTEGER NOT NULL DEFAULT 0,coverage INTEGER NOT NULL DEFAULT 1,stale INTEGER NOT NULL DEFAULT 0,current_directory TEXT,started_at INTEGER NOT NULL,finished_at INTEGER,error TEXT,last_accessed INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS nodes(id INTEGER PRIMARY KEY,scan_id TEXT NOT NULL,parent_id INTEGER,name_display TEXT NOT NULL,path_display TEXT NOT NULL,path_native BLOB NOT NULL,path_key TEXT NOT NULL,depth INTEGER NOT NULL,kind TEXT NOT NULL,size INTEGER NOT NULL DEFAULT 0,files INTEGER NOT NULL DEFAULT 0,folders INTEGER NOT NULL DEFAULT 0,modified_at INTEGER,state TEXT NOT NULL DEFAULT 'complete',fingerprint TEXT,extension TEXT,FOREIGN KEY(scan_id) REFERENCES scans(id) ON DELETE CASCADE);
          CREATE INDEX IF NOT EXISTS nodes_parent ON nodes(scan_id,parent_id); CREATE INDEX IF NOT EXISTS nodes_subtree ON nodes(scan_id,path_key); CREATE INDEX IF NOT EXISTS nodes_size ON nodes(scan_id,size DESC,id); CREATE INDEX IF NOT EXISTS nodes_name ON nodes(scan_id,name_display COLLATE NOCASE,id);
          CREATE TABLE IF NOT EXISTS issues(id INTEGER PRIMARY KEY,scan_id TEXT NOT NULL,node_id INTEGER,category TEXT NOT NULL,path_display TEXT NOT NULL,code TEXT,message TEXT NOT NULL);
          CREATE INDEX IF NOT EXISTS issues_scan ON issues(scan_id,category,id);
          CREATE TABLE IF NOT EXISTS pending_directories(scan_id TEXT NOT NULL,node_id INTEGER NOT NULL,path_native BLOB NOT NULL,depth INTEGER NOT NULL,PRIMARY KEY(scan_id,node_id));")?;
        conn.execute_batch("CREATE INDEX IF NOT EXISTS pending_order ON pending_directories(scan_id,depth DESC,node_id DESC);")?;
        let columns = conn
            .prepare("PRAGMA table_info(nodes)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        if !columns.iter().any(|column| column == "own_incomplete") {
            conn.execute_batch("ALTER TABLE nodes ADD COLUMN own_incomplete INTEGER NOT NULL DEFAULT 0; UPDATE nodes SET own_incomplete=1 WHERE EXISTS(SELECT 1 FROM issues WHERE issues.node_id=nodes.id AND issues.category<>'skippedLink');")?;
        }
        let scan_columns = conn
            .prepare("PRAGMA table_info(scans)")?
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<Result<Vec<_>, _>>()?;
        if !scan_columns.iter().any(|column| column == "published") {
            conn.execute_batch(
                "ALTER TABLE scans ADD COLUMN published INTEGER NOT NULL DEFAULT 1;",
            )?;
        }
        // Discard unpublished staged refreshes from interrupted sessions so restart never
        // restores a partial subtree stage over the previous published full-tree scan.
        conn.execute("DELETE FROM scans WHERE published = 0", [])?;
        conn.execute("UPDATE scans SET status='failed',finished_at=?1,error='Scan interrupted when SyncForge stopped' WHERE status IN ('queued','scanning','cancelling')", [crate::now_millis()])?;
        conn.execute("DELETE FROM scans WHERE status NOT IN ('queued','scanning','cancelling') AND last_accessed<?1", [crate::now_millis() - RETENTION_MS])?;
        conn.execute("DELETE FROM scans WHERE id IN (SELECT id FROM scans WHERE status NOT IN ('queued','scanning','cancelling') ORDER BY last_accessed DESC LIMIT -1 OFFSET 8)", [])?;
        conn.execute("DELETE FROM issues WHERE scan_id NOT IN (SELECT id FROM scans)", [])?;
        conn.execute(
            "DELETE FROM pending_directories WHERE scan_id NOT IN (SELECT id FROM scans)",
            [],
        )?;
        let auto_vacuum: i64 =
            conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0)).unwrap_or(0);
        if auto_vacuum != 2 {
            let db_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(u64::MAX);
            if db_bytes <= 256 * 1024 * 1024 {
                let _ = conn.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM;");
            }
        }
        crate::persistence::Database::reclaim_sqlite_pages(&conn, 16_384, true);
        let has_scans: bool =
            conn.query_row("SELECT EXISTS(SELECT 1 FROM scans)", [], |row| row.get(0))?;
        let db = SnifferDb::new(db_path.clone(), Some(conn));
        db.close_if_open();
        Ok(Self {
            db_path,
            db,
            has_scans: AtomicBool::new(has_scans),
            jobs: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            actions: Mutex::new(HashMap::new()),
            publication: Mutex::new(()),
            displayed: Mutex::new(None),
            aggregates: Mutex::new(VecDeque::new()),
            #[cfg(test)]
            aggregate_reads: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(not(test))]
            event_app: Mutex::new(None),
        })
    }

    pub fn start(
        self: &Arc<Self>,
        root: &str,
        app: AppHandle,
        state: Arc<AppState>,
    ) -> Result<ScanSnapshot, SnifferError> {
        self.start_native(Path::new(root), app, state, None)
    }

    pub fn refresh(
        self: &Arc<Self>,
        scan: &str,
        generation: &str,
        directory: &str,
        app: AppHandle,
        state: Arc<AppState>,
    ) -> Result<ScanSnapshot, SnifferError> {
        let old = self.validate_generation(scan, generation)?;
        if !matches!(old.status, ScanStatus::Completed | ScanStatus::Cancelled | ScanStatus::Failed)
        {
            return Err(SnifferError::new(
                "busy",
                "refresh",
                true,
                "Wait for the current scan to finish.",
            ));
        }
        let node = self.node(scan, generation, directory)?;
        if node.kind != "directory" {
            return Err(SnifferError::new(
                "unsupported",
                "refresh",
                false,
                "Refresh requires a directory.",
            ));
        }
        if old.issue_count.parse::<i64>().unwrap_or(0) > ISSUE_DETAIL_LIMIT
            && old.root_node_id.as_deref() != Some(directory)
        {
            return Err(SnifferError::new(
                "unsupported",
                "refresh",
                false,
                "Refresh the scan root to rebuild a scan whose issue details were capped.",
            ));
        }
        let path = self.native_node_path(scan, directory)?;
        self.start_native(
            &path,
            app,
            state,
            Some((scan.into(), directory.parse().map_err(|e| sql_error("refresh", e))?)),
        )
    }

    fn start_native(
        self: &Arc<Self>,
        root: &Path,
        app: AppHandle,
        state: Arc<AppState>,
        refresh: Option<(String, i64)>,
    ) -> Result<ScanSnapshot, SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("scan", e))?;
        self.set_app(app.clone());
        if refresh.is_none() {
            self.prune(7)?;
        }
        let root = root.canonicalize().map_err(|e| {
            SnifferError::new("notFound", "scan", true, format!("Could not open folder: {e}"))
        })?;
        if !root.is_dir() {
            return Err(SnifferError::new(
                "unsupported",
                "scan",
                false,
                "The selected path is not a folder.",
            ));
        }
        let mut active = self.active.lock().map_err(|e| sql_error("scan", e))?;
        if let Some(id) = active.as_ref() {
            return Err(SnifferError::new(
                "busy",
                "scan",
                true,
                format!("Folder Sniffer scan {id} is already queued or running."),
            ));
        }
        let id = Uuid::new_v4().to_string();
        let generation_id = Uuid::new_v4().to_string();
        let now = crate::now_millis();
        let snapshot = ScanSnapshot {
            id: id.clone(),
            generation_id: generation_id.clone(),
            root: display(&root),
            root_node_id: None,
            status: ScanStatus::Queued,
            revision: 1,
            files_visited: "0".into(),
            folders_visited: "0".into(),
            logical_bytes: "0".into(),
            issue_count: "0".into(),
            coverage_complete: true,
            stale: false,
            current_directory: Some(display(&root)),
            started_at: now,
            finished_at: None,
            error: None,
            refreshed_directory_id: None,
        };
        let published_flag: i64 = if refresh.is_some() { 0 } else { 1 };
        self.db.lock().map_err(|e| sql_error("scan", e))?.execute("INSERT INTO scans(id,generation_id,root_display,root_native,status,revision,started_at,last_accessed,published) VALUES(?1,?2,?3,?4,'queued',1,?5,?5,?6)", params![id,generation_id,display(&root),path_bytes(&root),now,published_flag]).map_err(|e| sql_error("scan",e))?;
        self.has_scans.store(true, Ordering::Release);
        let cancel = Arc::new(AtomicBool::new(false));
        self.jobs.lock().map_err(|e| sql_error("scan", e))?.insert(
            id.clone(),
            JobControl {
                snapshot: snapshot.clone(),
                cancel: cancel.clone(),
                last_emitted: Instant::now(),
                refresh,
            },
        );
        *active = Some(id.clone());
        drop(active);
        let service = Arc::clone(self);
        tauri::async_runtime::spawn_blocking(move || {
            let worker = Arc::clone(&service);
            let worker_id = id.clone();
            let worker_app = app.clone();
            let coordinator = Arc::clone(&state.work_coordinator);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                worker.run_scan(worker_id, root, cancel, worker_app, coordinator)
            }));
            if outcome.is_err() {
                service.finish(
                    &id,
                    ScanStatus::Failed,
                    Some(SnifferError::new(
                        "failed",
                        "scan",
                        true,
                        "The scan worker stopped unexpectedly.",
                    )),
                    &|snapshot| {
                        let _ = app.emit(PROGRESS_EVENT, snapshot);
                    },
                );
            }
            retry_pending_syncs(app, &state);
        });
        Ok(snapshot)
    }

    pub fn pin(&self, scan: Option<String>) -> Result<(), SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("pin", e))?;
        if let Some(id) = &scan {
            if self.get(Some(id))?.is_none() {
                return Err(SnifferError::new("expired", "pin", false, "Scan expired."));
            }
        }
        *self.displayed.lock().map_err(|e| sql_error("pin", e))? = scan;
        self.prune(8)
    }

    pub fn set_app(&self, _app: AppHandle) {
        #[cfg(not(test))]
        if let Ok(mut current) = self.event_app.lock() {
            *current = Some(_app);
        }
    }

    pub fn mark_writes_stale(&self, roots: &[PathBuf]) {
        if !self.has_scans.load(Ordering::Acquire) {
            let db_open = self.db.conn.lock().map(|guard| guard.is_some()).unwrap_or(false);
            if !db_open {
                return;
            }
        }
        let Ok(_publication) = self.publication.lock() else {
            return;
        };
        let mut empty_scans = false;
        let affected = (|| -> rusqlite::Result<Vec<String>> {
            let db = self.db.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mut statement = db.prepare("SELECT id,root_native FROM scans")?;
            let scans = statement
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            if scans.is_empty() {
                empty_scans = true;
            }
            let mut affected = Vec::new();
            for (id, native) in scans {
                let path = bytes_path(&native);
                if roots.iter().any(|root| path.starts_with(root) || root.starts_with(&path)) {
                    db.execute("UPDATE scans SET stale=1,revision=revision+1 WHERE id=?1", [&id])?;
                    affected.push(id);
                }
            }
            Ok(affected)
        })()
        .unwrap_or_default();
        if empty_scans {
            self.has_scans.store(false, Ordering::Release);
            if self.active.lock().ok().is_some_and(|active| active.is_none()) {
                self.db.close_if_open();
            }
        }
        for id in affected {
            self.update_job_quiet(&id, |s| {
                s.stale = true;
                s.revision += 1;
            });
            #[cfg(not(test))]
            if let Ok(Some(snapshot)) = self.get(Some(&id)) {
                if let Ok(app) = self.event_app.lock() {
                    if let Some(app) = app.as_ref() {
                        let _ = app.emit(PROGRESS_EVENT, &snapshot);
                    }
                }
            }
        }
    }

    fn prune(&self, maximum: usize) -> Result<(), SnifferError> {
        let displayed = self.displayed.lock().map_err(|e| sql_error("retention", e))?.clone();
        let mut protected = {
            let mut actions = self.actions.lock().map_err(|e| sql_error("retention", e))?;
            actions.retain(|_, action| action.review.expires_at >= crate::now_millis());
            actions.values().map(|action| action.scan_id.clone()).collect::<Vec<_>>()
        };
        protected.extend(
            self.jobs
                .lock()
                .map_err(|e| sql_error("retention", e))?
                .values()
                .filter(|job| {
                    matches!(
                        job.snapshot.status,
                        ScanStatus::Queued | ScanStatus::Scanning | ScanStatus::Cancelling
                    )
                })
                .filter_map(|job| job.refresh.as_ref().map(|(scan, _)| scan.clone())),
        );
        let removed = {
            let db = self.db.lock().map_err(|e| sql_error("retention", e))?;
            let mut statement = db
                .prepare("SELECT id,status,last_accessed FROM scans ORDER BY last_accessed ASC")
                .map_err(|e| sql_error("retention", e))?;
            let scans = statement
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
                })
                .map_err(|e| sql_error("retention", e))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| sql_error("retention", e))?;
            let mut count = scans.len();
            let mut removed = Vec::new();
            for (id, status, accessed) in scans {
                if matches!(status.as_str(), "queued" | "scanning" | "cancelling")
                    || displayed.as_deref() == Some(&id)
                    || protected.contains(&id)
                {
                    continue;
                }
                if count > maximum || accessed < crate::now_millis() - RETENTION_MS {
                    db.execute("DELETE FROM issues WHERE scan_id=?1", [&id])
                        .map_err(|e| sql_error("retention", e))?;
                    db.execute("DELETE FROM pending_directories WHERE scan_id=?1", [&id])
                        .map_err(|e| sql_error("retention", e))?;
                    db.execute("DELETE FROM scans WHERE id=?1", [&id])
                        .map_err(|e| sql_error("retention", e))?;
                    removed.push(id);
                    count -= 1;
                }
            }
            let freelist: i64 =
                db.query_row("PRAGMA freelist_count", [], |row| row.get(0)).unwrap_or(0);
            if !removed.is_empty() || freelist > 0 {
                crate::persistence::Database::reclaim_sqlite_pages(&db, 16_384, true);
            }
            self.has_scans.store(count > 0, Ordering::Release);
            removed
        };
        let mut jobs = self.jobs.lock().map_err(|e| sql_error("retention", e))?;
        for id in removed {
            jobs.remove(&id);
        }
        Ok(())
    }

    pub fn release_idle_memory(&self) {
        if let Ok(mut cache) = self.aggregates.lock() {
            cache.clear();
        }
        if self.active.lock().ok().is_some_and(|active| active.is_none()) {
            self.db.close_if_open();
        }
    }

    pub fn get(&self, id: Option<&str>) -> Result<Option<ScanSnapshot>, SnifferError> {
        if let Some(found) = id.and_then(|id| self.jobs.lock().ok()?.get(id).cloned()) {
            return Ok(Some(found.snapshot));
        }
        let db = self.db.lock().map_err(|e| sql_error("getScan", e))?;
        let result = if let Some(id) = id {
            db.query_row("SELECT id,generation_id,root_display,root_node_id,status,revision,files,folders,bytes,issues,coverage,stale,current_directory,started_at,finished_at,error FROM scans WHERE id=?1 ORDER BY started_at DESC LIMIT 1", [id], row_snapshot).optional()
        } else {
            db.query_row("SELECT id,generation_id,root_display,root_node_id,status,revision,files,folders,bytes,issues,coverage,stale,current_directory,started_at,finished_at,error FROM scans WHERE published=1 ORDER BY started_at DESC LIMIT 1", [], row_snapshot).optional()
        };
        result.map_err(|e| sql_error("getScan", e))
    }

    pub fn get_published(&self, id: Option<&str>) -> Result<Option<ScanSnapshot>, SnifferError> {
        let _publication = self.publication.lock().map_err(|e| sql_error("getScan", e))?;
        self.get(id)
    }

    pub fn cancel(&self, id: &str, app: &AppHandle) -> Result<ScanSnapshot, SnifferError> {
        let mut jobs = self.jobs.lock().map_err(|e| sql_error("cancel", e))?;
        let job = jobs.get_mut(id).ok_or_else(|| {
            SnifferError::new("notFound", "cancel", false, "The scan is no longer active.")
        })?;
        if matches!(job.snapshot.status, ScanStatus::Queued | ScanStatus::Scanning) {
            // Set the cooperative cancel flag without touching SQLite outside `self.publication`,
            // avoiding injecting writes into an active uncommitted batch/refresh transaction.
            job.cancel.store(true, Ordering::Release);
            job.snapshot.status = ScanStatus::Cancelling;
            job.snapshot.revision += 1;
            let _ = app.emit(PROGRESS_EVENT, &job.snapshot);
        }
        Ok(job.snapshot.clone())
    }
}

#[cfg(test)]
#[path = "../sniffer_tests.rs"]
mod tests;
