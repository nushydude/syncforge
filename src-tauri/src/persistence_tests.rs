use super::*;
use crate::duplicates::{
    DuplicateMatchMode, DuplicateScanJob, DuplicateScanPhase, DuplicateScanStatus,
};
use crate::models::Filters;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("test.db");
    let db = Database::open(&path).expect("open db");
    (dir, db)
}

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
    let snapshot = Snapshot {
        id: "legacy".into(),
        pair_id: pair.id.clone(),
        captured_at: 1,
        entries: vec![entry.clone()],
    };
    db.save_snapshot(&snapshot).unwrap();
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
    assert_eq!(db.latest_snapshot(&pair.id).unwrap().unwrap(), snapshot);
    let changed_roots = ["other".into(), "root-b".into()];
    let changed = db.load_sync_baseline(&pair, &changed_roots).unwrap();
    let returned = db.load_sync_baseline(&pair, &roots).unwrap();
    assert_ne!(changed.generation, returned.generation);
}

#[test]
fn action_filter_pages_sparse_matches_in_path_order() {
    let (_dir, db) = temp_db();
    db.conn.execute_batch("PRAGMA foreign_keys = OFF").expect("disable foreign keys");
    for index in 0..450 {
        let action = match index {
            40 => "deleteRight",
            240 => "deleteLeft",
            440 => "deleteRight",
            _ => "copyLeftToRight",
        };
        db.conn
            .execute(
                "INSERT INTO run_items (id, run_id, path, action, status)
             VALUES (?1, 'run', ?2, ?3, 'completed')",
                params![format!("id-{index}"), format!("file-{index:03}"), action],
            )
            .expect("insert item");
    }
    let (first, has_more) =
        db.list_run_items_page_filtered("run", 0, 2, Some("deletions")).expect("first page");
    assert!(has_more);
    assert_eq!(
        first.iter().map(|item| item.path.as_str()).collect::<Vec<_>>(),
        vec!["file-040", "file-240"]
    );
    let (second, has_more) =
        db.list_run_items_page_filtered("run", 2, 2, Some("deletions")).expect("second page");
    assert!(!has_more);
    assert_eq!(second[0].path, "file-440");
    let (right, _) =
        db.list_run_items_page_filtered("run", 0, 10, Some("deleteRight")).expect("right");
    assert_eq!(right.len(), 2);
    let (all, has_more) = db.list_run_items_page_filtered("run", 0, 2, None).expect("all");
    assert!(has_more);
    assert_eq!(all[0].path, "file-000");
    let query_plan: String = db.conn.query_row(
        "EXPLAIN QUERY PLAN SELECT id FROM run_items WHERE run_id = ?1 AND action = ?2 ORDER BY path COLLATE NOCASE, id LIMIT 200",
        params!["run", "deleteRight"], |row| row.get(3),
    ).expect("query plan");
    assert!(query_plan.contains("idx_run_items_run_action_path"), "{query_plan}");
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

fn snapshot_count_for_pair(db: &Database, pair_id: &str) -> i64 {
    db.conn
        .query_row("SELECT COUNT(*) FROM snapshots WHERE pair_id = ?1", params![pair_id], |row| {
            row.get(0)
        })
        .expect("count snapshots")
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
fn paging_queries_use_ordered_indexes() {
    let (_dir, db) = temp_db();
    let pair_id = new_pair_id();
    db.save_pair(&FolderPair {
        id: pair_id.clone(),
        name: "indexed".into(),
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
    .expect("pair");
    let run_id = new_pair_id();
    db.save_run(&RunReport {
        run_id: run_id.clone(),
        pair_id: pair_id.clone(),
        started_at: 1,
        finished_at: Some(2),
        status: RunStatus::Completed,
        files_copied: 0,
        files_deleted: 0,
        bytes_transferred: 0,
        errors: vec![],
    })
    .expect("run");
    let pair_plan: String = db.conn.query_row(
        "EXPLAIN QUERY PLAN SELECT summary_json FROM runs WHERE pair_id = ?1 ORDER BY started_at DESC LIMIT 100",
        params![pair_id], |row| row.get(3)).expect("history plan");
    assert!(pair_plan.contains("idx_runs_pair_started"), "{pair_plan}");
    let item_plan: String = db.conn.query_row(
        "EXPLAIN QUERY PLAN SELECT id FROM run_items WHERE run_id = ?1 ORDER BY path COLLATE NOCASE, id LIMIT 100",
        params![run_id], |row| row.get(3)).expect("item plan");
    assert!(item_plan.contains("idx_run_items_run_path"), "{item_plan}");
}

#[test]
fn save_snapshot_prunes_older_rows_for_pair() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "Prune".into(),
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
        updated_at: 2,
    };
    db.save_pair(&pair).expect("save pair");

    for captured_at in 1..=5_i64 {
        db.save_snapshot(&Snapshot {
            id: Uuid::new_v4().to_string(),
            pair_id: pair.id.clone(),
            captured_at,
            entries: vec![],
        })
        .expect("save snapshot");
    }

    assert_eq!(snapshot_count_for_pair(&db, &pair.id), SNAPSHOT_RETAIN_COUNT as i64);
    let latest = db.latest_snapshot(&pair.id).expect("latest").expect("snapshot");
    assert_eq!(latest.captured_at, 5);
}

#[test]
fn two_snapshots_for_same_pair_keeps_both_under_retain_limit() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "Pair".into(),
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
        updated_at: 2,
    };
    db.save_pair(&pair).expect("save pair");

    db.save_snapshot(&Snapshot {
        id: Uuid::new_v4().to_string(),
        pair_id: pair.id.clone(),
        captured_at: 1,
        entries: vec![],
    })
    .expect("first snapshot");
    db.save_snapshot(&Snapshot {
        id: Uuid::new_v4().to_string(),
        pair_id: pair.id.clone(),
        captured_at: 2,
        entries: vec![],
    })
    .expect("second snapshot");

    assert_eq!(snapshot_count_for_pair(&db, &pair.id), 2);
    let latest = db.latest_snapshot(&pair.id).expect("latest").expect("snapshot");
    assert_eq!(latest.captured_at, 2);
}

