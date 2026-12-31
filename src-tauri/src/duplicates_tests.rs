use super::*;
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

fn setup_folder() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    fs::create_dir_all(dir.path().join("nested")).expect("mkdir");
    fs::write(dir.path().join("first.txt"), "same contents").expect("write");
    fs::write(dir.path().join("nested/second.txt"), "same contents").expect("write");
    fs::write(dir.path().join("different.txt"), "different").expect("write");
    dir
}

#[test]
fn hash_mode_finds_exact_content_duplicates() {
    let dir = setup_folder();
    let cancel = AtomicBool::new(false);
    let mut observed_phase = None;
    let result = find_duplicates_with_progress(
        dir.path(),
        DuplicateMatchMode::Hash,
        &cancel,
        &mut |_, _| {},
        &mut |phase, total_files, hash_total_files, bytes_total| {
            if phase == DuplicateScanPhase::Hashing {
                observed_phase = Some((phase, total_files, hash_total_files, bytes_total));
            }
        },
        &mut |_, _, _, _| {},
    )
    .expect("scan");
    assert_eq!(result.groups.len(), 1);
    assert_eq!(result.groups[0].files.len(), 2);
    assert_eq!(result.hashed_files, 2);
    let (phase, _total, hash_files, hash_bytes) = observed_phase.expect("hashing phase");
    assert_eq!(phase, DuplicateScanPhase::Hashing);
    assert_eq!(hash_files, Some(2));
    assert!(hash_bytes.unwrap_or(0) > 2);
}

#[test]
fn recycle_reviewed_refuses_heuristic_modes_and_keeper_copy() {
    let dir = setup_folder();
    let result = find_duplicates(dir.path(), DuplicateMatchMode::Hash).expect("scan");
    let group = &result.groups[0];
    let keeper = &group.files[0];
    let duplicate = &group.files[1];
    let root_id = result.root_identity.as_deref().expect("root identity");

    let err_size = recycle_reviewed_with(
        dir.path(),
        root_id,
        DuplicateMatchMode::Size,
        duplicate,
        keeper.id.as_deref(),
        |_| unreachable!(),
        |_| unreachable!(),
    )
    .unwrap_err();
    assert!(err_size.contains("Exact content (hash)"));

    let err_keeper = recycle_reviewed_with(
        dir.path(),
        root_id,
        DuplicateMatchMode::Hash,
        keeper,
        keeper.id.as_deref(),
        |_| unreachable!(),
        |_| unreachable!(),
    )
    .unwrap_err();
    assert!(err_keeper.contains("Keeper"));

    #[cfg(windows)]
    {
        let mut recycled_path: Option<PathBuf> = None;
        recycle_reviewed_with(
            dir.path(),
            root_id,
            DuplicateMatchMode::Hash,
            duplicate,
            keeper.id.as_deref(),
            |cursor| {
                Ok(DuplicateMembersPage {
                    revision: "rev".into(),
                    group_id: group.id.clone().unwrap_or_default(),
                    files: if cursor == 0 { group.files.clone() } else { Vec::new() },
                    next_cursor: None,
                })
            },
            |path| {
                recycled_path = Some(path.to_path_buf());
                Ok(())
            },
        )
        .expect("recycle exact duplicate");
        assert!(recycled_path.is_some());
    }
}

#[test]
fn filename_mode_groups_same_names_even_when_content_differs() {
    let dir = TempDir::new().expect("tempdir");
    fs::create_dir_all(dir.path().join("a")).expect("mkdir");
    fs::create_dir_all(dir.path().join("b")).expect("mkdir");
    fs::write(dir.path().join("a/report.txt"), "one").expect("write");
    fs::write(dir.path().join("b/report.txt"), "two").expect("write");

    let result = find_duplicates(dir.path(), DuplicateMatchMode::Filename).expect("scan");
    assert_eq!(result.groups.len(), 1);
    assert_eq!(result.groups[0].files.len(), 2);
    assert!(result.groups[0].files.iter().all(|file| file.hash.is_none()));
}

#[test]
fn size_mode_does_not_hash_files() {
    let dir = setup_folder();
    let result = find_duplicates(dir.path(), DuplicateMatchMode::Size).expect("scan");
    assert_eq!(result.hashed_files, 0);
    assert_eq!(result.scanned_files, 3);
}

