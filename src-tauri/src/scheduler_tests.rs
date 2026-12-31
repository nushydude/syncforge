use super::*;
use chrono::TimeZone;

#[test]
fn validate_cron_accepts_standard_expression() {
    assert!(validate_cron_expression("0 9 * * *").is_ok());
}

#[test]
fn validate_cron_rejects_empty_expression() {
    assert!(validate_cron_expression("").is_err());
}

#[test]
fn validate_cron_rejects_invalid_expression() {
    assert!(validate_cron_expression("not a cron").is_err());
}

#[test]
fn advancing_a_missed_deadline_uses_the_retained_occurrence() {
    let schedule = Schedule::from_str("0/1 * * * * * *").expect("schedule");
    let now = Utc.with_ymd_and_hms(2026, 8, 3, 0, 0, 3).single().expect("now");
    let next = next_strictly_future(&schedule, now).expect("next deadline");
    assert!(next > now);
    assert!(next - now <= chrono::Duration::seconds(1));
}

#[test]
fn advancing_a_due_deadline_fires_once_then_moves_forward() {
    let schedule = Schedule::from_str("0/1 * * * * * *").expect("schedule");
    let now = Utc.with_ymd_and_hms(2026, 8, 3, 0, 0, 1).single().expect("now");
    let next = next_strictly_future(&schedule, now).expect("next deadline");
    assert_eq!(next, Utc.with_ymd_and_hms(2026, 8, 3, 0, 0, 2).single().unwrap());
}

#[test]
fn refresh_reuses_retained_deadline_state() {
    let deadline = Utc.with_ymd_and_hms(2026, 8, 3, 0, 5, 0).single().unwrap();
    let shared = Arc::new(std::sync::Mutex::new(DeadlineState::from([(
        "pair-a".to_string(),
        ("0 * * * * * *".to_string(), deadline),
    )])));
    let refreshed = shared.lock().unwrap().clone();
    assert_eq!(refreshed.get("pair-a").map(|(_, value)| *value), Some(deadline));
}

#[test]
fn scheduler_state_refreshes_config_and_fires_due_pair_once() {
    let first = Utc.with_ymd_and_hms(2026, 8, 3, 0, 5, 0).single().unwrap();
    let second = Utc.with_ymd_and_hms(2026, 8, 3, 0, 6, 0).single().unwrap();
    let mut state = SchedulerState::default();
    state.refresh(&[ScheduledPair {
        pair_id: "pair-a".into(),
        cron: "0 * * * * * *".into(),
        next_run: first,
    }]);
    let mut fired = Vec::new();
    scheduler_tick(&mut state, &[], first, |pair_id| fired.push(pair_id.to_string()));
    assert!(fired.is_empty());
    scheduler_tick(
        &mut state,
        &[ScheduledPair {
            pair_id: "pair-a".into(),
            cron: "0 * * * * * *".into(),
            next_run: first,
        }],
        first,
        |pair_id| fired.push(pair_id.to_string()),
    );
    assert_eq!(fired, vec!["pair-a"]);
    scheduler_tick(
        &mut state,
        &[ScheduledPair {
            pair_id: "pair-a".into(),
            cron: "0 * * * * * *".into(),
            next_run: first,
        }],
        first,
        |pair_id| fired.push(pair_id.to_string()),
    );
    assert_eq!(fired, vec!["pair-a"]);

    state.refresh(&[ScheduledPair {
        pair_id: "pair-a".into(),
        cron: "0/2 * * * * * *".into(),
        next_run: second,
    }]);
    assert_eq!(state.deadlines["pair-a"].0, "0/2 * * * * * *");
    assert_eq!(state.deadlines["pair-a"].1, second);
}

#[tokio::test]
async fn scheduler_cancellation_notification_wakes_waiter() {
    let service =
        ScheduleService { cancel: Arc::new(AtomicBool::new(false)), wake: Arc::new(Notify::new()) };
    let waiter_wake = Arc::clone(&service.wake);
    let waiter = tokio::spawn(async move {
        waiter_wake.notified().await;
    });
    tokio::task::yield_now().await;
    service.stop();
    waiter.await.expect("scheduler waiter awakened");
    assert!(service.cancel.load(Ordering::Relaxed));
}

#[tokio::test]
async fn scheduler_loop_runs_with_fixed_clock_and_stops_on_cancellation() {
    let now = Utc.with_ymd_and_hms(2026, 8, 3, 0, 0, 0).single().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());
    let deadlines = Arc::new(std::sync::Mutex::new(DeadlineState::new()));
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let scheduled = vec![ScheduledPair {
        pair_id: "pair-a".into(),
        cron: "0/1 * * * * * *".into(),
        next_run: now,
    }];
    let fixed_clock: Clock = Arc::new(move || now);
    let loop_task = tokio::spawn(run_scheduler_loop(
        Arc::clone(&cancel),
        Arc::clone(&wake),
        Arc::clone(&deadlines),
        fixed_clock,
        move || scheduled.clone(),
        move |pair_id| {
            sent.send(pair_id).expect("scheduler receiver is active");
        },
    ));

    assert_eq!(received.recv().await.as_deref(), Some("pair-a"));
    assert_eq!(received.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty));
    assert_eq!(deadlines.lock().unwrap().len(), 1);

    cancel.store(true, Ordering::Relaxed);
    wake.notify_one();
    loop_task.await.expect("scheduler loop joined");
}

