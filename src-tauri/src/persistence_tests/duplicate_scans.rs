use super::*;

#[test]
fn duplicate_scan_job_round_trip_and_interruption_recovery() {
    let (_dir, db) = temp_db();
    let job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "scan-1".into(),
        root: "/data".into(),
        mode: DuplicateMatchMode::Hash,
        status: DuplicateScanStatus::Running,
        phase: Some(DuplicateScanPhase::Hashing),
        files_found: 12,
        total_files: Some(24),
        hashed_files: 8,
        hash_total: Some(1024),
        bytes_processed: 512,
        bytes_total: Some(2048),
        current_path: Some("nested/file.bin".into()),
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 2,
    };
    db.save_duplicate_scan(&job).expect("save scan");

    let loaded = db.get_duplicate_scan("scan-1").expect("load scan").expect("scan");
    assert_eq!(loaded.id, job.id);
    assert!(loaded.sequence > 0);

    db.mark_duplicate_scans_interrupted().expect("interrupt scan");
    let interrupted =
        db.get_duplicate_scan("scan-1").expect("load interrupted scan").expect("scan");
    assert_eq!(interrupted.status, DuplicateScanStatus::Interrupted);
    assert!(interrupted.error.unwrap_or_default().contains("interrupted"));
}

#[test]
fn duplicate_terminal_and_attempt_transitions_reject_stale_writes() {
    let (_dir, db) = temp_db();
    let mut job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "race".into(),
        root: "root".into(),
        mode: DuplicateMatchMode::Size,
        status: DuplicateScanStatus::Running,
        phase: None,
        files_found: 0,
        total_files: None,
        hashed_files: 0,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.save_duplicate_scan(&job).unwrap();
    let stale = db.get_duplicate_scan("race").unwrap().unwrap();
    job.status = DuplicateScanStatus::Completed;
    db.save_duplicate_scan(&job).unwrap();
    let terminal = db.get_duplicate_scan("race").unwrap().unwrap();
    assert!(!db.request_duplicate_cancel("race", 1).unwrap());
    assert!(db.save_duplicate_scan(&stale).is_err());
    assert_eq!(
        db.get_duplicate_scan("race").unwrap().unwrap().status,
        DuplicateScanStatus::Completed
    );
    job.status = DuplicateScanStatus::Running;
    job.attempt = 2;
    db.save_duplicate_scan(&job).unwrap();
    assert!(db.save_duplicate_scan(&stale).is_err());
    let resumed = db.get_duplicate_scan("race").unwrap().unwrap();
    assert!(resumed.sequence > terminal.sequence);
    assert_eq!(resumed.attempt, 2);
    assert!(!db.request_duplicate_cancel("race", 1).unwrap());
    assert!(!db.get_duplicate_scan("race").unwrap().unwrap().cancel_requested);
    assert!(db.request_duplicate_cancel("race", 2).unwrap());
}

#[test]
fn duplicate_cancel_after_barrier_observes_durable_terminal() {
    use std::sync::{mpsc, Arc, Barrier};
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("race.sqlite");
    let db = Database::open(&path).unwrap();
    let job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "barrier".into(),
        root: "root".into(),
        mode: DuplicateMatchMode::Size,
        status: DuplicateScanStatus::Running,
        phase: None,
        files_found: 0,
        total_files: None,
        hashed_files: 0,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.save_duplicate_scan(&job).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let (done_tx, done_rx) = mpsc::channel();
    let path2 = path.clone();
    let barrier2 = Arc::clone(&barrier);
    let worker = std::thread::spawn(move || {
        let db = Database::open(&path2).unwrap();
        let mut terminal = db.get_duplicate_scan("barrier").unwrap().unwrap();
        barrier2.wait();
        terminal.status = DuplicateScanStatus::Completed;
        db.save_duplicate_scan(&terminal).unwrap();
        done_tx.send(()).unwrap();
    });
    barrier.wait();
    done_rx.recv().unwrap();
    assert!(!db.request_duplicate_cancel("barrier", 1).unwrap());
    worker.join().unwrap();
    assert_eq!(
        db.get_duplicate_scan("barrier").unwrap().unwrap().status,
        DuplicateScanStatus::Completed
    );
}

