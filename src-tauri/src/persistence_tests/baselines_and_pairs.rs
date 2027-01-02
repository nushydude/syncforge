use super::*;

#[test]
fn trusted_baseline_is_scoped_cas_and_preserves_legacy_history() {
    let (_dir, db) = temp_db();
    let mut pair = FolderPair {
        id: new_pair_id(),
        name: "test".into(),
        left_path: "/a".into(),
        right_path: "/b".into(),
        mode: SyncMode::Synchronize,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::Ask,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    db.save_pair(&pair).unwrap();
    let entry = FileEntry {
        relative_path: "f".into(),
        size: 1,
        modified_secs: 1,
        modified_nanos: 0,
        is_dir: false,
        hash: Some("hash".into()),
        deleted: false,
    };
    let legacy_entries = serde_json::to_string(&vec![entry.clone()]).unwrap();
    db.conn
        .execute(
            "INSERT INTO snapshots (id, pair_id, captured_at, entries_json) VALUES (?1, ?2, ?3, ?4)",
            params!["legacy", pair.id, 1_i64, legacy_entries],
        )
        .unwrap();
    // Simulate an existing installation upgraded without a trusted row.
    db.conn.execute("DELETE FROM sync_baselines WHERE pair_id=?1", params![pair.id]).unwrap();
    let roots = ["root-a".into(), "root-b".into()];
    let view = db.load_sync_baseline(&pair, &roots).unwrap();
    assert!(view.baseline.is_none());
    let generation = view.generation.unwrap();
    let entries = vec![(entry.clone(), entry)];
    assert!(db.save_sync_baseline(&pair, &roots, &generation, None, &entries).unwrap());
    assert!(!db.save_sync_baseline(&pair, &roots, &generation, None, &entries).unwrap());
    let revision = db.load_sync_baseline(&pair, &roots).unwrap().baseline.unwrap().revision;
    let mut report = RunReport {
        run_id: "atomic-run".into(),
        pair_id: pair.id.clone(),
        started_at: 1,
        finished_at: None,
        status: RunStatus::Running,
        files_copied: 0,
        files_deleted: 0,
        bytes_transferred: 0,
        errors: vec![],
    };
    db.save_run(&report).unwrap();
    report.status = RunStatus::Completed;
    report.finished_at = Some(2);
    assert!(!db
        .save_sync_baseline_and_run(&pair, &roots, &generation, None, &entries, &report)
        .unwrap());
    assert_eq!(db.get_run("atomic-run").unwrap().unwrap().status, RunStatus::Running);
    assert!(db
        .save_sync_baseline_and_run(&pair, &roots, &generation, Some(&revision), &entries, &report)
        .unwrap());
    assert_eq!(db.load_sync_baseline(&pair, &roots).unwrap().baseline.unwrap().revision, revision);
    assert_eq!(db.get_run("atomic-run").unwrap().unwrap().status, RunStatus::Completed);
    db.conn.execute_batch("CREATE TRIGGER reject_terminal BEFORE UPDATE ON runs BEGIN SELECT RAISE(ABORT, 'injected'); END;").unwrap();
    let mut changed_entries = entries.clone();
    changed_entries[0].0.modified_secs += 1;
    assert!(db
        .save_sync_baseline_and_run(
            &pair,
            &roots,
            &generation,
            Some(&revision),
            &changed_entries,
            &report
        )
        .is_err());
    assert_eq!(db.load_sync_baseline(&pair, &roots).unwrap().baseline.unwrap().revision, revision);
    db.conn.execute_batch("DROP TRIGGER reject_terminal;").unwrap();
    let mut draft = pair.clone();
    draft.filters.exclude.push("*.tmp".into());
    assert!(db.load_sync_baseline(&draft, &roots).unwrap().generation.is_none());
    assert!(!db
        .save_sync_baseline(&draft, &roots, &generation, Some(&revision), &entries)
        .unwrap());
    pair.filters.exclude.push("*.tmp".into());
    db.save_pair(&pair).unwrap();
    pair.filters.exclude.clear();
    db.save_pair(&pair).unwrap();
    let after = db.load_sync_baseline(&pair, &roots).unwrap();
    assert_ne!(after.generation.as_deref(), Some(generation.as_str()));
    assert!(after.baseline.is_none());
    assert!(!db.save_sync_baseline(&pair, &roots, &generation, Some(&revision), &entries).unwrap());
    let legacy_count: i64 = db
        .conn
        .query_row("SELECT COUNT(*) FROM snapshots WHERE id = 'legacy'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(legacy_count, 1);
    let changed_roots = ["other".into(), "root-b".into()];
    let changed = db.load_sync_baseline(&pair, &changed_roots).unwrap();
    let returned = db.load_sync_baseline(&pair, &roots).unwrap();
    assert_ne!(changed.generation, returned.generation);
}

#[test]
fn existing_pairs_continue_on_error_by_default_and_can_opt_out() {
    let (dir, db) = temp_db();
    db.conn
        .execute_batch(
            "PRAGMA user_version = 0;
             ALTER TABLE pairs DROP COLUMN continue_on_error;
             INSERT INTO pairs (id, name, left_path, right_path, mode, filters_json,
                                conflict_policy, created_at, updated_at)
             VALUES ('legacy', 'Existing pair', 'left', 'right', 'echo',
                     '{\"include\":[],\"exclude\":[]}', 'left', 1, 2);",
        )
        .expect("legacy pairs table");
    drop(db);

    let path = dir.path().join("test.db");
    let db = Database::open(&path).expect("migrate database");
    let mut pair = db.list_pairs().expect("list migrated pairs").remove(0);
    assert!(pair.continue_on_error);

    pair.continue_on_error = false;
    db.save_pair(&pair).expect("save opt-out");
    drop(db);
    let db = Database::open(&path).expect("reopen database");
    assert!(!db.get_pair(&pair.id).expect("load opt-out").unwrap().continue_on_error);
    assert!(!db.list_pairs().expect("list pairs")[0].continue_on_error);
}

#[test]
fn open_sets_wal_and_busy_timeout() {
    let (_dir, db) = temp_db();
    let journal_mode: String =
        db.conn.query_row("PRAGMA journal_mode", [], |row| row.get(0)).expect("journal_mode");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    let busy_timeout: i64 =
        db.conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0)).expect("busy_timeout");
    assert_eq!(busy_timeout, 5000);
}

