use super::*;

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
    let (plan, left_pre, right_pre) = crate::planner::build_preview(&pair, None, &cancel).unwrap();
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
