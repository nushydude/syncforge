use super::*;
use std::sync::Mutex;
use tempfile::TempDir;

#[test]
fn cancelled_copy_verification_preserves_destination_and_cleans_stage() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("source");
    let destination = dir.path().join("destination");
    fs::write(&source, b"new").unwrap();
    fs::write(&destination, b"original").unwrap();
    let error = safe_copy_file_cancellable(&source, &destination, true, &AtomicBool::new(true))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(destination).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn cancellation_stops_precondition_validation_and_index_building() {
    let flag = AtomicBool::new(true);
    let preconditions = PlanPreconditions { left: vec![], right: vec![] };
    assert!(PreconditionIndex::new_cancellable(&preconditions, &flag).is_err());
    let mut budget = ValidationBudget { cancel: Some(&flag), ..ValidationBudget::default() };
    assert!(
        validate_precondition(Path::new("unused"), None, "item", "target", &mut budget).is_err()
    );
}

#[test]
fn staging_preserves_existing_sibling_and_cleans_failed_stage() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("source");
    let dest = dir.path().join("destination");
    let sentinel = temp_copy_path(&dest);
    fs::write(&source, b"new").unwrap();
    fs::write(&dest, b"old").unwrap();
    fs::write(&sentinel, b"sentinel").unwrap();
    safe_copy_file(&source, &dest, true).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), b"new");
    assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
    assert!(safe_copy_file(&dir.path().join("missing"), &dest, true).is_err());
    assert_eq!(fs::read(&dest).unwrap(), b"new");
    assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn failed_commit_preserves_existing_destination_and_cleans_stage() {
    let dir = TempDir::new().unwrap();
    let source = dir.path().join("source");
    let destination = dir.path().join("existing-directory");
    fs::write(&source, b"new").unwrap();
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("sentinel"), b"old").unwrap();
    assert!(safe_copy_file(&source, &destination, true).is_err());
    assert_eq!(fs::read(destination.join("sentinel")).unwrap(), b"old");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn planned_directory_removal_never_removes_new_contents() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("tree");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("protected"), b"keep").unwrap();
    assert!(delete_path(&target, false).is_err());
    assert_eq!(fs::read(target.join("protected")).unwrap(), b"keep");
}

#[test]
fn temp_copy_path_appends_suffix() {
    let dest = PathBuf::from(r"C:\data\file.txt");
    assert_eq!(temp_copy_path(&dest), PathBuf::from(r"C:\data\file.txt.syncforge.tmp"));
}

#[test]
fn join_relative_normalizes_slashes() {
    let base = PathBuf::from("/root");
    let joined = join_relative(&base, "sub/file.txt");
    assert!(joined.to_string_lossy().contains("sub"));
    assert!(joined.extension().is_some_and(|e| e == "txt"));
}

#[test]
fn safe_copy_writes_dest_and_cleans_temp() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest.txt");
    fs::write(&src, "payload").expect("write");
    let bytes = safe_copy_file(&src, &dest, true).expect("copy");
    assert_eq!(bytes, 7);
    assert!(dest.exists());
    assert!(!temp_copy_path(&dest).exists());
    assert_eq!(fs::read_to_string(&dest).expect("read"), "payload");
}

#[test]
fn safe_copy_without_verify_overwrites_dest() {
    let dir = TempDir::new().expect("tempdir");
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest.txt");
    fs::write(&src, "new").expect("write");
    fs::write(&dest, "old").expect("write dest");
    safe_copy_file(&src, &dest, false).expect("copy");
    assert_eq!(fs::read_to_string(&dest).expect("read"), "new");
}

#[test]
fn stale_preview_precondition_rejects_changed_source_before_apply() {
    let dir = TempDir::new().expect("tempdir");
    let left = dir.path().join("left");
    let right = dir.path().join("right");
    fs::create_dir_all(&left).expect("left");
    fs::create_dir_all(&right).expect("right");
    fs::write(left.join("file.txt"), "new content").expect("write");
    let plan = SyncPlan {
        pair_id: "pair-a".into(),
        actions: vec![SyncAction::CopyLeftToRight { path: "file.txt".into() }],
        scanned_left: 1,
        scanned_right: 0,
        scan_skipped_left: 0,
        scan_skipped_right: 0,
        scan_warnings: vec![],
        requires_attention: false,
        preview_file_errors: Default::default(),
    };
    let expected = FileEntry {
        relative_path: "file.txt".into(),
        size: 3,
        modified_secs: 1,
        modified_nanos: 0,
        is_dir: false,
        hash: None,
        deleted: false,
    };
    let result = validate_plan_preconditions(
        &plan,
        &left,
        &right,
        &PlanPreconditions { left: vec![expected], right: vec![] },
    );
    assert!(result.expect_err("changed source must reject").contains("Preview is stale"));
    assert!(!right.join("file.txt").exists());
}

