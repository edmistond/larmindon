//! Directional audio cues: one capture worker, independent of transcription,
//! feeding the caption overlay's border and the Directional window.
//!
//! The worker runs only while the feature is enabled and something shows its
//! output: the overlay is visible or the Directional window is open. Every
//! change that could affect that calls [`reconcile`], which starts, retunes
//! or stops the worker to match.
//!
//! Threading: [`reconcile`] asks windows whether they are visible, which on
//! Windows waits for the main thread, and starting capture takes a moment.
//! Call it only from async commands or a spawned thread, never from the main
//! thread or a sync command. Snapshots are sent from the capture thread with
//! `emit_to`, so only the two windows that draw them receive them.

use larmindon_core::directional_audio::delivery::{Snapshot, ZONE_COUNT};
use larmindon_core::settings::{DirectionalSettings, Settings};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::CAPTION_OVERLAY_LABEL;

pub const DIRECTIONAL_WINDOW_LABEL: &str = "directional";

/// Border snapshot: intensity 0..=16 per zone, in the order FL C FR SL SR
/// BL BR.
const CUES_EVENT: &str = "directional-cues";
/// Synthetic snapshots from Test border, kept apart from live cues.
const TEST_EVENT: &str = "directional-test";
const LEVELS_EVENT: &str = "directional-levels";
const STATUS_EVENT: &str = "directional-status";

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DirectionalStatus {
    /// Not available on this platform.
    Unsupported,
    /// Turned off in settings.
    Off,
    /// Enabled, but neither the overlay nor the Directional window is
    /// showing, so nothing is captured.
    Standby,
    Running {
        device: String,
        layout: String,
        channels: usize,
        sample_rate: u32,
        /// Speaker label per channel, for the level meter.
        labels: Vec<String>,
    },
    /// Could not start, or the device went away. Retry restarts.
    Error { message: String },
}

#[derive(Serialize, Clone, Debug)]
pub struct PlaybackDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    /// Detected layout, e.g. "7.1", when the format could be read.
    pub layout: Option<String>,
    pub channels: Option<usize>,
    /// Whether the layout carries direction (5.1 or 7.1).
    pub supported: bool,
    pub error: Option<String>,
}

#[derive(Serialize, Clone)]
struct LevelsPayload<'a> {
    levels: &'a [f32],
}

#[derive(Serialize, Clone)]
struct TestPayload {
    levels: [u8; 7],
    /// False on the last frame: the test is over and live cues resume.
    active: bool,
}

/// A hidden overlay keeps its webview. Clear it on hide and restore the
/// latest snapshot on show, even if the preview kept capture running.
#[derive(Default)]
struct OverlayTarget {
    visible: bool,
    latest: Snapshot,
}

impl OverlayTarget {
    fn set_visible(&mut self, visible: bool) -> Option<Snapshot> {
        if self.visible == visible {
            return None;
        }
        self.visible = visible;
        Some(if visible {
            self.latest
        } else {
            [0; ZONE_COUNT]
        })
    }

    #[cfg(any(target_os = "windows", test))]
    fn update(&mut self, snapshot: Snapshot) -> Option<Snapshot> {
        self.latest = snapshot;
        self.visible.then_some(snapshot)
    }
}

/// Keep overlay sends ordered with visibility changes. This lock is separate
/// from Inner, which is held while the worker is joined.
#[derive(Default)]
struct Targets {
    overlay: Mutex<OverlayTarget>,
    window: AtomicBool,
}

impl Targets {
    fn update_overlay(
        &self,
        app: &AppHandle,
        change: impl FnOnce(&mut OverlayTarget) -> Option<Snapshot>,
    ) {
        if let Ok(mut overlay) = self.overlay.lock() {
            if let Some(snapshot) = change(&mut overlay) {
                let _ = app.emit_to(CAPTION_OVERLAY_LABEL, CUES_EVENT, snapshot);
            }
        }
    }
}

pub struct DirectionalState {
    inner: Mutex<Inner>,
}

struct Inner {
    status: DirectionalStatus,
    targets: Arc<Targets>,
    /// Bumped on every start, so a report from a worker that has since been
    /// replaced is ignored.
    generation: u64,
    #[cfg(target_os = "windows")]
    running: Option<Running>,
}

