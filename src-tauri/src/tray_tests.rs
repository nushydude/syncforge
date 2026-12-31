use super::*;

fn sample_snapshot() -> TraySnapshot {
    TraySnapshot {
        version: "0.15.1".into(),
        development: false,
        pairs: vec![
            TrayPairEntry {
                id: "p1".into(),
                name: "Documents".into(),
                enabled: true,
                watch_enabled: true,
                schedule_enabled: false,
                syncing: false,
            },
            TrayPairEntry {
                id: "p2".into(),
                name: "Photos".into(),
                enabled: true,
                watch_enabled: false,
                schedule_enabled: true,
                syncing: false,
            },
        ],
        active_sync_names: vec![],
        last_run: None,
        update_status: TrayUpdateStatus::Unknown,
    }
}

#[test]
fn formats_version_for_release_and_dev() {
    assert_eq!(format_version_label("0.15.1", false), "SyncForge v0.15.1");
    assert_eq!(format_version_label("0.15.1", true), "SyncForge v0.15.1 (Dev)");
}

#[test]
fn formats_idle_watching_scheduled_and_syncing_statuses() {
    let mut snap = sample_snapshot();
    assert_eq!(format_status_label(&snap), "Status: Idle · Watching 1 pair, 1 scheduled");

    snap.pairs.clear();
    assert_eq!(format_status_label(&snap), "Status: Idle · Ready");

    snap.active_sync_names = vec!["Documents".into()];
    assert_eq!(format_status_label(&snap), "Status: Syncing Documents…");

    snap.active_sync_names = vec!["Documents".into(), "Photos".into()];
    assert_eq!(format_status_label(&snap), "Status: Syncing 2 pairs…");
}

#[test]
fn formats_last_run_with_and_without_changes() {
    let now = Local.with_ymd_and_hms(2026, 12, 8, 10, 30, 0).single().expect("valid");
    assert_eq!(format_last_run_label(None, now), "Last run: No runs yet");

    let today_ts =
        Local.with_ymd_and_hms(2026, 12, 8, 9, 15, 0).single().expect("valid").timestamp_millis();
    let run = TrayLastRun {
        pair_name: "Documents".into(),
        status: RunStatus::Completed,
        timestamp_ms: today_ts,
        files_copied: 2,
        files_deleted: 1,
    };
    assert_eq!(
        format_last_run_label(Some(&run), now),
        "Last run: Documents · Completed (3 changed, 09:15)"
    );

    let earlier_ts =
        Local.with_ymd_and_hms(2026, 12, 7, 18, 5, 0).single().expect("valid").timestamp_millis();
    let quiet_run = TrayLastRun {
        pair_name: "Backup".into(),
        status: RunStatus::Failed,
        timestamp_ms: earlier_ts,
        files_copied: 0,
        files_deleted: 0,
    };
    assert_eq!(
        format_last_run_label(Some(&quiet_run), now),
        "Last run: Backup · Failed (Dec 7 18:05)"
    );
}

#[test]
fn formats_update_labels_and_tooltip() {
    assert_eq!(format_update_label(&TrayUpdateStatus::Unknown), None);
    assert_eq!(
        format_update_label(&TrayUpdateStatus::Checking).as_deref(),
        Some("Updates: Checking…")
    );
    assert_eq!(
        format_update_label(&TrayUpdateStatus::UpToDate).as_deref(),
        Some("Updates: Up to date")
    );
    assert_eq!(
        format_update_label(&TrayUpdateStatus::Available {
            version: "0.16.0".into(),
            channel: UpdateChannel::Stable,
        })
        .as_deref(),
        Some("Update available: v0.16.0")
    );
    assert_eq!(
        format_update_label(&TrayUpdateStatus::Available {
            version: "0.16.0-beta.1".into(),
            channel: UpdateChannel::Preview,
        })
        .as_deref(),
        Some("Preview update available: v0.16.0-beta.1")
    );

    let now = Local.with_ymd_and_hms(2026, 12, 8, 10, 30, 0).single().expect("valid");
    let mut snap = sample_snapshot();
    snap.update_status =
        TrayUpdateStatus::Available { version: "0.16.0".into(), channel: UpdateChannel::Stable };
    let tip = format_tooltip(&snap, now);
    assert!(tip.contains("SyncForge v0.15.1"));
    assert!(tip.contains("Status: Idle · Watching 1 pair, 1 scheduled"));
    assert!(tip.contains("Last run: No runs yet"));
    assert!(tip.contains("Update available: v0.16.0"));
}
