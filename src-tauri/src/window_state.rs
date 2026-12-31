use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, LogicalSize, Manager, Size, WebviewWindow, Window};

pub const DEFAULT_WINDOW_WIDTH: f64 = 900.0;
pub const DEFAULT_WINDOW_HEIGHT: f64 = 640.0;
pub const MIN_WINDOW_WIDTH: f64 = 480.0;
pub const MIN_WINDOW_HEIGHT: f64 = 360.0;
const MAX_FALLBACK_WIDTH: f64 = 7680.0;
const MAX_FALLBACK_HEIGHT: f64 = 4320.0;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
const WINDOW_STATE_FILENAME: &str = "window-state.json";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowGeometry {
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub maximized: bool,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self { width: DEFAULT_WINDOW_WIDTH, height: DEFAULT_WINDOW_HEIGHT, maximized: false }
    }
}

impl WindowGeometry {
    /// Returns a sanitized logical window geometry clamped to valid bounds.
    /// Rejects non-finite, zero, or negative dimensions back to defaults.
    pub fn sanitized(self, max_bounds: Option<(f64, f64)>) -> Self {
        let (max_w, max_h) = match max_bounds {
            Some((w, h))
                if w.is_finite()
                    && h.is_finite()
                    && w >= MIN_WINDOW_WIDTH
                    && h >= MIN_WINDOW_HEIGHT =>
            {
                (w, h)
            }
            _ => (MAX_FALLBACK_WIDTH, MAX_FALLBACK_HEIGHT),
        };

        let width = if self.width.is_finite() && self.width > 0.0 {
            self.width.clamp(MIN_WINDOW_WIDTH, max_w).round()
        } else {
            DEFAULT_WINDOW_WIDTH.min(max_w)
        };

        let height = if self.height.is_finite() && self.height > 0.0 {
            self.height.clamp(MIN_WINDOW_HEIGHT, max_h).round()
        } else {
            DEFAULT_WINDOW_HEIGHT.min(max_h)
        };

        Self { width, height, maximized: self.maximized }
    }
}

pub struct WindowStateStore {
    path: PathBuf,
    state: Mutex<StoredState>,
    generation: AtomicU64,
}

struct StoredState {
    geometry: WindowGeometry,
    dirty: bool,
}

impl WindowStateStore {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join(WINDOW_STATE_FILENAME);
        let geometry = read_geometry_from_disk(&path).unwrap_or_default();
        Self {
            path,
            state: Mutex::new(StoredState { geometry, dirty: false }),
            generation: AtomicU64::new(0),
        }
    }

    pub fn current(&self) -> WindowGeometry {
        self.state.lock().map(|guard| guard.geometry).unwrap_or_default()
    }

    /// Records a resize observation. Preserves the last non-maximized dimensions when maximized.
    /// Returns the new debounce generation when the geometry actually changed.
    pub fn record_resize(
        &self,
        logical_width: f64,
        logical_height: f64,
        maximized: bool,
    ) -> Option<u64> {
        if !logical_width.is_finite()
            || !logical_height.is_finite()
            || logical_width < MIN_WINDOW_WIDTH
            || logical_height < MIN_WINDOW_HEIGHT
        {
            return None;
        }

        let mut guard = self.state.lock().ok()?;
        let next = if maximized {
            WindowGeometry {
                width: guard.geometry.width,
                height: guard.geometry.height,
                maximized: true,
            }
        } else {
            WindowGeometry {
                width: logical_width.round(),
                height: logical_height.round(),
                maximized: false,
            }
            .sanitized(None)
        };

        if guard.geometry == next {
            return None;
        }
        guard.geometry = next;
        guard.dirty = true;
        drop(guard);

        Some(self.generation.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Resets geometry to defaults and persists immediately.
    pub fn reset_to_default(&self) -> WindowGeometry {
        let default_geom = WindowGeometry::default();
        if let Ok(mut guard) = self.state.lock() {
            guard.geometry = default_geom;
            guard.dirty = false;
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        let _ = write_geometry_to_disk(&self.path, default_geom);
        default_geom
    }

    /// Persists the current geometry if it matches `expected_generation` (or unconditionally when `None`).
    pub fn flush(&self, expected_generation: Option<u64>) {
        if let Some(expected) = expected_generation {
            if self.generation.load(Ordering::Acquire) != expected {
                return;
            }
        }

        let geometry = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            if !guard.dirty {
                return;
            }
            guard.dirty = false;
            guard.geometry
        };

        let _ = write_geometry_to_disk(&self.path, geometry);
    }
}

fn read_geometry_from_disk(path: &Path) -> Option<WindowGeometry> {
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: WindowGeometry = serde_json::from_str(&raw).ok()?;
    Some(parsed.sanitized(None))
}

fn write_geometry_to_disk(path: &Path, geometry: WindowGeometry) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let sanitized = geometry.sanitized(None);
    let payload = serde_json::to_string_pretty(&sanitized)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp_path = path.with_file_name(format!(".window-state-{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp_path, payload)?;
    match std::fs::rename(&tmp_path, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            // Windows rename can fail if destination is momentarily locked; fall back to direct write.
            let _ = std::fs::remove_file(&tmp_path);
            std::fs::write(path, serde_json::to_string_pretty(&sanitized).unwrap_or_default())
        }
    }
}

fn monitor_work_area_logical(window: &WebviewWindow) -> Option<(f64, f64)> {
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let scale = monitor.scale_factor();
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let work_area = monitor.work_area().size;
    let logical = work_area.to_logical::<f64>(scale);
    Some((logical.width, logical.height))
}

/// Applies the persisted window size to the main window during app startup.
pub fn restore_main_window_geometry(window: &WebviewWindow, store: &WindowStateStore) {
    let max_bounds = monitor_work_area_logical(window);
    let geometry = store.current().sanitized(max_bounds);
    let _ = window.set_size(Size::Logical(LogicalSize::new(geometry.width, geometry.height)));
    if geometry.maximized {
        let _ = window.maximize();
    }
}

/// Captures the current window dimensions (when visible and not minimized) and schedules a debounced save.
pub fn capture_window_resize(window: &Window, store: &Arc<WindowStateStore>) {
    if window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(false) {
        return;
    }
    let maximized = window.is_maximized().unwrap_or(false);
    let Ok(physical) = window.inner_size() else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 || physical.width == 0 || physical.height == 0 {
        return;
    }
    let logical = physical.to_logical::<f64>(scale);
    if let Some(generation) = store.record_resize(logical.width, logical.height, maximized) {
        let store_for_task = Arc::clone(store);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(SAVE_DEBOUNCE).await;
            store_for_task.flush(Some(generation));
        });
    }
}

