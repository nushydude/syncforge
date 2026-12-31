use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use chrono::{DateTime, Local, TimeZone};
use tauri::menu::{Menu, MenuBuilder, MenuItem, PredefinedMenuItem, SubmenuBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder, Wry};

use crate::models::{FolderPair, RunReport, RunStatus};
use crate::run_coordinator::run_tray_sync;
use crate::state::{AppState, TrayUpdateStatus};
use crate::update_channels::{check_updates_from_tray, UpdateChannel};
use crate::window_state::{
    reset_main_window_size, restore_main_window_geometry, MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH,
};

pub const TRAY_ID: &str = "main-tray";
pub const MAIN_WINDOW_LABEL: &str = "main";

pub fn main_window_title(development: bool) -> &'static str {
    if development {
        "SyncForge (Development)"
    } else {
        "SyncForge"
    }
}

const MENU_VERSION: &str = "tray:version";
const MENU_STATUS: &str = "tray:status";
const MENU_LAST_RUN: &str = "tray:last-run";
const MENU_SYNC_ALL: &str = "tray:sync-all";
const MENU_SYNC_PAIR_SUBMENU: &str = "tray:sync-pair-submenu";
const MENU_SYNC_PAIR_EMPTY: &str = "tray:sync-pair-empty";
const MENU_SYNC_PAIR_PREFIX: &str = "tray:sync-pair:";
const MENU_CANCEL_SYNCS: &str = "tray:cancel-syncs";
const MENU_UPDATE_STATUS: &str = "tray:update-status";
const MENU_CHECK_UPDATES: &str = "tray:check-updates";
const MENU_OPEN_UPDATE: &str = "tray:open-update";
const MENU_SHOW: &str = "tray:show";
const MENU_RESET_WINDOW: &str = "tray:reset-window";
const MENU_QUIT: &str = "tray:quit";

const MAX_DISPLAY_NAME_CHARS: usize = 28;

#[derive(Clone, Debug)]
pub struct TrayPairEntry {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub watch_enabled: bool,
    pub schedule_enabled: bool,
    pub syncing: bool,
}

#[derive(Clone, Debug)]
pub struct TrayLastRun {
    pub pair_name: String,
    pub status: RunStatus,
    pub timestamp_ms: i64,
    pub files_copied: u32,
    pub files_deleted: u32,
}

#[derive(Clone, Debug)]
pub struct TraySnapshot {
    pub version: String,
    pub development: bool,
    pub pairs: Vec<TrayPairEntry>,
    pub active_sync_names: Vec<String>,
    pub last_run: Option<TrayLastRun>,
    pub update_status: TrayUpdateStatus,
}

fn truncate_label(input: &str, max_chars: usize) -> String {
    let count = input.chars().count();
    if count <= max_chars {
        return input.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = input.chars().take(keep).collect();
    out.push('…');
    out
}

pub fn format_version_label(version: &str, development: bool) -> String {
    if development {
        format!("SyncForge v{version} (Dev)")
    } else {
        format!("SyncForge v{version}")
    }
}

pub fn format_status_label(snapshot: &TraySnapshot) -> String {
    if !snapshot.active_sync_names.is_empty() {
        return if snapshot.active_sync_names.len() == 1 {
            let name = truncate_label(&snapshot.active_sync_names[0], MAX_DISPLAY_NAME_CHARS);
            format!("Status: Syncing {name}…")
        } else {
            format!("Status: Syncing {} pairs…", snapshot.active_sync_names.len())
        };
    }

    let watching = snapshot.pairs.iter().filter(|p| p.enabled && p.watch_enabled).count();
    let scheduled = snapshot.pairs.iter().filter(|p| p.enabled && p.schedule_enabled).count();

    let mut parts = Vec::new();
    if watching > 0 {
        parts.push(format!("Watching {} pair{}", watching, if watching == 1 { "" } else { "s" }));
    }
    if scheduled > 0 {
        parts.push(format!("{scheduled} scheduled"));
    }

    if parts.is_empty() {
        "Status: Idle · Ready".to_string()
    } else {
        format!("Status: Idle · {}", parts.join(", "))
    }
}

fn run_status_label(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "Running",
        RunStatus::Completed => "Completed",
        RunStatus::CompletedWithErrors => "Completed with errors",
        RunStatus::Failed => "Failed",
        RunStatus::Cancelled => "Cancelled",
        RunStatus::Interrupted => "Interrupted",
    }
}

fn format_timestamp_with_now(timestamp_ms: i64, now: DateTime<Local>) -> Option<String> {
    let dt = Local.timestamp_millis_opt(timestamp_ms).single()?;
    if dt.date_naive() == now.date_naive() {
        Some(dt.format("%H:%M").to_string())
    } else {
        Some(dt.format("%b %e %H:%M").to_string().replace("  ", " "))
    }
}

