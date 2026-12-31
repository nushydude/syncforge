use crate::models::{ConflictPolicy, FileEntry, Filters, FolderPair, SyncMode};
use crate::persistence::{new_pair_id, Database};
use std::fs;
use tempfile::TempDir;

fn save_echo_pair(
    db: &Database,
    id: &str,
    left_dir: &std::path::Path,
    right_dir: &std::path::Path,
) {
    db.save_pair(&FolderPair {
        id: id.to_string(),
        name: "Test".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: SyncMode::Echo,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    })
    .expect("save");
}

fn preview_with_db(db: &Database, pair: &FolderPair) -> Result<crate::models::SyncPlan, String> {
    let keys = crate::fs_identity::pair_root_keys(
        std::path::Path::new(&pair.left_path),
        std::path::Path::new(&pair.right_path),
    )?;
    let baseline = crate::persistence::DatabaseHandle::load_sync_baseline(db, pair, &keys)
        .map_err(|e| e.to_string())?;
    super::preview_pair_impl(
        pair,
        baseline.baseline.as_ref(),
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
}

#[test]
fn preview_pair_impl_echo_plan_from_temp_folders() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");
    fs::write(left_dir.join("keep.txt"), "a").expect("write");
    fs::write(left_dir.join("sync.txt"), "b").expect("write");
    fs::write(right_dir.join("keep.txt"), "a").expect("write");
    fs::write(right_dir.join("remove.txt"), "gone").expect("write");

    let id = new_pair_id();
    save_echo_pair(&db, &id, &left_dir, &right_dir);
    let pair = db.get_pair(&id).expect("get").expect("pair");

    let plan = preview_with_db(&db, &pair).expect("preview");
    assert!(plan.actions.iter().any(|a| {
        matches!(
            a,
            crate::models::SyncAction::CopyLeftToRight { path }
                if path == "sync.txt"
        )
    }));
    assert!(plan.actions.iter().any(|a| {
        matches!(
            a,
            crate::models::SyncAction::DeleteRight { path }
                if path == "remove.txt"
        )
    }));
}

/// A cancel raised after the walk (during planning/hashing) must still stop
/// the preview — that phase reads file contents and used to run to completion.
#[test]
fn preview_stops_when_cancelled_before_planning() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");
    fs::write(left_dir.join("a.txt"), "a").expect("write");
    fs::write(right_dir.join("b.txt"), "b").expect("write");

    let id = new_pair_id();
    save_echo_pair(&db, &id, &left_dir, &right_dir);
    let pair = db.get_pair(&id).expect("get").expect("pair");

    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let error = super::preview_pair_impl(&pair, None, &cancel).expect_err("cancelled");

    assert!(error.contains("cancelled"), "unexpected error: {error}");
}

#[test]
#[cfg(windows)]
fn continue_on_error_skips_files_locked_during_preview() {
    run_preview_with_locked_file(true);
}

#[test]
#[cfg(windows)]
fn continue_on_error_skips_files_locked_after_preview() {
    run_preview_with_locked_file(false);
}