#[test]
fn manager_reader_runs_while_writer_connection_is_busy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = Arc::new(DatabaseManager::open(&dir.path().join("test.db")).expect("open"));
    manager
        .save_pair(&FolderPair {
            id: new_pair_id(),
            name: "concurrent".into(),
            left_path: "/a".into(),
            right_path: "/b".into(),
            mode: SyncMode::Echo,
            filters: Filters::default(),
            conflict_policy: ConflictPolicy::NewerWins,
            enabled: true,
            continue_on_error: true,
            watch_enabled: false,
            schedule_enabled: false,
            schedule_cron: None,
            created_at: 1,
            updated_at: 1,
        })
        .expect("seed pair");
    let barrier = Arc::new(Barrier::new(2));
    let writer_manager = Arc::clone(&manager);
    let writer_barrier = Arc::clone(&barrier);
    let writer = thread::spawn(move || {
        let db = writer_manager.writer.lock().expect("writer lock");
        db.conn.execute_batch("BEGIN IMMEDIATE").expect("begin");
        writer_barrier.wait();
        thread::sleep(Duration::from_millis(150));
        db.conn.execute_batch("COMMIT").expect("commit");
    });
    barrier.wait();
    let start = Instant::now();
    assert_eq!(manager.list_pairs().expect("read").len(), 1);
    assert!(start.elapsed() < Duration::from_secs(1));
    writer.join().expect("writer");
}

