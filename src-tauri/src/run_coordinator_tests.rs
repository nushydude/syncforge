use super::*;
use crate::state::{release_pair_run_slot, try_acquire_pair_run, AppState};
use tempfile::TempDir;

fn prepared_copy() -> (crate::models::FolderPair, crate::engine::PreparedPlan) {
    use crate::models::{FileEntry, FolderPair, SyncMode, SyncPlan};
    let pair = FolderPair {
        id: "p".into(),
        name: "test".into(),
        left_path: "left".into(),
        right_path: "right".into(),
        mode: SyncMode::Echo,
        filters: Default::default(),
        conflict_policy: ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: false,
        watch_enabled: true,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    let file = |hash: &str, modified| FileEntry {
        relative_path: "item".into(),
        size: 4,
        modified_secs: modified,
        modified_nanos: 0,
        is_dir: false,
        hash: Some(hash.into()),
        deleted: false,
    };
    let plan = SyncPlan {
        pair_id: pair.id.clone(),
        actions: vec![SyncAction::CopyLeftToRight { path: "item".into() }],
        scanned_left: 1,
        scanned_right: 1,
        scan_skipped_left: 0,
        scan_skipped_right: 0,
        scan_warnings: vec![],
        requires_attention: false,
        preview_file_errors: Default::default(),
    };
    let prepared = crate::engine::PreparedPlan {
        plan,
        preconditions: crate::engine::PlanPreconditions {
            left: vec![file("same", 10)],
            right: vec![file("same", 20)],
        },
        root_keys: ["l".into(), "r".into()],
        baseline_generation: None,
        baseline_revision: None,
    };
    (pair, prepared)
}

#[test]
fn watch_equivalent_content_does_not_repeat_copy_on_different_timestamps() {
    let (_, mut prepared) = prepared_copy();
    remove_equivalent_watch_copies(&mut prepared, None, &AtomicBool::new(false));
    assert!(prepared.plan.actions.is_empty());
}

#[test]
fn watch_equivalent_content_hashes_from_disk_when_fresh_plan_has_no_hashes() {
    let temp = tempfile::TempDir::new().unwrap();
    let left_dir = temp.path().join("left");
    let right_dir = temp.path().join("right");
    std::fs::create_dir_all(&left_dir).unwrap();
    std::fs::create_dir_all(&right_dir).unwrap();
    std::fs::write(left_dir.join("item"), b"same").unwrap();
    std::fs::write(right_dir.join("item"), b"same").unwrap();

    let (_, mut prepared) = prepared_copy();
    prepared.preconditions.left[0].hash = None;
    prepared.preconditions.right[0].hash = None;
    remove_equivalent_watch_copies(
        &mut prepared,
        Some((&left_dir, &right_dir)),
        &AtomicBool::new(false),
    );
    assert!(prepared.plan.actions.is_empty());
}

#[test]
fn failed_plan_fingerprint_ignores_unrelated_stage_churn_but_tracks_new_versions() {
    let (pair, mut prepared) = prepared_copy();
    let original = watch_plan_fingerprint(&pair, &prepared);
    let mut unrelated = prepared.preconditions.right[0].clone();
    unrelated.relative_path = ".syncforge-owned.stage".into();
    unrelated.modified_secs += 1;
    prepared.preconditions.right.push(unrelated);
    assert_eq!(watch_plan_fingerprint(&pair, &prepared), original);
    prepared.preconditions.left[0].hash = Some("changed".into());
    assert_ne!(watch_plan_fingerprint(&pair, &prepared), original);
}

#[test]
fn unchanged_failed_action_is_skipped_while_new_work_and_versions_continue() {
    let (pair, mut prepared) = prepared_copy();
    prepared.preconditions.right[0].hash = Some("different".into());
    let original = watch_action_evidence(&pair, &prepared);
    let known = std::collections::HashMap::from([(original[0].0.clone(), original[0].1.clone())]);
    prepared.plan.actions.push(SyncAction::CopyLeftToRight { path: "new".into() });
    let evidence = watch_action_evidence(&pair, &prepared);
    let suppressed = suppress_unchanged_failures(&mut prepared, &evidence, &known);
    assert_eq!(suppressed.len(), 1);
    assert!(matches!(&prepared.plan.actions[0], SyncAction::Skip { path, .. } if path == "item"));
    assert!(
        matches!(&prepared.plan.actions[1], SyncAction::CopyLeftToRight { path } if path == "new")
    );
    let (_, mut changed) = prepared_copy();
    changed.preconditions.right[0].hash = Some("new-version".into());
    let evidence = watch_action_evidence(&pair, &changed);
    assert!(suppress_unchanged_failures(&mut changed, &evidence, &known).is_empty());
}

#[test]
fn empty_watch_plan_is_detected() {
    assert!(watch_plan_is_empty(&[]));
    assert!(!watch_plan_is_empty(&[SyncAction::CopyLeftToRight { path: "a.txt".into() }]));
}

/// Simulates `run_watch_sync` acquiring, finding an empty plan, and releasing without
/// enqueueing a follow-up watch run (no feedback loop).
#[test]
fn empty_watch_plan_release_does_not_requeue_watch_sync() {
    let data_dir = TempDir::new().expect("tempdir");
    let state = AppState::new(data_dir.path().to_path_buf()).expect("app state");

    let cancel = try_acquire_pair_run(&state, "pair-a").expect("acquire");
    assert!(watch_plan_is_empty(&[]));

    let pending = release_pair_run_slot(&state, "pair-a", &cancel).expect("release");

    assert_eq!(pending, (false, false));
    assert!(state.pending_watch_syncs.lock().expect("lock").is_empty());
}
