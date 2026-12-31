use super::*;
use crate::models::ConflictPolicy;

#[test]
fn synchronize_one_sided_directories_are_created_on_the_other_side() {
    for (left, right, create_right) in
        [(vec![dir("folder")], vec![], true), (vec![], vec![dir("folder")], false)]
    {
        let plan = build_sync_plan(
            "pair",
            SyncMode::Synchronize,
            ConflictPolicy::NewerWins,
            &left,
            &right,
            None,
            ScanIntegrity::default(),
            DiffOptions::default(),
        );
        assert_eq!(plan.actions.len(), 1);
        if create_right {
            assert!(
                matches!(&plan.actions[0], SyncAction::CreateDirRight { path } if path == "folder")
            );
        } else {
            assert!(
                matches!(&plan.actions[0], SyncAction::CreateDirLeft { path } if path == "folder")
            );
        }
    }
}

#[test]
fn echo_retains_directory_but_plans_visible_leaf_deletion() {
    let right = vec![dir("folder"), file("folder/eligible.txt", 1, 1)];
    let plan = build_sync_plan(
        "pair",
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &[],
        &right,
        None,
        ScanIntegrity::default(),
        DiffOptions::default(),
    );
    assert!(plan
        .actions
        .iter()
        .any(|a| matches!(a, SyncAction::Skip { path, .. } if path == "folder")));
    assert!(plan
        .actions
        .iter()
        .any(|a| matches!(a, SyncAction::DeleteRight { path } if path == "folder/eligible.txt")));
}

fn file(path: &str, size: u64, modified: i64) -> FileEntry {
    file_with_nanos(path, size, modified, 0)
}

fn file_with_nanos(path: &str, size: u64, modified: i64, nanos: u32) -> FileEntry {
    FileEntry {
        relative_path: path.into(),
        size,
        modified_secs: modified,
        modified_nanos: nanos,
        is_dir: false,
        hash: None,
        deleted: false,
    }
}

fn dir(path: &str) -> FileEntry {
    FileEntry {
        relative_path: path.into(),
        size: 0,
        modified_secs: 0,
        modified_nanos: 0,
        is_dir: true,
        hash: None,
        deleted: false,
    }
}

fn paths(plan: &SyncPlan) -> Vec<&str> {
    plan.actions
        .iter()
        .map(|a| match a {
            SyncAction::CopyLeftToRight { path }
            | SyncAction::CopyRightToLeft { path }
            | SyncAction::DeleteRight { path }
            | SyncAction::DeleteLeft { path }
            | SyncAction::CreateDirRight { path }
            | SyncAction::CreateDirLeft { path }
            | SyncAction::RenameLeft { path, .. }
            | SyncAction::RenameRight { path, .. }
            | SyncAction::Conflict { path, .. }
            | SyncAction::Skip { path, .. } => path.as_str(),
        })
        .collect()
}

fn has_copy_ltr(plan: &SyncPlan, path: &str) -> bool {
    plan.actions.iter().any(|a| {
        matches!(
            a,
            SyncAction::CopyLeftToRight { path: p } if p == path
        )
    })
}

fn has_copy_rtl(plan: &SyncPlan, path: &str) -> bool {
    plan.actions.iter().any(|a| {
        matches!(
            a,
            SyncAction::CopyRightToLeft { path: p } if p == path
        )
    })
}

fn has_delete_right(plan: &SyncPlan, path: &str) -> bool {
    plan.actions.iter().any(|a| matches!(a, SyncAction::DeleteRight { path: p } if p == path))
}

fn has_conflict(plan: &SyncPlan, path: &str) -> bool {
    plan.actions.iter().any(|a| matches!(a, SyncAction::Conflict { path: p, .. } if p == path))
}

fn has_delete_left(plan: &SyncPlan, path: &str) -> bool {
    plan.actions.iter().any(|a| matches!(a, SyncAction::DeleteLeft { path: p } if p == path))
}

