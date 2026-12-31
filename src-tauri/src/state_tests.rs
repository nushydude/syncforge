use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Barrier;
use std::thread;
use tempfile::TempDir;

#[test]
fn heavy_jobs_are_admitted_at_the_global_capacity() {
    let coordinator = Arc::new(WorkCoordinator::new());
    let permit_a = coordinator
        .acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
        .expect("first permit");
    let permit_b = coordinator
        .acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
        .expect("second permit");
    let (sender, receiver) = mpsc::channel();
    let started = Arc::new(Barrier::new(2));
    let worker_started = Arc::clone(&started);
    let worker_coordinator = Arc::clone(&coordinator);
    let worker = thread::spawn(move || {
        worker_started.wait();
        let _permit = worker_coordinator
            .acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
            .expect("queued permit");
        sender.send(()).expect("send admission");
    });

    started.wait();
    assert!(receiver.try_recv().is_err());
    drop(permit_a);
    receiver.recv().expect("queued job admitted");
    drop(permit_b);
    worker.join().expect("worker joined");
}

#[tokio::test]
async fn permit_release_notifies_queued_background_work() {
    let coordinator = Arc::new(WorkCoordinator::new());
    let permit_a = coordinator
        .acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
        .expect("first permit");
    let permit_b = coordinator
        .acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
        .expect("second permit");
    let waiter_coordinator = Arc::clone(&coordinator);
    let waiter = tokio::spawn(async move {
        waiter_coordinator
            .wait_for_release(WorkRequest::new(Vec::new(), false, HeavyJobKind::ManualRun))
            .await;
    });
    tokio::task::yield_now().await;
    drop(permit_a);
    waiter.await.expect("waiter notified");
    drop(permit_b);
}

#[test]
fn overlapping_writer_roots_wait_for_each_other() {
    let coordinator = Arc::new(WorkCoordinator::new());
    let root = PathBuf::from("C:\\syncforge-test-root");
    let child = root.join("nested");
    let started = Arc::new(Barrier::new(2));
    let release_first = Arc::new(Barrier::new(2));
    let release_second = Arc::new(Barrier::new(2));
    let first_coordinator = Arc::clone(&coordinator);
    let first_started = Arc::clone(&started);
    let first_release = Arc::clone(&release_first);
    let active = Arc::new(AtomicUsize::new(0));
    let first_active = Arc::clone(&active);
    let (first_sender, first_receiver) = mpsc::channel();
    let first = thread::spawn(move || {
        let _permit = first_coordinator
            .acquire(WorkRequest::new(vec![root], true, HeavyJobKind::Watch))
            .expect("first writer permit");
        assert_eq!(first_active.fetch_add(1, Ordering::SeqCst), 0);
        first_started.wait();
        first_sender.send(()).expect("first writer started");
        first_release.wait();
        first_active.fetch_sub(1, Ordering::SeqCst);
    });

    let second_coordinator = Arc::clone(&coordinator);
    let second_started = Arc::clone(&started);
    let second_release = Arc::clone(&release_second);
    let second_active = Arc::clone(&active);
    let (second_sender, second_receiver) = mpsc::channel();
    let second = thread::spawn(move || {
        second_started.wait();
        let _permit = second_coordinator
            .acquire(WorkRequest::new(vec![child], true, HeavyJobKind::Scheduled))
            .expect("nested writer permit");
        let active_now = second_active.fetch_add(1, Ordering::SeqCst) + 1;
        second_sender.send(active_now).expect("second writer admitted");
        second_release.wait();
        second_active.fetch_sub(1, Ordering::SeqCst);
    });

    first_receiver.recv().expect("first writer admitted");
    assert!(second_receiver.try_recv().is_err());
    release_first.wait();
    assert_eq!(second_receiver.recv().expect("nested writer admitted"), 1);
    release_second.wait();
    first.join().expect("first writer joined");
    second.join().expect("second writer joined");
}

