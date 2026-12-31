use super::*;
#[test]
fn deadlines_run_under_continuous_unrelated_events_and_bound_active_pair() {
    let start = Instant::now();
    let mut scheduler = DebounceScheduler::new(Duration::from_millis(100));
    scheduler.max_delay = Duration::from_millis(300);
    scheduler.touch("quiet", start);
    for millis in (0..=350).step_by(10) {
        let now = start + Duration::from_millis(millis);
        scheduler.touch("busy", now);
        let ready = scheduler.take_ready(now);
        if millis == 100 {
            assert!(ready.contains(&"quiet".into()));
        }
        if millis == 300 {
            assert!(ready.contains(&"busy".into()));
        }
    }
}
#[test]
fn degraded_ready_tick_retains_one_catch_up_until_both_roots_recover() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    let key = |side, path: PathBuf| RootKey { pair_id: "pair".into(), side, path };
    let desired = HashSet::from([key("left", left.clone()), key("right", right)]);
    let mut slots = HashMap::new();
    reconcile_roots(&mut slots, &desired, |root| {
        if root.side == "right" {
            Err("offline".into())
        } else {
            Ok(((), "left-id".into()))
        }
    });
    let configured = HashSet::from(["pair".to_string()]);
    let configs = HashMap::from([("pair".to_string(), "config".to_string())]);
    let mut gate = crate::state::WatchGate::default();
    let epoch = gate.invalidate();
    assert!(gate.publish(epoch, healthy_pairs(&slots, &configs), &configured).is_empty());
    let mut debounce = DebounceScheduler::new(Duration::from_millis(1));
    let now = Instant::now();
    debounce.touch("pair", now);
    for pair in debounce.take_ready(now + Duration::from_millis(1)) {
        assert!(!gate.request_with(&pair, "config", |_| Some("left-id".into())));
    }
    // Release and capacity retry routes may ask again while degraded.
    assert!(!gate.request_with("pair", "config", |_| Some("left-id".into())));
    assert!(!gate.request_with("pair", "config", |_| Some("left-id".into())));
    reconcile_roots(&mut slots, &desired, |_| Ok(((), "right-id".into())));
    assert_eq!(gate.publish(epoch, healthy_pairs(&slots, &configs), &configured), vec!["pair"]);
    assert!(gate.publish(epoch, healthy_pairs(&slots, &configs), &configured).is_empty());
    assert!(gate.request_with("pair", "config", |path| Some(
        if path == left { "left-id" } else { "right-id" }.into()
    )));
    gate.mark_unhealthy("pair");
    assert!(gate.publish(epoch, healthy_pairs(&slots, &configs), &configured).is_empty());
    assert!(!gate.request_with("pair", "config", |_| Some("left-id".into())));
    assert!(gate.take_recheck());
    assert_eq!(gate.publish(epoch, healthy_pairs(&slots, &configs), &configured), vec!["pair"]);
    let new_epoch = gate.invalidate();
    assert!(!gate.request_with("pair", "config", |_| Some("left-id".into())));
    assert!(gate.publish(epoch, healthy_pairs(&slots, &configs), &configured).is_empty());
    assert!(!gate.request_with("pair", "config", |_| Some("left-id".into())));
    assert_eq!(gate.publish(new_epoch, healthy_pairs(&slots, &configs), &configured), vec!["pair"]);
}

#[test]
fn dispatch_detects_replaced_root_before_periodic_probe() {
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    std::fs::create_dir(&left).unwrap();
    std::fs::create_dir(&right).unwrap();
    let roots = vec![
        (left.clone(), crate::fs_identity::root_identity(&left).unwrap()),
        (right, crate::fs_identity::root_identity(&temp.path().join("right")).unwrap()),
    ];
    let mut gate = crate::state::WatchGate::default();
    let epoch = gate.invalidate();
    let configured = HashSet::from(["pair".to_string()]);
    gate.publish(
        epoch,
        HashMap::from([(
            "pair".into(),
            RegisteredWatch { config_fingerprint: "config".into(), roots },
        )]),
        &configured,
    );
    assert!(
        gate.request_with("pair", "config", |path| crate::fs_identity::root_identity(path).ok())
    );
    std::fs::rename(&left, temp.path().join("old-left")).unwrap();
    std::fs::create_dir(&left).unwrap();
    assert!(
        !gate.request_with("pair", "config", |path| crate::fs_identity::root_identity(path).ok())
    );
    assert!(gate.take_recheck());
    assert!(!gate.take_recheck());
}