#[cfg(target_os = "windows")]
struct Running {
    worker: larmindon_core::directional_audio::worker::DirectionalWorker,
    device_id: String,
    tuning: larmindon_core::directional_audio::pipeline::Tuning,
}

impl DirectionalState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                status: if supported() {
                    DirectionalStatus::Off
                } else {
                    DirectionalStatus::Unsupported
                },
                targets: Arc::new(Targets::default()),
                generation: 0,
                #[cfg(target_os = "windows")]
                running: None,
            }),
        }
    }
}

pub fn supported() -> bool {
    cfg!(target_os = "windows")
}

fn emit_status(app: &AppHandle, status: &DirectionalStatus) {
    let _ = app.emit_to(DIRECTIONAL_WINDOW_LABEL, STATUS_EVENT, status);
}

/// Starts, retunes or stops the worker to match the settings and which
/// windows are showing. `restart` reopens the device even if nothing changed
/// (Retry). See the module docs for where this may be called from.
pub fn reconcile(app: &AppHandle, restart: bool) {
    reconcile_with(app, restart, None);
}

/// `closing` names a window that is going away but may still be registered.
fn reconcile_with(app: &AppHandle, restart: bool, closing: Option<&str>) {
    if !supported() {
        return;
    }
    let settings: DirectionalSettings = match app.state::<Mutex<Settings>>().lock() {
        Ok(s) => s.directional.clone(),
        Err(_) => return,
    };
    let overlay_visible = closing != Some(CAPTION_OVERLAY_LABEL)
        && app
            .get_webview_window(CAPTION_OVERLAY_LABEL)
            .is_some_and(|w| w.is_visible().unwrap_or(false));
    let window_open = closing != Some(DIRECTIONAL_WINDOW_LABEL)
        && app.get_webview_window(DIRECTIONAL_WINDOW_LABEL).is_some();

    let state = app.state::<DirectionalState>();
    let Ok(mut inner) = state.inner.lock() else {
        return;
    };
    inner
        .targets
        .update_overlay(app, |overlay| overlay.set_visible(overlay_visible));
    inner.targets.window.store(window_open, Ordering::Relaxed);

    let wanted = settings.enabled && (overlay_visible || window_open);
    let status = start_or_stop(app, &mut inner, &settings, wanted, window_open, restart);
    if let Some(status) = status {
        inner.status = status;
        emit_status(app, &inner.status);
    }
}

/// Returns the new status if it changed.
#[cfg(target_os = "windows")]
fn start_or_stop(
    app: &AppHandle,
    inner: &mut Inner,
    settings: &DirectionalSettings,
    wanted: bool,
    meter: bool,
    restart: bool,
) -> Option<DirectionalStatus> {
    use larmindon_core::directional_audio::wasapi_loopback::LoopbackEnd;
    use larmindon_core::directional_audio::worker::{
        resolve_endpoint, DirectionalWorker, WorkerEvent,
    };

    let tuning = settings.tuning(meter);

    if !wanted {
        if let Some(running) = inner.running.take() {
            running.worker.stop();
        }
        let status = if settings.enabled {
            DirectionalStatus::Standby
        } else {
            DirectionalStatus::Off
        };
        return (status != inner.status).then_some(status);
    }

    // Same device, still running: adjust in place, keeping what the analyzer
    // has learned about the mix.
    if !restart {
        if let Some(running) = inner.running.as_mut() {
            if running.device_id == settings.device_id {
                if running.tuning != tuning {
                    running.worker.retune(tuning);
                    running.tuning = tuning;
                }
                return None;
            }
        }
    }

    if let Some(running) = inner.running.take() {
        running.worker.stop();
    }
    inner.generation += 1;
    let generation = inner.generation;
    let targets = Arc::clone(&inner.targets);
    let handle = app.clone();

    let endpoint = match resolve_endpoint(&settings.device_id) {
        Ok(endpoint) => endpoint,
        Err(message) => return Some(DirectionalStatus::Error { message }),
    };
    let started = DirectionalWorker::start(&endpoint.id, tuning, move |event| match event {
        WorkerEvent::Cues(snapshot) => {
            targets.update_overlay(&handle, |overlay| overlay.update(snapshot));
            if targets.window.load(Ordering::Relaxed) {
                let _ = handle.emit_to(DIRECTIONAL_WINDOW_LABEL, CUES_EVENT, snapshot);
            }
        }
        WorkerEvent::Levels(levels) => {
            let _ = handle.emit_to(
                DIRECTIONAL_WINDOW_LABEL,
                LEVELS_EVENT,
                LevelsPayload { levels },
            );
        }
        WorkerEvent::Ended(LoopbackEnd::Stopped) => {}
        WorkerEvent::Ended(end) => {
            // On the capture thread, which `stop` joins while holding the
            // state lock: hand off rather than lock here.
            let message = match end {
                LoopbackEnd::DeviceInvalidated => {
                    "The playback device was removed or its format changed. \
                     Check it in Windows sound settings, then Retry."
                        .to_string()
                }
                LoopbackEnd::Error(e) => format!("Capture stopped: {e}"),
                LoopbackEnd::Stopped => unreachable!(),
            };
            let app = handle.clone();
            std::thread::spawn(move || worker_ended(&app, generation, message));
        }
    });

    match started {
        Ok(worker) => {
            let format = worker.format();
            let status = DirectionalStatus::Running {
                device: endpoint.name,
                layout: format.map.layout.label().to_string(),
                channels: format.channels,
                sample_rate: format.sample_rate,
                labels: format.map.labels(),
            };
            inner.running = Some(Running {
                worker,
                device_id: settings.device_id.clone(),
                tuning,
            });
            Some(status)
        }
        Err(message) => Some(DirectionalStatus::Error { message }),
    }
}