fn plan(
    mode: SyncMode,
    policy: ConflictPolicy,
    left: &[FileEntry],
    right: &[FileEntry],
    snapshot: Option<&[FileEntry]>,
) -> SyncPlan {
    let baseline = snapshot.map(|entries| SyncBaseline {
        revision: "test".into(),
        entries: entries
            .iter()
            .map(|entry| {
                let mut entry = entry.clone();
                entry.hash = Some(format!(
                    "{}:{}:{}",
                    entry.size, entry.modified_secs, entry.modified_nanos
                ));
                (entry.clone(), entry)
            })
            .collect(),
    });
    let left: Vec<_> = left
        .iter()
        .cloned()
        .map(|mut e| {
            e.hash = Some(format!("{}:{}:{}", e.size, e.modified_secs, e.modified_nanos));
            e
        })
        .collect();
    let right: Vec<_> = right
        .iter()
        .cloned()
        .map(|mut e| {
            e.hash = Some(format!("{}:{}:{}", e.size, e.modified_secs, e.modified_nanos));
            e
        })
        .collect();
    build_sync_plan(
        "p1",
        mode,
        policy,
        &left,
        &right,
        baseline.as_ref(),
        ScanIntegrity::default(),
        DiffOptions::default(),
    )
}

#[test]
fn echo_copies_new_left_files_and_deletes_extra_right() {
    let plan = plan(
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &[file("a.txt", 1, 10), file("b.txt", 2, 20)],
        &[file("a.txt", 1, 10), file("orphan.txt", 3, 30)],
        None,
    );
    assert!(has_copy_ltr(&plan, "b.txt"));
    assert!(has_delete_right(&plan, "orphan.txt"));
}

#[test]
fn echo_overwrites_differing_files_from_left() {
    let plan = plan(
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &[file("doc.txt", 100, 50)],
        &[file("doc.txt", 50, 10)],
        None,
    );
    assert!(has_copy_ltr(&plan, "doc.txt"));
}

#[test]
fn contribute_skips_right_only_files() {
    let plan = plan(
        SyncMode::Contribute,
        ConflictPolicy::NewerWins,
        &[file("a.txt", 1, 1)],
        &[file("a.txt", 1, 1), file("extra.txt", 2, 2)],
        None,
    );
    assert!(plan
        .actions
        .iter()
        .any(|a| { matches!(a, SyncAction::Skip { path, .. } if path == "extra.txt") }));
    assert!(!has_delete_right(&plan, "extra.txt"));
}

#[test]
fn contribute_copies_new_left_file() {
    let plan =
        plan(SyncMode::Contribute, ConflictPolicy::NewerWins, &[file("new.txt", 1, 1)], &[], None);
    assert!(has_copy_ltr(&plan, "new.txt"));
}

#[test]
fn synchronize_copies_from_right_when_only_on_right() {
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[],
        &[file("only-right.txt", 1, 1)],
        None,
    );
    assert!(plan.actions.iter().any(|a| {
        matches!(a, SyncAction::CopyRightToLeft { path } if path == "only-right.txt")
    }));
}

#[test]
fn synchronize_reports_conflict_when_both_changed_since_snapshot_and_ask() {
    let snap = file("both.txt", 1, 1);
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &[file("both.txt", 10, 100)],
        &[file("both.txt", 20, 200)],
        Some(&[snap]),
    );
    assert!(has_conflict(&plan, "both.txt"));
}

#[test]
fn synchronize_newer_wins_when_both_changed_since_snapshot() {
    let snap = file("both.txt", 1, 1);
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[file("both.txt", 10, 100)],
        &[file("both.txt", 20, 200)],
        Some(&[snap]),
    );
    assert!(has_copy_rtl(&plan, "both.txt"));
    assert!(!has_conflict(&plan, "both.txt"));
}