#[cfg(windows)]
fn run_preview_with_locked_file(lock_before_preview: bool) {
    use crate::engine::{run_pair_impl, PlanPreconditions, RunOptions};
    use crate::models::RunStatus;
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::{atomic::AtomicBool, Arc};

    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");
    let left = data_dir.path().join("left");
    let right = data_dir.path().join("right");
    fs::create_dir_all(&left).expect("mkdir left");
    fs::create_dir_all(&right).expect("mkdir right");
    fs::write(left.join("locked.txt"), "locked").expect("write");
    fs::write(left.join("ok.txt"), "ok").expect("write");
    let lock_file = || {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(left.join("locked.txt"))
            .expect("hold exclusive file handle")
    };
    let lock = lock_before_preview.then(lock_file);
    save_echo_pair(&db, "preview-lock", &left, &right);
    let pair = db.get_pair("preview-lock").expect("load pair").expect("pair");
    let cancel = Arc::new(AtomicBool::new(false));

    let (plan, left_preconditions, right_preconditions) =
        super::build_preview(&pair, None, &cancel).expect("preview with locked file");
    assert_eq!(plan.preview_file_errors.contains_key("locked.txt"), lock_before_preview);
    assert!(!plan.requires_attention);
    drop(lock);
    let lock = (!lock_before_preview).then(lock_file);

    let root_keys = crate::fs_identity::pair_root_keys(&left, &right).unwrap();
    let baseline =
        crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
    let options = RunOptions {
        prepared: Some(crate::engine::PreparedPlan {
            plan,
            preconditions: PlanPreconditions {
                left: left_preconditions,
                right: right_preconditions,
            },
            root_keys,
            baseline_generation: baseline.generation,
            baseline_revision: baseline.baseline.map(|b| b.revision),
        }),
        ..RunOptions::default()
    };
    if !lock_before_preview {
        let error = run_pair_impl(&db, &pair, options, &cancel, |_| {})
            .expect_err("lost evidence must reject the preview");
        assert!(error.starts_with("Preview needs refreshing:"));
        assert!(!right.join("ok.txt").exists());
        return;
    }
    let report = run_pair_impl(&db, &pair, options, &cancel, |_| {}).expect("run preview");
    assert_eq!(report.status, RunStatus::CompletedWithErrors);
    assert_eq!(report.files_copied, 1);
    assert_eq!(report.errors.len(), 1);
    assert!(report.errors[0].starts_with("locked.txt:"));
    assert!(!right.join("locked.txt").exists());
    assert!(right.join("ok.txt").exists());
    drop(lock);

    let retry = run_pair_impl(&db, &pair, RunOptions::default(), &cancel, |_| {})
        .expect("retry with fresh scan");
    assert_eq!(retry.status, RunStatus::Completed);
    assert!(right.join("locked.txt").exists());
}

#[test]
fn preview_pair_command_delegates_to_impl() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("only-left.txt"), "x").expect("write");

    let id = new_pair_id();
    save_echo_pair(&db, &id, &left_dir, &right_dir);
    let pair = db.get_pair(&id).expect("get").expect("pair");

    let plan = preview_with_db(&db, &pair).expect("preview");
    assert!(plan.actions.iter().any(|a| {
        matches!(
            a,
            crate::models::SyncAction::CopyLeftToRight { path }
                if path == "only-left.txt"
        )
    }));
}

#[test]
fn preview_does_not_modify_files() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("a.txt"), "left").expect("write");
    fs::write(right_dir.join("b.txt"), "right").expect("write");

    let id = new_pair_id();
    db.save_pair(&FolderPair {
        id: id.clone(),
        name: "T".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: SyncMode::Echo,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::Ask,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    })
    .expect("save");

    let pair = db.get_pair(&id).expect("get").expect("pair");
    let _plan = preview_with_db(&db, &pair).expect("preview");

    assert!(right_dir.join("b.txt").exists());
    assert!(!right_dir.join("a.txt").exists());
}

#[test]
fn preview_uses_snapshot_when_present() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("both.txt"), "new-left").expect("write");
    fs::write(right_dir.join("both.txt"), "new-right").expect("write");

    let id = new_pair_id();
    db.save_pair(&FolderPair {
        id: id.clone(),
        name: "Sync".into(),
        left_path: left_dir.to_string_lossy().into_owned(),
        right_path: right_dir.to_string_lossy().into_owned(),
        mode: SyncMode::Synchronize,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::Ask,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 2,
    })
    .expect("save");

    let legacy_entries = serde_json::to_string(&vec![FileEntry {
        relative_path: "both.txt".into(),
        size: 1,
        modified_secs: 1,
        modified_nanos: 0,
        is_dir: false,
        hash: None,
        deleted: false,
    }])
    .unwrap();
    let raw = rusqlite::Connection::open(data_dir.path().join("test.db")).expect("raw conn");
    raw.execute(
        "INSERT INTO snapshots (id, pair_id, captured_at, entries_json) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![uuid::Uuid::new_v4().to_string(), id, 1_i64, legacy_entries],
    )
    .expect("legacy snapshot");

    let pair = db.get_pair(&id).expect("get").expect("pair");
    let plan = preview_with_db(&db, &pair).expect("preview");
    assert!(plan.actions.iter().any(|a| {
        matches!(
            a,
            crate::models::SyncAction::Conflict { path, .. }
                if path == "both.txt"
        )
    }));
}

