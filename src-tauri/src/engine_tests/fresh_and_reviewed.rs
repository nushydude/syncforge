use super::*;

#[test]
fn fresh_echo_run_performs_zero_content_hashes_and_emits_scan_progress() {
    use crate::hashing::{hash_invocation_count, reset_hash_invocations};
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(left_dir.join("sub")).unwrap();
    fs::create_dir_all(right_dir.join("sub")).unwrap();
    fs::write(left_dir.join("new.txt"), b"new-content").unwrap();
    fs::write(left_dir.join("sub/updated.txt"), b"updated-content").unwrap();
    fs::write(right_dir.join("sub/updated.txt"), b"old").unwrap();
    fs::write(right_dir.join("orphan.txt"), b"delete-me").unwrap();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();

    reset_hash_invocations();
    let mut scan_messages = Vec::new();
    let mut scan_paths = Vec::new();
    let cancel = AtomicBool::new(false);
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |event| {
            let (phase, message, path) = match &event {
                ProgressEvent::Update(u) => (u.phase, u.message, u.path),
                ProgressEvent::Owned(p) => {
                    (p.phase.as_str(), p.message.as_deref(), p.path.as_deref())
                }
            };
            if phase == "scanning" {
                if let Some(m) = message {
                    scan_messages.push(m.to_owned());
                }
                if let Some(p) = path {
                    scan_paths.push(p.to_owned());
                }
            }
        },
    )
    .unwrap();

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.files_copied, 2);
    assert_eq!(report.files_deleted, 1);
    assert_eq!(hash_invocation_count(), 0);
    assert!(!scan_messages.is_empty());
    assert!(scan_messages.iter().any(|m| m.contains("Checking folder names")));
    assert_eq!(fs::read(right_dir.join("new.txt")).unwrap(), b"new-content");
    assert_eq!(fs::read(right_dir.join("sub/updated.txt")).unwrap(), b"updated-content");
    assert!(!right_dir.join("orphan.txt").exists());
}

#[test]
fn reviewed_echo_run_hashes_each_planned_file_once_during_execution() {
    use crate::hashing::{hash_invocation_count, reset_hash_invocations};
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("a.txt"), b"alpha").unwrap();
    fs::write(left_dir.join("b.txt"), b"bravo").unwrap();
    fs::write(right_dir.join("c.txt"), b"charlie").unwrap();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let (plan, left_pre, right_pre) = crate::planner::build_preview(&pair, None, &cancel).unwrap();
    let prepared = prepared_for_test(&db, &pair, plan, left_pre, right_pre);

    reset_hash_invocations();
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { prepared: Some(prepared), use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.files_copied, 2);
    assert_eq!(report.files_deleted, 1);
    // 3 planned non-empty files (a.txt, b.txt on left; c.txt on right) hashed once each at AtExecution.
    assert_eq!(hash_invocation_count(), 3);
}

#[test]
fn prebuilt_fresh_run_skips_redundant_rescan_and_hashing() {
    use crate::hashing::{hash_invocation_count, reset_hash_invocations};
    use crate::scanner::with_scan_counting;
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("one.txt"), b"one").unwrap();
    fs::write(right_dir.join("extra.txt"), b"two").unwrap();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = AtomicBool::new(false);
    let ((plan, left_pre, right_pre), build_scans) = with_scan_counting(|| {
        crate::planner::build_fresh_plan_observed(&pair, None, &cancel, &mut |_, _, _| {}).unwrap()
    });
    assert_eq!(build_scans, 2);
    let prepared = prepared_for_test(&db, &pair, plan, left_pre, right_pre);

    reset_hash_invocations();
    let (report, run_scans) = with_scan_counting(|| {
        run_pair_impl(
            &db,
            &pair,
            RunOptions {
                prepared: Some(prepared),
                prebuilt_fresh: true,
                use_recycle_bin: false,
                ..Default::default()
            },
            &cancel,
            |_| {},
        )
        .unwrap()
    });

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(run_scans, 0);
    assert_eq!(hash_invocation_count(), 0);
    assert_eq!(report.files_copied, 1);
    assert_eq!(report.files_deleted, 1);
}

