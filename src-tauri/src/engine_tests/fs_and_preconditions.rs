use super::*;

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