#[test]
fn preview_uses_passed_config_not_persisted_pair() {
    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir");
    fs::create_dir_all(&right_dir).expect("mkdir");
    fs::write(left_dir.join("keep.txt"), "a").expect("write");
    fs::write(left_dir.join("skip.tmp"), "tmp").expect("write");

    let id = new_pair_id();
    save_echo_pair(&db, &id, &left_dir, &right_dir);

    let mut draft = db.get_pair(&id).expect("get").expect("pair");
    draft.filters = Filters { include: vec![], exclude: vec!["*.tmp".into()] };

    let plan = preview_with_db(&db, &draft).expect("preview");
    assert!(plan.actions.iter().any(|a| {
        matches!(
            a,
            crate::models::SyncAction::CopyLeftToRight { path }
                if path == "keep.txt"
        )
    }));
    assert!(!plan.actions.iter().any(|a| {
        matches!(
            a,
            crate::models::SyncAction::CopyLeftToRight { path }
                if path == "skip.tmp"
        )
    }));

    let persisted =
        preview_with_db(&db, &db.get_pair(&id).expect("get").expect("pair")).expect("preview");
    assert!(persisted.actions.iter().any(|a| {
        matches!(
            a,
            crate::models::SyncAction::CopyLeftToRight { path }
                if path == "skip.tmp"
        )
    }));
}

