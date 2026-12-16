// Floating status overlay for Listen sessions (FR-7, design §3.4 ②).
//
// A small always-on-top webview (`listen_status_overlay`) that mirrors the
// session state while a Meeting/Lecture/Dictation session is live. The
// window construction mirrors upstream `overlay.rs` (transparent, always on
// top, borderless, no taskbar entry) but is deliberately a separate window
// object: Handy's push-to-talk overlay and Listen's status overlay never
// share a webview. Visibility follows the session state machine (`Idle`/
// `Done` hide it, everything else shows it) and state detail travels as a
// tauri-specta event so both this overlay and the main window can react.

use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::atomic::{AtomicU8, Ordering};
use tauri::{AppHandle, Manager, WebviewWindowBuilder, WebviewWindow};
// Trait import makes the derived `.emit` method available (same as upstream events).
use tauri_specta::Event;

use super::session::{SessionManager, SessionMode, SessionState};
use crate::adapters::meeting_detection::DetectedMeeting;
use crate::settings::{self, OverlayPosition};

/// Window label for the Listen status overlay.
const STATUS_OVERLAY_LABEL: &str = "listen_status_overlay";

// Logical window sizes; keep in sync with the card geometry in
// src/listen/status-overlay (frontend entry, task 4.2). STATUS_* is the
// compact Pill form, EXPANDED_* the transcript-panel form it grows into
// (design D1), PROMPT_* the meeting prompt card form (task 3.1).
//
// 2026-09: bumped EXPANDED width/height so the expanded "all-list" panel
// feels like a proper read surface (not a tiny peek) while the compact
// pill stays a single-row status chrome.
const STATUS_WIDTH: f64 = 352.0;
const STATUS_HEIGHT: f64 = 48.0;
const EXPANDED_WIDTH: f64 = 500.0;
const EXPANDED_HEIGHT: f64 = 304.0;
const PROMPT_WIDTH: f64 = 360.0;
const PROMPT_HEIGHT: f64 = 176.0;

/// Which visual form the overlay window is currently laid out for. Prompt
/// is the meeting-detection card (start prompt); it is not a
/// session state and always yields to one (`set_session_state` clears it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OverlayForm {
    #[default]
    Pill,
    Expanded,
    Prompt,
}

impl OverlayForm {
    fn to_u8(self) -> u8 {
        match self {
            OverlayForm::Pill => 0,
            OverlayForm::Expanded => 1,
            OverlayForm::Prompt => 2,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => OverlayForm::Expanded,
            2 => OverlayForm::Prompt,
            _ => OverlayForm::Pill,
        }
    }
}

/// The overlay's current form; consulted on every (re)position so layout
/// matches the current form.
static FORM: AtomicU8 = AtomicU8::new(0);

fn current_form() -> OverlayForm {
    OverlayForm::from_u8(FORM.load(Ordering::Relaxed))
}

fn set_form(form: OverlayForm) {
    FORM.store(form.to_u8(), Ordering::Relaxed);
}

/// Logical size for the given form (design D1).
fn dimensions(form: OverlayForm) -> (f64, f64) {
    match form {
        OverlayForm::Pill => (STATUS_WIDTH, STATUS_HEIGHT),
        OverlayForm::Expanded => (EXPANDED_WIDTH, EXPANDED_HEIGHT),
        OverlayForm::Prompt => (PROMPT_WIDTH, PROMPT_HEIGHT),
    }
}

/// Collapse back to the Pill form; runs on the terminal session states
/// before the window hides so the next session always opens collapsed
/// (design D1), and whenever a prompt card is dismissed. Returns the Pill
/// dimensions for the native resize.
fn reset_to_pill() -> (f64, f64) {
    set_form(OverlayForm::Pill);
    dimensions(OverlayForm::Pill)
}

/// Inset above the usable desktop edge, in logical pixels.
const WORK_AREA_GAP: f64 = 12.0;

