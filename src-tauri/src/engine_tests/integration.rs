use super::*;

#[test]
fn synchronize_bootstraps_and_propagates_deletions_in_both_directions() {
    let temp = TempDir::new().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    let db = Mutex::new(crate::persistence::Database::open(&temp.path().join("test.db")).unwrap());
    let pair = FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "test".into(),
        left_path: left.to_string_lossy().into_owned(),
        right_path: right.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Synchronize,
        filters: Default::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: false,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    db.lock().unwrap().save_pair(&pair).unwrap();
    let run = || {
        run_pair_impl(
            &db,
            &pair,
            RunOptions { use_recycle_bin: false, ..Default::default() },
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
    };
    fs::write(left.join("a"), b"content").unwrap();
    assert_eq!(run().files_copied, 1);
    let keys = fs_identity::pair_root_keys(&left, &right).unwrap();
    let before = db.load_sync_baseline(&pair, &keys).unwrap().baseline.unwrap().revision;
    let cancelled = AtomicBool::new(false);
    let report = run_pair_impl(&db, &pair, RunOptions::default(), &cancelled, |event| {
        if let ProgressEvent::Update(update) = event {
            if update.message == Some("Capturing snapshot") {
                cancelled.store(true, Ordering::Relaxed);
            }
        }
    })
    .unwrap();
    assert_eq!(report.status, RunStatus::Cancelled);
    assert_eq!(db.load_sync_baseline(&pair, &keys).unwrap().baseline.unwrap().revision, before);
    fs::remove_file(left.join("a")).unwrap();
    assert_eq!(run().files_deleted, 1);
    assert!(!right.join("a").exists());
    fs::write(right.join("b"), b"content").unwrap();
    assert_eq!(run().files_copied, 1);
    fs::remove_file(right.join("b")).unwrap();
    assert_eq!(run().files_deleted, 1);
    assert!(!left.join("b").exists());
}

#[test]
fn baseline_cas_failure_finalizes_failed_report() {
    let temp = TempDir::new().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("item"), b"data").unwrap();
    let db = Mutex::new(crate::persistence::Database::open(&temp.path().join("test.db")).unwrap());
    let pair = FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "test".into(),
        left_path: left.to_string_lossy().into_owned(),
        right_path: right.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Synchronize,
        filters: Default::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: false,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    db.lock().unwrap().save_pair(&pair).unwrap();
    let mut failed = None;
    let error = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &AtomicBool::new(false),
        |event| match event {
            ProgressEvent::Update(update) if update.message == Some("Capturing snapshot") => {
                db.load_sync_baseline(&pair, &["other-left".into(), "other-right".into()]).unwrap();
            }
            ProgressEvent::Owned(progress) if progress.phase == "failed" => {
                failed = progress.report
            }
            _ => {}
        },
    )
    .unwrap_err();
    assert!(error.contains("baseline changed"));
    let report = failed.expect("failed progress");
    assert_eq!(report.status, RunStatus::Failed);
    assert_eq!(report.files_copied, 1);
    assert_eq!(db.lock().unwrap().get_run(&report.run_id).unwrap().unwrap(), report);
}

#[test]
fn reviewed_plan_rejects_new_scope_before_writing() {
    let temp = TempDir::new().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("original"), b"one").unwrap();
    let db = Mutex::new(crate::persistence::Database::open(&temp.path().join("test.db")).unwrap());
    let pair = FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "test".into(),
        left_path: left.to_string_lossy().into_owned(),
        right_path: right.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: Default::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: false,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    db.lock().unwrap().save_pair(&pair).unwrap();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let (plan, l, r) = crate::planner::build_preview(&pair, None, &cancel).unwrap();
    let prepared = prepared_for_test(&db, &pair, plan, l, r);
    fs::write(left.join("new"), b"two").unwrap();
    let error = run_pair_impl(
        &db,
        &pair,
        RunOptions { prepared: Some(prepared), ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(error.starts_with("Preview needs refreshing:"));
    assert!(!right.join("original").exists());
    assert!(!right.join("new").exists());
}

#[test]
fn run_pair_impl_rechecks_names_when_plan_provided() {
    use crate::planner::build_preview;
    use crate::scanner::with_scan_counting;

    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("only.txt"), "data").expect("write");

    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "PlanReuse".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");

    let cancel = std::sync::Arc::new(AtomicBool::new(false));

    let ((plan, left, right), preview_scans) =
        with_scan_counting(|| build_preview(&pair, None, &cancel).expect("preview"));
    let prepared = prepared_for_test(&db, &pair, plan, left, right);
    assert_eq!(preview_scans, 2, "preview should scan left and right once each");

    let (_, run_scans) = with_scan_counting(|| {
        run_pair_impl(
            &db,
            &pair,
            RunOptions { prepared: Some(prepared), use_recycle_bin: false, ..Default::default() },
            &cancel,
            |_| {},
        )
        .expect("run with plan")
    });
    assert_eq!(run_scans, 2, "cached echo runs recheck names without redundant post-run rescans");

    let (_, full_run_scans) = with_scan_counting(|| {
        run_pair_impl(
            &db,
            &pair,
            RunOptions { use_recycle_bin: false, ..Default::default() },
            &cancel,
            |_| {},
        )
        .expect("run without plan")
    });
    assert_eq!(
        full_run_scans, 2,
        "manual echo run without plan should pre-scan both sides without redundant post-run rescans"
    );
}

