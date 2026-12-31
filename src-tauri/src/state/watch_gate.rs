use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::AppState;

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
        self.request_with(&pair.id, &crate::planner::config_fingerprint(pair), |path| {
            crate::fs_identity::root_identity(path).ok()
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
