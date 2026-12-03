mod commands;
mod diff;
mod duplicates;
mod engine;
mod hashing;
mod history_export;
mod models;
mod notifications;
mod path_normalization;
mod persistence;
mod profile_ownership;
mod progress;
mod run_coordinator;
mod scanner;
mod scheduler;
mod sniffer;
mod state;
mod update_channels;
mod watcher;

#[cfg(test)]
mod perf_harness;

use std::sync::Arc;

use scheduler::refresh_schedule_service;
use state::AppState;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, Window, WindowEvent,
};
use watcher::refresh_watch_service;

/// When the user minimizes the window, hide it and leave the app in the tray.
fn minimize_to_tray(window: &Window) {
    if window.is_minimized().unwrap_or(false) {
        let _ = window.hide();
        let _ = window.unminimize();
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
        builder = builder.plugin(tauri_plugin_autostart::Builder::new().build());
    }

    let result = builder
        .setup(move |app| {
            let data_dir = app.state::<profile_ownership::AdmittedProfile>().0.clone();
            let app_state = Arc::new(
                AppState::new(data_dir).map_err(|e| -> Box<dyn std::error::Error> { e.into() })?,
            );
            app.manage(app_state.clone());

            let show_i = MenuItem::with_id(app, "show", "Show SyncForge", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&show_i, &quit_i])?;

            let _tray = TrayIconBuilder::with_id("main-tray")
                .icon(app.default_window_icon().ok_or("missing default window icon")?.clone())
                .menu(&tray_menu)
                .tooltip("SyncForge")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    }
                })
                .build(app)?;

            let _ = refresh_watch_service(app.handle(), &app_state);
            refresh_schedule_service(app.handle(), &app_state)?;

            #[cfg(desktop)]
            if !development {
                use tauri_plugin_autostart::ManagerExt;
                let _ = app.handle().autolaunch().enable();
            }

            Ok(())
        })
        .on_window_event(|window, event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                let _ = window.hide();
                api.prevent_close();
            }
            WindowEvent::Focused(false) | WindowEvent::Resized(_) => {
                // Defer so `is_minimized()` is updated (Tao has no dedicated minimize event).
                let window = window.clone();
                let window_for_tray = window.clone();
                let _ = window.run_on_main_thread(move || {
                    minimize_to_tray(&window_for_tray);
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
            update_channels::check_update_channel,
        ])
        .run(context);
    if let Err(error) = result {
        if let Some(failure) = admission_failure.lock().expect("admission failure lock").take() {
            profile_ownership::report_failure(&failure, development);
            if matches!(failure, profile_ownership::AdmissionFailure::Io { .. }) {
                std::process::exit(1);
            }
        } else {
            panic!("error while running tauri application: {error}");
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
        let installed = config.clone();
        configure_profile(&mut config, false);
        assert_eq!(config, installed);

        configure_profile(&mut config, true);
        assert_eq!(config.identifier, "com.syncforge.dev");
        assert_eq!(config.app.windows[0].label, installed.app.windows[0].label);
        assert_eq!(config.app.windows[0].title, "SyncForge (Development)");
    }
}
