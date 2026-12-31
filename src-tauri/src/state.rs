use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Condvar;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

use crate::models::PreviewActionPage;
use crate::persistence::{DatabaseManager, PersistenceError};
use crate::scheduler::ScheduleService;
use crate::sniffer::SnifferService;
use crate::update_channels::UpdateChannel;
use crate::watcher::WatchService;
use crate::window_state::WindowStateStore;

/// Global heavy-job concurrency cap to protect disks, shares, CPU hashing, and SQLite.
pub const HEAVY_JOB_CAPACITY: usize = 2;
pub const PREVIEW_PAGE_MAX: usize = 200;
const PREVIEW_PLAN_TTL_MS: i64 = 5 * 60 * 1000;
const PREVIEW_PLAN_MAX_COUNT: usize = 8;
const PREVIEW_PLAN_MAX_BYTES: usize = 128 * 1024 * 1024;

struct StoredPreviewPlan {
    id: String,
    pair_id: String,
    config_fingerprint: String,
    created_at: i64,
    prepared: crate::engine::PreparedPlan,
    conflict_indexes: Vec<usize>,
    estimated_bytes: usize,
}

pub struct PreviewPlanStore {
    plans: VecDeque<StoredPreviewPlan>,
    bytes: usize,
}

// Account for allocated capacities, not serialized lengths. Saturation makes overflow
// fail closed. The fixed node allowance conservatively covers BTreeMap allocation.
fn retained_preview_bytes(
    pair_id_capacity: usize,
    fingerprint_capacity: usize,
    prepared: &crate::engine::PreparedPlan,
) -> usize {
    use crate::models::{FileEntry, SyncAction};
    fn string(s: &String) -> usize {
        s.capacity().saturating_add(32)
    }
    fn entry(e: &FileEntry) -> usize {
        string(&e.relative_path).saturating_add(e.hash.as_ref().map_or(0, string))
    }
    fn action(a: &SyncAction) -> usize {
        match a {
            SyncAction::CopyLeftToRight { path }
            | SyncAction::CopyRightToLeft { path }
            | SyncAction::DeleteLeft { path }
            | SyncAction::DeleteRight { path }
            | SyncAction::CreateDirLeft { path }
            | SyncAction::CreateDirRight { path } => string(path),
            SyncAction::RenameLeft { from, path } | SyncAction::RenameRight { from, path } => {
                string(from).saturating_add(string(path))
            }
            SyncAction::Conflict { path, left, right } => string(path)
                .saturating_add(std::mem::size_of::<FileEntry>().saturating_mul(2))
                .saturating_add(entry(left))
                .saturating_add(entry(right)),
            SyncAction::Skip { path, reason } => string(path).saturating_add(string(reason)),
        }
    }
    let plan = &prepared.plan;
    let mut size = std::mem::size_of::<StoredPreviewPlan>()
        .saturating_add(128) // UUID, deque allocation and allocator overhead
        .saturating_add(pair_id_capacity.saturating_add(32))
        .saturating_add(fingerprint_capacity.saturating_add(32))
        .saturating_add(string(&plan.pair_id))
        .saturating_add(plan.actions.capacity().saturating_mul(std::mem::size_of::<SyncAction>()))
        // Conflict-index vector is allocated after this estimate; reserve an upper bound.
        .saturating_add(
            plan.actions.len().saturating_mul(std::mem::size_of::<usize>()).saturating_mul(2),
        )
        .saturating_add(
            plan.scan_warnings.capacity().saturating_mul(std::mem::size_of::<String>()),
        );
    for a in &plan.actions {
        size = size.saturating_add(action(a));
    }
    for warning in &plan.scan_warnings {
        size = size.saturating_add(string(warning));
    }
    for (path, error) in &plan.preview_file_errors {
        size = size.saturating_add(256).saturating_add(string(path)).saturating_add(string(error));
    }
    for entries in [&prepared.preconditions.left, &prepared.preconditions.right] {
        size = size
            .saturating_add(entries.capacity().saturating_mul(std::mem::size_of::<FileEntry>()));
        for e in entries {
            size = size.saturating_add(entry(e));
        }
    }
    for key in &prepared.root_keys {
        size = size.saturating_add(string(key));
    }
    size = size.saturating_add(prepared.baseline_generation.as_ref().map_or(0, string));
    size.saturating_add(prepared.baseline_revision.as_ref().map_or(0, string))
}