#[test]
fn synchronize_copies_newer_when_one_side_changed() {
    let snap = file("doc.txt", 5, 50);
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &[file("doc.txt", 5, 100)],
        &[file("doc.txt", 5, 50)],
        Some(&[snap]),
    );
    assert!(has_copy_ltr(&plan, "doc.txt"));
    assert!(!has_conflict(&plan, "doc.txt"));
}

#[test]
fn synchronize_first_plan_compares_contents_even_when_metadata_matches() {
    let dir = tempfile::TempDir::new().unwrap();
    let left_root = dir.path().join("left");
    let right_root = dir.path().join("right");
    std::fs::create_dir_all(&left_root).unwrap();
    std::fs::create_dir_all(&right_root).unwrap();
    std::fs::write(left_root.join("doc"), b"left").unwrap();
    std::fs::write(right_root.join("doc"), b"rght").unwrap();
    let entry = file("doc", 4, 100);
    let plan = build_sync_plan(
        "p",
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        std::slice::from_ref(&entry),
        std::slice::from_ref(&entry),
        None,
        ScanIntegrity::default(),
        DiffOptions {
            left_root: Some(left_root),
            right_root: Some(right_root),
            ..Default::default()
        },
    );
    assert!(has_conflict(&plan, "doc"));
    assert!(!plan.requires_attention);
}

#[test]
fn synchronize_equal_changed_content_ignores_different_timestamps() {
    let mut old_left = file("doc", 4, 10);
    old_left.hash = Some("old".into());
    let baseline =
        SyncBaseline { revision: "r".into(), entries: vec![(old_left.clone(), old_left)] };
    let mut left = file("doc", 4, 20);
    let mut right = file("doc", 4, 30);
    left.hash = Some("new".into());
    right.hash = Some("new".into());
    let plan = build_sync_plan(
        "p",
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &[left],
        &[right],
        Some(&baseline),
        ScanIntegrity::default(),
        DiffOptions::default(),
    );
    assert!(plan.actions.is_empty());
    assert!(!plan.requires_attention);
}

#[test]
fn synchronize_unreadable_live_content_requires_attention() {
    let entry = file("doc", 4, 100);
    let plan = build_sync_plan(
        "p",
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        std::slice::from_ref(&entry),
        std::slice::from_ref(&entry),
        None,
        ScanIntegrity::default(),
        DiffOptions::default(),
    );
    assert!(plan.requires_attention);
    assert!(matches!(plan.actions.as_slice(), [SyncAction::Skip { .. }]));
}

#[test]
fn synchronize_uses_changed_side_even_when_its_clock_is_older() {
    let old_left = file("clock.txt", 5, 100);
    let old_right = file("clock.txt", 5, 200);
    let mut old_left = old_left;
    old_left.hash = Some("old".into());
    let mut old_right = old_right;
    old_right.hash = Some("old".into());
    let baseline =
        SyncBaseline { revision: "r".into(), entries: vec![(old_left.clone(), old_right.clone())] };
    let mut changed = file("clock.txt", 6, 50);
    changed.hash = Some("new".into());
    let plan = build_sync_plan(
        "p",
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[changed],
        &[old_right],
        Some(&baseline),
        ScanIntegrity::default(),
        DiffOptions::default(),
    );
    assert!(has_copy_ltr(&plan, "clock.txt"));
}

#[test]
fn unverified_survivor_cannot_trigger_deletion() {
    let mut old = file("doc.txt", 5, 50);
    old.hash = Some("old".into());
    let baseline = SyncBaseline { revision: "r".into(), entries: vec![(old.clone(), old)] };
    let plan = build_sync_plan(
        "p",
        SyncMode::Synchronize,
        ConflictPolicy::Right,
        &[file("doc.txt", 5, 50)],
        &[],
        Some(&baseline),
        ScanIntegrity::default(),
        DiffOptions::default(),
    );
    assert!(plan.requires_attention);
    assert!(!has_delete_left(&plan, "doc.txt"));
}