/// Session state broadcast to the status overlay webview and the main
/// window; mirrors the shape of upstream `StreamPhaseEvent`.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct ListenSessionStateEvent {
    pub overlay_visible: bool,
    pub mic_unavailable: bool,
    pub capture_source: Option<super::processes::CaptureProcess>,
    pub state: SessionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<SessionMode>,
    /// Mic gate of a mixed (Meeting) session: `Some(true)` while mic audio
    /// is dropped from the mix (auto or manual), `Some(false)` while the
    /// mic records; `None` when the session has no gateable mic track.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mic_gated: Option<bool>,
    /// True when `mic_gated` came from meeting self-mute auto-suspension.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mic_auto_suspended: Option<bool>,
}

/// Creates the status overlay window, hidden by default.
pub fn create_status_overlay(app_handle: &AppHandle) {
    let mut builder = WebviewWindowBuilder::new(
        app_handle,
        STATUS_OVERLAY_LABEL,
        tauri::WebviewUrl::App("src/listen/status-overlay/index.html".into()),
    )
    .title("Listen")
    .resizable(false)
    .inner_size(STATUS_WIDTH, STATUS_HEIGHT)
    .shadow(false)
    .maximizable(false)
    .minimizable(false)
    .closable(false)
    .accept_first_mouse(true)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .transparent(true)
    .focusable(false)
    .focused(false)
    .visible(false);

    if let Some(data_dir) = crate::portable::data_dir() {
        builder = builder.data_directory(data_dir.join("webview"));
    }

    match builder.build() {
        Ok(_) => log::debug!("Listen status overlay window created (hidden)"),
        Err(e) => log::error!("Failed to create Listen status overlay window: {e}"),
    }
}

/// Push the session state: shows/hides the overlay window per the coarse
/// state and broadcasts the event to every webview.
pub fn set_session_state(app_handle: &AppHandle, state: SessionState, mode: Option<SessionMode>) {
    let (overlay_visible, capture_source, mic_unavailable) = app_handle.state::<SessionManager>().overlay_details();
    let visible = !matches!(state, SessionState::Idle | SessionState::Done);
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        if visible {
            // Session wins: a meeting prompt card never survives a session
            // transition — the overlay lays out as the Pill again.
            if current_form() == OverlayForm::Prompt {
                set_form(OverlayForm::Pill);
            }
            let _ = reposition_status_overlay(&window);
            if overlay_visible {
                let _ = window.show();
            } else {
                let _ = window.hide();
            }
        } else {
            // Terminal states collapse the window back to the Pill form
            // BEFORE hiding, so the next session opens collapsed (design D1).
            let (width, height) = reset_to_pill();
            let _ = window.set_size(tauri::LogicalSize::new(width, height));
            let _ = reposition_status_overlay(&window);
            let _ = window.hide();
        }
    }
    let mic_gate = app_handle.state::<SessionManager>().mic_gate_state();
    let _ = ListenSessionStateEvent {
        overlay_visible,
        mic_unavailable,
        capture_source,
        state,
        mode,
        mic_gated: mic_gate.map(|(gated, _)| gated),
        mic_auto_suspended: mic_gate.filter(|(gated, _)| *gated).map(|(_, auto)| auto),
    }
    .emit(app_handle);
}

#[tauri::command]
#[specta::specta]
pub async fn set_listen_status_overlay_visible(app_handle: AppHandle, visible: bool) -> Result<(), String> {
    let manager = app_handle.state::<SessionManager>();
    let window = app_handle.get_webview_window(STATUS_OVERLAY_LABEL)
        .ok_or("floating window unavailable")?;
    let previous = manager.overlay_details().0;
    manager.set_overlay_visible(visible).map_err(|e| e.to_string())?;
    let result = if visible {
        (|| -> tauri::Result<()> {
            if window.is_minimized()? {
                window.unminimize()?;
            }
            reposition_status_overlay(&window)?;
            window.show()
        })()
    } else {
        window.hide()
    };
    if let Err(error) = result {
        let _ = manager.set_overlay_visible(previous);
        return Err(error.to_string());
    }
    // The caller receives its acknowledgement directly. The broadcast keeps
    // other webviews in sync when the overlay itself initiates the change.
    if let Err(error) = tauri::Emitter::emit(&app_handle, "listen-overlay-visibility", visible) {
        log::warn!("Could not broadcast overlay visibility: {error}");
    }
    Ok(())
}

