use super::*;

fn fixture() -> (tempfile::TempDir, SnifferService, ScanSnapshot) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    let service = SnifferService::open(&dir.path().join("cache")).unwrap();
    let snapshot = ScanSnapshot {
        id: "scan".into(),
        generation_id: "generation".into(),
        root: display(&root),
        root_node_id: Some("1".into()),
        status: ScanStatus::Completed,
        revision: 7,
        files_visited: "250".into(),
        folders_visited: "1".into(),
        logical_bytes: "31375".into(),
        issue_count: "0".into(),
        coverage_complete: true,
        stale: false,
        current_directory: None,
        started_at: crate::now_millis(),
        finished_at: Some(crate::now_millis()),
        error: None,
        refreshed_directory_id: None,
    };
    let db = service.db.lock().unwrap();
    db.execute("INSERT INTO scans(id,generation_id,root_display,root_native,root_node_id,status,revision,files,folders,bytes,issues,coverage,stale,started_at,last_accessed) VALUES('scan','generation',?1,?2,1,'completed',7,250,1,31375,0,1,0,?3,?3)", params![display(&root), path_bytes(&root), crate::now_millis()]).unwrap();
    db.execute("INSERT INTO nodes(id,scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files,folders,state) VALUES(1,'scan',NULL,'root',?1,?2,'/',0,'directory',31375,250,1,'complete')", params![display(&root), path_bytes(&root)]).unwrap();
    db.execute("INSERT INTO nodes(id,scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files,folders,state) VALUES(2,'scan',1,'nested',?1,?2,'/2/',1,'directory',31375,250,0,'complete')", params![display(&root.join("nested")), path_bytes(&root.join("nested"))]).unwrap();
    for index in 0..250_i64 {
        let name = if index == 42 { "100%real.txt".into() } else { format!("file-{index}.txt") };
        let path = root.join("nested").join(&name);
        db.execute("INSERT INTO nodes(scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files,folders,state,extension) VALUES('scan',2,?1,?2,?3,?4,2,'file',?5,1,0,'complete','txt')", params![name,display(&path),path_bytes(&path),format!("/2/{}/",index+3),index+1]).unwrap();
    }
    drop(db);
    service.jobs.lock().unwrap().insert(
        "scan".into(),
        JobControl {
            snapshot: snapshot.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            last_emitted: Instant::now(),
            refresh: None,
        },
    );
    (dir, service, snapshot)
}

#[test]
fn indexed_queries_include_deep_files_and_cap_pages() {
    let (_dir, service, snapshot) = fixture();
    assert_eq!(validate_name("CON").is_err(), cfg!(windows));
    assert!(validate_name("bad/").is_err());
    let request = QueryRequest {
        scan_id: snapshot.id,
        generation_id: snapshot.generation_id,
        directory_id: "1".into(),
        scope: "subtreeFiles".into(),
        limit: 500,
        ..Default::default()
    };
    let first = service.query(request.clone()).unwrap();
    assert_eq!(first.rows.len(), 200);
    assert_eq!(first.rows[0].logical_size, "250");
    assert!(first.next_cursor.is_some());
    let second =
        service.query(QueryRequest { cursor: first.next_cursor, ..request.clone() }).unwrap();
    assert_eq!(second.rows.len(), 50);
    let literal =
        service.query(QueryRequest { search: "%".into(), cursor: None, ..request }).unwrap();
    assert_eq!(literal.rows.len(), 1);
    assert_eq!(literal.rows[0].name, "100%real.txt");
}

#[test]
fn filtered_summary_matches_query_and_bounds_tiles() {
    let (_dir, service, snapshot) = fixture();
    let query = QueryRequest {
        scan_id: snapshot.id.clone(),
        generation_id: snapshot.generation_id.clone(),
        directory_id: "1".into(),
        scope: "subtreeFiles".into(),
        min_size: Some("101".into()),
        ..Default::default()
    };
    let page = service.query(query.clone()).unwrap();
    let summary = service.summary(&snapshot.id, &snapshot.generation_id, "1", Some(query)).unwrap();
    assert_eq!(summary.tiles.len(), 41);
    assert_eq!(summary.tiles.last().unwrap().kind, "other");
    let bytes: u64 =
        summary.tiles.iter().map(|tile| tile.logical_size.parse::<u64>().unwrap()).sum();
    assert_eq!(bytes.to_string(), page.matched_bytes);
    assert_eq!(summary.zero_size_count, "0");
}