#[test]
fn duplicate_result_pages_are_bounded_and_legacy_identity_stays_absent() {
    let (_dir, db) = temp_db();
    let files = (0..100_001)
        .map(|i| duplicates::DuplicateFile {
            id: None,
            fingerprint: None,
            relative_path: format!("f{i}"),
            name: format!("f{i}"),
            size: 1,
            hash: None,
        })
        .collect::<Vec<_>>();
    let groups = (0..53)
        .map(|i| duplicates::DuplicateGroup {
            id: None,
            key: format!("g{i}"),
            files: if i == 0 { files.clone() } else { files[..2].to_vec() },
            potential_savings_bytes: 122,
        })
        .collect();
    let result = duplicates::DuplicateScanResult {
        revision: None,
        root_identity: None,
        root: "root".into(),
        mode: DuplicateMatchMode::Size,
        scanned_files: 123,
        hashed_files: 0,
        skipped_files: 0,
        potential_savings_bytes: 0,
        groups,
        warnings: vec![],
    };
    let job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "legacy".into(),
        root: "root".into(),
        mode: DuplicateMatchMode::Size,
        status: DuplicateScanStatus::Completed,
        phase: None,
        files_found: 123,
        total_files: None,
        hashed_files: 0,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: Some(result),
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.conn.execute("INSERT INTO duplicate_scans(id,root,mode,status,result_json,started_at,updated_at) VALUES(?1,?2,'size','completed',?3,1,1)", params![job.id,job.root,serde_json::to_string(job.result.as_ref().unwrap()).unwrap()]).unwrap();
    let revision = db.ensure_duplicate_index("legacy").unwrap().unwrap();
    let page = db.duplicate_groups_page("legacy", &revision, 0, 99999).unwrap();
    assert_eq!(page.groups.len(), 50);
    assert_eq!(page.next_cursor, Some(50));
    let second = db.duplicate_groups_page("legacy", &revision, 50, 99999).unwrap();
    assert_eq!(second.groups.len(), 3);
    let members =
        db.duplicate_members_page("legacy", &revision, &page.groups[0].id, 0, 99999).unwrap();
    assert_eq!(members.files.len(), 50);
    assert_eq!(members.next_cursor, Some(50));
    assert!(members.files.iter().all(|file| file.id.is_none()));
    assert!(db.duplicate_members_page("legacy", "old", &page.groups[0].id, 0, 50).is_err());
    let snapshot = db.duplicate_snapshot("legacy").unwrap().unwrap();
    assert!(snapshot.job.result.is_none());
    assert!(serde_json::to_vec(&snapshot).unwrap().len() < 4096);
    assert!(!snapshot.summary.unwrap().cleanup_available);
}

#[test]
fn abandoned_attempt_recovery_is_scoped_and_repeatable() {
    let (_dir, db) = temp_db();
    let mut job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "abandoned".into(),
        root: "root".into(),
        mode: DuplicateMatchMode::Size,
        status: DuplicateScanStatus::Running,
        phase: None,
        files_found: 0,
        total_files: None,
        hashed_files: 0,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.save_duplicate_scan(&job).unwrap();
    assert!(db.request_duplicate_cancel("abandoned", 1).unwrap());
    db.interrupt_abandoned_duplicate("abandoned", 1).unwrap();
    db.interrupt_abandoned_duplicate("abandoned", 1).unwrap();
    let recovered = db.get_duplicate_scan("abandoned").unwrap().unwrap();
    assert_eq!(recovered.status, DuplicateScanStatus::Interrupted);
    assert!(!recovered.cancel_requested);
    assert!(recovered.error.unwrap().contains("before its results could be saved"));
    job.attempt = 2;
    db.save_duplicate_scan(&job).unwrap();
    db.interrupt_abandoned_duplicate("abandoned", 1).unwrap();
    let current = db.get_duplicate_scan("abandoned").unwrap().unwrap();
    assert_eq!(current.status, DuplicateScanStatus::Running);
    assert_eq!(current.attempt, 2);
}