#[test]
fn changed_saved_pair_cannot_use_old_registration_and_gets_one_catch_up() {
    use crate::models::{ConflictPolicy, Filters, SyncMode};
    let temp = tempfile::TempDir::new().unwrap();
    let left = temp.path().join("left");
    let right = temp.path().join("right");
    let new_right = temp.path().join("new-right");
    for path in [&left, &right, &new_right] {
        std::fs::create_dir(path).unwrap();
    }
    let original = FolderPair {
        id: "pair".into(),
        name: "test".into(),
        left_path: left.to_string_lossy().into_owned(),
        right_path: right.to_string_lossy().into_owned(),
        mode: SyncMode::Echo,
        filters: Filters::default(),
        conflict_policy: ConflictPolicy::NewerWins,
        enabled: true,
        continue_on_error: false,
        watch_enabled: true,
        schedule_enabled: false,
        schedule_cron: None,
        created_at: 1,
        updated_at: 1,
    };
    let registered = |pair: &FolderPair| RegisteredWatch {
        config_fingerprint: crate::planner::config_fingerprint(pair),
        roots: [&pair.left_path, &pair.right_path]
            .iter()
            .map(|path| {
                let path = PathBuf::from(path);
                let identity = crate::fs_identity::root_identity(&path).unwrap();
                (path, identity)
            })
            .collect(),
    };
    let configured = HashSet::from([original.id.clone()]);
    for change in 0..3 {
        let mut gate = crate::state::WatchGate::default();
        let epoch = gate.invalidate();
        gate.publish(
            epoch,
            HashMap::from([(original.id.clone(), registered(&original))]),
            &configured,
        );
        assert!(gate.request(&original));
        let mut changed = original.clone();
        match change {
            0 => changed.right_path = new_right.to_string_lossy().into_owned(),
            1 => changed.mode = SyncMode::Synchronize,
            _ => changed.filters.exclude.push("*.tmp".into()),
        }
        // The database is now newer, but the supervisor has not processed refresh.
        assert!(!gate.request(&changed));
        assert!(!gate.request(&changed));
        let refreshed = gate.invalidate();
        // An old supervisor pass cannot restore authorization.
        assert!(gate
            .publish(
                epoch,
                HashMap::from([(original.id.clone(), registered(&original))]),
                &configured
            )
            .is_empty());
        assert!(gate.take_recheck());
        assert_eq!(
            gate.publish(
                refreshed,
                HashMap::from([(changed.id.clone(), registered(&changed))]),
                &configured
            ),
            vec!["pair"]
        );
        assert!(gate.request(&changed));
        assert!(gate
            .publish(
                refreshed,
                HashMap::from([(changed.id.clone(), registered(&changed))]),
                &configured
            )
            .is_empty());
    }
}

#[test]
fn replacement_directory_forces_registration_refresh_and_catch_up() {
    let temp = tempfile::TempDir::new().unwrap();
    let root = temp.path().join("watched");
    std::fs::create_dir(&root).unwrap();
    let key = RootKey { pair_id: "pair".into(), side: "left", path: root.clone() };
    let desired = HashSet::from([key.clone()]);
    let mut slots = HashMap::new();
    reconcile_roots(&mut slots, &desired, |root| {
        Ok(((), crate::fs_identity::root_identity(&root.path).unwrap()))
    });
    std::fs::rename(&root, temp.path().join("old")).unwrap();
    std::fs::create_dir(&root).unwrap();
    invalidate_changed_roots(&mut slots, |root| {
        crate::fs_identity::root_identity(&root.path).map_err(|e| e.to_string())
    });
    assert!(slots[&key].watcher.is_none());
    assert_eq!(snapshot_health(&slots)[0].status, "degraded");
    let recovered = reconcile_roots(&mut slots, &desired, |root| {
        Ok(((), crate::fs_identity::root_identity(&root.path).unwrap()))
    });
    assert_eq!(recovered, HashSet::from(["pair".to_string()]));
    assert_eq!(snapshot_health(&slots)[0].status, "watching");
}

#[test]
fn registration_failure_is_isolated_and_recovers_without_replacing_healthy_handle() {
    let key = |id: &str| RootKey { pair_id: id.into(), side: "left", path: PathBuf::from(id) };
    let desired = HashSet::from([key("healthy"), key("broken")]);
    let mut slots = HashMap::new();
    let mut calls = HashMap::<String, usize>::new();
    let first = reconcile_roots(&mut slots, &desired, |root| {
        *calls.entry(root.pair_id.clone()).or_default() += 1;
        if root.pair_id == "broken" {
            Err("offline".into())
        } else {
            Ok((42, "healthy-id".into()))
        }
    });
    assert!(first.is_empty());
    assert_eq!(
        snapshot_health(&slots).iter().find(|s| s.pair_id == "healthy").unwrap().status,
        "watching"
    );
    assert_eq!(
        snapshot_health(&slots).iter().find(|s| s.pair_id == "broken").unwrap().status,
        "degraded"
    );
    let recovered = reconcile_roots(&mut slots, &desired, |root| {
        *calls.entry(root.pair_id.clone()).or_default() += 1;
        Ok((99, "recovered-id".into()))
    });
    assert_eq!(recovered, HashSet::from(["broken".into()]));
    assert_eq!(calls["healthy"], 1);
    assert_eq!(slots[&key("healthy")].watcher, Some(42));
    assert!(snapshot_health(&slots).iter().all(|s| s.status == "watching"));
}