#[test]
fn insert_run_items_batches_in_one_transaction() {
    let (_dir, db) = temp_db();
    let pair_id = new_pair_id();
    db.save_pair(&FolderPair {
        id: pair_id.clone(),
        name: "Batch".into(),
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
        updated_at: 2,
    })
    .expect("save pair");
    let run_id = Uuid::new_v4().to_string();
    db.save_run(&RunReport {
        run_id: run_id.clone(),
        pair_id,
        started_at: 1,
        finished_at: None,
        status: RunStatus::Running,
        files_copied: 0,
        files_deleted: 0,
        bytes_transferred: 0,
        errors: vec![],
    })
    .expect("save run");
    let items: Vec<RunItem> = (0..3)
        .map(|i| RunItem {
            id: Uuid::new_v4().to_string(),
            run_id: run_id.clone(),
            path: format!("file{i}.txt"),
            action: "copyLeftToRight".into(),
            status: "completed".into(),
            message: None,
            bytes: Some(i as u64),
        })
        .collect();
    db.insert_run_items(&items).expect("insert batch");
    let loaded = db.list_run_items(&run_id).expect("list");
    assert_eq!(loaded.len(), 3);

    fail_next_run_item_batch();
    let error = db.insert_run_items(&items).expect_err("injected batch failure");
    assert!(matches!(error, PersistenceError::Database(rusqlite::Error::InvalidQuery)));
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
fn snapshot_and_run_tables_accept_rows() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "History".into(),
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
        updated_at: 2,
    };
    db.save_pair(&pair).expect("save pair");

    let snapshot = Snapshot {
        id: Uuid::new_v4().to_string(),
        pair_id: pair.id.clone(),
        captured_at: 10,
        entries: vec![FileEntry {
            relative_path: "file.txt".into(),
            size: 5,
            modified_secs: 9,
            modified_nanos: 123,
            is_dir: false,
            hash: None,
            deleted: false,
        }],
    };
    db.save_snapshot(&snapshot).expect("save snapshot");
    assert!(db.latest_snapshot(&pair.id).expect("latest").is_some());

    let report = RunReport {
        run_id: Uuid::new_v4().to_string(),
        pair_id: pair.id.clone(),
        started_at: 20,
        finished_at: Some(30),
        status: RunStatus::Completed,
        files_copied: 1,
        files_deleted: 0,
        bytes_transferred: 5,
        errors: vec![],
    };
    db.save_run(&report).expect("save run");

    let item = RunItem {
        id: Uuid::new_v4().to_string(),
        run_id: report.run_id.clone(),
        path: "file.txt".into(),
        action: "copyLeftToRight".into(),
        status: "completed".into(),
        message: None,
        bytes: Some(5),
    };
    db.insert_run_item(&item).expect("insert item");
}

