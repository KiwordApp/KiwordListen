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
use crate::adapters::meeting_detection::{DetectedMeeting, SessionAnchor};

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
const STATUS_WIDTH: f64 = 240.0;
const STATUS_HEIGHT: f64 = 48.0;
const EXPANDED_WIDTH: f64 = 500.0;
const EXPANDED_HEIGHT: f64 = 304.0;
const PROMPT_WIDTH: f64 = 360.0;
const PROMPT_HEIGHT: f64 = 176.0;

/// Which visual form the overlay window is currently laid out for. Prompt
/// is the meeting-detection card (start prompt or end hint); it is not a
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

/// Distance from the bottom edge of the monitor, clearing the Windows
/// taskbar (same spirit as overlay.rs's OVERLAY_BOTTOM_OFFSET).
const BOTTOM_OFFSET: f64 = 40.0;

/// Session state broadcast to the status overlay webview and the main
/// window; mirrors the shape of upstream `StreamPhaseEvent`.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct ListenSessionStateEvent {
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
    let visible = !matches!(state, SessionState::Idle | SessionState::Done);
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        if visible {
            // Session wins: a meeting prompt card never survives a session
            // transition — the overlay lays out as the Pill again.
            if current_form() == OverlayForm::Prompt {
                set_form(OverlayForm::Pill);
            }
            reposition_bottom_center(&window);
            let _ = window.show();
        } else {
            // Terminal states collapse the window back to the Pill form
            // BEFORE hiding, so the next session opens collapsed (design D1).
            let (width, height) = reset_to_pill();
            let _ = window.set_size(tauri::LogicalSize::new(width, height));
            reposition_bottom_center(&window);
            let _ = window.hide();
        }
    }
    let mic_gate = app_handle.state::<SessionManager>().mic_gate_state();
    let _ = ListenSessionStateEvent {
        state,
        mode,
        mic_gated: mic_gate.map(|(gated, _)| gated),
        mic_auto_suspended: mic_gate.filter(|(gated, _)| *gated).map(|(_, auto)| auto),
    }
    .emit(app_handle);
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
        reposition_bottom_center(&window);
    }
}

/// Bottom-center the overlay on the primary monitor (logical coordinates).
/// Reads the current-form dimensions so an expanded window is laid out with
/// its own size (design D1).
fn reposition_bottom_center(window: &WebviewWindow) {
    let Some(monitor) = window.primary_monitor().ok().flatten() else {
        return;
    };
    let (width, height) = dimensions(current_form());
    let scale = monitor.scale_factor();
    let x = monitor.position().x as f64 / scale
        + (monitor.size().width as f64 / scale - width) / 2.0;
    let y = monitor.position().y as f64 / scale + monitor.size().height as f64 / scale
        - height
        - BOTTOM_OFFSET;
    let _ = window.set_position(tauri::Position::Logical(tauri::LogicalPosition { x, y }));
}

/// Lay the overlay out for the Prompt form and make it visible. The card
/// content itself (start prompt vs end hint) travels via the
/// `MeetingDetectedEvent` / `MeetingEndedEvent` payloads the monitor
/// already emits.
fn show_prompt_form(app_handle: &AppHandle) {
    set_form(OverlayForm::Prompt);
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let (width, height) = dimensions(OverlayForm::Prompt);
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
        reposition_bottom_center(&window);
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
    show_prompt_form(app_handle);
}

/// Show the meeting-ended hint (a session is recording this process;
/// offers stop-and-finalize).
pub fn show_meeting_end_hint(app_handle: &AppHandle, anchor: &SessionAnchor) {
    log::debug!(
        "meeting ended hint: {} pid {}",
        anchor.meeting_title,
        anchor.process_id
    );
    show_prompt_form(app_handle);
}

/// Hide whichever meeting card is showing. A live session keeps the overlay
/// visible: the card just collapses back to the Pill so the session UI
/// survives (the monitor's stale-prompt cleanup and the end-hint Continue
/// must never hide a recording overlay — session wins, 6.2d).
pub fn hide_meeting_prompt(app_handle: &AppHandle) {
    log::debug!("hide meeting prompt");
    let session_live = {
        let manager = app_handle.state::<SessionManager>();
        !matches!(manager.state(), SessionState::Idle | SessionState::Done)
    };
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let (width, height) = reset_to_pill();
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
        reposition_bottom_center(&window);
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