/// Windows replacement preserves the old destination until commit succeeds.
#[test]
#[cfg(windows)]
fn commit_temp_file_replaces_existing_via_copy_fallback() {
    let dir = TempDir::new().expect("tempdir");
    let dest = dir.path().join("dest.txt");
    let temp = temp_copy_path(&dest);
    fs::write(&dest, "old").expect("write dest");
    fs::write(&temp, "new").expect("write temp");
    commit_temp_file(&temp, &dest).expect("commit");
    assert_eq!(fs::read_to_string(&dest).expect("read"), "new");
    assert!(!temp.exists());
}

#[test]
#[cfg(all(unix, not(target_os = "linux")))]
fn commit_temp_file_preserves_dest_when_replace_fails() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("tempdir");
    let dest = dir.path().join("dest.txt");
    let temp = temp_copy_path(&dest);
    fs::write(&dest, "original").expect("write dest");
    fs::write(&temp, "replacement").expect("write temp");
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o000)).expect("chmod dest");

    commit_temp_file(&temp, &dest).expect_err("commit should fail");

    fs::set_permissions(&dest, fs::Permissions::from_mode(0o644)).expect("restore dest");
    assert_eq!(fs::read_to_string(&dest).expect("read dest"), "original");
    assert!(temp.exists());
}

#[test]
#[cfg(windows)]
fn delete_path_recycle_bin_removes_file() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("to-recycle.txt");
    fs::write(&file, "recycle-me").expect("write");
    delete_path(&file, true).expect("recycle delete");
    assert!(!file.exists());
}

#[test]
fn delete_preconditions_reject_opposite_reappearance_and_missing_hash() {
    let temp = TempDir::new().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(right.join("item"), b"right").unwrap();
    let mut entry =
        scan_directory(&right, &crate::models::Filters::default()).unwrap().entries.remove(0);
    entry.hash = Some(hashing::hash_file(&right.join("item")).unwrap());
    let preconditions = PlanPreconditions { left: vec![], right: vec![entry.clone()] };
    let index = PreconditionIndex::new(&preconditions);
    let action = SyncAction::DeleteRight { path: "item".into() };
    assert!(validate_action_precondition(
        &action,
        &left,
        &right,
        &index,
        &mut ValidationBudget::default()
    )
    .is_ok());
    fs::write(left.join("item"), b"appeared").unwrap();
    assert!(validate_action_precondition(
        &action,
        &left,
        &right,
        &index,
        &mut ValidationBudget::default()
    )
    .is_err());
    fs::remove_file(left.join("item")).unwrap();
    entry.hash = None;
    let missing = PlanPreconditions { left: vec![], right: vec![entry] };
    assert!(validate_action_precondition(
        &action,
        &left,
        &right,
        &PreconditionIndex::new(&missing),
        &mut ValidationBudget::default()
    )
    .is_err());
}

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
    let keys = path_normalization::pair_root_keys(&left, &right).unwrap();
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
fn build_snapshot_entries_prefers_left_on_overlap() {
    let left = vec![FileEntry {
        relative_path: "a.txt".into(),
        size: 2,
        modified_secs: 2,
        modified_nanos: 0,
        is_dir: false,
        hash: None,
        deleted: false,
    }];
    let right = vec![FileEntry {
        relative_path: "a.txt".into(),
        size: 1,
        modified_secs: 1,
        modified_nanos: 0,
        is_dir: false,
        hash: None,
        deleted: false,
    }];
    let merged = build_snapshot_entries(&left, &right);
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].size, 2);
}

