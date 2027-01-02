use super::*;
use std::fs;
use tempfile::TempDir;

fn matches_filter_rules(relative_path: &str, filters: &Filters) -> bool {
    let include = build_glob_set(&filters.include).ok().flatten();
    let exclude = build_glob_set(&filters.exclude).ok().flatten();
    matches_filters(relative_path, include.as_ref(), exclude.as_ref())
}

#[test]
fn matches_include_and_exclude() {
    let filters = Filters { include: vec!["*.txt".into()], exclude: vec!["*.tmp".into()] };
    assert!(matches_filter_rules("notes.txt", &filters));
    assert!(matches_filter_rules("sub/notes.txt", &filters));
    assert!(!matches_filter_rules("notes.tmp", &filters));
    assert!(!matches_filter_rules("image.png", &filters));
}

#[cfg(windows)]
#[test]
fn prospective_case_aliases_follow_destination_parent_semantics() {
    let root = tempfile::TempDir::new().unwrap();
    let seed = root.path().join("seed");
    std::fs::write(&seed, b"a").unwrap();
    let mut entry = scan_directory(root.path(), &Filters::default()).unwrap().entries.remove(0);
    entry.relative_path = "Name".into();
    let mut other = entry.clone();
    other.relative_path = "name".into();
    let sensitive = windows_directory_case_sensitive(root.path()).unwrap();
    assert_eq!(
        validate_prospective_windows_names(
            &[entry.clone(), other.clone()],
            root.path(),
            "left",
            "right",
            &NEVER_CANCEL
        )
        .is_ok(),
        sensitive
    );
    assert_eq!(
        validate_prospective_windows_names(
            &[other, entry],
            root.path(),
            "left",
            "right",
            &NEVER_CANCEL
        )
        .is_ok(),
        sensitive
    );
}

#[cfg(unix)]
#[test]
fn name_mapping_rejects_dangling_symlink_without_modifying_it() {
    use std::os::unix::fs::symlink;
    let root = tempfile::TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("name"), b"source").unwrap();
    let link = right.join("name");
    symlink("missing-target", &link).unwrap();
    let entries = scan_directory(&left, &Filters::default()).unwrap().entries;
    assert!(validate_name_mapping(&left, &right, &entries, &[]).is_err());
    assert_eq!(std::fs::read_link(&link).unwrap(), std::path::PathBuf::from("missing-target"));
}

#[test]
fn name_mapping_uses_destination_filesystem_rules() {
    let root = tempfile::TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("Name"), b"a").unwrap();
    std::fs::write(right.join("name"), b"b").unwrap();
    let l = scan_directory(&left, &Filters::default()).unwrap();
    let r = scan_directory(&right, &Filters::default()).unwrap();
    let reconciled = validate_name_mapping(&left, &right, &l.entries, &r.entries).unwrap();
    if right.join("Name").exists() {
        assert_eq!(
            reconciled.renames,
            vec![CaseRename {
                side: CaseRenameSide::Right,
                from: "name".into(),
                to: "Name".into(),
                original_from: "name".into(),
                is_dir: false,
            }]
        );
    } else {
        assert!(reconciled.renames.is_empty());
    }
}

#[test]
fn empty_include_matches_all_non_excluded() {
    let filters = Filters { include: vec![], exclude: vec!["*.tmp".into()] };
    assert!(matches_filter_rules("any.bin", &filters));
    assert!(!matches_filter_rules("skip.tmp", &filters));
}

#[test]
fn cancelled_scan_stops_before_walking() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(root.join("a.txt"), "hello").expect("write");

    let cancel = AtomicBool::new(true);
    let error =
        scan_directory_cancellable(root, &Filters::default(), &cancel).expect_err("cancelled scan");

    assert!(matches!(error, ScanError::Cancelled));
    assert_eq!(error.to_string(), "cancelled");
}

#[test]
fn uncancelled_scan_still_returns_entries() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(root.join("a.txt"), "hello").expect("write");

    let cancel = AtomicBool::new(false);
    let output = scan_directory_cancellable(root, &Filters::default(), &cancel).expect("scan");

    assert_eq!(output.entries.len(), 1);
}