#[test]
fn run_pair_impl_echo_integration() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("sync.txt"), "from-left").expect("write");
    fs::write(right_dir.join("orphan.txt"), "remove-me").expect("write");

    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "Echo".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut events = Vec::new();
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { verify_hashes: true, use_recycle_bin: false, ..Default::default() },
        &cancel,
        |p| match p {
            ProgressEvent::Owned(p) => events.push(p.phase),
            ProgressEvent::Update(p) => events.push(p.phase.to_owned()),
        },
    )
    .expect("run");

    assert_eq!(report.status, RunStatus::Completed);
    assert!(right_dir.join("sync.txt").exists());
    assert!(!right_dir.join("orphan.txt").exists());
    assert!(events.contains(&"completed".to_string()));
}

#[test]
fn run_pair_impl_finalizes_run_on_scan_failure() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );

    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&right_dir).expect("mkdir");

    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "Broken".into(),
        left_path: data_dir.path().join("missing-left").to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut failed_report: Option<RunReport> = None;
    let err = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |p| {
            if let ProgressEvent::Owned(p) = p {
                if p.phase == "failed" {
                    failed_report = p.report.clone();
                }
            }
        },
    )
    .expect_err("scan should fail");

    assert!(err.contains("Invalid folder pair: cannot resolve left folder"));
    let report = failed_report.expect("failed progress event");
    assert_eq!(report.status, RunStatus::Failed);
    assert!(report.finished_at.is_some());
}

#[test]
fn run_pair_impl_finalizes_run_on_cancel() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");

    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "Cancel".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");

    let cancel = AtomicBool::new(true);
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .expect("cancelled run returns report");

    assert_eq!(report.status, RunStatus::Cancelled);
    assert!(report.finished_at.is_some());
}

#[test]
fn cancel_mid_run_preserves_previous_snapshot_baseline() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("first.txt"), "one").expect("write");
    fs::write(left_dir.join("second.txt"), "two").expect("write");

    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "CancelMid".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let report = run_pair_impl(&db, &pair, RunOptions::default(), &cancel, |p| {
        if let ProgressEvent::Update(p) = p {
            if p.phase == "running" && p.current >= 2 {
                cancel.store(true, Ordering::Relaxed);
            }
        }
    })
    .expect("cancelled run returns report");

    assert_eq!(report.status, RunStatus::Cancelled);
    assert!(report.files_copied > 0 || report.files_deleted > 0);

    let root_keys = crate::fs_identity::pair_root_keys(&left_dir, &right_dir).expect("keys");
    let baseline =
        db.lock().expect("lock").load_sync_baseline(&pair, &root_keys).expect("baseline");
    assert!(baseline.baseline.is_none(), "partial cancellation must not advance the baseline");
}

#[test]
fn stop_on_error_does_not_apply_remaining_actions() {
    run_after_file_error(false, RunStatus::Failed);
}

#[test]
fn continue_on_error_applies_remaining_actions() {
    run_after_file_error(true, RunStatus::CompletedWithErrors);
}