/// Toggle the overlay between the compact Pill and the expanded transcript
/// panel. The bottom edge stays anchored, so the window grows upward
/// (design D2, FR-2/FR-8).
#[tauri::command]
#[specta::specta]
pub fn set_listen_status_overlay_expanded(app_handle: AppHandle, expanded: bool) {
    // Store the form first so the reposition below uses the new dimensions.
    set_form(if expanded {
        OverlayForm::Expanded
    } else {
        OverlayForm::Pill
    });
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let (width, height) = dimensions(current_form());
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
        let _ = reposition_status_overlay(&window);
    }
}

/// Compute the native rectangle entirely in the target monitor's physical
/// coordinates. The work area already excludes taskbars and docked panels.
/// The Top/Bottom edge follows the shared `overlay_position` setting so the
/// status overlay matches the recording overlay's placement (FR-7).
fn overlay_rect(
    origin: (i32, i32),
    area: (u32, u32),
    scale: f64,
    form: OverlayForm,
    position: OverlayPosition,
) -> (tauri::PhysicalPosition<i32>, tauri::PhysicalSize<u32>) {
    let (w, h) = dimensions(form);
    let width = ((w * scale).round() as u32).min(area.0);
    let height = ((h * scale).round() as u32).min(area.1);
    let gap = (WORK_AREA_GAP * scale).round() as u32;
    let x = origin.0 + ((area.0 - width) / 2) as i32;
    let y = match position {
        OverlayPosition::Top => origin.1 + gap as i32,
        OverlayPosition::Bottom => origin.1 + (area.1 - height).saturating_sub(gap) as i32,
    };
    (tauri::PhysicalPosition::new(x, y), tauri::PhysicalSize::new(width, height))
}

/// Position the overlay along the configured edge (top/bottom) of the monitor
/// the main window sits on, horizontally centered. Reads `overlay_position`
/// so the overlay follows Settings > Advanced > Overlay position.
fn reposition_status_overlay(window: &WebviewWindow) -> tauri::Result<()> {
    let monitor = window.app_handle().get_webview_window("main")
        .and_then(|main| main.current_monitor().ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten());
    if let Some(monitor) = monitor {
        let area = monitor.work_area();
        let position = settings::get_settings(window.app_handle()).overlay_position;
        let (point, size) = overlay_rect(
            (area.position.x, area.position.y), (area.size.width, area.size.height),
            monitor.scale_factor(), current_form(), position,
        );
        window.set_position(point)?;
        window.set_size(size)?;
    }
    Ok(())
}

/// Reposition a visible status overlay after the Overlay position setting
/// changes so it tracks the new Top/Bottom edge immediately.
pub fn update_status_overlay_position(app_handle: &AppHandle) {
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let _ = reposition_status_overlay(&window);
    }
}

/// Lay the overlay out for the Prompt form and make it visible. The card
/// content itself travels via the `MeetingDetectedEvent` payload the
/// monitor already emits.
fn show_prompt_form(app_handle: &AppHandle) {
    set_form(OverlayForm::Prompt);
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let (width, height) = dimensions(OverlayForm::Prompt);
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
        let _ = reposition_status_overlay(&window);
        let _ = window.show();
    }
}

// Meeting prompt cards (tasks 2.2/2.4/2.6): the stable seam the monitor
// calls. The card content is rendered by the overlay webview from the
// meeting events; these entry points only drive the native window form.

/// Show the meeting-start prompt card for a confirmed detection.
pub fn show_meeting_prompt(app_handle: &AppHandle, meeting: &DetectedMeeting) {
    log::debug!(
        "meeting detected: {} ({}) pid {}",
        meeting.meeting_title,
        meeting.provider_id,
        meeting.process_id
    );
    if matches!(app_handle.state::<SessionManager>().state(), SessionState::Idle | SessionState::Done) {
        show_prompt_form(app_handle);
    }
}

