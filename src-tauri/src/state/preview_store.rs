use std::collections::VecDeque;

use crate::models::PreviewActionPage;

pub const PREVIEW_PAGE_MAX: usize = 200;
#[cfg(test)]
pub(super) const PREVIEW_PLAN_TTL_MS: i64 = 5 * 60 * 1000;
#[cfg(not(test))]
const PREVIEW_PLAN_TTL_MS: i64 = 5 * 60 * 1000;
const PREVIEW_PLAN_MAX_COUNT: usize = 8;
const PREVIEW_PLAN_MAX_BYTES: usize = 128 * 1024 * 1024;

pub(super) struct StoredPreviewPlan {
    id: String,
    pair_id: String,
    config_fingerprint: String,
    created_at: i64,
    prepared: crate::engine::PreparedPlan,
    conflict_indexes: Vec<usize>,
    estimated_bytes: usize,
}

pub struct PreviewPlanStore {
    pub(super) plans: VecDeque<StoredPreviewPlan>,
    pub(super) bytes: usize,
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

    fn find_matching_index(
        &mut self,
        id: &str,
        pair_id: &str,
        config_fingerprint: &str,
        now: i64,
    ) -> Result<usize, String> {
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
        Ok(index)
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
        let index = self.find_matching_index(id, pair_id, config_fingerprint, now)?;
        let stored = self.plans.get(index).expect("preview index exists");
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
        let index = self.find_matching_index(id, pair_id, config_fingerprint, now)?;
        let stored = self.plans.get(index).expect("preview index exists");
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
        let index = self.find_matching_index(id, pair_id, config_fingerprint, now)?;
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