#[test]
fn snapshot_loads_entries_without_modified_nanos() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "Legacy".into(),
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
        updated_at: 2,
    };
    db.save_pair(&pair).expect("save pair");

    let legacy_json = r#"[{"relativePath":"old.txt","size":3,"modifiedSecs":42,"isDir":false}]"#;
    db.conn
        .execute(
            "INSERT INTO snapshots (id, pair_id, captured_at, entries_json) VALUES (?1, ?2, ?3, ?4)",
            params![
                Uuid::new_v4().to_string(),
                pair.id,
                10_i64,
                legacy_json,
            ],
        )
        .expect("insert legacy snapshot");

    let loaded = db.latest_snapshot(&pair.id).expect("load").expect("snapshot");
    assert_eq!(loaded.entries.len(), 1);
    assert_eq!(loaded.entries[0].modified_nanos, 0);
    assert_eq!(loaded.entries[0].modified_secs, 42);
}

#[test]
fn list_runs_and_detail_round_trip() {
    let (_dir, db) = temp_db();
    let pair_a = new_pair_id();
    let pair_b = new_pair_id();
    for id in [&pair_a, &pair_b] {
        db.save_pair(&FolderPair {
            id: id.clone(),
            name: format!("Pair {id}"),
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
            updated_at: 2,
        })
        .expect("save pair");
    }

    let run_a_old = RunReport {
        run_id: Uuid::new_v4().to_string(),
        pair_id: pair_a.clone(),
        started_at: 10,
        finished_at: Some(20),
        status: RunStatus::Completed,
        files_copied: 1,
        files_deleted: 0,
        bytes_transferred: 5,
        errors: vec![],
    };
    let run_a_new = RunReport {
        run_id: Uuid::new_v4().to_string(),
        pair_id: pair_a.clone(),
        started_at: 30,
        finished_at: Some(40),
        status: RunStatus::Failed,
        files_copied: 0,
        files_deleted: 0,
        bytes_transferred: 0,
        errors: vec!["disk full".into()],
    };
    let run_b = RunReport {
        run_id: Uuid::new_v4().to_string(),
        pair_id: pair_b.clone(),
        started_at: 50,
        finished_at: Some(60),
        status: RunStatus::Completed,
        files_copied: 2,
        files_deleted: 1,
        bytes_transferred: 99,
        errors: vec![],
    };

    for report in [&run_a_old, &run_a_new, &run_b] {
        db.save_run(report).expect("save run");
    }

    let item = RunItem {
        id: Uuid::new_v4().to_string(),
        run_id: run_a_new.run_id.clone(),
        path: "notes.txt".into(),
        action: "copyLeftToRight".into(),
        status: "failed".into(),
        message: Some("disk full".into()),
        bytes: None,
    };
    db.insert_run_item(&item).expect("insert item");

    let all = db.list_runs(None).expect("list all");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].run_id, run_b.run_id);
    assert_eq!(all[1].run_id, run_a_new.run_id);
    assert_eq!(all[2].run_id, run_a_old.run_id);

    let pair_a_runs = db.list_runs(Some(&pair_a)).expect("list pair a");
    assert_eq!(pair_a_runs.len(), 2);
    assert!(pair_a_runs.iter().all(|r| r.pair_id == pair_a));

    let detail = db.get_run(&run_a_new.run_id).expect("get run").expect("run");
    assert_eq!(detail.status, RunStatus::Failed);

    let items = db.list_run_items(&run_a_new.run_id).expect("list items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].path, "notes.txt");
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

    let snapshot = Snapshot {
        id: Uuid::new_v4().to_string(),
        pair_id: pair.id.clone(),
        captured_at: 10,
        entries: vec![],
    };
    db.save_snapshot(&snapshot).expect("save snapshot");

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
fn last_synced_at_by_pair_uses_latest_completed_run() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "History lookup".into(),
        left_path: "/a".into(),
        right_path: "/b".into(),
        mode: SyncMode::Synchronize,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    db.save_pair(&pair).expect("save pair");

    for (run_id, finished_at, status) in [
        ("completed-old", Some(20), RunStatus::Completed),
        ("completed-new", Some(40), RunStatus::Completed),
        ("failed-newer", Some(60), RunStatus::Failed),
        ("cancelled-newer", Some(80), RunStatus::Cancelled),
    ] {
        db.save_run(&RunReport {
            run_id: run_id.into(),
            pair_id: pair.id.clone(),
            started_at: finished_at.unwrap_or(0) - 1,
            finished_at,
            status,
            files_copied: 0,
            files_deleted: 0,
            bytes_transferred: 0,
            errors: vec![],
        })
        .expect("save run");
    }

    let last_synced = db.last_synced_at_by_pair().expect("last synced lookup");
    assert_eq!(last_synced.get(&pair.id), Some(&40));
}