fn prepared_for_test(
    db: &dyn DatabaseHandle,
    pair: &FolderPair,
    plan: SyncPlan,
    left: Vec<FileEntry>,
    right: Vec<FileEntry>,
) -> PreparedPlan {
    let root_keys =
        path_normalization::pair_root_keys(Path::new(&pair.left_path), Path::new(&pair.right_path))
            .unwrap();
    let baseline = db.load_sync_baseline(pair, &root_keys).unwrap();
    PreparedPlan {
        plan,
        preconditions: PlanPreconditions { left, right },
        root_keys,
        baseline_generation: baseline.generation,
        baseline_revision: baseline.baseline.map(|b| b.revision),
    }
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
    let (plan, l, r) = crate::commands::preview::build_preview(&pair, None, &cancel).unwrap();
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
    use crate::commands::preview::build_preview;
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

    let root_keys = crate::path_normalization::pair_root_keys(&left_dir, &right_dir).expect("keys");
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
    assert!(db.latest_snapshot(&pair.id).expect("snapshot").is_none());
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

fn dir_child_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read_dir")
        .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn make_pair(
    left_dir: &Path,
    right_dir: &Path,
    mode: crate::models::SyncMode,
    policy: crate::models::ConflictPolicy,
) -> FolderPair {
    FolderPair {
        id: crate::persistence::new_pair_id(),
        name: "CaseTest".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode,
        filters: crate::models::Filters::default(),
        conflict_policy: policy,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    }
}

#[test]
fn rename_case_only_refuses_to_overwrite_distinct_file() {
    let temp = TempDir::new().unwrap();
    let a = temp.path().join("alpha.txt");
    let b = temp.path().join("beta.txt");
    fs::write(&a, b"one").unwrap();
    fs::write(&b, b"two").unwrap();
    let err = rename_case_only(&a, &b).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(&a).unwrap(), b"one");
    assert_eq!(fs::read(&b).unwrap(), b"two");
}

#[test]
fn echo_reconciles_folder_case_mismatch_without_recopying_unchanged_files() {
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(left_dir.join("done")).unwrap();
    fs::create_dir_all(right_dir.join("Done")).unwrap();
    fs::write(left_dir.join("done/same.txt"), b"unchanged").unwrap();
    let same_meta = fs::metadata(left_dir.join("done/same.txt")).unwrap();
    fs::write(right_dir.join("Done/same.txt"), b"unchanged").unwrap();
    let right_same = fs::File::options().write(true).open(right_dir.join("Done/same.txt")).unwrap();
    right_same.set_modified(same_meta.modified().unwrap()).unwrap();
    drop(right_same);
    fs::write(left_dir.join("done/new.txt"), b"added").unwrap();
    fs::write(right_dir.join("Done/extra.txt"), b"remove").unwrap();
    let case_insensitive = right_dir.join("done").exists();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();

    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let (plan, left_pre, right_pre) =
        crate::commands::preview::build_preview(&pair, None, &cancel).unwrap();
    let prepared = prepared_for_test(&db, &pair, plan.clone(), left_pre, right_pre);

    if case_insensitive {
        assert!(plan.actions.iter().any(|a| matches!(a, SyncAction::RenameRight { from, path } if from == "Done" && path == "done")));
        assert!(!plan.actions.iter().any(|a| a.path() == "done/same.txt"));
        assert!(plan
            .actions
            .iter()
            .any(|a| matches!(a, SyncAction::CopyLeftToRight { path } if path == "done/new.txt")));
        assert!(plan
            .actions
            .iter()
            .any(|a| matches!(a, SyncAction::DeleteRight { path } if path == "done/extra.txt")));
    }

    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { prepared: Some(prepared), use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(report.status, RunStatus::Completed);
    if case_insensitive {
        assert_eq!(report.files_copied, 1);
        assert_eq!(report.files_deleted, 1);
        assert_eq!(dir_child_names(&right_dir), vec!["done"]);
        assert_eq!(dir_child_names(&right_dir.join("done")), vec!["new.txt", "same.txt"]);
        assert_eq!(fs::read(right_dir.join("done/new.txt")).unwrap(), b"added");
    }
}

#[test]
fn echo_reconciles_file_case_mismatch_with_content_update() {
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).unwrap();
    fs::create_dir_all(&right_dir).unwrap();
    fs::write(left_dir.join("readme.txt"), b"updated content").unwrap();
    fs::write(right_dir.join("README.txt"), b"old").unwrap();
    let case_insensitive = right_dir.join("readme.txt").exists();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Echo,
        crate::models::ConflictPolicy::Left,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(fs::read(right_dir.join("readme.txt")).unwrap(), b"updated content");
    if case_insensitive {
        assert_eq!(dir_child_names(&right_dir), vec!["readme.txt"]);
    }
}

#[test]
fn contribute_reconciles_folder_case_and_preserves_right_only_files() {
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(left_dir.join("done")).unwrap();
    fs::create_dir_all(right_dir.join("Done")).unwrap();
    fs::write(left_dir.join("done/new.txt"), b"new").unwrap();
    fs::write(right_dir.join("Done/keep.txt"), b"keep").unwrap();
    let case_insensitive = right_dir.join("done").exists();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Contribute,
        crate::models::ConflictPolicy::Left,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let report = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(report.status, RunStatus::Completed);
    if case_insensitive {
        assert_eq!(dir_child_names(&right_dir), vec!["done"]);
        assert_eq!(dir_child_names(&right_dir.join("done")), vec!["keep.txt", "new.txt"]);
        assert_eq!(fs::read(right_dir.join("done/keep.txt")).unwrap(), b"keep");
    }
}

