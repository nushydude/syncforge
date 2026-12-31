use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use tokio::sync::Notify;

use crate::sniffer::SnifferService;

/// Global heavy-job concurrency cap to protect disks, shares, CPU hashing, and SQLite.
pub const HEAVY_JOB_CAPACITY: usize = 2;

pub struct WorkCoordinator {
    heavy_jobs: Mutex<WorkState>,
    wake: Condvar,
    released: Arc<Notify>,
    pub(super) sniffer: Mutex<Option<std::sync::Weak<SnifferService>>>,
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

    fn release_manual_waiter(&self, slots: &mut WorkState, counted_waiter: &mut bool) {
        if *counted_waiter {
            *counted_waiter = false;
            slots.manual_waiters -= 1;
            if slots.manual_waiters == 0 {
                self.wake.notify_all();
                self.released.notify_waiters();
            }
        }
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
            if can_admit_background(&slots, &request) {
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
                self.release_manual_waiter(&mut slots, &mut counted_waiter);
                return Err("cancelled".into());
            }
            if slots.available == 0 && !counted_waiter {
                slots.manual_waiters += 1;
                counted_waiter = true;
            }
            slots = self.wake.wait(slots).map_err(|e| e.to_string())?;
        }
        self.release_manual_waiter(&mut slots, &mut counted_waiter);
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
        if !can_admit_background(&slots, &request) {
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
                .map(|slots| can_admit_background(&slots, &request))
                .unwrap_or(false);
            if ready {
                return;
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub(super) fn manual_waiter_count(&self) -> usize {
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

fn can_admit_background(slots: &WorkState, request: &WorkRequest) -> bool {
    can_admit(slots, request) && !(slots.manual_waiters > 0 && slots.available <= 1)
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
