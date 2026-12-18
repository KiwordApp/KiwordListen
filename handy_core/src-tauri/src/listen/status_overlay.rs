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
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Duration;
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
// The expanded panel spans the full work-area height (it pops upward from a
// Bottom pill / downward from a Top pill), so EXPANDED_HEIGHT is only the
// pre-monitor fallback — `overlay_rect` derives the real height from the
// target monitor.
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

/// The overlay's interactive region in CSS pixels relative to the webview
/// viewport, reported by the frontend as its pill/panel/card move or resize.
/// Everything outside it must stay click-through so the transparent window
/// never swallows clicks meant for whatever sits behind it. `None` until the
/// first report, in which case the poll leaves the window interactive (the
/// safe pre-fix behaviour) rather than risk a dead pill.
#[derive(Clone, Copy)]
struct HitRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

static HIT_RECT: Mutex<Option<HitRect>> = Mutex::new(None);

/// Click-through hit-test poll interval. Fast enough that the pill reacts to a
/// click as soon as the cursor reaches it, cheap enough to run continuously
/// (one cursor read plus one window-position read per tick).
const HIT_TEST_POLL_MS: u64 = 16;

/// Last ignore-cursor value applied to the window, so the poll only calls the
/// platform API on transitions instead of every tick.
static IGNORE_CURSOR_APPLIED: AtomicBool = AtomicBool::new(false);

/// Makes the overlay click-through except over its interactive region.
///
/// A transparent window is still a real OS window: on Windows (and macOS) it
/// keeps capturing the mouse across its whole rectangle even where the pixels
/// are transparent. Without this, the empty margins around the pill — the
/// right-aligned window is much wider/taller than the pill — swallow clicks on
/// whatever is behind them (FR-7 follow-up: the bottom-right corner became
/// unclickable). The window therefore ignores cursor events by default and
/// this poll re-enables them only while the cursor is inside the region the
/// webview reported.
fn start_click_through_poll(app_handle: &AppHandle) {
    let app = app_handle.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(HIT_TEST_POLL_MS));
        let Some(window) = app.get_webview_window(STATUS_OVERLAY_LABEL) else {
            continue;
        };
        let ignore = click_through_decision(&app, &window);
        if ignore != IGNORE_CURSOR_APPLIED.load(Ordering::Relaxed) {
            IGNORE_CURSOR_APPLIED.store(ignore, Ordering::Relaxed);
            if let Err(error) = window.set_ignore_cursor_events(ignore) {
                log::debug!("status overlay click-through toggle failed: {error}");
            }
        }
    });
}

/// Whether the overlay should currently ignore cursor events: `true` unless
/// the cursor sits inside the interactive region reported by the webview.
fn click_through_decision(app_handle: &AppHandle, window: &WebviewWindow) -> bool {
    let Some(rect) = *HIT_RECT.lock().unwrap_or_else(|e| e.into_inner()) else {
        return false;
    };
    let Some((cursor_x, cursor_y)) = crate::input::get_cursor_position(app_handle) else {
        return false;
    };
    let Ok(position) = window.outer_position() else {
        return false;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    // enigo reports physical coordinates on Windows but logical ones on
    // macOS/Linux (see `overlay::get_monitor_with_cursor`), while window
    // positions are always physical. Fold both into the cursor's space.
    #[cfg(target_os = "windows")]
    let (origin_x, origin_y, unit) = (position.x as f64, position.y as f64, scale);
    #[cfg(not(target_os = "windows"))]
    let (origin_x, origin_y, unit) = (
        position.x as f64 / scale,
        position.y as f64 / scale,
        1.0,
    );
    let left = origin_x + rect.x * unit;
    let top = origin_y + rect.y * unit;
    let inside = (cursor_x as f64) >= left
        && (cursor_x as f64) < left + rect.width * unit
        && (cursor_y as f64) >= top
        && (cursor_y as f64) < top + rect.height * unit;
    !inside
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

/// Inset from the usable desktop edges (right edge plus the top/bottom edge
/// the pill is anchored to), in logical pixels.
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
    /// Current Top/Bottom overlay edge. The webview lays the pill against
    /// this edge and grows the expanded panel away from it.
    pub overlay_position: OverlayPosition,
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
        Ok(_) => {
            // Keep the transparent margins click-through; the poll hands the
            // cursor back to the webview while it is over the pill/panel/card.
            start_click_through_poll(app_handle);
            log::debug!("Listen status overlay window created (hidden)");
        }
        Err(e) => log::error!("Failed to create Listen status overlay window: {e}"),
    }
}