#[test]
fn root_conflict_is_not_a_capacity_retry_loop() {
    let coordinator = Arc::new(WorkCoordinator::new());
    let root = PathBuf::from("C:\\syncforge-test-root");
    let child = root.join("nested");
    let permit = coordinator
        .acquire(WorkRequest::new(vec![root], true, HeavyJobKind::Watch))
        .expect("writer permit");
    assert!(coordinator
        .try_acquire(WorkRequest::new(vec![child.clone()], true, HeavyJobKind::Scheduled))
        .expect("try admission")
        .is_none());
    drop(permit);
    assert!(coordinator
        .try_acquire(WorkRequest::new(vec![child], true, HeavyJobKind::Scheduled))
        .expect("retry admission")
        .is_some());
}

#[test]
fn automatic_queue_preserves_both_reasons_with_one_pair_entry() {
    let data_dir = TempDir::new().expect("tempdir");
    let state = AppState::new(data_dir.path().to_path_buf()).expect("app state");
    assert!(enqueue_pending_watch_sync(&state, "pair-a"));
    assert!(enqueue_pending_schedule_sync(&state, "pair-a"));
    assert!(enqueue_pending_schedule_sync(&state, "pair-b"));
    assert_eq!(state.pending_watch_syncs.lock().unwrap().len(), 1);
    assert_eq!(state.pending_schedule_syncs.lock().unwrap().len(), 2);
}

#[test]
fn preview_accounting_uses_reserved_capacity_and_releases_it() {
    let mut reason = String::with_capacity(1024 * 1024);
    reason.push('x');
    let prepared = crate::engine::PreparedPlan {
        plan: crate::models::SyncPlan {
            pair_id: "pair".into(),
            actions: vec![crate::models::SyncAction::Skip { path: "file".into(), reason }],
            scanned_left: 0,
            scanned_right: 0,
            scan_skipped_left: 0,
            scan_skipped_right: 0,
            scan_warnings: vec![],
            requires_attention: false,
            preview_file_errors: Default::default(),
        },
        preconditions: crate::engine::PlanPreconditions { left: vec![], right: vec![] },
        root_keys: [String::new(), String::new()],
        baseline_generation: None,
        baseline_revision: None,
    };
    let mut store = PreviewPlanStore::new();
    let id = store.insert("pair".into(), "config".into(), prepared, 100).unwrap();
    assert!(store.bytes >= 1024 * 1024);
    store.take(&id, "pair", "config", 101).unwrap();
    assert_eq!(store.bytes, 0);
}

#[test]
fn preview_plan_store_pages_bounds_and_validates_handles() {
    let mut store = PreviewPlanStore::new();
    let plan = crate::models::SyncPlan {
        pair_id: "pair-a".into(),
        actions: (0..=PREVIEW_PAGE_MAX)
            .map(|index| crate::models::SyncAction::Skip {
                path: format!("file-{index}.txt"),
                reason: "test".into(),
            })
            .collect(),
        scanned_left: 0,
        scanned_right: 0,
        scan_skipped_left: 0,
        scan_skipped_right: 0,
        scan_warnings: vec![],
        requires_attention: false,
        preview_file_errors: Default::default(),
    };
    let id = store
        .insert(
            "pair-a".into(),
            "fingerprint-a".into(),
            crate::engine::PreparedPlan {
                plan,
                preconditions: crate::engine::PlanPreconditions { left: vec![], right: vec![] },
                root_keys: [String::new(), String::new()],
                baseline_generation: None,
                baseline_revision: None,
            },
            100,
        )
        .expect("store plan");
    assert!(
        store.bytes >= (PREVIEW_PAGE_MAX + 1) * std::mem::size_of::<crate::models::SyncAction>()
    );
    let first = store
        .get_page(&id, "pair-a", "fingerprint-a", 0, PREVIEW_PAGE_MAX + 50, 101)
        .expect("first page");
    assert_eq!(first.actions.len(), PREVIEW_PAGE_MAX);
    assert_eq!(first.next_cursor, Some(PREVIEW_PAGE_MAX));
    assert!(store.get_page(&id, "pair-a", "wrong", 0, 1, 101).is_err());
    assert!(store
        .get_page(&id, "pair-a", "fingerprint-a", 0, 1, 100 + PREVIEW_PLAN_TTL_MS)
        .is_err());
    assert_eq!(store.bytes, 0);
}

