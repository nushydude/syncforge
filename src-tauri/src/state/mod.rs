mod preview_store;
mod watch_gate;
mod work_coordinator;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crate::persistence::{DatabaseManager, PersistenceError};
use crate::scheduler::ScheduleService;
use crate::sniffer::SnifferService;
use crate::update_channels::UpdateChannel;
use crate::watcher::WatchService;
use crate::window_state::WindowStateStore;

#[cfg(test)]
use preview_store::PREVIEW_PLAN_TTL_MS;
pub use preview_store::{PreviewPlanStore, PREVIEW_PAGE_MAX};
pub(crate) use watch_gate::watch_is_ready_or_defer;
pub use watch_gate::{RegisteredWatch, WatchGate};
pub use work_coordinator::{
    canonical_job_roots, HeavyJobKind, HeavyJobPermit, WorkCoordinator, WorkRequest,
};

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
                plans.purge_expired(crate::now_millis());
            }
        }
        self.db.release_idle_memory();
        self.sniffer.release_idle_memory();
    }

    pub fn active_run_ids(&self) -> Result<Vec<String>, String> {
        let guard = self.active_runs.lock().map_err(|e| e.to_string())?;
        let mut ids: Vec<String> = guard.keys().cloned().collect();
        ids.sort();
        Ok(ids)
    }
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

    let watch_pending =
        state.pending_watch_syncs.lock().ok().is_some_and(|mut g| g.remove(pair_id));
    let schedule_pending =
        state.pending_schedule_syncs.lock().ok().is_some_and(|mut g| g.remove(pair_id));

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
    target.lock().map(|mut pending| pending.insert(pair_id.to_owned())).unwrap_or(false)
}

fn dequeue_locked(state: &AppState, pair_id: &str, reason: AutomaticReason) {
    let target = match reason {
        AutomaticReason::Watch => &state.pending_watch_syncs,
        AutomaticReason::Schedule => &state.pending_schedule_syncs,
    };
    if let Ok(mut pending) = target.lock() {
        pending.remove(pair_id);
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
#[path = "../state_tests.rs"]
mod tests;