fn run_after_file_error(continue_on_error: bool, expected_status: RunStatus) {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("blocked.txt"), "blocked").expect("write");
    fs::write(left_dir.join("ok.txt"), "ok").expect("write");
    fs::create_dir(right_dir.join("blocked.txt")).expect("block copy target");

    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "File error handling".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let report = run_pair_impl(&db, &pair, RunOptions::default(), &cancel, |_| {})
        .expect("run returns report");

    assert_eq!(report.status, expected_status);
    assert_eq!(report.errors.len(), 1);
    assert!(report.errors[0].starts_with("blocked.txt:"));
    assert_eq!(right_dir.join("ok.txt").exists(), continue_on_error);
    assert!(right_dir.join("blocked.txt").is_dir());
    assert!(!temp_copy_path(&right_dir.join("blocked.txt")).exists());

    let db = db.lock().expect("lock");
    let items = db.list_run_items(&report.run_id).expect("items");
    assert_eq!(items.len(), 1 + usize::from(continue_on_error));
    assert_eq!(items[0].path, "blocked.txt");
    assert_eq!(items[0].status, "failed");
    assert_eq!(db.get_run(&report.run_id).expect("history"), Some(report));
    let root_keys = crate::fs_identity::pair_root_keys(&left_dir, &right_dir).unwrap();
    assert!(db.load_sync_baseline(&pair, &root_keys).expect("baseline").baseline.is_none());
    assert!(db.last_synced_at_by_pair().expect("last synced").is_empty());
}

#[test]
fn large_run_flushes_run_items_in_bounded_batches() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "Batching".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");
    let action_count = RUN_ITEM_BATCH_SIZE * 2 + RUN_ITEM_BATCH_SIZE / 2 + 1;
    let plan = SyncPlan {
        pair_id: pair.id.clone(),
        actions: (0..action_count)
            .map(|index| SyncAction::CreateDirRight { path: format!("dir-{index}") })
            .collect(),
        scanned_left: 0,
        scanned_right: 0,
        scan_skipped_left: 0,
        scan_skipped_right: 0,
        scan_warnings: vec![],
        requires_attention: false,
        preview_file_errors: Default::default(),
    };
    let prepared = prepared_for_test(&db, &pair, plan, vec![], vec![]);
    crate::persistence::reset_run_item_batch_counter();
    reset_progress_emit_counter();
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { prepared: Some(prepared), use_recycle_bin: false, ..Default::default() },
        &AtomicBool::new(false),
        |_| {},
    )
    .expect("run");
    let items = db.lock().expect("lock").list_run_items(&report.run_id).expect("items");
    assert_eq!(items.len(), action_count);
    assert_eq!(crate::persistence::run_item_batch_insert_count(), 3);
    assert!(max_run_item_buffer() <= RUN_ITEM_BATCH_SIZE);

    let failing_plan = SyncPlan {
        pair_id: pair.id.clone(),
        actions: vec![SyncAction::CreateDirRight { path: "failure-dir".into() }],
        scanned_left: 0,
        scanned_right: 0,
        scan_skipped_left: 0,
        scan_skipped_right: 0,
        scan_warnings: vec![],
        requires_attention: false,
        preview_file_errors: Default::default(),
    };
    let current_right = scan_directory(&right_dir, &pair.filters).unwrap().entries;
    let prepared = prepared_for_test(&db, &pair, failing_plan, vec![], current_right);
    crate::persistence::fail_next_run_item_batch();
    let error = run_pair_impl(
        &db,
        &pair,
        RunOptions { prepared: Some(prepared), use_recycle_bin: false, ..Default::default() },
        &AtomicBool::new(false),
        |_| {},
    )
    .expect_err("injected history batch failure");
    assert!(error.contains("history persistence failed"));
}

#[test]
#[cfg(all(unix, not(target_os = "linux")))]
fn run_echo_refuses_when_scan_skips_paths() {
    use std::os::unix::fs::PermissionsExt;

    let data_dir = TempDir::new().expect("tempdir");
    let db = Mutex::new(
        crate::persistence::Database::open(&data_dir.path().join("test.db")).expect("db"),
    );

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("visible.txt"), "ok").expect("write");
    let secret = left_dir.join("secret.txt");
    fs::write(&secret, "hidden").expect("write");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).expect("chmod");

    let pair = crate::models::FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "Echo".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: crate::models::SyncMode::Echo,
        filters: crate::models::Filters::default(),
        conflict_policy: crate::models::ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    };
    db.lock().expect("lock").save_pair(&pair).expect("save pair");

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let err = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .expect_err("run must fail");

    assert!(err.contains("Cannot run Echo sync"));
    assert!(err.contains("skipped"));

    fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).expect("restore");
}