pub fn format_last_run_label(last_run: Option<&TrayLastRun>, now: DateTime<Local>) -> String {
    let Some(run) = last_run else {
        return "Last run: No runs yet".to_string();
    };
    let name = truncate_label(&run.pair_name, 22);
    let outcome = run_status_label(run.status);
    let changes = run.files_copied.saturating_add(run.files_deleted);
    let time = format_timestamp_with_now(run.timestamp_ms, now);

    match (changes > 0, time) {
        (true, Some(t)) => format!("Last run: {name} · {outcome} ({changes} changed, {t})"),
        (true, None) => format!("Last run: {name} · {outcome} ({changes} changed)"),
        (false, Some(t)) => format!("Last run: {name} · {outcome} ({t})"),
        (false, None) => format!("Last run: {name} · {outcome}"),
    }
}

pub fn format_update_label(status: &TrayUpdateStatus) -> Option<String> {
    match status {
        TrayUpdateStatus::Unknown => None,
        TrayUpdateStatus::Checking => Some("Updates: Checking…".to_string()),
        TrayUpdateStatus::UpToDate => Some("Updates: Up to date".to_string()),
        TrayUpdateStatus::Available { version, channel } => {
            let prefix = match channel {
                UpdateChannel::Stable => "Update available",
                UpdateChannel::Preview => "Preview update available",
            };
            Some(format!("{prefix}: v{version}"))
        }
        TrayUpdateStatus::Error(_) => Some("Updates: Check failed".to_string()),
    }
}

pub fn format_tooltip(snapshot: &TraySnapshot, now: DateTime<Local>) -> String {
    let mut lines = vec![
        format_version_label(&snapshot.version, snapshot.development),
        format_status_label(snapshot),
        format_last_run_label(snapshot.last_run.as_ref(), now),
    ];
    if let TrayUpdateStatus::Available { version, .. } = &snapshot.update_status {
        lines.push(format!("Update available: v{version}"));
    }
    let full = lines.join("\n");
    #[cfg(windows)]
    {
        // Windows NOTIFYICONDATAW.szTip is capped at 128 UTF-16 code units including NUL.
        const MAX_UTF16: usize = 127;
        if full.encode_utf16().count() > MAX_UTF16 {
            let mut out = String::new();
            let mut units = 0usize;
            for ch in full.chars() {
                let len = ch.len_utf16();
                if units + len + 1 > MAX_UTF16 {
                    out.push('…');
                    break;
                }
                out.push(ch);
                units += len;
            }
            return out;
        }
    }
    full
}

fn build_snapshot(
    version: String,
    development: bool,
    pairs: Vec<FolderPair>,
    sync_in_progress: &HashSet<String>,
    latest_run: Option<RunReport>,
    update_status: TrayUpdateStatus,
) -> TraySnapshot {
    let names_by_id: HashMap<&str, &str> =
        pairs.iter().map(|p| (p.id.as_str(), p.name.as_str())).collect();

    let mut active_sync_names: Vec<String> = sync_in_progress
        .iter()
        .map(|id| names_by_id.get(id.as_str()).copied().unwrap_or("Folder pair").to_string())
        .collect();
    active_sync_names.sort();

    let last_run = latest_run.map(|report| TrayLastRun {
        pair_name: names_by_id
            .get(report.pair_id.as_str())
            .copied()
            .unwrap_or("Unknown pair")
            .to_string(),
        status: report.status,
        timestamp_ms: report.finished_at.unwrap_or(report.started_at),
        files_copied: report.files_copied,
        files_deleted: report.files_deleted,
    });

    let pair_entries = pairs
        .into_iter()
        .map(|pair| {
            let syncing = sync_in_progress.contains(&pair.id);
            TrayPairEntry {
                id: pair.id,
                name: pair.name,
                enabled: pair.enabled,
                watch_enabled: pair.watch_enabled,
                schedule_enabled: pair.schedule_enabled,
                syncing,
            }
        })
        .collect();

    TraySnapshot {
        version,
        development,
        pairs: pair_entries,
        active_sync_names,
        last_run,
        update_status,
    }
}

fn collect_snapshot(app: &AppHandle, state: &AppState) -> TraySnapshot {
    let version = app.package_info().version.to_string();
    let development = tauri::is_dev();
    let pairs = state.db.list_pairs().unwrap_or_default();
    let latest_run = state.db.latest_run().ok().flatten();
    let sync_in_progress = state.sync_in_progress.lock().map(|g| g.clone()).unwrap_or_default();
    let update_status = state.tray_update_status.lock().map(|g| g.clone()).unwrap_or_default();

    build_snapshot(version, development, pairs, &sync_in_progress, latest_run, update_status)
}