#[test]
fn release_idle_memory_drains_reader_pool_and_reopens_cleanly() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let manager = DatabaseManager::open(&dir.path().join("syncforge.db")).expect("open manager");
    assert_eq!(manager.list_pairs().expect("initial list_pairs").len(), 0);
    assert_eq!(manager.readers.lock().expect("readers lock").len(), 1);

    manager.release_idle_memory();
    assert_eq!(manager.readers.lock().expect("readers lock").len(), 0);

    assert_eq!(manager.list_pairs().expect("reopened list_pairs").len(), 0);
    assert_eq!(manager.readers.lock().expect("readers lock").len(), 1);
}

#[test]
fn database_manager_save_run_prunes_beyond_retention_cap() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let manager = DatabaseManager::open(&dir.path().join("syncforge.db")).expect("open manager");
    let pair = FolderPair {
        id: new_pair_id(),
        name: "Echo Retention".into(),
        left_path: "/a".into(),
        right_path: "/b".into(),
        mode: SyncMode::Echo,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::Left,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    manager.save_pair(&pair).expect("save pair");

    for i in 0..(RUN_RETAIN_PER_PAIR + 15) {
        let report = RunReport {
            run_id: format!("echo-run-{i:04}"),
            pair_id: pair.id.clone(),
            started_at: 1000 + i,
            finished_at: Some(1001 + i),
            status: RunStatus::Completed,
            files_copied: 1,
            files_deleted: 0,
            bytes_transferred: 10,
            errors: vec![],
        };
        DatabaseHandle::save_run(&manager, &report).expect("save run via manager");
    }

    let count: i64 = manager
        .read(|db| {
            db.conn
                .query_row("SELECT COUNT(*) FROM runs WHERE pair_id = ?1", params![pair.id], |r| {
                    r.get(0)
                })
                .map_err(Into::into)
        })
        .expect("count runs");
    assert_eq!(count, RUN_RETAIN_PER_PAIR);
}