#[test]
fn every_heavy_job_command_route_uses_the_same_admission_gate() {
    let coordinator = Arc::new(WorkCoordinator::new());
    let roots = vec![PathBuf::from("C:\\syncforge-route-test")];
    let cancel = std::sync::atomic::AtomicBool::new(false);
    drop(
        crate::commands::run::admit_manual_run(&coordinator, roots.clone(), &cancel)
            .expect("manual"),
    );
    drop(
        crate::commands::preview::admit_preview(&coordinator, roots.clone(), &cancel)
            .expect("preview"),
    );
    drop(
        crate::run_coordinator::admit_watch(&coordinator, roots.clone())
            .expect("watch")
            .expect("watch capacity"),
    );
    drop(
        crate::run_coordinator::admit_scheduled(&coordinator, roots.clone())
            .expect("scheduled")
            .expect("scheduled capacity"),
    );
    drop(
        crate::commands::duplicates::admit_duplicate(&coordinator, roots.clone(), &cancel)
            .expect("duplicate"),
    );
    drop(crate::commands::sniffer::admit_sniffer(&coordinator, roots, true).expect("sniffer"));
}

#[test]
fn cancelled_waiter_wakes_immediately_without_holding_slot() {
    let coordinator = Arc::new(WorkCoordinator::new());
    let _p1 =
        coordinator.acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch)).expect("p1");
    let _p2 =
        coordinator.acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch)).expect("p2");

    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let coord_waiter = Arc::clone(&coordinator);
    let cancel_waiter = Arc::clone(&cancel);
    let handle = std::thread::spawn(move || {
        coord_waiter.acquire_manual_cancellable(
            WorkRequest::new(Vec::new(), true, HeavyJobKind::ManualRun),
            &cancel_waiter,
        )
    });

    std::thread::sleep(std::time::Duration::from_millis(30));
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    coordinator.notify_cancel();

    let result = handle.join().expect("join");
    let Err(err) = result else {
        panic!("expected cancelled admission");
    };
    assert_eq!(err, "cancelled");
}

#[test]
fn manual_reservation_prevents_background_slot_stealing() {
    let coordinator = Arc::new(WorkCoordinator::new());
    let permit_a = coordinator
        .acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
        .expect("first background permit");
    let permit_b = coordinator
        .acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
        .expect("second background permit");
    let manual_coordinator = Arc::clone(&coordinator);
    let (manual_sender, manual_receiver) = mpsc::channel();
    let manual = thread::spawn(move || {
        let permit = manual_coordinator
            .acquire_manual(WorkRequest::new(Vec::new(), true, HeavyJobKind::ManualRun))
            .expect("manual permit");
        manual_sender.send(()).expect("manual admission");
        permit
    });
    for _ in 0..10_000 {
        if coordinator.manual_waiter_count() == 1 {
            break;
        }
        thread::yield_now();
    }
    assert_eq!(coordinator.manual_waiter_count(), 1);
    drop(permit_a);
    assert!(coordinator
        .try_acquire(WorkRequest::new(Vec::new(), false, HeavyJobKind::Watch))
        .expect("background admission")
        .is_none());
    manual_receiver.recv().expect("manual job admitted");
    let manual_permit = manual.join().expect("manual worker joined");
    drop(manual_permit);
    drop(permit_b);
}