#[test]
#[cfg(all(unix, not(target_os = "linux")))]
fn preview_echo_refuses_when_scan_skips_paths() {
    use std::os::unix::fs::PermissionsExt;

    let data_dir = TempDir::new().expect("tempdir");
    let db = Database::open(&data_dir.path().join("test.db")).expect("db");

    let left_dir = data_dir.path().join("left");
    let right_dir = data_dir.path().join("right");
    fs::create_dir_all(&left_dir).expect("mkdir left");
    fs::create_dir_all(&right_dir).expect("mkdir right");
    fs::write(left_dir.join("visible.txt"), "ok").expect("write");
    let secret = left_dir.join("secret.txt");
    fs::write(&secret, "hidden").expect("write");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).expect("chmod");
    fs::write(right_dir.join("orphan.txt"), "gone").expect("write");

    let id = new_pair_id();
    save_echo_pair(&db, &id, &left_dir, &right_dir);
    let pair = db.get_pair(&id).expect("get").expect("pair");

    let err = preview_with_db(&db, &pair).expect_err("preview must fail");
    assert!(err.contains("Cannot run Echo sync"));
    assert!(err.contains("skipped"));

    fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).expect("restore");
}
#[test]
fn selection_does_not_impose_read_budgets() {
    use crate::models::SyncAction;
    use std::sync::atomic::AtomicBool;
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("fixture"), b"x").unwrap();
    // Synthetic sizes exercise the old per-file and aggregate guards without
    // allocating hundreds of MiB. The repeated entries exercise the old file cap.
    let item = FileEntry {
        relative_path: "fixture".into(),
        size: 513 * 1024 * 1024,
        modified_secs: 0,
        modified_nanos: 0,
        is_dir: false,
        hash: None,
        deleted: false,
    };
    let mut entries = vec![item; 10_001];
    let actions = vec![SyncAction::CopyLeftToRight { path: "fixture".into() }];
    let mut count = 0;
    let cancel = AtomicBool::new(false);
    let mut hash_ctx = crate::planner::PreviewHashContext {
        actions: &actions,
        hashed_files: &mut count,
        cancel: &cancel,
        file_errors: None,
    };
    crate::planner::populate_preview_hashes_for_actions(
        &mut entries,
        dir.path(),
        &[],
        &mut hash_ctx,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(count, 10_001);
    assert!(entries.iter().all(|entry| entry.hash.is_some()));
}
#[cfg(windows)]
fn create_sparse_fixture(path: &std::path::Path, size: u64) {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            device: *mut c_void,
            code: u32,
            input: *const c_void,
            input_len: u32,
            output: *mut c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    let file = fs::File::create(path).unwrap();
    let mut returned = 0;
    let marked_sparse = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            0x0009_00c4,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        marked_sparse,
        0,
        "mark generated fixture sparse: {}",
        std::io::Error::last_os_error()
    );
    file.set_len(size).unwrap();
    drop(file);
}
#[test]
#[cfg(windows)]
fn preview_accepts_real_sparse_file_over_512_mib() {
    let data = TempDir::new().unwrap();
    let left = data.path().join("left");
    let right = data.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    create_sparse_fixture(&left.join("large.bin"), 512 * 1024 * 1024 + 1);
    let db = Database::open(&data.path().join("test.db")).unwrap();
    save_echo_pair(&db, "large", &left, &right);
    let pair = db.get_pair("large").unwrap().unwrap();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (plan, entries, right_entries) = super::build_preview(&pair, None, &cancel).unwrap();
    assert!(plan.actions.iter().any(
        |a| matches!(a, crate::models::SyncAction::CopyLeftToRight { path } if path == "large.bin")
    ));
    assert_eq!(entries[0].size, 512 * 1024 * 1024 + 1);
    assert!(entries[0].hash.is_some());
    let root_keys = crate::fs_identity::pair_root_keys(&left, &right).unwrap();
    let baseline =
        crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
    let options = crate::engine::RunOptions {
        prepared: Some(crate::engine::PreparedPlan {
            plan,
            preconditions: crate::engine::PlanPreconditions { left: entries, right: right_entries },
            root_keys,
            baseline_generation: baseline.generation,
            baseline_revision: baseline.baseline.map(|value| value.revision),
        }),
        use_recycle_bin: false,
        ..Default::default()
    };
    let report = crate::engine::run_pair_impl(&db, &pair, options, &cancel, |_| {}).unwrap();
    assert_eq!(report.status, crate::models::RunStatus::Completed);
    assert_eq!(report.files_copied, 1);
    assert_eq!(report.bytes_transferred, 512 * 1024 * 1024 + 1);
    assert_eq!(fs::metadata(right.join("large.bin")).unwrap().len(), 512 * 1024 * 1024 + 1);
}
#[test]
fn reviewed_run_rejects_late_target_edit_with_same_size_and_mtime() {
    let data = TempDir::new().unwrap();
    let left = data.path().join("left");
    let right = data.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("file.txt"), b"source").unwrap();
    let target = right.join("file.txt");
    fs::write(&target, b"before").unwrap();
    let set_time = |time| {
        fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    };
    set_time(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000));
    let reviewed_mtime = fs::metadata(&target).unwrap().modified().unwrap();
    let db = Database::open(&data.path().join("test.db")).unwrap();
    save_echo_pair(&db, "late-edit", &left, &right);
    let pair = db.get_pair("late-edit").unwrap().unwrap();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (plan, left_entries, right_entries) = super::build_preview(&pair, None, &cancel).unwrap();
    let root_keys = crate::fs_identity::pair_root_keys(&left, &right).unwrap();
    let baseline =
        crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
    let options = crate::engine::RunOptions {
        prepared: Some(crate::engine::PreparedPlan {
            plan,
            preconditions: crate::engine::PlanPreconditions {
                left: left_entries,
                right: right_entries,
            },
            root_keys,
            baseline_generation: baseline.generation,
            baseline_revision: baseline.baseline.map(|value| value.revision),
        }),
        use_recycle_bin: false,
        ..Default::default()
    };
    let error = crate::engine::run_pair_impl(&db, &pair, options, &cancel, |event| {
        if matches!(event, crate::engine::ProgressEvent::Update(update)
            if update.phase == "running" && update.path == Some("file.txt"))
        {
            fs::write(&target, b"edited").unwrap();
            set_time(reviewed_mtime);
        }
    })
    .unwrap_err();
    assert!(error.contains("target content changed"), "{error}");
    assert_eq!(fs::read(target).unwrap(), b"edited");
}