impl PreviewPlanStore {
    pub fn new() -> Self {
        Self { plans: VecDeque::new(), bytes: 0 }
    }

    pub fn insert(
        &mut self,
        pair_id: String,
        config_fingerprint: String,
        prepared: crate::engine::PreparedPlan,
        now: i64,
    ) -> Result<String, String> {
        self.remove_expired(now);
        let id = uuid::Uuid::new_v4().to_string();
        let plan = &prepared.plan;
        let estimated_bytes =
            retained_preview_bytes(pair_id.capacity(), config_fingerprint.capacity(), &prepared);
        if estimated_bytes > PREVIEW_PLAN_MAX_BYTES {
            return Err("preview plan exceeds the bounded storage limit".into());
        }
        self.bytes = self.bytes.saturating_add(estimated_bytes);
        let conflict_indexes = plan
            .actions
            .iter()
            .enumerate()
            .filter_map(|(index, action)| {
                matches!(action, crate::models::SyncAction::Conflict { .. }).then_some(index)
            })
            .collect();
        self.plans.push_back(StoredPreviewPlan {
            id: id.clone(),
            pair_id,
            config_fingerprint,
            created_at: now,
            prepared,
            conflict_indexes,
            estimated_bytes,
        });
        self.trim_to_bounds();
        Ok(id)
    }

    pub fn get_page(
        &mut self,
        id: &str,
        pair_id: &str,
        config_fingerprint: &str,
        cursor: usize,
        limit: usize,
        now: i64,
    ) -> Result<PreviewActionPage, String> {
        if limit == 0 {
            return Err("preview page limit must be greater than zero".into());
        }
        self.remove_expired(now);
        let stored = self
            .plans
            .iter()
            .find(|plan| plan.id == id)
            .ok_or_else(|| "Preview needs refreshing: plan expired or not found".to_string())?;
        if stored.pair_id != pair_id || stored.config_fingerprint != config_fingerprint {
            return Err(
                "Preview needs refreshing: plan no longer matches this pair configuration".into()
            );
        }
        let cursor = cursor.min(stored.prepared.plan.actions.len());
        let end = cursor
            .saturating_add(limit.min(PREVIEW_PAGE_MAX))
            .min(stored.prepared.plan.actions.len());
        Ok(PreviewActionPage {
            plan_id: stored.id.clone(),
            cursor,
            next_cursor: (end < stored.prepared.plan.actions.len()).then_some(end),
            actions: stored.prepared.plan.actions[cursor..end].to_vec(),
        })
    }

    pub fn get_conflicts_page(
        &mut self,
        id: &str,
        pair_id: &str,
        config_fingerprint: &str,
        cursor: usize,
        limit: usize,
        now: i64,
    ) -> Result<PreviewActionPage, String> {
        if limit == 0 {
            return Err("preview conflict page limit must be greater than zero".into());
        }
        self.remove_expired(now);
        let stored = self
            .plans
            .iter()
            .find(|plan| plan.id == id)
            .ok_or_else(|| "Preview needs refreshing: plan expired or not found".to_string())?;
        if stored.pair_id != pair_id || stored.config_fingerprint != config_fingerprint {
            return Err(
                "Preview needs refreshing: plan no longer matches this pair configuration".into()
            );
        }
        let page_limit = limit.min(PREVIEW_PAGE_MAX);
        let cursor = cursor.min(stored.conflict_indexes.len());
        let end = cursor.saturating_add(page_limit).min(stored.conflict_indexes.len());
        let actions = stored.conflict_indexes[cursor..end]
            .iter()
            .map(|index| stored.prepared.plan.actions[*index].clone())
            .collect();
        Ok(PreviewActionPage {
            plan_id: stored.id.clone(),
            cursor,
            next_cursor: (end < stored.conflict_indexes.len()).then_some(end),
            actions,
        })
    }

    pub fn take(
        &mut self,
        id: &str,
        pair_id: &str,
        config_fingerprint: &str,
        now: i64,
    ) -> Result<crate::engine::PreparedPlan, String> {
        self.remove_expired(now);
        let index = self
            .plans
            .iter()
            .position(|plan| plan.id == id)
            .ok_or_else(|| "Preview needs refreshing: plan expired or not found".to_string())?;
        let stored = self.plans.get(index).expect("preview index exists");
        if stored.pair_id != pair_id || stored.config_fingerprint != config_fingerprint {
            return Err(
                "Preview needs refreshing: plan no longer matches this pair configuration".into()
            );
        }
        let stored = self.plans.remove(index).expect("preview index exists");
        self.bytes = self.bytes.saturating_sub(stored.estimated_bytes);
        Ok(stored.prepared)
    }