fn build_tray_menu(app: &AppHandle, snapshot: &TraySnapshot) -> tauri::Result<Menu<Wry>> {
    let now = Local::now();
    let version_item = MenuItem::with_id(
        app,
        MENU_VERSION,
        format_version_label(&snapshot.version, snapshot.development),
        false,
        None::<&str>,
    )?;
    let status_item =
        MenuItem::with_id(app, MENU_STATUS, format_status_label(snapshot), false, None::<&str>)?;
    let last_run_item = MenuItem::with_id(
        app,
        MENU_LAST_RUN,
        format_last_run_label(snapshot.last_run.as_ref(), now),
        false,
        None::<&str>,
    )?;

    let enabled_pairs: Vec<&TrayPairEntry> =
        snapshot.pairs.iter().filter(|pair| pair.enabled).collect();
    let idle_enabled_count = enabled_pairs.iter().filter(|pair| !pair.syncing).count();
    let sync_all_label = if enabled_pairs.is_empty() {
        "Sync All Enabled Pairs".to_string()
    } else {
        format!(
            "Sync All ({} pair{})",
            enabled_pairs.len(),
            if enabled_pairs.len() == 1 { "" } else { "s" }
        )
    };
    let sync_all_item = MenuItem::with_id(
        app,
        MENU_SYNC_ALL,
        sync_all_label,
        idle_enabled_count > 0,
        None::<&str>,
    )?;

    let mut pair_submenu_builder =
        SubmenuBuilder::with_id(app, MENU_SYNC_PAIR_SUBMENU, "Sync Pair");
    if enabled_pairs.is_empty() {
        let empty =
            MenuItem::with_id(app, MENU_SYNC_PAIR_EMPTY, "No enabled pairs", false, None::<&str>)?;
        pair_submenu_builder = pair_submenu_builder.item(&empty);
    } else {
        for pair in &enabled_pairs {
            let label = if pair.syncing {
                format!("{} (Syncing…)", truncate_label(&pair.name, MAX_DISPLAY_NAME_CHARS))
            } else {
                truncate_label(&pair.name, MAX_DISPLAY_NAME_CHARS)
            };
            let item = MenuItem::with_id(
                app,
                format!("{MENU_SYNC_PAIR_PREFIX}{}", pair.id),
                label,
                !pair.syncing,
                None::<&str>,
            )?;
            pair_submenu_builder = pair_submenu_builder.item(&item);
        }
    }
    let pair_submenu = pair_submenu_builder.build()?;

    let mut builder = MenuBuilder::new(app)
        .item(&version_item)
        .item(&status_item)
        .item(&last_run_item)
        .separator()
        .item(&sync_all_item)
        .item(&pair_submenu);

    if !snapshot.active_sync_names.is_empty() {
        let cancel_item =
            MenuItem::with_id(app, MENU_CANCEL_SYNCS, "Cancel Active Syncs", true, None::<&str>)?;
        builder = builder.item(&cancel_item);
    }

    builder = builder.separator();

    match &snapshot.update_status {
        TrayUpdateStatus::Available { version, channel } => {
            let prefix = match channel {
                UpdateChannel::Stable => "Update Available",
                UpdateChannel::Preview => "Preview Update Available",
            };
            let open_update = MenuItem::with_id(
                app,
                MENU_OPEN_UPDATE,
                format!("{prefix}: v{version} (Open)"),
                true,
                None::<&str>,
            )?;
            builder = builder.item(&open_update);
        }
        other => {
            if let Some(label) = format_update_label(other) {
                let status =
                    MenuItem::with_id(app, MENU_UPDATE_STATUS, label, false, None::<&str>)?;
                builder = builder.item(&status);
            }
            let checking = matches!(other, TrayUpdateStatus::Checking);
            let check_item = MenuItem::with_id(
                app,
                MENU_CHECK_UPDATES,
                if checking { "Checking for Updates…" } else { "Check for Updates" },
                !checking,
                None::<&str>,
            )?;
            builder = builder.item(&check_item);
        }
    }

    let show_item = MenuItem::with_id(app, MENU_SHOW, "Show SyncForge", true, None::<&str>)?;
    let reset_window_item =
        MenuItem::with_id(app, MENU_RESET_WINDOW, "Reset Window Size", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT, "Quit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;

    builder
        .separator()
        .item(&show_item)
        .item(&reset_window_item)
        .item(&sep)
        .item(&quit_item)
        .build()
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }
    let state = app.try_state::<Arc<AppState>>();
    let geometry =
        state.as_ref().map(|s| s.window_state.current().sanitized(None)).unwrap_or_default();
    let builder =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title(main_window_title(tauri::is_dev()))
            .inner_size(geometry.width, geometry.height)
            .min_inner_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
            .visible(false);
    if let Ok(window) = builder.build() {
        if let Some(state) = state {
            restore_main_window_geometry(&window, &state.window_state);
        }
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn handle_menu_event(app: &AppHandle, id: &str) {
    let Some(state) = app.try_state::<Arc<AppState>>() else {
        return;
    };
    let state = Arc::clone(state.inner());

    match id {
        MENU_SHOW => show_main_window(app),
        MENU_RESET_WINDOW => reset_main_window_size(app, &state.window_state),
        MENU_SYNC_ALL => {
            let app_handle = app.clone();
            std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                let Ok(pairs) = state.db.list_pairs() else {
                    return;
                };
                for pair in pairs.into_iter().filter(|p| p.enabled) {
                    run_tray_sync(app_handle.clone(), Arc::clone(&state), pair.id);
                }
            }));
        }
        MENU_CANCEL_SYNCS => {
            if let Ok(guard) = state.active_runs.lock() {
                for flag in guard.values() {
                    flag.store(true, Ordering::Relaxed);
                }
            }
            state.work_coordinator.notify_cancel();
            refresh_tray(app);
        }
        MENU_CHECK_UPDATES => {
            check_updates_from_tray(app.clone(), state);
        }
        MENU_OPEN_UPDATE => {
            if app.get_webview_window(MAIN_WINDOW_LABEL).is_some() {
                show_main_window(app);
                let _ = app.emit("tray://open-updates", ());
            } else {
                state.pending_open_updates.store(true, Ordering::Release);
                show_main_window(app);
            }
        }
        MENU_QUIT => {
            state.window_state.flush(None);
            app.exit(0);
        }
        other => {
            if let Some(pair_id) = other.strip_prefix(MENU_SYNC_PAIR_PREFIX) {
                run_tray_sync(app.clone(), state, pair_id.to_string());
            }
        }
    }
}