#[test]
fn large_filtered_pages_and_tiles_share_aggregates_for_one_generation_revision() {
    let (_dir, service, snapshot) = fixture();
    {
        let db = service.db.lock().unwrap();
        db.execute_batch(
            "WITH RECURSIVE sequence(n) AS (
                VALUES(1) UNION ALL SELECT n + 1 FROM sequence WHERE n < 100000
            )
            INSERT INTO nodes (
                scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size
            )
            SELECT 'scan',1,'bulk-' || n,'root/bulk-' || n,X'','bulk-' || n,1,'file',n % 3
            FROM sequence;",
        )
        .unwrap();
    }
    let query = QueryRequest {
        scan_id: snapshot.id.clone(),
        generation_id: snapshot.generation_id.clone(),
        directory_id: "1".into(),
        sort_by: "name".into(),
        search: "bulk-".into(),
        limit: 100,
        ..Default::default()
    };
    let first = service.query(query.clone()).unwrap();
    let second =
        service.query(QueryRequest { cursor: first.next_cursor.clone(), ..query.clone() }).unwrap();
    let summary =
        service.summary(&snapshot.id, &snapshot.generation_id, "1", Some(query.clone())).unwrap();
    assert_eq!(first.match_count, "100000");
    assert_eq!(first.matched_bytes, "100000");
    assert_eq!(first.rows.len(), 100);
    assert_eq!(second.rows.len(), 100);
    assert_eq!(summary.zero_size_count, "33333");
    assert_eq!(summary.tiles.len(), 41);
    assert_eq!(service.aggregate_reads.load(Ordering::Relaxed), 1);

    service.update_job_quiet(&snapshot.id, |scan| scan.revision += 1);
    assert_eq!(service.query(query).unwrap().match_count, "100000");
    assert_eq!(service.aggregate_reads.load(Ordering::Relaxed), 2);
}

#[test]
fn active_scan_observes_new_rows_at_the_same_revision() {
    let (_dir, service, snapshot) = fixture();
    let query = QueryRequest {
        scan_id: snapshot.id.clone(),
        generation_id: snapshot.generation_id.clone(),
        directory_id: "1".into(),
        search: "live-entry".into(),
        ..Default::default()
    };
    assert_eq!(service.query(query.clone()).unwrap().match_count, "0");
    service.update_job_quiet(&snapshot.id, |scan| scan.status = ScanStatus::Scanning);
    service.db.lock().unwrap().execute(
        "INSERT INTO nodes (scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size)
        VALUES ('scan',1,'live-entry','root/live-entry',X'','live-entry',1,'file',3)",
        [],
    ).unwrap();
    let changed = service.query(query).unwrap();
    assert_eq!(changed.revision, snapshot.revision);
    assert_eq!(changed.match_count, "1");
    assert_eq!(service.aggregate_reads.load(Ordering::Relaxed), 2);
}

#[test]
fn category_issue_cursor_terminates_at_filtered_count() {
    let (_dir, service, _) = fixture();
    {
        let db = service.db.lock().unwrap();
        for category in ["permissionDenied", "skippedLink", "skippedLink"] {
            db.execute("INSERT INTO issues(scan_id,category,path_display,message) VALUES('scan',?1,'path','message')",[category]).unwrap();
        }
        db.execute("UPDATE scans SET issues=3 WHERE id='scan'", []).unwrap();
    }
    let page = service.issues("scan", Some("permissionDenied"), None, 1).unwrap();
    assert_eq!(page.rows.len(), 1);
    assert!(page.next_cursor.is_none());
    let missing = service.issues("scan", Some("vanished"), None, 1).unwrap();
    assert!(missing.rows.is_empty());
    assert!(missing.next_cursor.is_none());
}

#[test]
fn retention_protects_displayed_and_reviewed_scans() {
    let (_dir, service, _) = fixture();
    {
        let db = service.db.lock().unwrap();
        for index in 0..12 {
            db.execute("INSERT INTO scans(id,generation_id,root_display,root_native,status,revision,started_at,last_accessed) VALUES(?1,'generation','root',X'','completed',1,?2,?2)",params![format!("old-{index}"),crate::now_millis()-100+index]).unwrap();
        }
    }
    service.pin(Some("old-0".into())).unwrap();
    assert!(service.get(Some("old-0")).unwrap().is_some());
    let count: i64 = service
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM scans", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 8);
}