#[test]
fn new_terminal_snapshot_is_indexed_without_full_json_copy() {
    let dir = tempfile::TempDir::new().unwrap();
    let manager = DatabaseManager::open(&dir.path().join("db.sqlite")).unwrap();
    let fixtures = tempfile::TempDir::new().unwrap();
    std::fs::write(fixtures.path().join("a"), b"same").unwrap();
    std::fs::write(fixtures.path().join("b"), b"same").unwrap();
    let result = duplicates::find_duplicates(fixtures.path(), DuplicateMatchMode::Hash).unwrap();
    let mut job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "compact".into(),
        root: result.root.clone(),
        mode: result.mode,
        status: DuplicateScanStatus::Running,
        phase: None,
        files_found: 2,
        total_files: None,
        hashed_files: 2,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    manager.save_duplicate_scan(&job).unwrap();
    job.status = DuplicateScanStatus::Completed;
    job.result = Some(result);
    let snapshot = manager.save_duplicate_terminal(&job).unwrap();
    let revision = snapshot.summary.unwrap().revision;
    let raw: Option<String> = manager
        .read(|db| {
            db.conn
                .query_row("SELECT result_json FROM duplicate_scans WHERE id='compact'", [], |r| {
                    r.get(0)
                })
                .map_err(Into::into)
        })
        .unwrap();
    assert!(raw.is_none());
    assert_eq!(manager.duplicate_groups_page("compact", &revision, 0, 50).unwrap().groups.len(), 1);
}