#[test]
fn different_pairs_can_run_concurrently() {
    let data_dir = TempDir::new().expect("tempdir");
    let state = AppState::new(data_dir.path().to_path_buf()).expect("app state");

    let slot_a = try_acquire_pair_run(&state, "pair-a").expect("acquire a");
    let slot_b = try_acquire_pair_run(&state, "pair-b").expect("acquire b");

    assert!(try_acquire_pair_run(&state, "pair-a").is_err());

    assert!(release_pair_run_slot(&state, "pair-a", &slot_a).is_some());
    let slot_a2 = try_acquire_pair_run(&state, "pair-a").expect("re-acquire a");

    assert!(release_pair_run_slot(&state, "pair-b", &slot_b).is_some());
    assert!(release_pair_run_slot(&state, "pair-a", &slot_a2).is_some());
}

#[test]
fn pending_watch_and_schedule_queues_are_separate() {
    let data_dir = TempDir::new().expect("tempdir");
    let state = AppState::new(data_dir.path().to_path_buf()).expect("app state");

    enqueue_pending_watch_sync(&state, "pair-a");
    enqueue_pending_watch_sync(&state, "pair-a");
    enqueue_pending_schedule_sync(&state, "pair-c");
    enqueue_pending_schedule_sync(&state, "pair-b");

    let mut watch = state.pending_watch_syncs.lock().expect("lock").drain().collect::<Vec<_>>();
    watch.sort();
    let mut schedule =
        state.pending_schedule_syncs.lock().expect("lock").drain().collect::<Vec<_>>();
    schedule.sort();

    assert_eq!(watch, vec!["pair-a".to_string()]);
    assert_eq!(schedule, vec!["pair-b".to_string(), "pair-c".to_string()]);
}

#[test]
fn release_slot_drains_only_matching_pair_pending() {
    let data_dir = TempDir::new().expect("tempdir");
    let state = AppState::new(data_dir.path().to_path_buf()).expect("app state");
    enqueue_pending_watch_sync(&state, "pair-a");
    enqueue_pending_watch_sync(&state, "pair-b");
    enqueue_pending_schedule_sync(&state, "pair-a");

    let slot = try_acquire_pair_run(&state, "pair-a").expect("acquire");
    let pending = release_pair_run_slot(&state, "pair-a", &slot).expect("release");

    assert_eq!(pending, (true, true));
    assert!(state.pending_watch_syncs.lock().expect("lock").contains("pair-b"));
    assert!(state.pending_schedule_syncs.lock().expect("lock").is_empty());
}

#[test]
fn atomic_admission_race_never_strands_watch_or_schedule() {
    for reason in [AutomaticReason::Watch, AutomaticReason::Schedule] {
        for _ in 0..20 {
            let data_dir = TempDir::new().unwrap();
            let state = Arc::new(AppState::new(data_dir.path().to_path_buf()).unwrap());
            let slot = try_acquire_pair_run(&state, "pair").unwrap();
            let barrier = Arc::new(Barrier::new(3));
            let start = Arc::clone(&barrier);
            let dispatch_state = Arc::clone(&state);
            let dispatch = thread::spawn(move || {
                start.wait();
                acquire_or_enqueue(&dispatch_state, "pair", reason).unwrap()
            });
            let start = Arc::clone(&barrier);
            let release_state = Arc::clone(&state);
            let release = thread::spawn(move || {
                start.wait();
                release_pair_run_slot(&release_state, "pair", &slot).unwrap()
            });
            barrier.wait();
            let acquired = dispatch.join().unwrap();
            let pending = release.join().unwrap();
            let delivered = match reason {
                AutomaticReason::Watch => pending.0,
                AutomaticReason::Schedule => pending.1,
            };
            assert!(acquired.is_some() || delivered, "reason must be owned or handed to release");
        }
    }
}