#[test]
fn legacy_results_deserialize_without_cleanup_identity() {
    let value = serde_json::json!({"root":"x", "mode":"size", "scannedFiles":0, "hashedFiles":0, "skippedFiles":0, "potentialSavingsBytes":0, "groups":[], "warnings":[]});
    let result: DuplicateScanResult = serde_json::from_value(value).unwrap();
    assert!(result.revision.is_none());
    assert!(result.root_identity.is_none());
}
#[cfg(windows)]
#[test]
fn handoff_validates_reviewed_file_and_keeper_without_mutation() {
    let dir = setup_folder();
    let result = find_duplicates(dir.path(), DuplicateMatchMode::Hash).unwrap();
    let files = &result.groups[0].files;
    let mut calls = Vec::new();
    let page = |_| {
        Ok(DuplicateMembersPage {
            revision: result.revision.clone().unwrap(),
            group_id: "fixture".into(),
            files: files.clone(),
            next_cursor: None,
        })
    };
    handoff_reviewed_with(
        Path::new(&result.root),
        result.root_identity.as_deref().unwrap(),
        result.mode,
        &files[1],
        page,
        |p| {
            // Both checked files must refuse a write-open until the handoff returns.
            for file in files {
                let reviewed = dir.path().join(&file.relative_path);
                assert_eq!(fs::read(&reviewed).unwrap(), b"same contents");
                assert!(fs::OpenOptions::new().write(true).open(&reviewed).is_err());
            }
            calls.push(p.to_path_buf());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(calls.len(), 1);
    assert!(dir.path().join(&files[1].relative_path).exists());
    fs::write(dir.path().join(&files[0].relative_path), b"different now").unwrap();
    let page = |_| {
        Ok(DuplicateMembersPage {
            revision: result.revision.clone().unwrap(),
            group_id: "fixture".into(),
            files: files.clone(),
            next_cursor: None,
        })
    };
    assert!(handoff_reviewed_with(
        Path::new(&result.root),
        result.root_identity.as_deref().unwrap(),
        result.mode,
        &files[1],
        page,
        |_| panic!("stale keeper must not invoke handoff")
    )
    .is_err());
}

#[cfg(windows)]
#[test]
fn handoff_refuses_a_replaced_file_and_reports_opener_errors_separately() {
    let dir = setup_folder();
    let result = find_duplicates(dir.path(), DuplicateMatchMode::Hash).unwrap();
    let files = &result.groups[0].files;
    let page = |_| {
        Ok(DuplicateMembersPage {
            revision: result.revision.clone().unwrap(),
            group_id: "fixture".into(),
            files: files.clone(),
            next_cursor: None,
        })
    };
    let error = handoff_reviewed_with(
        Path::new(&result.root),
        result.root_identity.as_deref().unwrap(),
        result.mode,
        &files[1],
        page,
        |_| Err("opener unavailable".into()),
    )
    .unwrap_err();
    assert!(error.contains("Could not send the Explorer request"));
    let path = dir.path().join(&files[1].relative_path);
    fs::write(&path, b"changed").unwrap();
    let page = |_| {
        Ok(DuplicateMembersPage {
            revision: result.revision.clone().unwrap(),
            group_id: "fixture".into(),
            files: files.clone(),
            next_cursor: None,
        })
    };
    let error = handoff_reviewed_with(
        Path::new(&result.root),
        result.root_identity.as_deref().unwrap(),
        result.mode,
        &files[1],
        page,
        |_| panic!("stale item must not invoke handoff"),
    )
    .unwrap_err();
    assert!(error.contains("Scan again"));
}

#[cfg(windows)]
#[test]
fn physical_file_identity_preserves_full_id_for_fallback_and_file_id_info() {
    // FileIdInfo format: `vol:id:len:mtime:ctime`
    assert_eq!(physical_file_identity("1a2b:[01, 02, 03]:4096:100:200"), Some("1a2b:[01, 02, 03]"));
    // New single-colon BY_HANDLE_FILE_INFORMATION fallback: `vol:highlow:len:mtime:ctime`
    let a = physical_file_identity("deadbeef:0000000000000001:4096:100:200");
    let b = physical_file_identity("deadbeef:0000000000000002:4096:100:200");
    assert_eq!(a, Some("deadbeef:0000000000000001"));
    assert_eq!(b, Some("deadbeef:0000000000000002"));
    // All-zero IDs (some FAT/SMB shares) must return None so distinct files are not deduplicated.
    assert_eq!(physical_file_identity("deadbeef:0000000000000000:4096:100:200"), None);
    assert_eq!(physical_file_identity("1a2b:[00, 00, 00, 00]:4096:100:200"), None);
    assert_ne!(a, b);
    // Legacy 2-colon fallback (`vol:high:low:len:mtime:ctime`) must also preserve `low`
    let leg_a = physical_file_identity("12345:0:101:4096:100:200");
    let leg_b = physical_file_identity("12345:0:202:4096:100:200");
    assert_eq!(leg_a, Some("12345:0:101"));
    assert_eq!(leg_b, Some("12345:0:202"));
    assert_ne!(leg_a, leg_b);
}