#[test]
fn watch_enabled_persists() {
    let (_dir, db) = temp_db();
    let mut pair = FolderPair {
        id: new_pair_id(),
        name: "Watch".into(),
        left_path: r"C:\left".into(),
        right_path: r"D:\right".into(),
        mode: SyncMode::Synchronize,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: true,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 100,
        updated_at: 200,
    };
    db.save_pair(&pair).expect("save");
    let loaded = db.get_pair(&pair.id).expect("get").expect("pair");
    assert!(loaded.watch_enabled);

    pair.watch_enabled = false;
    db.save_pair(&pair).expect("update");
    let loaded = db.get_pair(&pair.id).expect("get").expect("pair");
    assert!(!loaded.watch_enabled);
}

#[test]
fn schedule_fields_persist() {
    let (_dir, db) = temp_db();
    let mut pair = FolderPair {
        id: new_pair_id(),
        name: "Scheduled".into(),
        left_path: r"C:\left".into(),
        right_path: r"D:\right".into(),
        mode: SyncMode::Synchronize,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: true,
        schedule_cron: Some("0 9 * * *".into()),
        created_at: 100,
        updated_at: 200,
    };
    db.save_pair(&pair).expect("save");
    let loaded = db.get_pair(&pair.id).expect("get").expect("pair");
    assert!(loaded.schedule_enabled);
    assert_eq!(loaded.schedule_cron.as_deref(), Some("0 9 * * *"));

    pair.schedule_enabled = false;
    pair.schedule_cron = None;
    db.save_pair(&pair).expect("update");
    let loaded = db.get_pair(&pair.id).expect("get").expect("pair");
    assert!(!loaded.schedule_enabled);
    assert!(loaded.schedule_cron.is_none());
}

#[test]
fn pair_crud_round_trip() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "Test".into(),
        left_path: r"C:\left".into(),
        right_path: r"D:\right".into(),
        mode: SyncMode::Synchronize,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::Ask,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 100,
        updated_at: 200,
    };

    db.save_pair(&pair).expect("save");
    let listed = db.list_pairs().expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0], pair);

    db.delete_pair(&pair.id).expect("delete");
    assert!(db.list_pairs().expect("list").is_empty());
}

#[test]
fn delete_pair_cascades_snapshots_and_runs() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "Cascade".into(),
        left_path: "/a".into(),
        right_path: "/b".into(),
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
    };
    db.save_pair(&pair).expect("save pair");

    db.conn
        .execute(
            "INSERT INTO snapshots (id, pair_id, captured_at, entries_json) VALUES (?1, ?2, ?3, '[]')",
            params![Uuid::new_v4().to_string(), pair.id, 10_i64],
        )
        .expect("insert legacy snapshot");

    let report = RunReport {
        run_id: Uuid::new_v4().to_string(),
        pair_id: pair.id.clone(),
        started_at: 20,
        finished_at: None,
        status: RunStatus::Running,
        files_copied: 0,
        files_deleted: 0,
        bytes_transferred: 0,
        errors: vec![],
    };
    db.save_run(&report).expect("save run");

    let item = RunItem {
        id: Uuid::new_v4().to_string(),
        run_id: report.run_id.clone(),
        path: "x.txt".into(),
        action: "copyLeftToRight".into(),
        status: "pending".into(),
        message: None,
        bytes: None,
    };
    db.insert_run_item(&item).expect("insert item");

    db.delete_pair(&pair.id).expect("delete pair");

    let snapshot_count: i64 = db
        .conn
        .query_row("SELECT COUNT(*) FROM snapshots", [], |row| row.get(0))
        .expect("count snapshots");
    let run_count: i64 =
        db.conn.query_row("SELECT COUNT(*) FROM runs", [], |row| row.get(0)).expect("count runs");
    let run_item_count: i64 = db
        .conn
        .query_row("SELECT COUNT(*) FROM run_items", [], |row| row.get(0))
        .expect("count run items");

    assert_eq!(snapshot_count, 0);
    assert_eq!(run_count, 0);
    assert_eq!(run_item_count, 0);
}