#[test]
fn synchronize_without_snapshot_newer_wins_copies_newer_not_conflict() {
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[file("both.txt", 10, 100)],
        &[file("both.txt", 20, 200)],
        None,
    );
    assert!(has_copy_rtl(&plan, "both.txt"));
    assert!(!has_conflict(&plan, "both.txt"));
}

#[test]
fn synchronize_without_snapshot_ask_reports_conflict() {
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &[file("both.txt", 10, 100)],
        &[file("both.txt", 20, 200)],
        None,
    );
    assert!(has_conflict(&plan, "both.txt"));
}

#[test]
fn synchronize_without_snapshot_left_policy_copies_left() {
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::Left,
        &[file("both.txt", 10, 100)],
        &[file("both.txt", 20, 200)],
        None,
    );
    assert!(has_copy_ltr(&plan, "both.txt"));
    assert!(!has_conflict(&plan, "both.txt"));
}

#[test]
fn identical_files_produce_no_actions_in_echo() {
    let entry = file("same.txt", 1, 1);
    let plan = plan(
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        std::slice::from_ref(&entry),
        std::slice::from_ref(&entry),
        None,
    );
    assert!(plan.actions.is_empty());
}

#[test]
fn echo_creates_subdirectory_for_nested_copy() {
    let plan = plan(
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &[dir("sub"), file("sub/nested.txt", 1, 1)],
        &[],
        None,
    );
    assert!(paths(&plan).contains(&"sub"));
    assert!(has_copy_ltr(&plan, "sub/nested.txt"));
}

#[test]
fn synchronize_baseline_deletes_unchanged_left_survivor() {
    let snap = file("gone.txt", 1, 1);
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[file("gone.txt", 1, 1)],
        &[],
        Some(&[snap]),
    );
    assert!(has_delete_left(&plan, "gone.txt"));
    assert!(!has_copy_ltr(&plan, "gone.txt"));
}

#[test]
fn synchronize_baseline_deletes_unchanged_right_survivor() {
    let snap = file("gone.txt", 1, 1);
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[],
        &[file("gone.txt", 1, 1)],
        Some(&[snap]),
    );
    assert!(has_delete_right(&plan, "gone.txt"));
}

#[test]
fn synchronize_without_snapshot_treats_one_sided_as_new_file() {
    let plan =
        plan(SyncMode::Synchronize, ConflictPolicy::NewerWins, &[file("new.txt", 1, 1)], &[], None);
    assert!(has_copy_ltr(&plan, "new.txt"));
    assert!(!has_delete_right(&plan, "new.txt"));
}

#[test]
fn synchronize_one_sided_modify_and_delete_reports_conflict_when_ask() {
    let snap = file("doc.txt", 1, 1);
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &[file("doc.txt", 9, 9)],
        &[],
        Some(&[snap]),
    );
    assert!(has_conflict(&plan, "doc.txt"));
}

#[test]
fn synchronize_keep_both_policy_skips_true_conflict() {
    let snap = file("both.txt", 1, 1);
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::KeepBoth,
        &[file("both.txt", 10, 100)],
        &[file("both.txt", 20, 200)],
        Some(&[snap]),
    );
    assert!(plan.actions.iter().any(|a| {
        matches!(
            a,
            SyncAction::Skip { path, reason }
                if path == "both.txt" && reason.contains("keep both")
        )
    }));
}

#[test]
fn apply_conflict_resolutions_replaces_conflict_actions() {
    use super::apply_conflict_resolutions;
    use crate::models::ConflictResolution;
    use std::collections::HashMap;

    let left = file("x.txt", 1, 1);
    let right = file("x.txt", 2, 2);
    let mut actions = vec![SyncAction::Conflict {
        path: "x.txt".into(),
        left: Box::new(left.clone()),
        right: Box::new(right.clone()),
    }];
    let mut resolutions = HashMap::new();
    resolutions.insert("x.txt".into(), ConflictResolution::Right);
    apply_conflict_resolutions(&mut actions, &resolutions);
    assert!(matches!(
        actions[0],
        SyncAction::CopyRightToLeft { ref path } if path == "x.txt"
    ));
}

