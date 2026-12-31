mod commands;
mod diff;
mod duplicates;
mod engine;
mod fs_identity;
mod hashing;
mod history_export;
mod models;
mod notifications;
mod path_normalization;
mod persistence;
mod planner;
mod profile_ownership;
mod progress;
mod run_coordinator;
mod scanner;
mod scheduler;
mod sniffer;
mod state;
mod tray;
mod update_channels;
mod watcher;
mod window_state;

#[cfg(test)]
mod perf_harness;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use scheduler::refresh_schedule_service;
use state::AppState;
use tauri::{Manager, RunEvent, Window, WindowEvent};
use tray::setup_tray;
use watcher::refresh_watch_service;
use window_state::capture_window_resize;

const TRAY_ARG: &str = "--tray";

pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn started_in_tray_from<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().skip(1).any(|arg| arg.as_ref() == TRAY_ARG)
}

fn started_in_tray() -> bool {
    started_in_tray_from(std::env::args_os().map(|arg| arg.to_string_lossy().into_owned()))
}

#[tauri::command]
fn set_ui_keep_alive(active: bool, state: tauri::State<'_, Arc<AppState>>) {
    state.ui_keep_alive.store(active, Ordering::Release);
}

#[tauri::command]
fn take_pending_open_updates(state: tauri::State<'_, Arc<AppState>>) -> bool {
    state.pending_open_updates.swap(false, Ordering::AcqRel)
}

/// When the user minimizes the window, close (or hide when queued) and leave the app in the tray.
/// Returns true if the window was minimized and hidden or closed.
fn minimize_to_tray(window: &Window) -> bool {
    if window.is_minimized().unwrap_or(false) {
        let keep_alive = window
            .try_state::<Arc<AppState>>()
            .is_some_and(|state| state.ui_keep_alive.load(Ordering::Acquire));
        if keep_alive {
            let _ = window.hide();
            let _ = window.unminimize();
        } else {
            let _ = window.close();
        }
        true
    } else {
        false
    }
}