/// Push the session state: shows/hides the overlay window per the coarse
/// state and broadcasts the event to every webview.
pub fn set_session_state(app_handle: &AppHandle, state: SessionState, mode: Option<SessionMode>) {
    let (overlay_visible, _, _) = app_handle.state::<SessionManager>().overlay_details();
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
    broadcast_session_state(app_handle, state, mode);
}

/// Broadcast the current session state without touching window visibility.
/// Shares the event shape with `set_session_state`; the position-change path
/// reuses it so a mid-session Top/Bottom switch re-lays out the webview.
fn broadcast_session_state(app_handle: &AppHandle, state: SessionState, mode: Option<SessionMode>) {
    let (overlay_visible, capture_source, mic_unavailable, mic_gate) = {
        let manager = app_handle.state::<SessionManager>();
        let (visible, source, unavailable) = manager.overlay_details();
        (visible, source, unavailable, manager.mic_gate_state())
    };
    let _ = ListenSessionStateEvent {
        overlay_visible,
        mic_unavailable,
        capture_source,
        state,
        mode,
        mic_gated: mic_gate.map(|(gated, _)| gated),
        mic_auto_suspended: mic_gate.filter(|(gated, _)| *gated).map(|(_, auto)| auto),
        overlay_position: settings::get_settings(app_handle).overlay_position,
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
/// panel. The pill's edge stays anchored and the panel grows away from it —
/// upward when the pill sits at the Bottom edge, downward at the Top —
/// spanning the full work-area height (design D2, FR-2/FR-8).
#[tauri::command]
#[specta::specta]
pub fn set_listen_status_overlay_expanded(app_handle: AppHandle, expanded: bool) {
    // Store the form first so the reposition below uses the new geometry.
    set_form(if expanded {
        OverlayForm::Expanded
    } else {
        OverlayForm::Pill
    });
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        // Single layout source: overlay_rect owns the size (including the
        // full-height expanded panel), so no separate set_size here.
        let _ = reposition_status_overlay(&window);
    }
}

/// Report the overlay's interactive region (CSS pixels relative to the
/// overlay viewport) so the click-through poll keeps exactly this area
/// interactive. An empty rectangle clears it, handing the whole window back to
/// the click-through default.
#[tauri::command]
#[specta::specta]
pub fn set_listen_status_overlay_hit_rect(x: f64, y: f64, width: f64, height: f64) {
    let rect = (width > 0.0 && height > 0.0).then_some(HitRect {
        x,
        y,
        width,
        height,
    });
    *HIT_RECT.lock().unwrap_or_else(|e| e.into_inner()) = rect;
}

/// Compute the native rectangle entirely in the target monitor's physical
/// coordinates. The work area already excludes taskbars and docked panels.
/// The Top/Bottom edge follows the shared `overlay_position` setting so the
/// status overlay matches the recording overlay's placement (FR-7). The
/// overlay is right-aligned (never centered over the content area) and the
/// expanded panel spans the full work-area height.
fn overlay_rect(
    origin: (i32, i32),
    area: (u32, u32),
    scale: f64,
    form: OverlayForm,
    position: OverlayPosition,
) -> (tauri::PhysicalPosition<i32>, tauri::PhysicalSize<u32>) {
    let (w, h) = dimensions(form);
    let gap = (WORK_AREA_GAP * scale).round() as u32;
    let width = ((w * scale).round() as u32).min(area.0);
    // The expanded transcript fills the work area (minus the edge gaps) so it
    // reads as a full-height column; the compact forms keep their fixed
    // logical height.
    let height = match form {
        OverlayForm::Expanded => area.1.saturating_sub(gap * 2),
        _ => ((h * scale).round() as u32).min(area.1),
    };
    // Right-aligned: keep the overlay clear of the central content column
    // where Meeting/Dictation UIs live. Both edges share the same right edge.
    let x = origin.0 + area.0.saturating_sub(width + gap) as i32;
    let y = match position {
        OverlayPosition::Top => origin.1 + gap as i32,
        OverlayPosition::Bottom => origin.1 + area.1.saturating_sub(height + gap) as i32,
    };
    (tauri::PhysicalPosition::new(x, y), tauri::PhysicalSize::new(width, height))
}

/// Position the overlay along the configured edge (top/bottom) of the monitor
/// the main window sits on, right-aligned. Reads `overlay_position` so the
/// overlay follows Settings > Advanced > Overlay position.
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
/// changes so it tracks the new Top/Bottom edge immediately, then re-broadcast
/// the session state so the webview re-lays out (pill edge + panel growth
/// direction) for the new edge.
pub fn update_status_overlay_position(app_handle: &AppHandle) {
    if let Some(window) = app_handle.get_webview_window(STATUS_OVERLAY_LABEL) {
        let _ = reposition_status_overlay(&window);
    }
    let (state, mode) = {
        let manager = app_handle.state::<SessionManager>();
        (manager.state(), manager.mode())
    };
    broadcast_session_state(app_handle, state, mode);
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

    // The overlay is right-aligned (clear of the central content column) and
    // its bottom edge clears the taskbar on a scaled secondary monitor placed
    // to the left of the primary (negative origin).
    #[test]
    fn overlay_is_right_aligned_and_clears_taskbar_on_scaled_secondary_monitor() {
        let origin = (-1920, -120);
        let area = (1920, 984);
        let scale = 1.5;
        let gap = (WORK_AREA_GAP * scale) as i32; // 18 logical -> physical
        for form in [OverlayForm::Pill, OverlayForm::Expanded, OverlayForm::Prompt] {
            let (p, size) = overlay_rect(origin, area, scale, form, OverlayPosition::Bottom);
            // Right edge clears the work area's right edge by the gap.
            assert_eq!(p.x + size.width as i32, origin.0 + area.0 as i32 - gap);
            // Bottom edge sits the gap above the work area's bottom edge.
            assert_eq!(p.y + size.height as i32, origin.1 + area.1 as i32 - gap);
        }
        // The expanded panel spans the full work-area height (minus both gaps).
        let (_, expanded) =
            overlay_rect(origin, area, scale, OverlayForm::Expanded, OverlayPosition::Bottom);
        assert_eq!(expanded.height, area.1 - (gap as u32) * 2);
        // The compact forms keep their logical height and never fill it.
        let (_, pill) =
            overlay_rect(origin, area, scale, OverlayForm::Pill, OverlayPosition::Bottom);
        assert_eq!(pill.height, (STATUS_HEIGHT * scale).round() as u32);
    }

    // A work area narrower than the requested width clamps the overlay to fit
    // (still right-aligned with the edge gap).
    #[test]
    fn overlay_clamps_to_a_narrow_work_area() {
        let (p, size) = overlay_rect(
            (48, 10),
            (400, 240),
            2.0,
            OverlayForm::Expanded,
            OverlayPosition::Bottom,
        );
        assert_eq!(size.width, 400);
        assert_eq!(size.height, 240 - 24 * 2); // area height - 2 * gap
        // Too narrow for the edge gap: the overlay pins to the area's left
        // edge and spans its full width instead of overflowing.
        assert_eq!(p.x + size.width as i32, 48 + 400);
    }

    // The overlay honors the shared Overlay position setting: Top anchors to
    // the top edge, Bottom to the bottom edge; both are right-aligned.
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

        // Both edges share the same right-aligned x.
        assert_eq!(top.x, bottom.x);
        assert_eq!(top.x + size.width as i32, 1920 - WORK_AREA_GAP as i32);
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