#[test]
fn fresh_run_continues_past_source_changed_after_scan_when_continue_on_error() {
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("a.txt"), b"alpha").unwrap();
    fs::write(left_dir.join("b.txt"), b"bravo").unwrap();

    let mut pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    pair.continue_on_error = true;
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = AtomicBool::new(false);
    let mut mutated = false;
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |event| {
            if !mutated {
                if let ProgressEvent::Update(update) = event {
                    if update.phase == "running" && update.path == Some("a.txt") {
                        mutated = true;
                        fs::write(left_dir.join("a.txt"), b"alpha-changed-live").unwrap();
                    }
                }
            }
        },
    )
    .unwrap();

    assert!(mutated);
    assert_eq!(report.status, RunStatus::CompletedWithErrors);
    assert_eq!(report.files_copied, 1);
    assert_eq!(report.errors.len(), 1);
    assert!(report.errors[0].contains("a.txt"), "{:?}", report.errors);
    assert!(!report.errors[0].contains("Preview needs refreshing"), "{:?}", report.errors);
    assert!(!report.errors[0].contains("Preview is stale"), "{:?}", report.errors);
    assert!(!right_dir.join("a.txt").exists());
    assert_eq!(fs::read(right_dir.join("b.txt")).unwrap(), b"bravo");

    let items = db.lock().unwrap().list_run_items(&report.run_id).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items.iter().find(|i| i.path == "a.txt").unwrap().status, "failed");
    assert_eq!(items.iter().find(|i| i.path == "b.txt").unwrap().status, "completed");
}

#[test]
fn fresh_run_stops_on_source_changed_after_scan_when_stop_on_error() {
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("a.txt"), b"alpha").unwrap();
    fs::write(left_dir.join("b.txt"), b"bravo").unwrap();

    let mut pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    pair.continue_on_error = false;
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = AtomicBool::new(false);
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |event| {
            if let ProgressEvent::Update(update) = event {
                if update.phase == "running" && update.path == Some("a.txt") {
                    fs::write(left_dir.join("a.txt"), b"alpha-changed-live").unwrap();
                }
            }
        },
    )
    .unwrap();

    assert_eq!(report.status, RunStatus::Failed);
    assert_eq!(report.files_copied, 0);
    assert_eq!(report.errors.len(), 1);
    assert!(!report.errors[0].contains("Preview needs refreshing"), "{:?}", report.errors);
    assert!(!right_dir.join("a.txt").exists());
    assert!(!right_dir.join("b.txt").exists());
}

#[test]
fn fresh_run_symlink_and_directory_deletion_safety() {
    let temp = TempDir::new().unwrap();
    let outside = temp.path().join("outside.txt");
    fs::write(&outside, b"keep-me").unwrap();
    let link = temp.path().join("link.txt");
    if try_create_symlink_file(&outside, &link) {
        let err = delete_path(&link, false).unwrap_err();
        assert!(err.to_string().contains("symbolic link removal blocked"), "{err}");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&outside).unwrap(), b"keep-me");

        let copy_err = safe_copy_file_cancellable(
            &link,
            &temp.path().join("dest.txt"),
            false,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(copy_err.to_string().contains("source is a link"), "{copy_err}");
        assert!(!temp.path().join("dest.txt").exists());
    }

    // Fresh DeleteRight refuses when a planned file becomes a directory or symlink after scan.
    let db = Mutex::new(crate::persistence::Database::open(&temp.path().join("test.db")).unwrap());
    let left_dir = temp.path().join("left");
    let right_dir = temp.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("a.txt"), b"ok").unwrap();
    fs::write(right_dir.join("extra.txt"), b"stale").unwrap();
    fs::write(right_dir.join("swap.txt"), b"victim").unwrap();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = AtomicBool::new(false);
    let mut mutated = false;
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |event| {
            if !mutated {
                if let ProgressEvent::Update(update) = event {
                    if update.phase == "running" && update.path == Some("extra.txt") {
                        mutated = true;
                        // Replace extra.txt with a directory; swap.txt's opposite side gets a dangling symlink if supported.
                        fs::remove_file(right_dir.join("extra.txt")).unwrap();
                        fs::create_dir(right_dir.join("extra.txt")).unwrap();
                        fs::write(right_dir.join("extra.txt/protected.txt"), b"keep").unwrap();
                        let _ = try_create_symlink_file(
                            &temp.path().join("dangling-target"),
                            &left_dir.join("swap.txt"),
                        );
                    }
                }
            }
        },
    )
    .unwrap();

    assert!(mutated);
    assert_eq!(report.status, RunStatus::CompletedWithErrors);
    assert!(right_dir.join("extra.txt/protected.txt").exists());
    assert_eq!(fs::read(right_dir.join("a.txt")).unwrap(), b"ok");
}