#[test]
fn scan_directory_collects_files_and_dirs() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::create_dir_all(root.join("sub")).expect("mkdir");
    fs::write(root.join("a.txt"), "hello").expect("write");
    fs::write(root.join("sub/b.txt"), "world").expect("write");
    fs::write(root.join("skip.tmp"), "x").expect("write");

    let filters = Filters { include: vec![], exclude: vec!["*.tmp".into()] };
    let output = scan_directory(root, &filters).expect("scan");
    let paths: Vec<_> = output.entries.iter().map(|e| e.relative_path.as_str()).collect();
    assert!(paths.contains(&"a.txt"));
    assert!(paths.contains(&"sub"));
    assert!(paths.contains(&"sub/b.txt"));
    assert!(!paths.contains(&"skip.tmp"));
    assert_eq!(output.skipped_entries, 0);
    assert!(output.warnings.is_empty());
}

#[test]
#[cfg(all(unix, not(target_os = "linux")))]
fn scan_directory_records_warning_for_unreadable_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(root.join("readable.txt"), "ok").expect("write");
    let secret = root.join("secret.txt");
    fs::write(&secret, "hidden").expect("write");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).expect("chmod");

    let output = scan_directory(root, &Filters::default()).expect("scan");
    assert!(output.skipped_entries >= 1);
    assert!(output.warnings.iter().any(|w| w.contains("secret.txt")));

    fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).expect("restore");
}

#[test]
fn scan_warning_list_is_capped() {
    let mut warnings = Vec::new();
    let root = Path::new("/tmp/root");
    for i in 0..60 {
        let path = format!("/tmp/root/file{i}.txt");
        push_scan_warning(&mut warnings, root, Some(Path::new(&path)), "walk failed");
    }
    append_overflow_summary(&mut warnings, 60);
    assert_eq!(warnings.len(), MAX_SCAN_WARNINGS + 1);
    assert!(warnings.last().unwrap().contains("10 more skipped"));
}

#[test]
fn destructive_scan_guard_blocks_echo_when_skips_present() {
    let left = ScanOutput {
        entries: vec![],
        skipped_entries: 1,
        warnings: vec!["secret.txt: metadata unavailable".into()],
    };
    let right = ScanOutput { entries: vec![], skipped_entries: 0, warnings: vec![] };
    assert!(assert_destructive_scan_allowed(SyncMode::Echo, &left, &right).is_err());
    assert!(assert_destructive_scan_allowed(SyncMode::Contribute, &left, &right).is_ok());
}

#[test]
fn scan_populates_modified_nanos_from_metadata() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(root.join("a.txt"), "hello").expect("write");

    let output = scan_directory(root, &Filters::default()).expect("scan");
    let entry = output.entries.iter().find(|e| e.relative_path == "a.txt").expect("entry");

    let meta = fs::metadata(root.join("a.txt")).expect("metadata");
    let (secs, nanos) = metadata_modified(&meta);
    assert_eq!(entry.modified_secs, secs);
    assert_eq!(entry.modified_nanos, nanos);
}

#[test]
fn scan_skips_syncforge_temp_files_but_keeps_user_files() {
    let copy_tmp = format!(".syncforge-{}.tmp", uuid::Uuid::new_v4());
    let export_tmp = format!(".syncforge-export-{}.tmp", uuid::Uuid::new_v4());
    assert!(is_syncforge_temp_file(&copy_tmp));
    assert!(is_syncforge_temp_file(&export_tmp));
    assert!(!is_syncforge_temp_file(".syncforge-notes.txt"));
    assert!(!is_syncforge_temp_file("normal.txt"));

    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::write(root.join(&copy_tmp), "partial").expect("write");
    fs::write(root.join(&export_tmp), "export").expect("write");
    fs::write(root.join("normal.txt"), "data").expect("write");

    let output = scan_directory(root, &Filters::default()).expect("scan");
    let names: Vec<_> = output.entries.iter().map(|e| e.relative_path.as_str()).collect();
    assert!(!names.contains(&copy_tmp.as_str()));
    assert!(!names.contains(&export_tmp.as_str()));
    assert!(names.contains(&"normal.txt"));
}