#[test]
fn terminal_index_failure_rolls_back_row_and_recovers_atomically() {
    let (_dir, db) = temp_db();
    let fixtures = tempfile::TempDir::new().unwrap();
    std::fs::write(fixtures.path().join("a"), b"same").unwrap();
    std::fs::write(fixtures.path().join("b"), b"same").unwrap();
    let result = duplicates::find_duplicates(fixtures.path(), DuplicateMatchMode::Hash).unwrap();
    let mut job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "atomic".into(),
        root: result.root.clone(),
        mode: result.mode,
        status: DuplicateScanStatus::Running,
        phase: None,
        files_found: 2,
        total_files: None,
        hashed_files: 2,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.save_duplicate_scan(&job).unwrap();
    db.conn.execute_batch("CREATE TRIGGER reject_index BEFORE INSERT ON duplicate_group_index BEGIN SELECT RAISE(FAIL,'injected'); END;").unwrap();
    job.status = DuplicateScanStatus::Completed;
    job.result = Some(result);
    assert!(db.save_duplicate_scan(&job).is_err());
    let persisted = db.get_duplicate_scan("atomic").unwrap().unwrap();
    assert_eq!(persisted.status, DuplicateScanStatus::Running);
    assert!(persisted.result.is_none());
    let count: i64 = db
        .conn
        .query_row("SELECT COUNT(*) FROM duplicate_group_index WHERE job_id='atomic'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
    db.conn.execute_batch("DROP TRIGGER reject_index").unwrap();
    db.save_duplicate_scan(&job).unwrap();
    let saved = db.duplicate_snapshot("atomic").unwrap().unwrap();
    assert_eq!(saved.job.status, DuplicateScanStatus::Completed);
    assert!(saved.summary.is_some());
    assert!(!serde_json::to_value(saved).unwrap().as_object().unwrap().contains_key("result"));
}

#[test]
fn indexed_reviewed_item_lookup_is_revision_scoped() {
    let (_db_dir, db) = temp_db();
    let fixtures = tempfile::TempDir::new().unwrap();
    std::fs::write(fixtures.path().join("a"), b"same").unwrap();
    std::fs::write(fixtures.path().join("b"), b"same").unwrap();
    let result = duplicates::find_duplicates(fixtures.path(), DuplicateMatchMode::Hash).unwrap();
    let revision = result.revision.clone().unwrap();
    let item = result.groups[0].files[0].clone();
    let item_id = item.id.clone().unwrap();
    let job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "modern".into(),
        root: result.root.clone(),
        mode: result.mode,
        status: DuplicateScanStatus::Completed,
        phase: None,
        files_found: 2,
        total_files: None,
        hashed_files: 2,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: Some(result),
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.save_duplicate_scan(&job).unwrap();
    db.ensure_duplicate_index("modern").unwrap();
    let (_, loaded) = db.duplicate_member_by_id("modern", &revision, &item_id).unwrap().unwrap();
    assert_eq!(loaded, item);
    assert!(db.duplicate_member_by_id("modern", "old", &item_id).is_err());
    assert!(db.duplicate_member_by_id("modern", &revision, "unknown").unwrap().is_none());
}

#[test]
fn failed_terminal_write_does_not_create_terminal_state() {
    let (_dir, db) = temp_db();
    let mut job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "fail".into(),
        root: "root".into(),
        mode: DuplicateMatchMode::Size,
        status: DuplicateScanStatus::Running,
        phase: None,
        files_found: 0,
        total_files: None,
        hashed_files: 0,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.save_duplicate_scan(&job).unwrap();
    db.conn.execute_batch("CREATE TRIGGER fail_terminal BEFORE UPDATE ON duplicate_scans WHEN NEW.status='completed' BEGIN SELECT RAISE(FAIL,'injected'); END;").unwrap();
    job.status = DuplicateScanStatus::Completed;
    assert!(db.save_duplicate_scan(&job).is_err());
    assert_eq!(
        db.get_duplicate_scan("fail").unwrap().unwrap().status,
        DuplicateScanStatus::Running
    );
}

#[test]
fn duplicate_rescan_prunes_superseded_revisions() {
    let (_dir, db) = temp_db();
    let fixtures = tempfile::TempDir::new().unwrap();
    std::fs::write(fixtures.path().join("a"), b"same").unwrap();
    std::fs::write(fixtures.path().join("b"), b"same").unwrap();
    let mut res1 = duplicates::find_duplicates(fixtures.path(), DuplicateMatchMode::Hash).unwrap();
    res1.revision = Some("rev-1".into());
    let mut res2 = res1.clone();
    res2.revision = Some("rev-2".into());

    let mut job = DuplicateScanJob {
        attempt: 1,
        sequence: 0,
        id: "superseded".into(),
        root: res1.root.clone(),
        mode: res1.mode,
        status: DuplicateScanStatus::Running,
        phase: None,
        files_found: 2,
        total_files: None,
        hashed_files: 2,
        hash_total: None,
        bytes_processed: 0,
        bytes_total: None,
        current_path: None,
        cancel_requested: false,
        result: None,
        error: None,
        started_at: 1,
        updated_at: 1,
    };
    db.save_duplicate_scan(&job).unwrap();
    job.status = DuplicateScanStatus::Completed;
    job.result = Some(res1);
    db.save_duplicate_scan(&job).unwrap();

    // Resume into attempt 2 with rev-2.
    job.attempt = 2;
    job.status = DuplicateScanStatus::Running;
    job.result = None;
    db.save_duplicate_scan(&job).unwrap();
    job.status = DuplicateScanStatus::Completed;
    job.result = Some(res2);
    db.save_duplicate_scan(&job).unwrap();

    let rev1_members: i64 = db
        .conn
        .query_row(
            "SELECT COUNT(*) FROM duplicate_member_index WHERE job_id='superseded' AND revision='rev-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let rev2_members: i64 = db
        .conn
        .query_row(
            "SELECT COUNT(*) FROM duplicate_member_index WHERE job_id='superseded' AND revision='rev-2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rev1_members, 0);
    assert_eq!(rev2_members, 2);
}