#[test]
fn synchronize_respects_policies_and_propagates_subsequent_case_renames() {
    for (policy, expect_left_name) in [
        (crate::models::ConflictPolicy::Left, "done"),
        (crate::models::ConflictPolicy::Right, "Done"),
        (crate::models::ConflictPolicy::NewerWins, "Done"),
    ] {
        let data_dir = TempDir::new().unwrap();
        let db = Mutex::new(
            crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap(),
        );
        let left_dir = data_dir.path().join("left");
        let right_dir = data_dir.path().join("right");
        fs::create_dir_all(&left_dir).unwrap();
        fs::create_dir_all(&right_dir).unwrap();
        fs::write(left_dir.join("done.txt"), b"same").unwrap();
        fs::write(right_dir.join("Done.txt"), b"same").unwrap();
        let case_insensitive = right_dir.join("done.txt").exists();
        let older =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let newer =
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_500);
        fs::File::options()
            .write(true)
            .open(left_dir.join("done.txt"))
            .unwrap()
            .set_modified(older)
            .unwrap();
        fs::File::options()
            .write(true)
            .open(right_dir.join("Done.txt"))
            .unwrap()
            .set_modified(newer)
            .unwrap();

        let pair = make_pair(&left_dir, &right_dir, crate::models::SyncMode::Synchronize, policy);
        db.lock().unwrap().save_pair(&pair).unwrap();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let report = run_pair_impl(
            &db,
            &pair,
            RunOptions { use_recycle_bin: false, ..Default::default() },
            &cancel,
            |_| {},
        )
        .unwrap();
        assert_eq!(report.status, RunStatus::Completed);
        if case_insensitive {
            let expected = format!("{expect_left_name}.txt");
            assert_eq!(dir_child_names(&left_dir), vec![expected.clone()]);
            assert_eq!(dir_child_names(&right_dir), vec![expected]);
        }
    }

    // Subsequent rename on left (Done -> done) alongside an edit on left should propagate to right without conflict
    let data_dir = TempDir::new().unwrap();
    let db =
        Mutex::new(crate::persistence::Database::open(&data_dir.path().join("test.db")).unwrap());
    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(left_dir.join("Done")).unwrap();
    fs::create_dir_all(right_dir.join("Done")).unwrap();
    let case_insensitive = right_dir.join("done").exists();
    fs::write(left_dir.join("Done/note.txt"), b"v1").unwrap();
    fs::write(right_dir.join("Done/note.txt"), b"v1").unwrap();

    let pair = make_pair(
        &left_dir,
        &right_dir,
        crate::models::SyncMode::Synchronize,
        crate::models::ConflictPolicy::Ask,
    );
    db.lock().unwrap().save_pair(&pair).unwrap();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let initial = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(initial.status, RunStatus::Completed);

    rename_case_only(&left_dir.join("Done"), &left_dir.join("done")).unwrap();
    fs::write(left_dir.join("done/note.txt"), b"v2-from-left").unwrap();

    let follow_up = run_pair_impl(
        &db,
        &pair,
        RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(follow_up.status, RunStatus::Completed);
    if case_insensitive {
        assert_eq!(dir_child_names(&right_dir), vec!["done"]);
    }
    assert_eq!(fs::read(right_dir.join("done/note.txt")).unwrap(), b"v2-from-left");
}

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
    let (plan, left_pre, right_pre) =
        crate::commands::preview::build_preview(&pair, None, &cancel).unwrap();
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
        crate::commands::preview::build_fresh_plan_observed(&pair, None, &cancel, &mut |_, _, _| {})
            .unwrap()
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

fn try_create_symlink_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("unexpected symlink_file error: {err}"),
        }
    }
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
    let keys = path_normalization::pair_root_keys(&left_dir, &right_dir).unwrap();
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
    let (plan, left_pre, right_pre) = crate::commands::preview::build_fresh_plan_observed(
        &pair,
        None,
        &cancel,
        &mut |_, _, _| {},
    )
    .unwrap();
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
    let (plan, left_pre, right_pre) =
        crate::commands::preview::build_preview(&pair, None, &cancel).unwrap();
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