#[test]
fn plan_includes_scan_counts() {
    let plan = build_sync_plan(
        "pair-99",
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &[file("a.txt", 1, 1)],
        &[file("b.txt", 1, 1)],
        None,
        ScanIntegrity {
            warnings: vec!["left: 2 paths skipped".into()],
            skipped_left: 2,
            ..ScanIntegrity::default()
        },
        DiffOptions::default(),
    );
    assert_eq!(plan.pair_id, "pair-99");
    assert_eq!(plan.scanned_left, 1);
    assert_eq!(plan.scanned_right, 1);
    assert_eq!(plan.scan_warnings.len(), 1);
    assert_eq!(plan.scan_skipped_left, 2);
}

#[test]
fn nanos_differ_detects_change_in_echo() {
    let plan = plan(
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &[file_with_nanos("doc.txt", 10, 100, 500_000_000)],
        &[file_with_nanos("doc.txt", 10, 100, 100_000_000)],
        None,
    );
    assert!(has_copy_ltr(&plan, "doc.txt"));
}

#[test]
fn same_sec_different_content_detected_with_hash_compare() {
    use std::fs;
    use tempfile::TempDir;

    let dir = TempDir::new().expect("tempdir");
    let left_root = dir.path().join("left");
    let right_root = dir.path().join("right");
    fs::create_dir_all(&left_root).expect("mkdir left");
    fs::create_dir_all(&right_root).expect("mkdir right");
    fs::write(left_root.join("doc.txt"), "aaaaaaaaaa").expect("write left");
    fs::write(right_root.join("doc.txt"), "bbbbbbbbbb").expect("write right");

    let left = vec![file_with_nanos("doc.txt", 10, 100, 0)];
    let right = vec![file_with_nanos("doc.txt", 10, 100, 0)];

    let without_hash = build_sync_plan(
        "p1",
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &left,
        &right,
        None,
        ScanIntegrity::default(),
        DiffOptions {
            left_root: Some(left_root.clone()),
            right_root: Some(right_root.clone()),
            content_hash_compare: false,
            content_hash_max_bytes: 50 * 1024 * 1024,
            ..DiffOptions::default()
        },
    );
    assert!(without_hash.actions.is_empty());

    let with_hash = build_sync_plan(
        "p1",
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &left,
        &right,
        None,
        ScanIntegrity::default(),
        DiffOptions {
            left_root: Some(left_root),
            right_root: Some(right_root),
            content_hash_compare: true,
            content_hash_max_bytes: 50 * 1024 * 1024,
            ..DiffOptions::default()
        },
    );
    assert!(has_copy_ltr(&with_hash, "doc.txt"));
}

/// Previewing an in-sync pair must not read file contents. Hashing every
/// matching file cost minutes of disk I/O on large libraries.
#[test]
fn identical_metadata_does_not_read_file_contents_by_default() {
    use crate::hashing::{hash_invocation_count, reset_hash_invocations};
    use std::fs;
    use tempfile::TempDir;

    let dir = TempDir::new().expect("tempdir");
    let left_root = dir.path().join("left");
    let right_root = dir.path().join("right");
    fs::create_dir_all(&left_root).expect("mkdir left");
    fs::create_dir_all(&right_root).expect("mkdir right");
    fs::write(left_root.join("doc.txt"), "same").expect("write left");
    fs::write(right_root.join("doc.txt"), "diff").expect("write right");

    let left = vec![file_with_nanos("doc.txt", 4, 100, 7)];
    let right = vec![file_with_nanos("doc.txt", 4, 100, 7)];
    reset_hash_invocations();

    let plan = build_sync_plan(
        "p1",
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &left,
        &right,
        None,
        ScanIntegrity::default(),
        DiffOptions {
            left_root: Some(left_root),
            right_root: Some(right_root),
            ..DiffOptions::default()
        },
    );

    assert_eq!(hash_invocation_count(), 0, "default preview must not hash");
    assert!(plan.actions.is_empty());
}