#[test]
fn reconcile_folder_case_mismatch_emits_single_folder_rename_and_projects_children() {
    let root = TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(left.join("done")).unwrap();
    fs::create_dir_all(right.join("Done")).unwrap();
    fs::write(left.join("done/a.txt"), b"same").unwrap();
    fs::write(left.join("done/b.txt"), b"same2").unwrap();
    fs::write(right.join("Done/a.txt"), b"same").unwrap();
    fs::write(right.join("Done/b.txt"), b"same2").unwrap();

    let l = scan_directory(&left, &Filters::default()).unwrap();
    let r = scan_directory(&right, &Filters::default()).unwrap();
    let reconciled = reconcile_name_mapping_cancellable(
        ReconcileSides {
            left_root: &left,
            right_root: &right,
            left: &l.entries,
            right: &r.entries,
        },
        SyncMode::Echo,
        ConflictPolicy::Left,
        &Filters::default(),
        None,
        &NEVER_CANCEL,
    )
    .unwrap();

    if right.join("done").exists() {
        assert_eq!(
            reconciled.renames,
            vec![CaseRename {
                side: CaseRenameSide::Right,
                from: "Done".into(),
                to: "done".into(),
                original_from: "Done".into(),
                is_dir: true,
            }]
        );
        assert_eq!(
            reconciled.right_disk_paths.get("done/a.txt").map(String::as_str),
            Some("Done/a.txt")
        );
        assert!(reconciled.right_entries.iter().any(|e| e.relative_path == "done/b.txt"));
    } else {
        assert!(reconciled.renames.is_empty());
    }
}

#[test]
fn reconcile_nested_multilevel_case_mismatch_orders_shallowest_first() {
    let root = TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(left.join("A/B")).unwrap();
    fs::create_dir_all(right.join("a/b")).unwrap();
    fs::write(left.join("A/B/file.txt"), b"hello").unwrap();
    fs::write(right.join("a/b/File.txt"), b"hello").unwrap();

    let l = scan_directory(&left, &Filters::default()).unwrap();
    let r = scan_directory(&right, &Filters::default()).unwrap();
    let reconciled = reconcile_name_mapping_cancellable(
        ReconcileSides {
            left_root: &left,
            right_root: &right,
            left: &l.entries,
            right: &r.entries,
        },
        SyncMode::Echo,
        ConflictPolicy::Left,
        &Filters::default(),
        None,
        &NEVER_CANCEL,
    )
    .unwrap();

    if right.join("A").exists() {
        assert_eq!(
            reconciled.renames,
            vec![
                CaseRename {
                    side: CaseRenameSide::Right,
                    from: "a".into(),
                    to: "A".into(),
                    original_from: "a".into(),
                    is_dir: true,
                },
                CaseRename {
                    side: CaseRenameSide::Right,
                    from: "A/b".into(),
                    to: "A/B".into(),
                    original_from: "a/b".into(),
                    is_dir: true,
                },
                CaseRename {
                    side: CaseRenameSide::Right,
                    from: "A/B/File.txt".into(),
                    to: "A/B/file.txt".into(),
                    original_from: "a/b/File.txt".into(),
                    is_dir: false,
                },
            ]
        );
        assert_eq!(
            reconciled.right_disk_paths.get("A/B/file.txt").map(String::as_str),
            Some("a/b/File.txt")
        );
    } else {
        assert!(reconciled.renames.is_empty());
    }
}