    pub fn purge_expired(&mut self, now: i64) -> usize {
        let before = self.plans.len();
        self.remove_expired(now);
        before.saturating_sub(self.plans.len())
    }

    pub fn remove_pair(&mut self, pair_id: &str) -> usize {
        let before = self.plans.len();
        self.plans.retain(|plan| {
            if plan.pair_id == pair_id {
                self.bytes = self.bytes.saturating_sub(plan.estimated_bytes);
                false
            } else {
                true
            }
        });
        before.saturating_sub(self.plans.len())
    }

    pub fn clear(&mut self) -> usize {
        let cleared = self.plans.len();
        self.plans.clear();
        self.bytes = 0;
        cleared
    }

    fn remove_expired(&mut self, now: i64) {
        while self
            .plans
            .front()
            .is_some_and(|plan| now.saturating_sub(plan.created_at) >= PREVIEW_PLAN_TTL_MS)
        {
            if let Some(plan) = self.plans.pop_front() {
                self.bytes = self.bytes.saturating_sub(plan.estimated_bytes);
            }
        }
    }

    fn trim_to_bounds(&mut self) {
        while self.plans.len() > PREVIEW_PLAN_MAX_COUNT || self.bytes > PREVIEW_PLAN_MAX_BYTES {
            if let Some(plan) = self.plans.pop_front() {
                self.bytes = self.bytes.saturating_sub(plan.estimated_bytes);
            } else {
                break;
            }
        }
    }
}

pub struct WorkCoordinator {
    heavy_jobs: Mutex<WorkState>,
    wake: Condvar,
    released: Arc<Notify>,
    sniffer: Mutex<Option<std::sync::Weak<SnifferService>>>,
}