#[test]
fn prune_excess_run_items_preserves_running_and_newest_run_and_summaries() {
    let (_dir, db) = temp_db();
    let pair = FolderPair {
        id: new_pair_id(),
        name: "Items Cap".into(),
        left_path: "/a".into(),
        right_path: "/b".into(),
        mode: SyncMode::Echo,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::Left,
        enabled: true,
        continue_on_error: true,
        watch_enabled: false,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    db.save_pair(&pair).expect("save pair");

    for (run_id, started_at, status) in [
        ("oldest", 10, RunStatus::Completed),
        ("middle", 20, RunStatus::Completed),
        ("newest", 30, RunStatus::Completed),
        ("active", 40, RunStatus::Running),
    ] {
        db.save_run(&RunReport {
            run_id: run_id.into(),
            pair_id: pair.id.clone(),
            started_at,
            finished_at: (status != RunStatus::Running).then_some(started_at + 1),
            status,
            files_copied: 3,
            files_deleted: 0,
            bytes_transferred: 30,
            errors: vec![],
        })
        .expect("save run");
        let items: Vec<RunItem> = (0..3)
            .map(|n| RunItem {
                id: format!("{run_id}-item-{n}"),
                run_id: run_id.into(),
                path: format!("f{n}.txt"),
                action: "copyLeftToRight".into(),
                status: "completed".into(),
                message: None,
                bytes: Some(10),
            })
            .collect();
        db.insert_run_items(&items).expect("insert items");
    }

    assert!(Database::prune_excess_run_items_in_tx(&db.conn, 6).expect("prune"));
    // Oldest + middle items pruned, newest + active preserved, and all 4 summary rows retained.
    assert_eq!(db.list_run_items("oldest").unwrap().len(), 0);
    assert_eq!(db.list_run_items("middle").unwrap().len(), 0);
    assert_eq!(db.list_run_items("newest").unwrap().len(), 3);
    assert_eq!(db.list_run_items("active").unwrap().len(), 3);
    assert!(db.get_run("oldest").unwrap().is_some());
    assert!(db.get_run("middle").unwrap().is_some());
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

#[test]
fn migration_v2_purges_legacy_snapshots_and_upgrades_auto_vacuum() {
    let dir = tempfile::TempDir::new().unwrap();
    let db_path = dir.path().join("legacy.db");
    {
        // Simulate a v1 database created in auto_vacuum=NONE with legacy snapshots.
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA auto_vacuum = NONE;").unwrap();
        drop(conn);
        let db = Database::open(&db_path).unwrap();
        let pair = FolderPair {
            id: "p1".into(),
            name: "Legacy".into(),
            left_path: "/a".into(),
            right_path: "/b".into(),
            mode: SyncMode::Echo,
            filters: Filters::default(),
            conflict_policy: ConflictPolicy::Left,
            enabled: true,
            continue_on_error: true,
            watch_enabled: false,
            schedule_enabled: false,
            schedule_cron: None,
            created_at: 1,
            updated_at: 1,
        };
        db.save_pair(&pair).unwrap();
        db.save_snapshot(&Snapshot {
            id: "snap-1".into(),
            pair_id: "p1".into(),
            captured_at: 1,
            entries: vec![],
        })
        .unwrap();
        // Force back to v1 and NONE to exercise upgrade path.
        db.conn
            .execute_batch("PRAGMA auto_vacuum = NONE; VACUUM; PRAGMA user_version = 1;")
            .unwrap();
    }

    let upgraded = Database::open(&db_path).unwrap();
    let snap_count: i64 =
        upgraded.conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0)).unwrap();
    let auto_vacuum: i64 = upgraded.conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap();
    let user_version: i64 =
        upgraded.conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(snap_count, 0);
    assert_eq!(auto_vacuum, 2);
    assert_eq!(user_version, 2);
}