#[cfg(not(target_os = "windows"))]
fn start_or_stop(
    _app: &AppHandle,
    _inner: &mut Inner,
    _settings: &DirectionalSettings,
    _wanted: bool,
    _meter: bool,
    _restart: bool,
) -> Option<DirectionalStatus> {
    None
}

/// A worker stopped on its own (device lost or a capture error).
#[cfg(target_os = "windows")]
fn worker_ended(app: &AppHandle, generation: u64, message: String) {
    let state = app.state::<DirectionalState>();
    let Ok(mut inner) = state.inner.lock() else {
        return;
    };
    if inner.generation != generation {
        return;
    }
    // Its thread has finished; dropping the handle just joins it.
    inner.running = None;
    inner.status = DirectionalStatus::Error { message };
    emit_status(app, &inner.status);
}

/// Opens the Directional window, or focuses it if it is already open.
fn show_directional_window(app: &AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(DIRECTIONAL_WINDOW_LABEL) {
        window.show().map_err(|e| e.to_string())?;
        return window.set_focus().map_err(|e| e.to_string());
    }
    let window = WebviewWindowBuilder::new(
        app,
        DIRECTIONAL_WINDOW_LABEL,
        WebviewUrl::App("directional.html".into()),
    )
    .title("Directional Cues")
    .inner_size(420.0, 640.0)
    .min_inner_size(360.0, 420.0)
    .resizable(true)
    .build()
    .map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "macos"))]
    window.remove_menu().map_err(|e| e.to_string())?;
    Ok(())
}

/// For the menu: window creation belongs off the main thread on Windows.
pub fn open_window_from_menu(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        if let Err(e) = show_directional_window(&app) {
            eprintln!("Failed to open Directional window: {e}");
        }
        reconcile(&app, false);
    });
}

/// After the window `label` has been destroyed. Called on the main thread, so
/// the work moves to a new one.
pub fn window_closed(app: &AppHandle, label: &str) {
    let app = app.clone();
    let label = label.to_string();
    std::thread::spawn(move || reconcile_with(&app, false, Some(&label)));
}

// ---------------------------------------------------------------------------
// Commands. All async: see the module docs.
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn directional_supported() -> bool {
    supported()
}

#[tauri::command]
pub async fn open_directional_window(app: AppHandle) -> Result<(), String> {
    show_directional_window(&app)?;
    reconcile(&app, false);
    Ok(())
}