#[test]
fn reconcile_file_vs_folder_case_collision_returns_clear_error() {
    let root = TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(right.join("Done")).unwrap();
    fs::write(left.join("done"), b"file").unwrap();

    let l = scan_directory(&left, &Filters::default()).unwrap();
    let r = scan_directory(&right, &Filters::default()).unwrap();
    let res = reconcile_name_mapping_cancellable(
        ReconcileSides {
            left_root: &left,
            right_root: &right,
            left: &l.entries,
            right: &r.entries,
        },
        SyncMode::Echo,
        ConflictPolicy::Left,
        &Filters::default(),
        None,
        &NEVER_CANCEL,
    );
    if right.join("done").exists() {
        let err = res.unwrap_err();
        assert!(err.contains("left file 'done'"), "{err}");
        assert!(err.contains("right folder 'Done'"), "{err}");
    } else {
        assert!(res.is_ok());
    }
}

#[test]
fn reconcile_unscanned_filtered_collision_reports_side_and_disk_spelling() {
    let root = TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(left.join("done")).unwrap();
    fs::create_dir_all(right.join("Done")).unwrap();
    fs::write(left.join("done/item.txt"), b"a").unwrap();
    fs::write(right.join("Done/item.txt"), b"b").unwrap();

    let l = scan_directory(&left, &Filters::default()).unwrap();
    let right_filters = Filters { include: vec![], exclude: vec!["Done".into(), "Done/**".into()] };
    let r = scan_directory(&right, &right_filters).unwrap();
    assert!(r.entries.is_empty());

    let res = reconcile_name_mapping_cancellable(
        ReconcileSides {
            left_root: &left,
            right_root: &right,
            left: &l.entries,
            right: &r.entries,
        },
        SyncMode::Echo,
        ConflictPolicy::Left,
        &right_filters,
        None,
        &NEVER_CANCEL,
    );
    if right.join("done").exists() {
        let err = res.unwrap_err();
        assert!(err.contains("left 'done'"), "{err}");
        assert!(err.contains("right entry 'Done'"), "{err}");
    } else {
        assert!(res.is_ok());
    }
}

#[test]
fn reconcile_borrows_entries_when_no_renames_needed() {
    let root = TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(left.join("sub")).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("sub/file.txt"), b"hello").unwrap();

    let l = scan_directory(&left, &Filters::default()).unwrap();
    let r = scan_directory(&right, &Filters::default()).unwrap();
    let reconciled = reconcile_name_mapping_cancellable(
        ReconcileSides {
            left_root: &left,
            right_root: &right,
            left: &l.entries,
            right: &r.entries,
        },
        SyncMode::Echo,
        ConflictPolicy::Left,
        &Filters::default(),
        None,
        &NEVER_CANCEL,
    )
    .unwrap();

    assert!(reconciled.renames.is_empty());
    assert!(matches!(reconciled.left_entries, Cow::Borrowed(_)));
    assert!(matches!(reconciled.right_entries, Cow::Borrowed(_)));
}

#[test]
fn verify_no_unscanned_collisions_skips_absent_subtrees_and_detects_filtered_files() {
    let root = TempDir::new().unwrap();
    let left = root.path().join("left");
    let right = root.path().join("right");
    fs::create_dir_all(left.join("absent/nested/deep")).unwrap();
    fs::write(left.join("absent/nested/deep/a.txt"), b"a").unwrap();
    fs::create_dir_all(left.join("present")).unwrap();
    fs::write(left.join("present/ok.txt"), b"ok").unwrap();

    fs::create_dir_all(right.join("present")).unwrap();

    let l = scan_directory(&left, &Filters::default()).unwrap();
    let r = scan_directory(&right, &Filters::default()).unwrap();
    verify_no_unscanned_collisions(
        "left",
        "right",
        &l.entries,
        &r.entries,
        &right,
        &[],
        &NEVER_CANCEL,
    )
    .unwrap();

    // An unscanned file inside an existing folder must still be detected.
    fs::write(right.join("present/ok.txt"), b"filtered-on-right").unwrap();
    let err = verify_no_unscanned_collisions(
        "left",
        "right",
        &l.entries,
        &r.entries,
        &right,
        &[],
        &NEVER_CANCEL,
    )
    .unwrap_err();
    assert!(err.contains("present/ok.txt"), "{err}");
}