pub fn setup_tray(
    app: &tauri::App,
    state: &Arc<AppState>,
) -> Result<(), Box<dyn std::error::Error>> {
    let snapshot = collect_snapshot(app.handle(), state);
    let menu = build_tray_menu(app.handle(), &snapshot)?;
    let tooltip = format_tooltip(&snapshot, Local::now());

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(app.default_window_icon().ok_or("missing default window icon")?.clone())
        .menu(&menu)
        .tooltip(tooltip)
        .on_menu_event(|app, event| {
            handle_menu_event(app, event.id.as_ref());
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(())
}

/// Refreshes the system tray menu and tooltip from live application state without blocking the caller.
pub fn refresh_tray(app: &AppHandle) {
    let Some(state) = app.try_state::<Arc<AppState>>() else {
        return;
    };
    if let Ok(guard) = state.sync_in_progress.lock() {
        let mut ids: Vec<String> = guard.iter().cloned().collect();
        ids.sort();
        let _ = crate::run_coordinator::emit_event(app, "sync://active-runs", &ids);
    }
    let state = Arc::clone(state.inner());
    let app_handle = app.clone();
    let generation = state.tray_refresh_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;

    std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
        let snapshot = collect_snapshot(&app_handle, &state);
        if state.tray_refresh_gen.load(std::sync::atomic::Ordering::Acquire) != generation {
            return;
        }
        let app_for_ui = app_handle.clone();
        let state_for_ui = Arc::clone(&state);
        let _ = app_handle.run_on_main_thread(move || {
            if state_for_ui.tray_refresh_gen.load(std::sync::atomic::Ordering::Acquire)
                != generation
            {
                return;
            }
            if let Some(tray) = app_for_ui.tray_by_id(TRAY_ID) {
                if let Ok(menu) = build_tray_menu(&app_for_ui, &snapshot) {
                    let _ = tray.set_menu(Some(menu));
                }
                let tooltip = format_tooltip(&snapshot, Local::now());
                let _ = tray.set_tooltip(Some(tooltip));
            }
        });
    }));
}

#[cfg(test)]
mod tests {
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

        let today_ts = Local
            .with_ymd_and_hms(2026, 12, 8, 9, 15, 0)
            .single()
            .expect("valid")
            .timestamp_millis();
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

        let earlier_ts = Local
            .with_ymd_and_hms(2026, 12, 7, 18, 5, 0)
            .single()
            .expect("valid")
            .timestamp_millis();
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
        snap.update_status = TrayUpdateStatus::Available {
            version: "0.16.0".into(),
            channel: UpdateChannel::Stable,
        };
        let tip = format_tooltip(&snap, now);
        assert!(tip.contains("SyncForge v0.15.1"));
        assert!(tip.contains("Status: Idle · Watching 1 pair, 1 scheduled"));
        assert!(tip.contains("Last run: No runs yet"));
        assert!(tip.contains("Update available: v0.16.0"));
    }
}