#[derive(Default)]
struct WorkState {
    available: usize,
    writers: Vec<PathBuf>,
    manual_waiters: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeavyJobKind {
    ManualRun,
    Preview,
    Watch,
    Scheduled,
    Duplicate,
    Sniffer,
}

#[derive(Clone)]
pub struct WorkRequest {
    pub roots: Vec<PathBuf>,
    pub writer: bool,
    pub kind: HeavyJobKind,
}

impl WorkRequest {
    pub fn new(roots: Vec<PathBuf>, writer: bool, kind: HeavyJobKind) -> Self {
        Self { roots, writer, kind }
    }
}

pub fn canonical_job_roots(paths: &[&str]) -> Vec<PathBuf> {
    paths
        .iter()
        .map(|path| {
            let candidate = PathBuf::from(path);
            std::fs::canonicalize(&candidate).unwrap_or_else(|_| {
                if candidate.is_absolute() {
                    candidate
                } else {
                    std::env::current_dir().unwrap_or_default().join(candidate)
                }
            })
        })
        .collect()
}

pub struct HeavyJobPermit {
    coordinator: Arc<WorkCoordinator>,
    writer: bool,
    roots: Vec<PathBuf>,
}

impl WorkCoordinator {
    pub fn new() -> Self {
        Self {
            heavy_jobs: Mutex::new(WorkState {
                available: HEAVY_JOB_CAPACITY,
                ..Default::default()
            }),
            wake: Condvar::new(),
            released: Arc::new(Notify::new()),
            sniffer: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn acquire(self: &Arc<Self>, request: WorkRequest) -> Result<HeavyJobPermit, String> {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        self.acquire_cancellable(request, &cancel)
    }

    pub fn acquire_cancellable(
        self: &Arc<Self>,
        request: WorkRequest,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<HeavyJobPermit, String> {
        let mut slots = self.heavy_jobs.lock().map_err(|e| e.to_string())?;
        loop {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            if can_admit(&slots, &request) && !(slots.manual_waiters > 0 && slots.available <= 1) {
                break;
            }
            slots = self.wake.wait(slots).map_err(|e| e.to_string())?;
        }
        self.admit(&mut slots, request)
    }

    pub fn acquire_manual(
        self: &Arc<Self>,
        request: WorkRequest,
    ) -> Result<HeavyJobPermit, String> {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        self.acquire_manual_cancellable(request, &cancel)
    }

    pub fn acquire_manual_cancellable(
        self: &Arc<Self>,
        request: WorkRequest,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<HeavyJobPermit, String> {
        let mut slots = self.heavy_jobs.lock().map_err(|e| e.to_string())?;
        // Only reserve capacity priority against background jobs when capacity itself is exhausted;
        // a manual waiter blocked solely on root overlap should not starve unrelated background pairs.
        let mut counted_waiter = false;
        while !can_admit(&slots, &request) {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                if counted_waiter {
                    slots.manual_waiters -= 1;
                    if slots.manual_waiters == 0 {
                        self.wake.notify_all();
                        self.released.notify_waiters();
                    }
                }
                return Err("cancelled".into());
            }
            if slots.available == 0 && !counted_waiter {
                slots.manual_waiters += 1;
                counted_waiter = true;
            }
            slots = self.wake.wait(slots).map_err(|e| e.to_string())?;
        }
        if counted_waiter {
            slots.manual_waiters -= 1;
            if slots.manual_waiters == 0 {
                self.wake.notify_all();
                self.released.notify_waiters();
            }
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        self.admit(&mut slots, request)
    }

    pub fn notify_cancel(&self) {
        if let Ok(_slots) = self.heavy_jobs.lock() {
            self.wake.notify_all();
        }
    }

    pub fn try_acquire(
        self: &Arc<Self>,
        request: WorkRequest,
    ) -> Result<Option<HeavyJobPermit>, String> {
        let mut slots = self.heavy_jobs.lock().map_err(|e| e.to_string())?;
        if !can_admit(&slots, &request) || (slots.manual_waiters > 0 && slots.available <= 1) {
            return Ok(None);
        }
        self.admit(&mut slots, request).map(Some)
    }

    pub async fn wait_for_release(self: &Arc<Self>, request: WorkRequest) {
        loop {
            let notified = self.released.notified();
            tokio::pin!(notified);
            // Register before examining admission, so a release cannot be lost between the check and await.
            notified.as_mut().enable();
            let ready = self
                .heavy_jobs
                .lock()
                .map(|slots| {
                    can_admit(&slots, &request)
                        && !(slots.manual_waiters > 0 && slots.available <= 1)
                })
                .unwrap_or(false);
            if ready {
                return;
            }
            notified.await;
        }
    }

    #[cfg(test)]
    fn manual_waiter_count(&self) -> usize {
        self.heavy_jobs.lock().map(|slots| slots.manual_waiters).unwrap_or(0)
    }

    fn admit(
        self: &Arc<Self>,
        slots: &mut WorkState,
        request: WorkRequest,
    ) -> Result<HeavyJobPermit, String> {
        let _job_kind = request.kind;
        slots.available -= 1;
        if request.writer {
            slots.writers.extend(request.roots.iter().cloned());
        }
        Ok(HeavyJobPermit {
            coordinator: Arc::clone(self),
            writer: request.writer,
            roots: request.roots,
        })
    }
}

fn can_admit(slots: &WorkState, request: &WorkRequest) -> bool {
    slots.available > 0
        && (!request.writer
            || !slots
                .writers
                .iter()
                .any(|active| request.roots.iter().any(|root| paths_overlap(active, root))))
}

fn paths_overlap(left: &std::path::Path, right: &std::path::Path) -> bool {
    let left_s = left.to_string_lossy();
    let right_s = right.to_string_lossy();
    crate::path_normalization::pair_roots_nested(&left_s, &right_s)
}

impl Drop for HeavyJobPermit {
    fn drop(&mut self) {
        if let Ok(mut slots) = self.coordinator.heavy_jobs.lock() {
            slots.available += 1;
            if self.writer {
                slots.writers.retain(|active| !self.roots.iter().any(|root| active == root));
            }
            self.coordinator.wake.notify_all();
            self.coordinator.released.notify_waiters();
        }
        if self.writer {
            if let Ok(observer) = self.coordinator.sniffer.lock() {
                if let Some(sniffer) = observer.as_ref().and_then(std::sync::Weak::upgrade) {
                    sniffer.mark_writes_stale(&self.roots);
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TrayUpdateStatus {
    #[default]
    Unknown,
    Checking,
    UpToDate,
    Available {
        version: String,
        channel: UpdateChannel,
    },
    Error(String),
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub work_coordinator: Arc<WorkCoordinator>,
    pub db: Arc<DatabaseManager>,
    pub window_state: Arc<WindowStateStore>,
    pub update_channel: Mutex<UpdateChannel>,
    pub tray_update_status: Mutex<TrayUpdateStatus>,
    pub ui_keep_alive: AtomicBool,
    pub pending_open_updates: AtomicBool,
    pub tray_refresh_gen: std::sync::atomic::AtomicU64,
    pub update_check_gen: std::sync::atomic::AtomicU64,
    /// Cancellation flags for active duplicate analysis jobs.
    pub duplicate_scan_cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Roots with an active legacy duplicate operation; rejecting repeats bounds queued work.
    pub active_duplicate_jobs: Mutex<HashSet<PathBuf>>,
    pub sniffer: Arc<SnifferService>,
    /// Per-pair cancel flags while a sync run is active.
    pub active_runs: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Serializes admission, pending registration and release as one transition.
    pair_admission: Mutex<()>,
    pub capacity_waiters: Mutex<HashSet<(String, AutomaticReason)>>,
    pub watch_failed_fingerprints: Mutex<HashMap<String, HashMap<String, String>>>,
    pub watch_gate: Mutex<WatchGate>,
    /// Per-pair cancel flags while a preview scan is active.
    pub preview_cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Pair ids whose debounced watch sync could not start while that pair was busy.
    pub pending_watch_syncs: Mutex<HashSet<String>>,
    /// Pair ids whose scheduled sync could not start while that pair was busy.
    pub pending_schedule_syncs: Mutex<HashSet<String>>,
    /// Unified automatic queue bound: one pending job per pair regardless of reason.
    pub pending_automatic_syncs: Mutex<HashSet<String>>,
    /// Pair ids currently executing sync (manual, watch, or schedule).
    pub sync_in_progress: Mutex<HashSet<String>>,
    pub watch_service: Mutex<Option<WatchService>>,
    pub schedule_service: Mutex<Option<ScheduleService>>,
    pub preview_plans: Mutex<PreviewPlanStore>,
}

impl AppState {
    pub fn new(data_dir: PathBuf) -> Result<Self, PersistenceError> {
        let db_path = data_dir.join("syncforge.db");
        let db = DatabaseManager::open(&db_path)?;
        let sniffer = SnifferService::open(&data_dir.join("sniffer-cache"))
            .map_err(PersistenceError::Database)?;
        db.mark_duplicate_scans_interrupted()?;
        db.mark_sync_runs_interrupted()?;
        let sniffer = Arc::new(sniffer);
        let coordinator = Arc::new(WorkCoordinator::new());
        *coordinator.sniffer.lock().expect("new coordinator") = Some(Arc::downgrade(&sniffer));
        let window_state = Arc::new(WindowStateStore::load(&data_dir));
        let update_channel = crate::update_channels::load_update_channel(&data_dir);
        Ok(Self {
            data_dir,
            work_coordinator: coordinator,
            db: Arc::new(db),
            window_state,
            update_channel: Mutex::new(update_channel),
            tray_update_status: Mutex::new(TrayUpdateStatus::Unknown),
            ui_keep_alive: AtomicBool::new(false),
            pending_open_updates: AtomicBool::new(false),
            tray_refresh_gen: std::sync::atomic::AtomicU64::new(0),
            update_check_gen: std::sync::atomic::AtomicU64::new(0),
            duplicate_scan_cancels: Mutex::new(HashMap::new()),
            active_duplicate_jobs: Mutex::new(HashSet::new()),
            sniffer,
            active_runs: Mutex::new(HashMap::new()),
            pair_admission: Mutex::new(()),
            capacity_waiters: Mutex::new(HashSet::new()),
            watch_failed_fingerprints: Mutex::new(HashMap::new()),
            watch_gate: Mutex::new(WatchGate::default()),
            preview_cancels: Mutex::new(HashMap::new()),
            pending_watch_syncs: Mutex::new(HashSet::new()),
            pending_schedule_syncs: Mutex::new(HashSet::new()),
            pending_automatic_syncs: Mutex::new(HashSet::new()),
            sync_in_progress: Mutex::new(HashSet::new()),
            watch_service: Mutex::new(None),
            schedule_service: Mutex::new(None),
            preview_plans: Mutex::new(PreviewPlanStore::new()),
        })
    }

    pub fn release_idle_memory(&self, clear_previews: bool) {
        if let Ok(mut plans) = self.preview_plans.lock() {
            if clear_previews {
                plans.clear();
            } else {
                plans.purge_expired(now_millis());
            }
        }
        self.db.release_idle_memory();
        self.sniffer.release_idle_memory();
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Registration health and deferred Watch intent share one lock so recovery
/// cannot race with a request that observes a degraded pair.
#[derive(Default)]
pub struct WatchGate {
    epoch: u64,
    recheck: bool,
    healthy: HashMap<String, RegisteredWatch>,
    paused: HashSet<String>,
}

#[derive(Clone)]
pub struct RegisteredWatch {
    pub config_fingerprint: String,
    pub roots: Vec<(PathBuf, String)>,
}

impl WatchGate {
    pub fn request(&mut self, pair: &crate::models::FolderPair) -> bool {
        self.request_with(&pair.id, &crate::commands::preview::config_fingerprint(pair), |path| {
            crate::path_normalization::root_identity(path).ok()
        })
    }
    pub(crate) fn request_with(
        &mut self,
        pair_id: &str,
        config_fingerprint: &str,
        identify: impl Fn(&std::path::Path) -> Option<String>,
    ) -> bool {
        let ready = self.healthy.get(pair_id).is_some_and(|registration| {
            registration.config_fingerprint == config_fingerprint
                && registration.roots.len() == 2
                && registration.roots.iter().all(|(path, expected)| {
                    path.is_dir() && identify(path).as_ref() == Some(expected)
                })
        });
        if ready {
            true
        } else {
            if self.healthy.remove(pair_id).is_some() {
                self.recheck = true;
            }
            self.paused.insert(pair_id.to_owned());
            false
        }
    }
    pub fn publish(
        &mut self,
        epoch: u64,
        healthy: HashMap<String, RegisteredWatch>,
        configured: &HashSet<String>,
    ) -> Vec<String> {
        if self.epoch != epoch || self.recheck {
            return Vec::new();
        }
        self.healthy = healthy;
        self.paused.retain(|id| configured.contains(id));
        let ready: Vec<_> =
            self.paused.iter().filter(|id| self.healthy.contains_key(*id)).cloned().collect();
        for id in &ready {
            self.paused.remove(id);
        }
        ready
    }
    pub fn mark_unhealthy(&mut self, pair_id: &str) {
        self.healthy.remove(pair_id);
        self.paused.insert(pair_id.to_owned());
        self.recheck = true;
    }
    pub fn take_recheck(&mut self) -> bool {
        std::mem::take(&mut self.recheck)
    }
    pub fn invalidate(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.healthy.clear();
        self.epoch
    }
}

pub(crate) fn watch_is_ready_or_defer(state: &AppState, pair: &crate::models::FolderPair) -> bool {
    state.watch_gate.lock().map(|mut gate| gate.request(pair)).unwrap_or(false)
}

/// Reserves a run slot for `pair_id`. Different pairs may run concurrently.
pub fn try_acquire_pair_run(state: &AppState, pair_id: &str) -> Result<Arc<AtomicBool>, String> {
    let _guard = state.pair_admission.lock().map_err(|e| e.to_string())?;
    acquire_pair_run_locked(state, pair_id)
}

fn acquire_pair_run_locked(state: &AppState, pair_id: &str) -> Result<Arc<AtomicBool>, String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut runs = state.active_runs.lock().map_err(|e| e.to_string())?;
    if runs.contains_key(pair_id) {
        return Err(format!("sync run already in progress for pair {pair_id}"));
    }
    let mut in_progress = state.sync_in_progress.lock().map_err(|e| e.to_string())?;
    in_progress.insert(pair_id.to_string());
    drop(in_progress);
    runs.insert(pair_id.to_string(), cancel.clone());
    Ok(cancel)
}

/// Clears the run slot when it matches `slot` and transfers pending reasons.
/// Returns whether a pending watch sync and/or scheduled sync were queued for this pair.
pub fn release_pair_run_slot(
    state: &AppState,
    pair_id: &str,
    slot: &Arc<AtomicBool>,
) -> Option<(bool, bool)> {
    let _guard = state.pair_admission.lock().ok()?;
    let mut runs = state.active_runs.lock().ok()?;
    let active = runs.get(pair_id)?;
    if !Arc::ptr_eq(active, slot) {
        return None;
    }
    runs.remove(pair_id);
    drop(runs);

    if let Ok(mut in_progress) = state.sync_in_progress.lock() {
        in_progress.remove(pair_id);
    }
    let watch_pending =
        state.pending_watch_syncs.lock().ok().is_some_and(|mut g| g.remove(pair_id));
    let schedule_pending =
        state.pending_schedule_syncs.lock().ok().is_some_and(|mut g| g.remove(pair_id));
    if watch_pending || schedule_pending {
        if let Ok(mut automatic) = state.pending_automatic_syncs.lock() {
            automatic.remove(pair_id);
        }
    }

    Some((watch_pending, schedule_pending))
}

#[derive(Clone, Copy, Debug, Hash, Eq, PartialEq)]
pub enum AutomaticReason {
    Watch,
    Schedule,
}

fn enqueue_locked(state: &AppState, pair_id: &str, reason: AutomaticReason) -> bool {
    let target = match reason {
        AutomaticReason::Watch => &state.pending_watch_syncs,
        AutomaticReason::Schedule => &state.pending_schedule_syncs,
    };
    let inserted =
        target.lock().map(|mut pending| pending.insert(pair_id.to_owned())).unwrap_or(false);
    if let Ok(mut all) = state.pending_automatic_syncs.lock() {
        all.insert(pair_id.to_owned());
    }
    inserted
}

fn dequeue_locked(state: &AppState, pair_id: &str, reason: AutomaticReason) {
    let target = match reason {
        AutomaticReason::Watch => &state.pending_watch_syncs,
        AutomaticReason::Schedule => &state.pending_schedule_syncs,
    };
    if let Ok(mut pending) = target.lock() {
        pending.remove(pair_id);
    }
    let watch = state.pending_watch_syncs.lock().map(|g| g.contains(pair_id)).unwrap_or(true);
    let schedule = state.pending_schedule_syncs.lock().map(|g| g.contains(pair_id)).unwrap_or(true);
    if !watch && !schedule {
        if let Ok(mut all) = state.pending_automatic_syncs.lock() {
            all.remove(pair_id);
        }
    }
}

/// Atomically owns a slot or records the triggering reason for its owner to drain.
pub(crate) fn acquire_or_enqueue(
    state: &AppState,
    pair_id: &str,
    reason: AutomaticReason,
) -> Result<Option<Arc<AtomicBool>>, String> {
    let _guard = state.pair_admission.lock().map_err(|e| e.to_string())?;
    if state.active_runs.lock().map_err(|e| e.to_string())?.contains_key(pair_id) {
        enqueue_locked(state, pair_id, reason);
        return Ok(None);
    }
    let slot = acquire_pair_run_locked(state, pair_id)?;
    dequeue_locked(state, pair_id, reason);
    Ok(Some(slot))
}

/// Releases ownership and records the retry without a release/enqueue gap.
pub(crate) fn defer_for_capacity(
    state: &AppState,
    pair_id: &str,
    slot: &Arc<AtomicBool>,
    reason: AutomaticReason,
) -> bool {
    let Ok(_guard) = state.pair_admission.lock() else {
        return false;
    };
    let Ok(mut runs) = state.active_runs.lock() else {
        return false;
    };
    if !runs.get(pair_id).is_some_and(|active| Arc::ptr_eq(active, slot)) {
        return false;
    }
    runs.remove(pair_id);
    if let Ok(mut progress) = state.sync_in_progress.lock() {
        progress.remove(pair_id);
    }
    enqueue_locked(state, pair_id, reason);
    true
}

pub(crate) fn take_pending_sync(state: &AppState, reason: AutomaticReason) -> Option<String> {
    let _guard = state.pair_admission.lock().ok()?;
    let target = match reason {
        AutomaticReason::Watch => &state.pending_watch_syncs,
        AutomaticReason::Schedule => &state.pending_schedule_syncs,
    };
    let id = target.lock().ok()?.iter().next().cloned()?;
    dequeue_locked(state, &id, reason);
    Some(id)
}

#[cfg(test)]
pub(crate) fn enqueue_pending_watch_sync(state: &AppState, pair_id: impl Into<String>) -> bool {
    let Ok(_guard) = state.pair_admission.lock() else {
        return false;
    };
    enqueue_locked(state, &pair_id.into(), AutomaticReason::Watch)
}
#[cfg(test)]
pub(crate) fn enqueue_pending_schedule_sync(state: &AppState, pair_id: impl Into<String>) -> bool {
    let Ok(_guard) = state.pair_admission.lock() else {
        return false;
    };
    enqueue_locked(state, &pair_id.into(), AutomaticReason::Schedule)
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