#[test]
fn aggregate_partial_children_without_claiming_empty_complete_directory() {
    let (_dir, service, _) = fixture();
    {
        let db = service.db.lock().unwrap();
        db.execute("UPDATE nodes SET state='scanning' WHERE id=2", []).unwrap();
        db.execute("INSERT INTO pending_directories VALUES('scan',2,X'',1)", []).unwrap();
    }
    service.aggregate_ancestors("scan", 2).unwrap();
    let root = service.node("scan", "generation", "1").unwrap();
    assert_eq!(root.logical_size, "31375");
    assert_eq!(root.status, "scanning");
    service.db.lock().unwrap().execute("DELETE FROM pending_directories", []).unwrap();
    service.aggregate_ancestors("scan", 2).unwrap();
    assert_eq!(service.node("scan", "generation", "1").unwrap().status, "complete");
}

#[test]
fn overlapping_writes_invalidate_scan_and_old_cursors() {
    let (_dir, service, snapshot) = fixture();
    let query = QueryRequest {
        scan_id: "scan".into(),
        generation_id: "generation".into(),
        directory_id: "2".into(),
        ..Default::default()
    };
    let first = service.query(query.clone()).unwrap();
    service.mark_writes_stale(&[PathBuf::from(snapshot.root).join("nested")]);
    assert!(service.get(Some("scan")).unwrap().unwrap().stale);
    let error = service.query(QueryRequest { cursor: first.next_cursor, ..query }).unwrap_err();
    assert_eq!(error.code, "staleCursor");
}

#[test]
fn action_rejects_replaced_identity_and_root() {
    let (dir, service, _) = fixture();
    let path = dir.path().join("root").join("target.txt");
    fs::write(&path, b"original").unwrap();
    let original = fingerprint(&path, &fs::symlink_metadata(&path).unwrap());
    service.db.lock().unwrap().execute("INSERT INTO nodes(scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,fingerprint) VALUES('scan',1,'target.txt',?1,?2,'/999/',1,'file',?3)",params![display(&path),path_bytes(&path),original]).unwrap();
    let node = service.db.lock().unwrap().last_insert_rowid().to_string();
    fs::rename(&path, path.with_extension("old")).unwrap();
    fs::write(&path, b"replaced").unwrap();
    let request = PrepareActionRequest {
        scan_id: "scan".into(),
        generation_id: "generation".into(),
        node_id: node,
        action: "rename".into(),
        new_name: Some("renamed.txt".into()),
    };
    let error = service.prepare_action(request).unwrap_err();
    assert_eq!(error.code, if cfg!(windows) { "staleTarget" } else { "unsupported" });
    let error = service
        .prepare_action(PrepareActionRequest {
            scan_id: "scan".into(),
            generation_id: "generation".into(),
            node_id: "1".into(),
            action: "rename".into(),
            new_name: Some("renamed".into()),
        })
        .unwrap_err();
    assert_eq!(error.code, "unsupported");
    assert_eq!(fs::read(&path).unwrap(), b"replaced");
}

#[cfg(windows)]
#[test]
fn identity_bound_rename_preserves_collision_and_supports_case_only() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.txt");
    let collision = dir.path().join("collision.txt");
    fs::write(&source, b"source").unwrap();
    fs::write(&collision, b"collision").unwrap();
    let expected = fingerprint(&source, &fs::symlink_metadata(&source).unwrap());
    let result = safe_rename(dir.path(), &source, &collision, &expected);
    assert!(
        result.is_err(),
        "unexpected rename success: source={:?}, destination={:?}",
        fs::read(&source),
        fs::read(&collision)
    );
    assert_eq!(fs::read(&source).unwrap(), b"source");
    assert_eq!(fs::read(&collision).unwrap(), b"collision");
    let renamed = dir.path().join("SOURCE.txt");
    safe_rename(dir.path(), &source, &renamed, &expected).unwrap();
    assert_eq!(fs::read(&renamed).unwrap(), b"source");
}