fn configure_profile(config: &mut tauri::Config, development: bool) {
    if development {
        // The identifier selects both app data and the default Windows WebView profile.
        config.identifier = "com.syncforge.dev".into();
        for window in &mut config.app.windows {
            window.title.push_str(" (Development)");
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let development = tauri::is_dev();
    let mut context = tauri::generate_context!();
    configure_profile(context.config_mut(), development);

    let admission_failure = Arc::new(std::sync::Mutex::new(None));
    let mut builder = tauri::Builder::default()
        .plugin(profile_ownership::plugin(admission_failure.clone()))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build());
    if !development {
        builder = builder.plugin(tauri_plugin_autostart::Builder::new().arg(TRAY_ARG).build());
    }

    let built = builder
        .setup(move |app| {
            let data_dir = app.state::<profile_ownership::AdmittedProfile>().0.clone();
            let app_state = Arc::new(
                AppState::new(data_dir).map_err(|e| -> Box<dyn std::error::Error> { e.into() })?,
            );
            app.manage(app_state.clone());

            setup_tray(app, &app_state)?;

            let _ = refresh_watch_service(app.handle(), &app_state);
            refresh_schedule_service(app.handle(), &app_state)?;

            #[cfg(desktop)]
            if !development {
                use tauri_plugin_autostart::ManagerExt;
                let _ = app.handle().autolaunch().enable();
                update_channels::start_background_update_checker(
                    app.handle().clone(),
                    Arc::clone(&app_state),
                );
            }

            if !started_in_tray() {
                tray::show_main_window(app.handle());
            }

            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                let keep_alive = if let Some(state) = window.try_state::<Arc<AppState>>() {
                    state.window_state.flush(None);
                    state.ui_keep_alive.load(Ordering::Acquire)
                } else {
                    false
                };
                if keep_alive {
                    let _ = window.hide();
                    api.prevent_close();
                }
            }
            WindowEvent::Destroyed if window.label() == tray::MAIN_WINDOW_LABEL => {
                if let Some(state) = window.try_state::<Arc<AppState>>() {
                    state.ui_keep_alive.store(false, Ordering::Release);
                    state.release_idle_memory(true);
                }
            }
            WindowEvent::Focused(false) => {
                // Defer so `is_minimized()` is updated (Tao has no dedicated minimize event).
                let window = window.clone();
                let window_for_tray = window.clone();
                let _ = window.run_on_main_thread(move || {
                    let _ = minimize_to_tray(&window_for_tray);
                });
            }
            WindowEvent::Resized(_) => {
                // Defer so `is_minimized()` is updated before we either hide to tray or persist size.
                let window = window.clone();
                let window_for_tray = window.clone();
                let _ = window.run_on_main_thread(move || {
                    if !minimize_to_tray(&window_for_tray) {
                        if let Some(state) = window_for_tray.try_state::<Arc<AppState>>() {
                            capture_window_resize(&window_for_tray, &state.window_state);
                        }
                    }
                });
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            commands::dialog::pick_folder,
            commands::dialog::path_exists,
            commands::dialog::paths_equal,
            commands::duplicates::start_duplicate_scan,
            commands::duplicates::get_duplicate_scan,
            commands::duplicates::duplicate_groups_page,
            commands::duplicates::duplicate_members_page,
            commands::duplicates::resume_duplicate_scan,
            commands::duplicates::cancel_duplicate_scan,
            commands::duplicates::reveal_duplicate,
            commands::duplicates::recycle_duplicate,
            commands::pairs::list_pairs,
            commands::pairs::get_last_synced_at_by_pair,
            commands::pairs::save_pair,
            commands::pairs::delete_pair,
            commands::preview::preview_pair,
            commands::preview::cancel_preview,
            commands::preview::get_preview_actions,
            commands::preview::get_preview_conflicts,
            commands::run::run_pair,
            commands::run::cancel_run,
            commands::run::get_active_sync_runs,
            commands::history::get_history,
            watcher::get_watch_health,
            commands::history::get_run_detail,
            commands::history::export_history_run,
            commands::schedule::set_schedule,
            commands::sniffer::start_sniffer_scan,
            commands::sniffer::get_sniffer_scan,
            commands::sniffer::pin_sniffer_scan,
            commands::sniffer::cancel_sniffer_scan,
            commands::sniffer::query_sniffer_entries,
            commands::sniffer::get_sniffer_summary,
            commands::sniffer::get_sniffer_node,
            commands::sniffer::query_sniffer_issues,
            commands::sniffer::refresh_sniffer_subtree,
            commands::sniffer::prepare_sniffer_action,
            commands::sniffer::execute_sniffer_action,
            commands::sniffer::show_sniffer_item_properties,
            commands::sniffer::open_sniffer_item,
            update_channels::check_update_channel,
            update_channels::set_update_channel,
            update_channels::get_tray_update_status,
            set_ui_keep_alive,
            take_pending_open_updates,
        ])
        .build(context);
    match built {
        Ok(app) => {
            app.run(|_app_handle, event| {
                if let RunEvent::ExitRequested { api, code, .. } = event {
                    if code.is_none() {
                        api.prevent_exit();
                    }
                }
            });
        }
        Err(error) => {
            if let Some(failure) = admission_failure.lock().expect("admission failure lock").take()
            {
                profile_ownership::report_failure(&failure, development);
                if matches!(failure, profile_ownership::AdmissionFailure::Io { .. }) {
                    std::process::exit(1);
                }
            } else {
                panic!("error while running tauri application: {error}");
            }
        }
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn development_uses_a_separate_profile_and_visible_title() {
        let mut config: tauri::Config =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(config.identifier, "com.syncforge.app");
        assert!(config.app.windows.is_empty());
        let installed = config.clone();
        configure_profile(&mut config, false);
        assert_eq!(config, installed);

        configure_profile(&mut config, true);
        assert_eq!(config.identifier, "com.syncforge.dev");
        assert_eq!(tray::main_window_title(false), "SyncForge");
        assert_eq!(tray::main_window_title(true), "SyncForge (Development)");
    }

    #[test]
    fn tray_launch_argument_selects_headless_startup() {
        assert!(!started_in_tray_from(["SyncForge.exe"]));
        assert!(started_in_tray_from(["SyncForge.exe", "--tray"]));
    }
}
