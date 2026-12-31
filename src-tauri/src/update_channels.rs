use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use semver::Version;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, ResourceId, State, Webview};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::UpdaterExt;
use url::Url;

use crate::state::{AppState, TrayUpdateStatus};
use crate::tray::refresh_tray;

const PREVIEW_UPDATE_ENDPOINT: &str =
    "https://github.com/nushydude/syncforge/releases/download/app-preview-channel/latest.json";
const UPDATE_CHANNEL_FILENAME: &str = "update-channel.json";
const BACKGROUND_INITIAL_DELAY: Duration = Duration::from_secs(30);
const BACKGROUND_CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    Stable,
    Preview,
}

pub fn load_update_channel(data_dir: &Path) -> UpdateChannel {
    let path = data_dir.join(UPDATE_CHANNEL_FILENAME);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<UpdateChannel>(&raw).ok())
        .unwrap_or(UpdateChannel::Stable)
}

fn save_update_channel(data_dir: &Path, channel: UpdateChannel) {
    if std::fs::create_dir_all(data_dir).is_err() {
        return;
    }
    let Ok(payload) = serde_json::to_string(&channel) else {
        return;
    };
    let path = data_dir.join(UPDATE_CHANNEL_FILENAME);
    let tmp = path.with_file_name(format!(".update-channel-{}.tmp", uuid::Uuid::new_v4()));
    if std::fs::write(&tmp, &payload).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::write(&path, payload);
        }
    } else {
        let _ = std::fs::write(&path, payload);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayUpdateEvent {
    pub status: &'static str,
    pub channel: UpdateChannel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelUpdateMetadata {
    rid: ResourceId,
    current_version: String,
    version: String,
    date: Option<String>,
    body: Option<String>,
    raw_json: serde_json::Value,
}

fn select_newest_update<T>(
    current_version: &str,
    candidates: impl IntoIterator<Item = (String, T)>,
) -> Result<Option<T>, String> {
    let current_version = Version::parse(current_version)
        .map_err(|error| format!("Invalid current updater version: {error}"))?;
    let mut newest: Option<(Version, T)> = None;

    for (version, candidate) in candidates {
        let version = Version::parse(&version)
            .map_err(|error| format!("Invalid updater version '{version}': {error}"))?;
        if version.cmp_precedence(&current_version) != std::cmp::Ordering::Greater {
            continue;
        }

        let is_newer = newest.as_ref().is_none_or(|(newest_version, _)| {
            version.cmp_precedence(newest_version) == std::cmp::Ordering::Greater
        });
        if is_newer {
            newest = Some((version, candidate));
        }
    }

    Ok(newest.map(|(_, candidate)| candidate))
}

fn combine_preview_candidates<T>(
    current_version: &str,
    stable: Result<Option<(String, T)>, String>,
    preview: Result<Option<(String, T)>, String>,
) -> Result<Option<T>, String> {
    let (stable, stable_error) = match stable {
        Ok(update) => (update, None),
        Err(error) => (None, Some(format!("stable feed: {error}"))),
    };
    let (preview, preview_error) = match preview {
        Ok(update) => (update, None),
        Err(error) => (None, Some(format!("preview feed: {error}"))),
    };

    let errors = [stable_error, preview_error].into_iter().flatten().collect::<Vec<_>>();
    let candidates = [stable, preview].into_iter().flatten();

    if errors.len() == 2 {
        return Err(format!("Failed to check stable and preview feeds: {}", errors.join("; ")));
    }

    select_newest_update(current_version, candidates)
}

async fn check_preview_feeds<T>(
    current_version: &str,
    stable: impl std::future::Future<Output = Result<Option<(String, T)>, String>>,
    preview: impl std::future::Future<Output = Result<Option<(String, T)>, String>>,
) -> Result<Option<T>, String> {
    let (stable, preview) = tokio::join!(stable, preview);
    combine_preview_candidates(current_version, stable, preview)
}

async fn check_update_for_app(
    app: &AppHandle,
    channel: UpdateChannel,
) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let current_version = app.package_info().version.to_string();
    match channel {
        UpdateChannel::Stable => {
            let updater = app
                .updater_builder()
                .build()
                .map_err(|error| format!("Failed to create updater: {error}"))?;
            updater.check().await.map_err(|error| format!("Failed to check for updates: {error}"))
        }
        UpdateChannel::Preview => {
            let preview_endpoint = Url::parse(PREVIEW_UPDATE_ENDPOINT)
                .map_err(|error| format!("Invalid preview update endpoint: {error}"))?;

            let stable_check = async {
                match app.updater_builder().build() {
                    Ok(updater) => updater
                        .check()
                        .await
                        .map(|update| update.map(|update| (update.version.clone(), update)))
                        .map_err(|error| format!("{error}")),
                    Err(error) => Err(format!("{error}")),
                }
            };
            let preview_check = async {
                match app
                    .updater_builder()
                    .endpoints(vec![preview_endpoint])
                    .map_err(|error| format!("{error}"))
                    .and_then(|builder| builder.build().map_err(|error| format!("{error}")))
                {
                    Ok(updater) => updater
                        .check()
                        .await
                        .map(|update| update.map(|update| (update.version.clone(), update)))
                        .map_err(|error| format!("{error}")),
                    Err(error) => Err(error),
                }
            };

            check_preview_feeds(&current_version, stable_check, preview_check).await
        }
    }
}

fn set_tray_update_status(app: &AppHandle, state: &AppState, status: TrayUpdateStatus) {
    if let Ok(mut guard) = state.tray_update_status.lock() {
        *guard = status;
    }
    refresh_tray(app);
}

#[tauri::command]
pub fn set_update_channel(channel: UpdateChannel, app: AppHandle, state: State<'_, Arc<AppState>>) {
    let changed = state
        .update_channel
        .lock()
        .map(|mut current| {
            if *current != channel {
                *current = channel;
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if changed {
        state.update_check_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        save_update_channel(&state.data_dir, channel);
        set_tray_update_status(&app, &state, TrayUpdateStatus::Unknown);
    }
}

#[tauri::command]
pub fn get_tray_update_status(state: State<'_, Arc<AppState>>) -> Option<TrayUpdateEvent> {
    let channel = state.update_channel.lock().map(|g| *g).unwrap_or(UpdateChannel::Stable);
    let status = state.tray_update_status.lock().map(|g| g.clone()).unwrap_or_default();
    match status {
        TrayUpdateStatus::Available { version, channel: available_channel } => {
            Some(TrayUpdateEvent {
                status: "available",
                channel: available_channel,
                version: Some(version),
                body: None,
                error: None,
            })
        }
        TrayUpdateStatus::UpToDate => Some(TrayUpdateEvent {
            status: "upToDate",
            channel,
            version: None,
            body: None,
            error: None,
        }),
        TrayUpdateStatus::Unknown | TrayUpdateStatus::Checking | TrayUpdateStatus::Error(_) => None,
    }
}

#[tauri::command]
pub async fn check_update_channel(
    webview: Webview,
    channel: UpdateChannel,
    state: State<'_, Arc<AppState>>,
) -> Result<Option<ChannelUpdateMetadata>, String> {
    let changed = state
        .update_channel
        .lock()
        .map(|mut current| {
            if *current != channel {
                *current = channel;
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if changed {
        save_update_channel(&state.data_dir, channel);
    }
    let check_gen = state.update_check_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    let app = webview.app_handle().clone();
    set_tray_update_status(&app, &state, TrayUpdateStatus::Checking);

    match check_update_for_app(&app, channel).await {
        Ok(Some(update)) => {
            if state.update_check_gen.load(std::sync::atomic::Ordering::Acquire) == check_gen {
                set_tray_update_status(
                    &app,
                    &state,
                    TrayUpdateStatus::Available { version: update.version.clone(), channel },
                );
            }
            Ok(Some(ChannelUpdateMetadata {
                current_version: update.current_version.clone(),
                version: update.version.clone(),
                date: None,
                body: update.body.clone(),
                raw_json: update.raw_json.clone(),
                rid: webview.resources_table().add(update),
            }))
        }
        Ok(None) => {
            if state.update_check_gen.load(std::sync::atomic::Ordering::Acquire) == check_gen {
                set_tray_update_status(&app, &state, TrayUpdateStatus::UpToDate);
            }
            Ok(None)
        }
        Err(error) => {
            if state.update_check_gen.load(std::sync::atomic::Ordering::Acquire) == check_gen {
                set_tray_update_status(&app, &state, TrayUpdateStatus::Error(error.clone()));
            }
            Err(error)
        }
    }
}

pub fn check_updates_from_tray(app: AppHandle, state: Arc<AppState>) {
    let channel = state.update_channel.lock().map(|g| *g).unwrap_or(UpdateChannel::Stable);
    let check_gen = state.update_check_gen.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    set_tray_update_status(&app, &state, TrayUpdateStatus::Checking);

    std::mem::drop(tauri::async_runtime::spawn(async move {
        let window_hidden =
            !app.get_webview_window("main").and_then(|w| w.is_visible().ok()).unwrap_or(false);

        match check_update_for_app(&app, channel).await {
            Ok(Some(update)) => {
                if state.update_check_gen.load(std::sync::atomic::Ordering::Acquire) != check_gen {
                    return;
                }
                let version = update.version.clone();
                let body = update.body.clone();
                set_tray_update_status(
                    &app,
                    &state,
                    TrayUpdateStatus::Available { version: version.clone(), channel },
                );
                let _ = app.emit(
                    "tray://update-status",
                    TrayUpdateEvent {
                        status: "available",
                        channel,
                        version: Some(version.clone()),
                        body,
                        error: None,
                    },
                );
                let _ = app
                    .notification()
                    .builder()
                    .title("SyncForge update available")
                    .body(format!("Version v{version} is ready to install."))
                    .show();
            }
            Ok(None) => {
                if state.update_check_gen.load(std::sync::atomic::Ordering::Acquire) != check_gen {
                    return;
                }
                set_tray_update_status(&app, &state, TrayUpdateStatus::UpToDate);
                let _ = app.emit(
                    "tray://update-status",
                    TrayUpdateEvent {
                        status: "upToDate",
                        channel,
                        version: None,
                        body: None,
                        error: None,
                    },
                );
                if window_hidden {
                    let _ = app
                        .notification()
                        .builder()
                        .title("SyncForge is up to date")
                        .body(format!("You are running v{}.", app.package_info().version))
                        .show();
                }
            }
            Err(error) => {
                if state.update_check_gen.load(std::sync::atomic::Ordering::Acquire) != check_gen {
                    return;
                }
                set_tray_update_status(&app, &state, TrayUpdateStatus::Error(error.clone()));
                let _ = app.emit(
                    "tray://update-status",
                    TrayUpdateEvent {
                        status: "error",
                        channel,
                        version: None,
                        body: None,
                        error: Some(error.clone()),
                    },
                );
                if window_hidden {
                    let _ = app
                        .notification()
                        .builder()
                        .title("Update check failed")
                        .body(error)
                        .show();
                }
            }
        }
    }));
}

pub fn start_background_update_checker(app: AppHandle, state: Arc<AppState>) {
    std::mem::drop(tauri::async_runtime::spawn(async move {
        let mut last_notified: Option<(UpdateChannel, String)> = None;
        tokio::time::sleep(BACKGROUND_INITIAL_DELAY).await;
        loop {
            if app.get_webview_window(crate::tray::MAIN_WINDOW_LABEL).is_none() {
                let channel =
                    state.update_channel.lock().map(|g| *g).unwrap_or(UpdateChannel::Stable);
                match check_update_for_app(&app, channel).await {
                    Ok(Some(update)) => {
                        let version = update.version.clone();
                        set_tray_update_status(
                            &app,
                            &state,
                            TrayUpdateStatus::Available { version: version.clone(), channel },
                        );
                        let key = (channel, version.clone());
                        if last_notified.as_ref() != Some(&key) {
                            last_notified = Some(key);
                            let _ = app
                                .notification()
                                .builder()
                                .title("SyncForge update available")
                                .body(format!("Version v{version} is ready to install."))
                                .show();
                        }
                    }
                    Ok(None) => {
                        set_tray_update_status(&app, &state, TrayUpdateStatus::UpToDate);
                    }
                    Err(_) => {}
                }
            }
            tokio::time::sleep(BACKGROUND_CHECK_INTERVAL).await;
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::{check_preview_feeds, combine_preview_candidates};

    fn candidate(version: &str, source: &str) -> Option<(String, String)> {
        Some((version.to_string(), source.to_string()))
    }

    #[tokio::test]
    async fn preview_checks_both_feeds_before_waiting_for_either_response() {
        let (stable_started, wait_stable) = tokio::sync::oneshot::channel();
        let (preview_started, wait_preview) = tokio::sync::oneshot::channel();
        let stable = async {
            stable_started.send(()).unwrap();
            wait_preview.await.unwrap();
            Ok(candidate("0.15.0", "stable"))
        };
        let preview = async {
            preview_started.send(()).unwrap();
            wait_stable.await.unwrap();
            Ok(candidate("0.16.0-beta.1", "preview"))
        };
        let selected = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            check_preview_feeds("0.14.0", stable, preview),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(selected.as_deref(), Some("preview"));
    }

    #[test]
    fn selects_highest_semver_update_across_stable_and_preview_feeds() {
        let selected = combine_preview_candidates(
            "0.14.0",
            Ok(candidate("0.15.0", "stable")),
            Ok(candidate("0.16.0-beta.1", "preview")),
        )
        .unwrap();

        assert_eq!(selected.as_deref(), Some("preview"));
    }

    #[test]
    fn stable_release_promotes_over_preview_of_the_same_version() {
        let selected = combine_preview_candidates(
            "0.14.0",
            Ok(candidate("0.15.0", "stable")),
            Ok(candidate("0.15.0-beta.1", "preview")),
        )
        .unwrap();

        assert_eq!(selected.as_deref(), Some("stable"));
    }

    #[test]
    fn older_stable_release_does_not_replace_newer_preview() {
        let selected = combine_preview_candidates(
            "0.15.0-beta.1",
            Ok(candidate("0.14.0", "stable")),
            Ok(candidate("0.15.0-beta.1", "preview")),
        )
        .unwrap();

        assert_eq!(selected, None);
    }

    #[test]
    fn ignores_releases_that_are_not_newer_than_installed_version() {
        let selected = combine_preview_candidates(
            "0.15.0",
            Ok(candidate("0.15.0", "stable")),
            Ok(candidate("0.15.0-beta.1", "preview")),
        )
        .unwrap();

        assert_eq!(selected, None);
    }

    #[test]
    fn a_failed_feed_does_not_hide_an_update_from_the_other_feed() {
        let selected = combine_preview_candidates(
            "0.14.0",
            Err("stable unavailable".to_string()),
            Ok(candidate("0.15.0-beta.1", "preview")),
        )
        .unwrap();

        assert_eq!(selected.as_deref(), Some("preview"));
    }

    #[test]
    fn stable_release_remains_available_when_preview_feed_fails() {
        let selected = combine_preview_candidates(
            "0.15.0-beta.2",
            Ok(candidate("0.15.0", "stable")),
            Err("preview unavailable".to_string()),
        )
        .unwrap();

        assert_eq!(selected.as_deref(), Some("stable"));
    }

    #[test]
    fn compares_prerelease_numeric_identifiers_numerically() {
        let selected = combine_preview_candidates(
            "0.14.0",
            Ok(candidate("0.15.0-beta.2", "stable")),
            Ok(candidate("0.15.0-beta.10", "preview")),
        )
        .unwrap();

        assert_eq!(selected.as_deref(), Some("preview"));
    }

    #[test]
    fn one_failed_feed_and_one_empty_feed_is_no_update() {
        let selected = combine_preview_candidates::<String>(
            "0.14.0",
            Err("stable unavailable".to_string()),
            Ok(None),
        )
        .unwrap();

        assert_eq!(selected, None);
    }

    #[test]
    fn total_feed_failure_is_reported() {
        let error = combine_preview_candidates::<String>(
            "0.14.0",
            Err("stable unavailable".to_string()),
            Err("preview unavailable".to_string()),
        )
        .unwrap_err();

        assert!(error.contains("stable feed: stable unavailable"));
        assert!(error.contains("preview feed: preview unavailable"));
    }

    #[test]
    fn update_channel_persists_and_falls_back_on_corrupt_data() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(super::load_update_channel(dir.path()), super::UpdateChannel::Stable);

        super::save_update_channel(dir.path(), super::UpdateChannel::Preview);
        assert_eq!(super::load_update_channel(dir.path()), super::UpdateChannel::Preview);

        std::fs::write(dir.path().join(super::UPDATE_CHANNEL_FILENAME), "{bad-json")
            .expect("write corrupt");
        assert_eq!(super::load_update_channel(dir.path()), super::UpdateChannel::Stable);
    }
}