#[test]
fn invalid_names_are_not_silently_normalized() {
    for name in ["trailing ", " leading", "nul\0suffix", "dot.", "bad/name"] {
        assert!(validate_name(name).is_err(), "{name:?}");
    }
    #[cfg(windows)]
    for name in ["file:stream", "CON.txt", "bad?name"] {
        assert!(validate_name(name).is_err());
    }
}

fn staged_fixture(service: &SnifferService, old: &ScanSnapshot) -> ScanSnapshot {
    let mut snapshot = old.clone();
    snapshot.id = "replacement".into();
    snapshot.generation_id = "replacement-generation".into();
    snapshot.root = display(&PathBuf::from(&old.root).join("nested"));
    snapshot.root_node_id = Some("300".into());
    snapshot.status = ScanStatus::Scanning;
    snapshot.logical_bytes = "500".into();
    snapshot.files_visited = "1".into();
    snapshot.folders_visited = "0".into();
    {
        let db = service.db.lock().unwrap();
        db.execute("INSERT INTO nodes(id,scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files) VALUES(299,'scan',1,'sibling','sibling',X'','/299/',1,'file',10,1)",[]).unwrap();
        db.execute("UPDATE nodes SET size=size+10,files=files+1 WHERE id=1", []).unwrap();
        db.execute("INSERT INTO scans(id,generation_id,root_display,root_native,root_node_id,status,revision,started_at,last_accessed) VALUES('replacement','replacement-generation',?1,?2,300,'scanning',7,?3,?3)",params![snapshot.root,path_bytes(Path::new(&snapshot.root)),crate::now_millis()]).unwrap();
        db.execute("INSERT INTO nodes(id,scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files) VALUES(300,'replacement',NULL,'nested',?1,?2,'/',0,'directory',500,1)",params![snapshot.root,path_bytes(Path::new(&snapshot.root))]).unwrap();
        db.execute("INSERT INTO nodes(id,scan_id,parent_id,name_display,path_display,path_native,path_key,depth,kind,size,files) VALUES(301,'replacement',300,'new.txt','new.txt',X'','/301/',1,'file',500,1)",[]).unwrap();
    }
    service.jobs.lock().unwrap().insert(
        snapshot.id.clone(),
        JobControl {
            snapshot: snapshot.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
            last_emitted: Instant::now(),
            refresh: Some(("scan".into(), 2)),
        },
    );
    snapshot
}