/// The current status, for a window that has just opened. Later changes
/// arrive as `directional-status` events.
#[tauri::command]
pub async fn get_directional_status(app: AppHandle) -> Result<DirectionalStatus, String> {
    // The window asking is open now; make sure the worker knows.
    reconcile(&app, false);
    let state = app.state::<DirectionalState>();
    let inner = state.inner.lock().map_err(|e| e.to_string())?;
    Ok(inner.status.clone())
}

#[tauri::command]
pub async fn list_playback_devices() -> Result<Vec<PlaybackDevice>, String> {
    #[cfg(target_os = "windows")]
    {
        use larmindon_core::directional_audio::wasapi_loopback::list_render_endpoints;
        let endpoints = list_render_endpoints().map_err(|e| e.to_string())?;
        Ok(endpoints
            .into_iter()
            .map(|e| {
                let (layout, channels, supported, error) = match &e.format {
                    Ok(f) => (
                        Some(f.map.layout.label().to_string()),
                        Some(f.channels),
                        f.map.layout.supports_direction(),
                        None,
                    ),
                    Err(err) => (None, None, false, Some(err.clone())),
                };
                PlaybackDevice {
                    id: e.id,
                    name: e.name,
                    is_default: e.is_default,
                    layout,
                    channels,
                    supported,
                    error,
                }
            })
            .collect())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(Vec::new())
    }
}

/// Saves the directional block alone and applies it at once. The rest of the
/// settings file is left as it is, so this window and Preferences can't undo
/// each other's changes.
#[tauri::command]
pub async fn save_directional_settings(
    directional: DirectionalSettings,
    app: AppHandle,
) -> Result<(), String> {
    directional.validate()?;
    let redacted = {
        let state = app.state::<Mutex<Settings>>();
        let mut settings = state.lock().map_err(|e| e.to_string())?;
        let mut updated = settings.clone();
        updated.directional = directional;
        updated.save()?;
        *settings = updated;
        settings.redacted()
    };
    let _ = app.emit("settings-changed", redacted);
    reconcile(&app, false);
    Ok(())
}

/// Restarts capture, e.g. after the device came back.
#[tauri::command]
pub async fn retry_directional(app: AppHandle) {
    reconcile(&app, true);
}

/// Lights each zone in turn on the overlay and in the Directional window,
/// whether or not live capture is running. Sent as its own event so the
/// views can show it as a test.
#[tauri::command]
pub async fn directional_test_border(app: AppHandle) {
    std::thread::spawn(move || {
        const STEP: std::time::Duration = std::time::Duration::from_millis(350);
        let send = |levels: [u8; 7], active: bool| {
            let payload = TestPayload { levels, active };
            let _ = app.emit_to(CAPTION_OVERLAY_LABEL, TEST_EVENT, payload.clone());
            let _ = app.emit_to(DIRECTIONAL_WINDOW_LABEL, TEST_EVENT, payload);
        };
        // Clockwise from front left.
        for zone in [0usize, 1, 2, 4, 6, 5, 3] {
            let mut levels = [0u8; 7];
            levels[zone] = 16;
            send(levels, true);
            std::thread::sleep(STEP);
        }
        send([16; 7], true);
        std::thread::sleep(STEP * 2);
        send([0; 7], false);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hiding_clears_the_overlay_even_when_capture_stops_afterwards() {
        let mut overlay = OverlayTarget::default();
        let dark = [0; ZONE_COUNT];
        assert_eq!(overlay.set_visible(true), Some(dark));
        assert_eq!(overlay.update([9; ZONE_COUNT]), Some([9; ZONE_COUNT]));
        assert_eq!(overlay.set_visible(false), Some(dark));
        assert_eq!(overlay.update(dark), None);
        assert_eq!(overlay.set_visible(true), Some(dark));
    }

    #[test]
    fn showing_restores_only_the_latest_preview_snapshot() {
        let mut overlay = OverlayTarget::default();
        overlay.set_visible(true);
        overlay.update([8; ZONE_COUNT]);
        overlay.set_visible(false);
        assert_eq!(overlay.update([2; ZONE_COUNT]), None);
        assert_eq!(overlay.set_visible(false), None);
        assert_eq!(overlay.set_visible(true), Some([2; ZONE_COUNT]));
        assert_eq!(overlay.set_visible(true), None);
    }
}
