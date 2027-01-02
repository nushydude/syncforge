use super::*;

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
fn legacy_file_entry_json_defaults_modified_nanos_to_zero() {
    let legacy_json = r#"[{"relativePath":"old.txt","size":3,"modifiedSecs":42,"isDir":false}]"#;
    let entries: Vec<FileEntry> = serde_json::from_str(legacy_json).expect("deserialize");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].modified_nanos, 0);
    assert_eq!(entries[0].modified_secs, 42);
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

    assert!(Database::prune_excess_run_items(&db.conn, 6, None).expect("prune"));
    // Oldest + middle items pruned, newest + active preserved, and all 4 summary rows retained.
    assert_eq!(db.list_run_items("oldest").unwrap().len(), 0);
    assert_eq!(db.list_run_items("middle").unwrap().len(), 0);
    assert_eq!(db.list_run_items("newest").unwrap().len(), 3);
    assert_eq!(db.list_run_items("active").unwrap().len(), 3);
    assert!(db.get_run("oldest").unwrap().is_some());
    assert!(db.get_run("middle").unwrap().is_some());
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
        db.conn
            .execute(
                "INSERT INTO snapshots (id, pair_id, captured_at, entries_json) VALUES ('snap-1', 'p1', 1, '[]')",
                [],
            )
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