#[test]
fn subtree_refresh_preserves_siblings_and_publishes_ancestor_totals() {
    let (_dir, service, old) = fixture();
    let staged = staged_fixture(&service, &old);
    {
        let db = service.db.lock().unwrap();
        db.execute("INSERT INTO issues(scan_id,node_id,category,path_display,message) VALUES('scan',299,'old','sibling','old issue')", []).unwrap();
        db.execute("INSERT INTO issues(scan_id,node_id,category,path_display,message) VALUES('replacement',301,'new','new.txt','new issue')", []).unwrap();
    }
    service.update_job_quiet("scan", |snapshot| snapshot.issue_count = "1".into());
    service.update_job_quiet("replacement", |snapshot| snapshot.issue_count = "10005".into());
    service.publish_refresh(&staged.id, &AtomicBool::new(false)).unwrap();
    let published = service.get(Some(&staged.id)).unwrap().unwrap();
    assert_eq!(published.root, old.root);
    assert_eq!(published.logical_bytes, "510");
    assert_eq!(published.issue_count, "10006");
    assert_eq!(published.refreshed_directory_id.as_deref(), Some("300"));
    let page = service
        .query(QueryRequest {
            scan_id: published.id.clone(),
            generation_id: published.generation_id.clone(),
            directory_id: published.root_node_id.clone().unwrap(),
            scope: "subtreeFiles".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.matched_bytes, "510");
    assert_eq!(service.node("scan", "generation", "1").unwrap().logical_size, "31385");
}

#[test]
fn cancelled_refresh_does_not_publish_replacement() {
    let (_dir, service, old) = fixture();
    let staged = staged_fixture(&service, &old);
    let error = service.publish_refresh(&staged.id, &AtomicBool::new(true)).unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert_eq!(service.get(Some(&staged.id)).unwrap().unwrap().root, staged.root);
    assert_eq!(service.node("scan", "generation", "1").unwrap().logical_size, "31385");
    assert_eq!(service.node(&staged.id, &staged.generation_id, "300").unwrap().parent_id, None);
}

#[test]
fn cancelled_batch_rolls_back_rows_and_counters() {
    let (dir, service, snapshot) = fixture();
    let path = dir.path().join("root/new.txt");
    fs::write(&path, b"new").unwrap();
    let mut batch = vec![Ok(path.clone())];
    let error = service
        .publish_batch(
            scan::BatchParent { scan_id: "scan", parent: 1, depth: 1 },
            path.parent().unwrap(),
            &mut batch,
            &AtomicBool::new(true),
            &|_| {},
        )
        .unwrap_err();
    assert_eq!(error.code, "cancelled");
    assert_eq!(service.get(Some("scan")).unwrap().unwrap().files_visited, snapshot.files_visited);
    let count: i64 = service
        .db
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM nodes WHERE path_display=?1", [display(&path)], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
    assert!(service.db.lock().unwrap().is_autocommit());
}

#[test]
fn wide_traversal_commits_exact_bounded_results_without_rescanning() {
    let (dir, service, _) = fixture();
    let root = dir.path().join("root");
    for index in 0..1100 {
        fs::write(root.join(format!("wide-{index}.txt")), b"abc").unwrap();
    }
    fs::create_dir(root.join("empty")).unwrap();
    service.db.lock().unwrap().execute("DELETE FROM nodes", []).unwrap();
    service.update_job_quiet("scan", |snapshot| {
        snapshot.status = ScanStatus::Scanning;
        snapshot.root_node_id = None;
        snapshot.files_visited = "0".into();
        snapshot.folders_visited = "0".into();
        snapshot.logical_bytes = "0".into();
    });
    let updates = Mutex::new(Vec::new());
    service
        .traverse("scan", &root, &AtomicBool::new(false), &|snapshot| {
            updates.lock().unwrap().push(snapshot.clone())
        })
        .unwrap();
    service.finish("scan", ScanStatus::Completed, None, &|snapshot| {
        updates.lock().unwrap().push(snapshot.clone())
    });
    let completed = service.get(Some("scan")).unwrap().unwrap();
    assert_eq!(completed.files_visited, "1100");
    assert_eq!(completed.folders_visited, "1");
    assert_eq!(completed.logical_bytes, "3300");
    let root_id = completed.root_node_id.unwrap();
    let summary = service.summary("scan", "generation", &root_id, None).unwrap();
    assert_eq!(summary.logical_bytes, "3300");
    assert_eq!(summary.directory.status, "complete");
    assert_eq!(summary.tiles.len(), 41);
    assert_eq!(summary.zero_size_count, "1");
    let query = QueryRequest {
        scan_id: "scan".into(),
        generation_id: "generation".into(),
        directory_id: root_id,
        scope: "subtreeFiles".into(),
        ..Default::default()
    };
    let first = service.query(query.clone()).unwrap();
    let second = service.query(QueryRequest { cursor: first.next_cursor, ..query }).unwrap();
    assert_eq!(first.rows.len(), 100);
    assert_eq!(second.rows.len(), 100);
    assert!(!second
        .rows
        .iter()
        .any(|row| first.rows.iter().any(|previous| previous.node_id == row.node_id)));
    assert!(updates.lock().unwrap().windows(2).all(|pair| pair[0].revision < pair[1].revision));
}

#[test]
fn lazy_db_stays_closed_when_idle_and_releases_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let service = SnifferService::open(&cache).unwrap();
    assert!(!service.db.is_open());

    service.mark_writes_stale(&[dir.path().to_path_buf()]);
    assert!(!service.db.is_open());

    assert!(service.get(None).unwrap().is_none());
    assert!(service.db.is_open());

    service.release_idle_memory();
    assert!(!service.db.is_open());

    let (_fixture_dir, populated, snapshot) = fixture();
    let query = QueryRequest {
        scan_id: snapshot.id,
        generation_id: snapshot.generation_id,
        directory_id: "1".into(),
        scope: "subtreeFiles".into(),
        ..Default::default()
    };
    let _ = populated.summary("scan", "generation", "1", Some(query)).unwrap();
    assert!(!populated.aggregates.lock().unwrap().is_empty());
    populated.release_idle_memory();
    assert!(populated.aggregates.lock().unwrap().is_empty());
    assert!(!populated.db.is_open());
}