#[test]
fn fresh_synchronize_retains_baseline_when_post_scan_change_occurs() {
    let temp = TempDir::new().unwrap();
    let left_dir = temp.path().join("left");
    let right_dir = temp.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("base.txt"), b"base").unwrap();

    let db = Mutex::new(crate::persistence::Database::open(&temp.path().join("test.db")).unwrap());
    let mut pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Synchronize,
        crate::models::ConflictPolicy::Left,
    );
    pair.continue_on_error = true;
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = AtomicBool::new(false);
    let init = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(init.status, RunStatus::Completed);
    let keys = fs_identity::pair_root_keys(&left_dir, &right_dir).unwrap();
    let rev_before = db.load_sync_baseline(&pair, &keys).unwrap().baseline.unwrap().revision;

    fs::write(left_dir.join("live.txt"), b"v1").unwrap();
    fs::write(left_dir.join("ok.txt"), b"ok").unwrap();
    let mut mutated = false;
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |event| {
            if !mutated {
                if let ProgressEvent::Update(update) = event {
                    if update.phase == "running" && update.path == Some("live.txt") {
                        mutated = true;
                        fs::write(left_dir.join("live.txt"), b"v2-changed-live").unwrap();
                    }
                }
            }
        },
    )
    .unwrap();
    assert!(mutated);
    assert_eq!(report.status, RunStatus::CompletedWithErrors);
    assert_eq!(report.files_copied, 1);
    assert_eq!(db.load_sync_baseline(&pair, &keys).unwrap().baseline.unwrap().revision, rev_before);
}

#[test]
fn prebuilt_fresh_run_handles_post_scan_change_per_item_and_prefixes_path() {
    let temp = TempDir::new().unwrap();
    let left_dir = temp.path().join("left");
    let right_dir = temp.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("a.txt"), b"alpha").unwrap();
    fs::write(left_dir.join("b.txt"), b"bravo").unwrap();

    let db = Mutex::new(crate::persistence::Database::open(&temp.path().join("test.db")).unwrap());
    let mut pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    pair.continue_on_error = true;
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = AtomicBool::new(false);
    let (plan, left_pre, right_pre) =
        crate::planner::build_fresh_plan_observed(&pair, None, &cancel, &mut |_, _, _| {}).unwrap();
    let prepared = prepared_for_test(&db, &pair, plan, left_pre, right_pre);

    fs::write(left_dir.join("a.txt"), b"alpha-changed-before-run").unwrap();
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions {
            prepared: Some(prepared),
            prebuilt_fresh: true,
            use_recycle_bin: false,
            ..Default::default()
        },
        &cancel,
        |_| {},
    )
    .unwrap();

    assert_eq!(report.status, RunStatus::CompletedWithErrors);
    assert_eq!(report.files_copied, 1);
    assert_eq!(report.errors.len(), 1);
    assert!(report.errors[0].starts_with("a.txt: "), "{:?}", report.errors);
    assert!(!report.errors[0].contains("Preview needs refreshing"), "{:?}", report.errors);
    assert_eq!(fs::read(right_dir.join("b.txt")).unwrap(), b"bravo");
}

#[test]
fn reviewed_run_aborts_globally_on_mid_run_source_change_even_when_continue_on_error() {
    let temp = TempDir::new().unwrap();
    let left_dir = temp.path().join("left");
    let right_dir = temp.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("a.txt"), b"alpha").unwrap();
    fs::write(left_dir.join("b.txt"), b"bravo").unwrap();

    let db = Mutex::new(crate::persistence::Database::open(&temp.path().join("test.db")).unwrap());
    let mut pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    pair.continue_on_error = true;
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let (plan, left_pre, right_pre) = crate::planner::build_preview(&pair, None, &cancel).unwrap();
    let prepared = prepared_for_test(&db, &pair, plan, left_pre, right_pre);

    let err = run_pair_impl(
        &db,
        &pair,
        RunOptions { prepared: Some(prepared), use_recycle_bin: false, ..Default::default() },
        &cancel,
        |event| {
            if let ProgressEvent::Update(update) = event {
                if update.phase == "running" && update.path == Some("a.txt") {
                    fs::write(left_dir.join("a.txt"), b"alpha-changed-mid-run").unwrap();
                }
            }
        },
    )
    .unwrap_err();

    assert!(err.starts_with("Preview needs refreshing:"), "{err}");
    assert!(!right_dir.join("a.txt").exists());
    assert!(!right_dir.join("b.txt").exists());
}

#[test]
fn fresh_precondition_file_access_error_omits_duplicate_path_prefix() {
    let err = PreconditionError::file_access_at("a.txt", "Permission denied");
    assert_eq!(format_fresh_precondition_error(&err), "Permission denied");
    assert!(err.to_string().starts_with("Preview validation failed at a.txt:"));
}