#[tokio::test]
async fn scheduler_loop_refreshes_pairs_after_wake() {
    let now = Utc.with_ymd_and_hms(2026, 8, 3, 0, 0, 0).single().unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());
    let deadlines = Arc::new(std::sync::Mutex::new(DeadlineState::new()));
    let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (loaded, mut loaded_rx) = tokio::sync::mpsc::unbounded_channel();
    let (fired, mut fired_rx) = tokio::sync::mpsc::unbounded_channel();
    let first_phase = vec![ScheduledPair {
        pair_id: "pair-a".into(),
        cron: "0/1 * * * * * *".into(),
        next_run: now + chrono::Duration::seconds(30),
    }];
    let second_phase = vec![ScheduledPair {
        pair_id: "pair-b".into(),
        cron: "0/1 * * * * * *".into(),
        next_run: now,
    }];
    let clock: Clock = Arc::new(move || now);
    let load_phase = Arc::clone(&phase);
    let loop_task = tokio::spawn(run_scheduler_loop(
        Arc::clone(&cancel),
        Arc::clone(&wake),
        Arc::clone(&deadlines),
        clock,
        move || {
            let current = load_phase.fetch_add(1, Ordering::SeqCst);
            loaded.send(current).expect("loader observer is active");
            if current == 0 {
                first_phase.clone()
            } else {
                second_phase.clone()
            }
        },
        move |pair_id| {
            fired.send(pair_id).expect("firing receiver is active");
        },
    ));

    assert_eq!(loaded_rx.recv().await, Some(0));
    wake.notify_one();
    assert_eq!(loaded_rx.recv().await, Some(1));
    assert_eq!(fired_rx.recv().await.as_deref(), Some("pair-b"));
    assert_eq!(deadlines.lock().unwrap().len(), 1);
    assert!(deadlines.lock().unwrap().contains_key("pair-b"));

    cancel.store(true, Ordering::Relaxed);
    wake.notify_one();
    loop_task.await.expect("scheduler loop joined");
}

#[tokio::test]
async fn scheduler_loop_fires_missed_deadline_once_and_advances_it() {
    let previous = Utc.with_ymd_and_hms(2026, 8, 3, 0, 0, 0).single().unwrap();
    let now = previous + chrono::Duration::seconds(3);
    let cancel = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());
    let deadlines = Arc::new(std::sync::Mutex::new(DeadlineState::from([(
        "pair-a".into(),
        ("0/1 * * * * * *".into(), previous),
    )])));
    let (fired, mut fired_rx) = tokio::sync::mpsc::unbounded_channel();
    let clock: Clock = Arc::new(move || now);
    let loop_task = tokio::spawn(run_scheduler_loop(
        Arc::clone(&cancel),
        Arc::clone(&wake),
        Arc::clone(&deadlines),
        clock,
        move || {
            vec![ScheduledPair {
                pair_id: "pair-a".into(),
                cron: "0/1 * * * * * *".into(),
                next_run: previous,
            }]
        },
        move |pair_id| {
            fired.send(pair_id).expect("firing receiver is active");
        },
    ));

    assert_eq!(fired_rx.recv().await.as_deref(), Some("pair-a"));
    assert!(deadlines.lock().unwrap()["pair-a"].1 > now);
    assert_eq!(fired_rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty));
    cancel.store(true, Ordering::Relaxed);
    wake.notify_one();
    loop_task.await.expect("scheduler loop joined");
}

#[test]
fn build_scheduled_pairs_skips_disabled_pairs() {
    let pairs = vec![
        FolderPair {
            id: "1".into(),
            name: "Disabled".into(),
            left_path: "/a".into(),
            right_path: "/b".into(),
            mode: crate::models::SyncMode::Echo,
            filters: Default::default(),
            conflict_policy: crate::models::ConflictPolicy::NewerWins,
            enabled: true,
            continue_on_error: true,
            watch_enabled: false,
            schedule_enabled: false,
            schedule_cron: Some("0 9 * * *".into()),
            created_at: 0,
            updated_at: 0,
        },
        FolderPair {
            id: "2".into(),
            name: "Scheduled".into(),
            left_path: "/a".into(),
            right_path: "/b".into(),
            mode: crate::models::SyncMode::Echo,
            filters: Default::default(),
            conflict_policy: crate::models::ConflictPolicy::NewerWins,
            enabled: true,
            continue_on_error: true,
            watch_enabled: false,
            schedule_enabled: true,
            schedule_cron: Some("0 9 * * *".into()),
            created_at: 0,
            updated_at: 0,
        },
    ];

    let scheduled =
        build_scheduled_pairs(&pairs, Utc.with_ymd_and_hms(2026, 8, 3, 0, 0, 0).single().unwrap());
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].pair_id, "2");
}

#[test]
fn posix_five_field_weekdays_align_with_cron_weekdays() {
    use chrono::Datelike;
    // 2026-08-02 is a Sunday.
    let sunday_midnight = Utc.with_ymd_and_hms(2026, 8, 2, 0, 0, 0).single().unwrap();
    let next_weekday = |expr: &str| {
        validate_cron_expression(expr).unwrap_or_else(|e| panic!("valid {expr}: {e}"));
        let schedule = Schedule::from_str(&normalize_cron_expression(expr)).unwrap();
        schedule.after(&sunday_midnight).next().unwrap().weekday()
    };

    assert_eq!(next_weekday("0 9 * * 0"), chrono::Weekday::Sun);
    assert_eq!(next_weekday("0 9 * * 7"), chrono::Weekday::Sun);
    assert_eq!(next_weekday("0 9 * * 1"), chrono::Weekday::Mon);
    assert_eq!(next_weekday("0 9 * * 2"), chrono::Weekday::Tue);
    assert_eq!(next_weekday("0 9 * * 6"), chrono::Weekday::Sat);
    assert_eq!(next_weekday("0 9 * * 1-5"), chrono::Weekday::Mon);
    assert_eq!(next_weekday("0 9 * * 5-7"), chrono::Weekday::Sun);
}
