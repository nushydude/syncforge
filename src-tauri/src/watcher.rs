use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use tauri::{AppHandle, State};

use crate::models::FolderPair;
use crate::path_normalization;
use crate::run_coordinator::{emit_event, run_watch_sync};
use crate::state::{AppState, RegisteredWatch};

pub const DEBOUNCE_MS: u64 = 2000;
const MAX_DEBOUNCE_MS: u64 = 10_000;
const REGISTRATION_RETRY: Duration = Duration::from_secs(5);

/// Bounded per-pair debounce: continuous changes are serviced by a maximum deadline.
#[derive(Debug)]
pub struct DebounceScheduler {
    delay: Duration,
    max_delay: Duration,
    deadlines: HashMap<String, (Instant, Instant)>,
}
impl DebounceScheduler {
    pub fn new(delay: Duration) -> Self {
        Self { delay, max_delay: Duration::from_millis(MAX_DEBOUNCE_MS), deadlines: HashMap::new() }
    }
    pub fn touch(&mut self, pair_id: &str, now: Instant) {
        let value = self
            .deadlines
            .entry(pair_id.to_string())
            .or_insert((now + self.delay, now + self.max_delay));
        value.0 = (now + self.delay).min(value.1);
    }
    pub fn take_ready(&mut self, now: Instant) -> Vec<String> {
        let ready: Vec<_> = self
            .deadlines
            .iter()
            .filter(|(_, (deadline, _))| now >= *deadline)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ready {
            self.deadlines.remove(id);
        }
        ready
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.values().map(|(deadline, _)| *deadline).min()
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct RootKey {
    pair_id: String,
    side: &'static str,
    path: PathBuf,
}

fn desired_roots(pairs: &[FolderPair]) -> HashSet<RootKey> {
    pairs
        .iter()
        .filter(|p| p.enabled && p.watch_enabled)
        .flat_map(|pair| {
            [
                RootKey {
                    pair_id: pair.id.clone(),
                    side: "left",
                    path: PathBuf::from(path_normalization::to_long_path(&pair.left_path)),
                },
                RootKey {
                    pair_id: pair.id.clone(),
                    side: "right",
                    path: PathBuf::from(path_normalization::to_long_path(&pair.right_path)),
                },
            ]
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchHealth {
    pub pair_id: String,
    pub status: &'static str,
    pub issues: Vec<String>,
}

struct RootSlot<W> {
    watcher: Option<W>,
    identity: Option<String>,
    error: Option<String>,
    failed_once: bool,
}

/// Reconciles each registration independently; failed roots never drop healthy handles.
fn reconcile_roots<W>(
    slots: &mut HashMap<RootKey, RootSlot<W>>,
    desired: &HashSet<RootKey>,
    mut register: impl FnMut(&RootKey) -> Result<(W, String), String>,
) -> HashSet<String> {
    slots.retain(|key, _| desired.contains(key));
    let mut recovered = HashSet::new();
    for key in desired {
        let slot = slots.entry(key.clone()).or_insert_with(|| RootSlot {
            watcher: None,
            identity: None,
            error: None,
            failed_once: false,
        });
        if slot.watcher.is_some() {
            continue;
        }
        match register(key) {
            Ok((watcher, identity)) => {
                slot.watcher = Some(watcher);
                slot.identity = Some(identity);
                slot.error = None;
                if slot.failed_once {
                    recovered.insert(key.pair_id.clone());
                }
                slot.failed_once = false;
            }
            Err(error) => {
                slot.error = Some(error);
                slot.failed_once = true;
            }
        }
    }
    recovered
}

fn invalidate_changed_roots<W>(
    slots: &mut HashMap<RootKey, RootSlot<W>>,
    mut identify: impl FnMut(&RootKey) -> Result<String, String>,
) {
    for (key, slot) in slots {
        if slot.watcher.is_none() {
            continue;
        }
        let observed = identify(key);
        if observed.as_ref().ok() != slot.identity.as_ref() {
            slot.watcher = None;
            slot.identity = None;
            slot.error = Some(observed.err().unwrap_or_else(|| "folder identity changed".into()));
            slot.failed_once = true;
        }
    }
}

fn watch_configs(pairs: &[FolderPair]) -> HashMap<String, String> {
    pairs
        .iter()
        .filter(|pair| pair.enabled && pair.watch_enabled)
        .map(|pair| (pair.id.clone(), crate::planner::config_fingerprint(pair)))
        .collect()
}

fn healthy_pairs<W>(
    slots: &HashMap<RootKey, RootSlot<W>>,
    configs: &HashMap<String, String>,
) -> HashMap<String, RegisteredWatch> {
    let mut roots: HashMap<String, Vec<(PathBuf, String)>> = HashMap::new();
    let mut unhealthy = HashSet::new();
    for (key, slot) in slots {
        if slot.watcher.is_some() && slot.error.is_none() {
            if let Some(identity) = &slot.identity {
                roots
                    .entry(key.pair_id.clone())
                    .or_default()
                    .push((key.path.clone(), identity.clone()));
                continue;
            }
        }
        unhealthy.insert(key.pair_id.clone());
    }
    roots
        .into_iter()
        .filter_map(|(id, paths)| {
            if paths.len() != 2 || unhealthy.contains(&id) {
                return None;
            }
            configs.get(&id).map(|config_fingerprint| {
                (
                    id,
                    RegisteredWatch {
                        config_fingerprint: config_fingerprint.clone(),
                        roots: paths,
                    },
                )
            })
        })
        .collect()
}

fn snapshot_health<W>(slots: &HashMap<RootKey, RootSlot<W>>) -> Vec<WatchHealth> {
    let mut issues: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for (key, slot) in slots {
        let list = issues.entry(key.pair_id.clone()).or_default();
        if let Some(error) = &slot.error {
            list.push(format!("{} folder ({}): {}", key.side, key.path.display(), error));
        }
    }
    issues
        .into_iter()
        .map(|(pair_id, mut issues)| {
            issues.sort();
            WatchHealth {
                pair_id,
                status: if issues.is_empty() { "watching" } else { "degraded" },
                issues,
            }
        })
        .collect()
}

enum Control {
    Refresh(Vec<FolderPair>, u64),
    Wake,
    Stop,
}
pub struct WatchService {
    control: Sender<Control>,
    health: Arc<Mutex<Vec<WatchHealth>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for WatchService {
    fn drop(&mut self) {
        let _ = self.control.send(Control::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl WatchService {
    fn start(app: AppHandle, state: Arc<AppState>, pairs: Vec<FolderPair>, epoch: u64) -> Self {
        let (control, rx) = mpsc::channel();
        let control_thread = control.clone();
        let health = Arc::new(Mutex::new(Vec::new()));
        let health_thread = Arc::clone(&health);
        let thread = std::thread::spawn(move || {
            let dirty = Arc::new(Mutex::new(HashSet::<String>::new()));
            let faults = Arc::new(Mutex::new(HashMap::<RootKey, String>::new()));
            let mut desired = desired_roots(&pairs);
            let mut configs = watch_configs(&pairs);
            let mut current_epoch = epoch;
            let mut slots = HashMap::<RootKey, RootSlot<RecommendedWatcher>>::new();
            let mut debounce = DebounceScheduler::new(Duration::from_millis(DEBOUNCE_MS));
            let mut retry_at = Instant::now();
            let mut last_health = Vec::new();
            let mut first_pass = true;
            loop {
                if !first_pass {
                    let now = Instant::now();
                    let next_wake = match (
                        debounce.next_deadline(),
                        (!desired.is_empty() || !slots.is_empty()).then_some(retry_at),
                    ) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    let msg = match next_wake {
                        Some(deadline) => rx.recv_timeout(deadline.saturating_duration_since(now)),
                        None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                    };
                    let mut stop = false;
                    let mut handle_msg = |msg: Control| -> bool {
                        match msg {
                            Control::Refresh(pairs, epoch) => {
                                current_epoch = epoch;
                                desired = desired_roots(&pairs);
                                configs = watch_configs(&pairs);
                                let active_pairs: HashSet<_> =
                                    desired.iter().map(|root| root.pair_id.as_str()).collect();
                                if let Ok(mut failed) = state.watch_failed_fingerprints.lock() {
                                    failed.retain(|pair_id, _| {
                                        active_pairs.contains(pair_id.as_str())
                                    });
                                }
                                retry_at = Instant::now();
                                true
                            }
                            Control::Wake => true,
                            Control::Stop => false,
                        }
                    };
                    match msg {
                        Ok(first) => {
                            if !handle_msg(first) {
                                stop = true;
                            }
                            while !stop {
                                match rx.try_recv() {
                                    Ok(next) => {
                                        if !handle_msg(next) {
                                            stop = true;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    if stop {
                        break;
                    }
                }
                first_pass = false;
                let mut probe_now = false;
                // Consume faults under the gate lock, matching the callback's lock order.
                // A fault arriving later leaves recheck set and blocks stale publication.
                if let Ok(mut gate) = state.watch_gate.lock() {
                    if let Ok(mut errors) = faults.lock() {
                        for (key, error) in errors.drain() {
                            if let Some(slot) = slots.get_mut(&key) {
                                slot.watcher = None;
                                slot.identity = None;
                                slot.error = Some(error);
                                slot.failed_once = true;
                                probe_now = true;
                            }
                        }
                    }
                    probe_now |= gate.take_recheck();
                }
                let now = Instant::now();
                if probe_now {
                    retry_at = now;
                }
                if now >= retry_at {
                    // Detect unavailable or replaced roots, even when the same pathname still exists.
                    invalidate_changed_roots(&mut slots, |key| {
                        if !key.path.is_dir() {
                            return Err("folder is unavailable".into());
                        }
                        crate::fs_identity::root_identity(&key.path)
                            .map_err(|e| format!("cannot verify folder identity: {e}"))
                    });
                    let recovered = reconcile_roots(&mut slots, &desired, |key| {
                        let key_callback = key.clone();
                        let dirty_callback = Arc::clone(&dirty);
                        let faults_callback = Arc::clone(&faults);
                        let state_callback = Arc::clone(&state);
                        let control_callback = control_thread.clone();
                        if !key.path.is_dir() {
                            return Err("folder is unavailable".into());
                        }
                        let identity = crate::fs_identity::root_identity(&key.path)
                            .map_err(|e| format!("cannot verify folder identity: {e}"))?;
                        let mut watcher = RecommendedWatcher::new(
                            move |result: Result<notify::Event, notify::Error>| match result {
                                Ok(event)
                                    if event.need_rescan()
                                        || matches!(
                                            event.kind,
                                            EventKind::Create(_)
                                                | EventKind::Modify(_)
                                                | EventKind::Remove(_)
                                                | EventKind::Any
                                        ) =>
                                {
                                    // Ignore pure SyncForge staging/temp file churn so copy stages
                                    // do not self-trigger redundant watch cycles.
                                    let only_temp_files = !event.need_rescan()
                                        && !event.paths.is_empty()
                                        && event.paths.iter().all(|p| {
                                            p.file_name()
                                                .and_then(|n| n.to_str())
                                                .is_some_and(crate::scanner::is_syncforge_temp_file)
                                        });
                                    if !only_temp_files {
                                        if let Ok(mut dirty) = dirty_callback.lock() {
                                            if dirty.insert(key_callback.pair_id.clone()) {
                                                let _ = control_callback.send(Control::Wake);
                                            }
                                        }
                                    }
                                }
                                Err(error) => {
                                    if let Ok(mut gate) = state_callback.watch_gate.lock() {
                                        gate.mark_unhealthy(&key_callback.pair_id);
                                        if let Ok(mut faults) = faults_callback.lock() {
                                            faults.insert(key_callback.clone(), error.to_string());
                                        }
                                    }
                                    let _ = control_callback.send(Control::Wake);
                                }
                                _ => {}
                            },
                            Config::default(),
                        )
                        .map_err(|e| e.to_string())?;
                        watcher
                            .watch(&key.path, RecursiveMode::Recursive)
                            .map_err(|e| e.to_string())?;
                        let after = crate::fs_identity::root_identity(&key.path)
                            .map_err(|e| format!("cannot verify folder identity: {e}"))?;
                        if identity != after {
                            return Err("folder identity changed during registration".into());
                        }
                        Ok((watcher, identity))
                    });
                    if let Ok(mut dirty) = dirty.lock() {
                        dirty.extend(recovered);
                    }
                    retry_at = now + REGISTRATION_RETRY;
                }
                let configured: HashSet<String> =
                    desired.iter().map(|root| root.pair_id.clone()).collect();
                let recovered_pending = state
                    .watch_gate
                    .lock()
                    .map(|mut gate| {
                        gate.publish(current_epoch, healthy_pairs(&slots, &configs), &configured)
                    })
                    .unwrap_or_default();
                if let Ok(mut dirty) = dirty.lock() {
                    dirty.extend(recovered_pending);
                }
                let current = snapshot_health(&slots);
                if current != last_health {
                    if let Ok(mut shared) = health_thread.lock() {
                        *shared = current.clone();
                    }
                    let _ = emit_event(&app, "watch://health", &current);
                    last_health = current;
                }
                if let Ok(mut dirty) = dirty.lock() {
                    for id in dirty.drain() {
                        debounce.touch(&id, now);
                    }
                }
                // This runs on every iteration, even under sustained control or event traffic.
                for pair_id in debounce.take_ready(now) {
                    run_watch_sync(app.clone(), Arc::clone(&state), pair_id);
                }
            }
        });
        Self { control, health, thread: Some(thread) }
    }
}

#[tauri::command]
pub fn get_watch_health(state: State<'_, Arc<AppState>>) -> Result<Vec<WatchHealth>, String> {
    let service = state.watch_service.lock().map_err(|e| e.to_string())?;
    match service.as_ref() {
        Some(service) => {
            service.health.lock().map(|value| value.clone()).map_err(|e| e.to_string())
        }
        None => Ok(Vec::new()),
    }
}

pub fn refresh_watch_service(app: &AppHandle, state: &Arc<AppState>) -> Result<(), String> {
    // Serialize refreshes so an older configuration cannot replace a newer one.
    let mut guard = state.watch_service.lock().map_err(|e| e.to_string())?;
    let pairs = state.db.list_pairs().map_err(|e| e.to_string())?;
    let epoch = state.watch_gate.lock().map_err(|e| e.to_string())?.invalidate();
    if let Some(service) = guard.as_ref() {
        if service.control.send(Control::Refresh(pairs.clone(), epoch)).is_err() {
            // Supervisor thread exited unexpectedly; respawn a clean worker.
            *guard = Some(WatchService::start(app.clone(), Arc::clone(state), pairs, epoch));
        }
    } else {
        *guard = Some(WatchService::start(app.clone(), Arc::clone(state), pairs, epoch));
    }
    Ok(())
}

#[cfg(test)]
#[path = "watcher_tests.rs"]
mod tests;