#[test]
fn reviewed_run_accepts_over_10000_distinct_files() {
    let data = TempDir::new().unwrap();
    let left = data.path().join("left");
    let right = data.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    for i in 0..10_001 {
        fs::write(left.join(format!("{i:05}.txt")), b"x").unwrap();
    }
    let db = Database::open(&data.path().join("test.db")).unwrap();
    save_echo_pair(&db, "many", &left, &right);
    let pair = db.get_pair("many").unwrap().unwrap();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (plan, left_entries, right_entries) = super::build_preview(&pair, None, &cancel).unwrap();
    assert_eq!(plan.actions.len(), 10_001);
    assert!(left_entries.iter().all(|entry| entry.hash.is_some()));
    let root_keys = crate::fs_identity::pair_root_keys(&left, &right).unwrap();
    let baseline =
        crate::persistence::DatabaseHandle::load_sync_baseline(&db, &pair, &root_keys).unwrap();
    let prepared = crate::engine::PreparedPlan {
        plan,
        preconditions: crate::engine::PlanPreconditions {
            left: left_entries,
            right: right_entries,
        },
        root_keys,
        baseline_generation: baseline.generation,
        baseline_revision: baseline.baseline.map(|value| value.revision),
    };
    let mut cache = crate::state::PreviewPlanStore::new();
    let handle = cache.insert("many".into(), "fingerprint".into(), prepared, 1).unwrap();
    let prepared = cache.take(&handle, "many", "fingerprint", 2).unwrap();
    let options = crate::engine::RunOptions {
        prepared: Some(prepared),
        use_recycle_bin: false,
        ..Default::default()
    };
    let report = crate::engine::run_pair_impl(&db, &pair, options, &cancel, |_| {}).unwrap();
    assert_eq!(report.status, crate::models::RunStatus::Completed);
    assert_eq!(report.files_copied, 10_001);
    assert_eq!(report.bytes_transferred, 10_001);
}
#[test]
#[cfg(windows)]
fn preview_accepts_aggregate_over_512_mib() {
    let data = TempDir::new().unwrap();
    let left = data.path().join("left");
    let right = data.path().join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    create_sparse_fixture(&left.join("a.bin"), 256 * 1024 * 1024 + 1);
    create_sparse_fixture(&left.join("b.bin"), 256 * 1024 * 1024 + 1);
    let db = Database::open(&data.path().join("test.db")).unwrap();
    save_echo_pair(&db, "aggregate", &left, &right);
    let pair = db.get_pair("aggregate").unwrap().unwrap();
    let (plan, entries, _) = super::build_preview(
        &pair,
        None,
        &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .unwrap();
    assert_eq!(plan.actions.len(), 2);
    assert_eq!(entries.iter().map(|e| e.size).sum::<u64>(), 512 * 1024 * 1024 + 2);
    assert!(entries.iter().all(|e| e.hash.is_some()));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let report = crate::engine::run_pair_impl(
        &db,
        &pair,
        crate::engine::RunOptions { use_recycle_bin: false, ..Default::default() },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(report.status, crate::models::RunStatus::Completed);
    assert_eq!(report.files_copied, 2);
    assert_eq!(report.bytes_transferred, 512 * 1024 * 1024 + 2);
}