#[test]
fn equal_metadata_hashes_each_current_side_once_per_plan() {
    use crate::hashing::{hash_invocation_count, reset_hash_invocations};
    use std::fs;
    use tempfile::TempDir;

    let dir = TempDir::new().expect("tempdir");
    let left_root = dir.path().join("left");
    let right_root = dir.path().join("right");
    fs::create_dir_all(&left_root).expect("mkdir left");
    fs::create_dir_all(&right_root).expect("mkdir right");
    fs::write(left_root.join("doc.txt"), "left-content").expect("write left");
    fs::write(right_root.join("doc.txt"), "right-content").expect("write right");

    let left = vec![file_with_nanos("doc.txt", 12, 100, 0)];
    let right = vec![file_with_nanos("doc.txt", 12, 100, 0)];
    let snapshot = SyncBaseline {
        revision: "test".into(),
        entries: vec![(
            file_with_nanos("doc.txt", 12, 100, 0),
            file_with_nanos("doc.txt", 12, 100, 0),
        )],
    };
    reset_hash_invocations();

    let plan = build_sync_plan(
        "p1",
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &left,
        &right,
        Some(&snapshot),
        ScanIntegrity::default(),
        DiffOptions {
            left_root: Some(left_root),
            cancel: None,
            hash_progress: None,
            right_root: Some(right_root),
            content_hash_compare: true,
            ..DiffOptions::default()
        },
    );

    assert_eq!(hash_invocation_count(), 2);
    assert!(!plan.requires_attention);
}

#[test]
fn untrusted_metadata_baseline_does_not_trigger_physical_hashing() {
    use crate::hashing::{hash_invocation_count, reset_hash_invocations};
    use std::fs;
    use tempfile::TempDir;

    let dir = TempDir::new().expect("tempdir");
    let left_root = dir.path().join("left");
    let right_root = dir.path().join("right");
    fs::create_dir_all(&left_root).expect("mkdir left");
    fs::create_dir_all(&right_root).expect("mkdir right");
    fs::write(left_root.join("doc.txt"), "left-content").expect("write left");

    let left = vec![file_with_nanos("doc.txt", 12, 100, 0)];
    let snapshot = SyncBaseline {
        revision: "test".into(),
        entries: vec![(
            file_with_nanos("doc.txt", 12, 100, 0),
            file_with_nanos("doc.txt", 12, 100, 0),
        )],
    };
    reset_hash_invocations();

    let plan = build_sync_plan(
        "p1",
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &left,
        &[],
        Some(&snapshot),
        ScanIntegrity::default(),
        DiffOptions {
            left_root: Some(left_root),
            cancel: None,
            hash_progress: None,
            right_root: Some(right_root),
            ..DiffOptions::default()
        },
    );

    assert_eq!(hash_invocation_count(), 0);
    assert!(has_copy_ltr(&plan, "doc.txt"));
}

#[test]
fn hash_failure_marks_plan_as_needing_attention() {
    use crate::hashing::reset_hash_invocations;
    use tempfile::TempDir;

    let dir = TempDir::new().expect("tempdir");
    let left = vec![file_with_nanos("missing.txt", 12, 100, 0)];
    let right = vec![file_with_nanos("missing.txt", 12, 100, 0)];
    reset_hash_invocations();

    let plan = build_sync_plan(
        "p1",
        SyncMode::Echo,
        ConflictPolicy::NewerWins,
        &left,
        &right,
        None,
        ScanIntegrity::default(),
        DiffOptions {
            left_root: Some(dir.path().join("left")),
            right_root: Some(dir.path().join("right")),
            content_hash_compare: true,
            ..DiffOptions::default()
        },
    );

    assert!(plan.requires_attention);
    assert!(plan.scan_warnings.iter().any(|warning| warning.contains("hash failed")));
}