/// Resets the main window to its default dimensions, centers it, and brings it to the foreground.
pub fn reset_main_window_size(app: &AppHandle, store: &WindowStateStore) {
    let default_geom = store.reset_to_default();
    if let Some(window) = app.get_webview_window(crate::tray::MAIN_WINDOW_LABEL) {
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        if window.is_maximized().unwrap_or(false) {
            let _ = window.unmaximize();
        }
        let _ = window
            .set_size(Size::Logical(LogicalSize::new(default_geom.width, default_geom.height)));
        let _ = window.center();
        let _ = window.show();
        let _ = window.set_focus();
    } else {
        crate::tray::show_main_window(app);
        if let Some(window) = app.get_webview_window(crate::tray::MAIN_WINDOW_LABEL) {
            let _ = window.center();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn defaults_when_state_file_is_missing() {
        let dir = TempDir::new().expect("tempdir");
        let store = WindowStateStore::load(dir.path());
        assert_eq!(store.current(), WindowGeometry::default());
    }

    #[test]
    fn defaults_when_state_file_is_corrupt() {
        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join(WINDOW_STATE_FILENAME), "{not-json").expect("write");
        let store = WindowStateStore::load(dir.path());
        assert_eq!(store.current(), WindowGeometry::default());
    }

    #[test]
    fn sanitizes_bad_and_out_of_range_dimensions() {
        let bad = WindowGeometry { width: -50.0, height: f64::NAN, maximized: false };
        assert_eq!(bad.sanitized(None), WindowGeometry::default());

        let tiny = WindowGeometry { width: 100.0, height: 80.0, maximized: false };
        assert_eq!(
            tiny.sanitized(None),
            WindowGeometry { width: MIN_WINDOW_WIDTH, height: MIN_WINDOW_HEIGHT, maximized: false }
        );

        let huge = WindowGeometry { width: 5000.0, height: 3000.0, maximized: false };
        assert_eq!(
            huge.sanitized(Some((1920.0, 1040.0))),
            WindowGeometry { width: 1920.0, height: 1040.0, maximized: false }
        );
    }

    #[test]
    fn persists_and_reloads_resized_dimensions() {
        let dir = TempDir::new().expect("tempdir");
        let store = WindowStateStore::load(dir.path());

        let gen = store.record_resize(1280.4, 820.2, false).expect("changed");
        store.flush(Some(gen));

        let reloaded = WindowStateStore::load(dir.path());
        assert_eq!(
            reloaded.current(),
            WindowGeometry { width: 1280.0, height: 820.0, maximized: false }
        );
    }

    #[test]
    fn preserves_normal_dimensions_when_maximized() {
        let dir = TempDir::new().expect("tempdir");
        let store = WindowStateStore::load(dir.path());

        let gen1 = store.record_resize(1100.0, 720.0, false).expect("normal resize");
        store.flush(Some(gen1));

        let gen2 = store.record_resize(1920.0, 1080.0, true).expect("maximize");
        store.flush(Some(gen2));

        let reloaded = WindowStateStore::load(dir.path());
        assert_eq!(
            reloaded.current(),
            WindowGeometry { width: 1100.0, height: 720.0, maximized: true }
        );
    }

    #[test]
    fn ignores_too_small_or_minimized_dimensions() {
        let dir = TempDir::new().expect("tempdir");
        let store = WindowStateStore::load(dir.path());
        assert!(store.record_resize(0.0, 0.0, false).is_none());
        assert!(store.record_resize(160.0, 28.0, false).is_none());
        assert_eq!(store.current(), WindowGeometry::default());
    }

    #[test]
    fn reset_restores_defaults_and_overwrites_persisted_state() {
        let dir = TempDir::new().expect("tempdir");
        let store = WindowStateStore::load(dir.path());

        let gen = store.record_resize(1400.0, 900.0, true).expect("changed");
        store.flush(Some(gen));

        let reset = store.reset_to_default();
        assert_eq!(reset, WindowGeometry::default());

        let reloaded = WindowStateStore::load(dir.path());
        assert_eq!(reloaded.current(), WindowGeometry::default());
    }

    #[test]
    fn stale_generation_flush_is_skipped() {
        let dir = TempDir::new().expect("tempdir");
        let store = WindowStateStore::load(dir.path());

        let gen1 = store.record_resize(1000.0, 700.0, false).expect("gen1");
        let gen2 = store.record_resize(1200.0, 800.0, false).expect("gen2");
        store.flush(Some(gen1));
        assert!(!dir.path().join(WINDOW_STATE_FILENAME).exists());

        store.flush(Some(gen2));
        let reloaded = WindowStateStore::load(dir.path());
        assert_eq!(reloaded.current().width, 1200.0);
        assert_eq!(reloaded.current().height, 800.0);
    }
}