/// Hide whichever meeting card is showing. A live session keeps the overlay
/// visible: the card just collapses back to the Pill so the session UI
/// survives (the monitor's stale-prompt cleanup must never hide a recording
/// overlay — session wins, 6.2d).
pub fn hide_meeting_prompt(app_handle: &AppHandle) {
    log::debug!("hide meeting prompt");
    let session_live = {
        let manager = app_handle.state::<SessionManager>();
        !matches!(manager.state(), SessionState::Idle | SessionState::Done)
    };
    if current_form() != OverlayForm::Prompt { return; }
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let (width, height) = reset_to_pill();
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
        let _ = reposition_status_overlay(&window);
        if !session_live {
            let _ = window.hide();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // The FORM static is process-global state, and cargo runs tests in
    // parallel threads by default; without this lock the two form tests
    // race each other's set_form calls and fail non-deterministically.
    static FORM_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn overlay_stays_above_taskbar_on_scaled_secondary_monitor() {
        for form in [OverlayForm::Pill, OverlayForm::Expanded, OverlayForm::Prompt] {
            let (p, size) =
                overlay_rect((-1920, -120), (1920, 984), 1.5, form, OverlayPosition::Bottom);
            assert_eq!(p.y + size.height as i32, -120 + 984 - 18);
            assert_eq!(2 * (p.x + 1920) + size.width as i32, 1920);
        }
        let (p, size) = overlay_rect(
            (48, 10),
            (400, 240),
            2.0,
            OverlayForm::Expanded,
            OverlayPosition::Bottom,
        );
        assert_eq!((p.x, p.y, size.width, size.height), (48, 10, 400, 240));
    }

    // The overlay honors the shared Overlay position setting: Top anchors to
    // the top edge (centered horizontally), Bottom to the bottom edge.
    #[test]
    fn overlay_rect_follows_overlay_position_setting() {
        let origin = (0, 0);
        let area = (1920, 1080);

        let (top, _) = overlay_rect(origin, area, 1.0, OverlayForm::Pill, OverlayPosition::Top);
        assert_eq!(top.y, WORK_AREA_GAP as i32);

        let (bottom, size) =
            overlay_rect(origin, area, 1.0, OverlayForm::Pill, OverlayPosition::Bottom);
        assert_eq!(
            bottom.y + size.height as i32,
            1080 - WORK_AREA_GAP as i32
        );

        // Both edges share the same horizontal centering.
        assert_eq!(top.x, bottom.x);
    }

    // FR-6: expand -> terminal state -> new Recording must always start as
    // the collapsed 240x48 Pill, both in the Rust form flag and the
    // requested window dimensions.
    #[test]
    fn expanded_overlay_resets_to_pill_on_terminal_state() {
        let _guard = FORM_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // User expanded the transcript panel mid-session.
        set_form(OverlayForm::Expanded);
        assert_eq!(dimensions(current_form()), (EXPANDED_WIDTH, EXPANDED_HEIGHT));

        // Idle/Done drives the Rust-side reset before the window hides.
        let (width, height) = reset_to_pill();
        assert_eq!((width, height), (STATUS_WIDTH, STATUS_HEIGHT));
        assert_eq!(current_form(), OverlayForm::Pill);

        // A new Recording session lays out with the collapsed form again.
        assert_eq!(dimensions(current_form()), (STATUS_WIDTH, STATUS_HEIGHT));
    }

    // Session wins: a visible meeting prompt never survives a session
    // transition; the dismissed card resets the layout to the Pill form.
    #[test]
    fn prompt_form_yields_to_session_and_hides_back_to_pill() {
        let _guard = FORM_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        set_form(OverlayForm::Prompt);
        assert_eq!(dimensions(current_form()), (PROMPT_WIDTH, PROMPT_HEIGHT));

        // A session starting clears the prompt form (visible branch).
        if current_form() == OverlayForm::Prompt {
            set_form(OverlayForm::Pill);
        }
        assert_eq!(current_form(), OverlayForm::Pill);

        // The dismissed card path resets through reset_to_pill().
        set_form(OverlayForm::Prompt);
        let (width, height) = reset_to_pill();
        assert_eq!((width, height), (STATUS_WIDTH, STATUS_HEIGHT));
        assert_eq!(current_form(), OverlayForm::Pill);
    }
}