#[test]
fn newer_wins_prefers_higher_nanos_on_tied_seconds() {
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[file_with_nanos("both.txt", 10, 100, 900_000_000)],
        &[file_with_nanos("both.txt", 10, 100, 100_000_000)],
        None,
    );
    assert!(has_copy_ltr(&plan, "both.txt"));
}

#[test]
fn newer_wins_keeps_newer_modified_file_against_delete() {
    let plan = plan(
        SyncMode::Synchronize,
        ConflictPolicy::NewerWins,
        &[file_with_nanos("doc.txt", 20, 200, 0)],
        &[],
        Some(&[file_with_nanos("doc.txt", 10, 100, 0)]),
    );
    assert!(has_copy_ltr(&plan, "doc.txt"));
}

#[test]
fn echo_does_not_duplicate_create_dir_when_new_directory_contains_files() {
    let plan = plan(
        SyncMode::Echo,
        ConflictPolicy::Left,
        &[dir("folder"), file("folder/nested.txt", 5, 10)],
        &[],
        None,
    );
    let mkdir_count = plan
        .actions
        .iter()
        .filter(|a| matches!(a, SyncAction::CreateDirRight { path } if path == "folder"))
        .count();
    assert_eq!(mkdir_count, 1);
    assert!(has_copy_ltr(&plan, "folder/nested.txt"));
}

#[test]
fn case_only_folder_rename_preserves_deletion_on_opposite_side() {
    let file_hashed = |path: &str, size: u64, modified: i64, hash: &str| {
        let mut entry = file(path, size, modified);
        entry.hash = Some(hash.into());
        entry
    };
    // Baseline had Done/a.txt and Done/b.txt.
    // Left renamed Done -> done (keeping both files); Right deleted Done/a.txt (keeping Done/b.txt).
    // Projected right entries contain only `done/b.txt`; right_renames contains ("Done", "done").
    let left = vec![
        dir("done"),
        file_hashed("done/a.txt", 10, 100, "hash-a"),
        file_hashed("done/b.txt", 10, 100, "hash-b"),
    ];
    let right = vec![dir("done"), file_hashed("done/b.txt", 10, 100, "hash-b")];
    let baseline = SyncBaseline {
        revision: "rev-1".into(),
        entries: vec![
            (dir("Done"), dir("Done")),
            (
                file_hashed("Done/a.txt", 10, 100, "hash-a"),
                file_hashed("Done/a.txt", 10, 100, "hash-a"),
            ),
            (
                file_hashed("Done/b.txt", 10, 100, "hash-b"),
                file_hashed("Done/b.txt", 10, 100, "hash-b"),
            ),
        ],
    };
    let right_renames = vec![("Done".to_string(), "done".to_string())];
    let plan = build_sync_plan(
        "p1",
        SyncMode::Synchronize,
        ConflictPolicy::Ask,
        &left,
        &right,
        Some(&baseline),
        ScanIntegrity::default(),
        DiffOptions { right_renames: Some(&right_renames), ..DiffOptions::default() },
    );

    // Must propagate the deletion to left (DeleteLeft), NOT resurrect `done/a.txt` onto right!
    assert!(
        plan.actions
            .iter()
            .any(|a| matches!(a, SyncAction::DeleteLeft { path } if path == "done/a.txt")),
        "expected DeleteLeft for done/a.txt, got: {:?}",
        plan.actions
    );
    assert!(
        !plan
            .actions
            .iter()
            .any(|a| matches!(a, SyncAction::CopyLeftToRight { path } if path == "done/a.txt")),
        "deleted file must not be resurrected: {:?}",
        plan.actions
    );
}