#[test]
fn dirty_events_during_active_run_coalesce_and_survive_release() {
    let data_dir = TempDir::new().unwrap();
    let state = AppState::new(data_dir.path().to_path_buf()).unwrap();
    let active = try_acquire_pair_run(&state, "pair").unwrap();
    for _ in 0..20 {
        assert!(acquire_or_enqueue(&state, "pair", AutomaticReason::Watch).unwrap().is_none());
    }
    assert_eq!(state.pending_watch_syncs.lock().unwrap().len(), 1);
    assert_eq!(release_pair_run_slot(&state, "pair", &active), Some((true, false)));
}

#[test]
fn capacity_deferral_keeps_both_reasons_until_retry_admission() {
    let data_dir = TempDir::new().unwrap();
    let state = AppState::new(data_dir.path().to_path_buf()).unwrap();
    let slot = try_acquire_pair_run(&state, "pair").unwrap();
    assert!(acquire_or_enqueue(&state, "pair", AutomaticReason::Schedule).unwrap().is_none());
    assert!(defer_for_capacity(&state, "pair", &slot, AutomaticReason::Watch));
    let next = acquire_or_enqueue(&state, "pair", AutomaticReason::Watch).unwrap().unwrap();
    assert_eq!(release_pair_run_slot(&state, "pair", &next), Some((false, true)));
}

#[test]
fn cancel_flag_stored_in_active_runs() {
    let data_dir = TempDir::new().expect("tempdir");
    let state = AppState::new(data_dir.path().to_path_buf()).expect("app state");
    let slot = try_acquire_pair_run(&state, "pair-a").expect("acquire");
    state
        .active_runs
        .lock()
        .expect("lock")
        .get("pair-a")
        .expect("flag")
        .store(true, Ordering::Relaxed);
    assert!(slot.load(Ordering::Relaxed));
}

fn sample_prepared_plan(pair_id: &str) -> crate::engine::PreparedPlan {
    crate::engine::PreparedPlan {
        plan: crate::models::SyncPlan {
            pair_id: pair_id.into(),
            actions: vec![crate::models::SyncAction::CopyLeftToRight { path: "note.txt".into() }],
            scanned_left: 1,
            scanned_right: 0,
            scan_skipped_left: 0,
            scan_skipped_right: 0,
            scan_warnings: vec![],
            requires_attention: false,
            preview_file_errors: Default::default(),
        },
        preconditions: crate::engine::PlanPreconditions { left: vec![], right: vec![] },
        root_keys: ["left".into(), "right".into()],
        baseline_generation: None,
        baseline_revision: None,
    }
}

#[test]
fn preview_plan_store_purge_expired_and_clear_zero_bytes() {
    let mut store = PreviewPlanStore::new();
    let fresh_id = store
        .insert("pair-a".into(), "fp-a".into(), sample_prepared_plan("pair-a"), 1_000)
        .expect("insert first plan");
    let newer_id = store
        .insert("pair-b".into(), "fp-b".into(), sample_prepared_plan("pair-b"), 200_000)
        .expect("insert second plan");
    assert_eq!(store.plans.len(), 2);
    assert!(store.bytes > 0);

    // At 1_000 + PREVIEW_PLAN_TTL_MS, the first plan is expired while the second remains fresh.
    let expired = store.purge_expired(1_000 + PREVIEW_PLAN_TTL_MS);
    assert_eq!(expired, 1);
    assert_eq!(store.plans.len(), 1);
    assert!(store
        .get_page(&fresh_id, "pair-a", "fp-a", 0, 10, 1_000 + PREVIEW_PLAN_TTL_MS)
        .is_err());
    assert!(store
        .get_page(&newer_id, "pair-b", "fp-b", 0, 10, 1_000 + PREVIEW_PLAN_TTL_MS)
        .is_ok());

    let cleared = store.clear();
    assert_eq!(cleared, 1);
    assert!(store.plans.is_empty());
    assert_eq!(store.bytes, 0);
}
