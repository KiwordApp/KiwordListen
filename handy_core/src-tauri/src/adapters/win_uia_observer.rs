// Windows UI Automation implementation of `MeetingObserver`.
//
// Listens to the accessibility tree of the meeting window (Microsoft Teams
// first, per design.md §6.4: one target app end-to-end before widening) and
// reports speaker activity as `SpeakerEvent`s. Per FR-4 this is a pure UIA
// resolver: only names the meeting app itself exposes are trusted — no voice
// matching, no name guessing.
//
// Channels wired (docs/tech/speacker_resolver_pipeline.md §4-5):
// - `UIA_LiveRegionChangedEventId`: Teams announces "Alex Smith is speaking"
//   live regions from the floating call bar.
// - `UIA_AriaPropertiesPropertyId` changes: alternative announce channel on
//   some Teams builds.
// - Gallery-tile polling: Teams exposes each participant as a MenuItem (the
//   local user's tile may be an Image) whose name reads "John Chen, video is
//   on, Unmuted, ..." or, on current builds, "John Chen, Has control of
//   production tools, ...". The announce channels stay silent in
//   content-share layouts, so the worker polls the tiles and emits
//   unmuted/muted transitions as speaker events.
// - Self-tile mic fast path: Teams rewrites the local user's tile name on
//   every in-app mute/unmute, so a name-change callback on that tile emits
//   the `Microphone` event immediately instead of waiting up to
//   `ROSTER_POLL_MS` for the next poll (the overlay mic badge and the auto
//   mic gate track it live).

use core::ffi::c_void;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use tokio::sync::mpsc;
use windows::core::{implement, Ref};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, IAgileObject,
    IAgileObject_Impl, SAFEARRAY,
};
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VT_I4, VARIANT};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationEventHandler,
    IUIAutomationEventHandler_Impl, IUIAutomationPropertyChangedEventHandler,
    IUIAutomationPropertyChangedEventHandler_Impl, TreeScope, TreeScope_Children,
    TreeScope_Descendants, TreeScope_Subtree, UIA_AriaPropertiesPropertyId,
    UIA_ControlTypePropertyId, UIA_EVENT_ID, UIA_ImageControlTypeId, UIA_LiveRegionChangedEventId, UIA_MenuItemControlTypeId,
    UIA_ItemStatusPropertyId, UIA_NamePropertyId, UIA_ProcessIdPropertyId, UIA_PROPERTY_ID, UIA_TextControlTypeId,
};

use super::{MeetingObserver, SpeakerEvent, SpeakerSignal};
use std::collections::HashMap;

/// How often the observer worker checks whether the session dropped the event
/// channel; bounds worker shutdown latency.
const OBSERVER_POLL_MS: u64 = 500;

/// How often the worker polls the gallery tiles for participant state.
/// Mic state is the only per-participant signal Teams exposes in share
/// layouts; short polls tighten both the detection latency and the
/// backdating window of [`roster_transitions`].
const ROSTER_POLL_MS: u64 = 2000;

/// How often the worker re-runs window discovery while no participant tile
/// has ever been seen. A listen session typically starts on the pre-join
/// screen or the Teams main window (both tile-less); the real meeting window
/// only appears after the user joins, so observation must re-bind to it.
const WINDOW_RESCAN_MS: u64 = 10_000;

/// Shared state behind the two COM callback interfaces.
struct HandlerShared {
    tx: mpsc::Sender<SpeakerEvent>,
    /// Monotonic origin for `SpeakerEvent::timestamp_ms`. The audio path and
    /// the observer are both started by the session at the same instant, so
    /// "ms since observe() started" matches the segment timeline (P1).
    t0: Instant,
    /// Last mic state the self-tile fast path reported: 0 unknown, 1 open,
    /// 2 muted. Teams fires a burst of name changes around one mute toggle,
    /// so this dedupes to the actual transitions (see
    /// `HandlePropertyChangedEvent`).
    self_mic: AtomicU8,
}

#[implement(
    IUIAutomationEventHandler,
    IUIAutomationPropertyChangedEventHandler,
    IAgileObject
)]
struct UiaEventHandler {
    shared: Arc<HandlerShared>,
}

// Marker interface: no methods to implement, but the macro still requires the
// (empty) `_Impl` impl to build the vtable.
impl IAgileObject_Impl for UiaEventHandler_Impl {}

impl UiaEventHandler_Impl {
    /// Common body for both callback flavors: read the element's name and
    /// forward a `SpeakerEvent` when it matches the Teams announce patterns.
    fn report(&self, sender: Ref<'_, IUIAutomationElement>, changed: Option<&str>) {
        // Runs on a UIA worker thread (never inside the tokio runtime), so
        // blocking_send is safe. A closed channel means the session ended;
        // the worker polls the same condition and shuts down.
        let Ok(element) = sender.ok() else {
            return;
        };
        let Ok(name) = (unsafe { element.CurrentName() }) else {
            return;
        };
        let text = name.to_string();
        let Some((speaker_name, is_speaking)) = teams_announcement(&text, changed) else {
            return;
        };
        log::info!(
            "UIA speaker event: {speaker_name} {}",
            if is_speaking { "started speaking" } else { "stopped speaking" }
        );
        let _ = self.shared.tx.blocking_send(SpeakerEvent {
            signal: SpeakerSignal::ActiveSpeaker,
            timestamp_ms: self.shared.t0.elapsed().as_millis() as u64,
            speaker_name,
            is_speaking,
            // Announce channels never know about the self tile.
            is_self: false,
        });
    }

    /// Fast path for the local user's own tile: Teams rewrites its name on
    /// every in-app mute/unmute, so a name change here reports the mic state
    /// immediately rather than waiting up to `ROSTER_POLL_MS` for the roster
    /// poll. The overlay mic badge and the auto mic gate both key off this
    /// `Microphone` event. `self_mic` dedupes Teams' burst of name changes
    /// around one toggle down to the actual transition.
    fn report_self_mic(&self, speaker_name: &str, mic_open: bool) {
        let state = if mic_open { 1u8 } else { 2u8 };
        if self.shared.self_mic.swap(state, Ordering::Relaxed) == state {
            return;
        }
        log::info!(
            "UIA self mic event: {speaker_name} {}",
            if mic_open { "unmuted" } else { "muted" }
        );
        let _ = self.shared.tx.blocking_send(SpeakerEvent {
            signal: SpeakerSignal::Microphone,
            timestamp_ms: self.shared.t0.elapsed().as_millis() as u64,
            speaker_name: speaker_name.to_string(),
            is_speaking: mic_open,
            is_self: true,
        });
    }
}

impl IUIAutomationEventHandler_Impl for UiaEventHandler_Impl {
    fn HandleAutomationEvent(
        &self,
        sender: Ref<'_, IUIAutomationElement>,
        _eventid: UIA_EVENT_ID,
    ) -> windows::core::Result<()> {
        self.report(sender, None);
        Ok(())
    }
}

impl IUIAutomationPropertyChangedEventHandler_Impl for UiaEventHandler_Impl {
    fn HandlePropertyChangedEvent(
        &self,
        sender: Ref<'_, IUIAutomationElement>,
        propertyid: UIA_PROPERTY_ID,
        newvalue: &VARIANT,
    ) -> windows::core::Result<()> {
        let changed = windows::core::BSTR::try_from(newvalue).ok().map(|s| s.to_string());
        // Self-tile mic fast path: Teams flips the local user's tile name on
        // every mute/unmute, so react here instead of waiting for the next
        // roster poll. Only the self tile carries the "Myself video" prefix
        // (`is_self`), so unrelated name changes never hit this path.
        if propertyid == UIA_NamePropertyId {
            if let Some((name, mic_open, true)) = changed.as_deref().and_then(parse_tile_speaker) {
                self.report_self_mic(&name, mic_open);
                return Ok(());
            }
        }
        if propertyid == UIA_NamePropertyId && changed.as_deref().is_none_or(|name| {
            parse_speaker_text(name).is_none() && !name.split(", ").skip(1).any(|s| tile_speaking_status(s).is_some())
        }) { return Ok(()); }
        self.report(sender, changed.as_deref());
        Ok(())
    }
}

/// Announce suffix patterns per locale, longest variants first so e.g.
/// "已停止发言" is not left partially stripped as "… 已". The English
/// patterns keep their leading space; Chinese has no separator between the
/// name and the suffix. `bool` = is_speaking.
const SPEAKER_SUFFIXES: &[(&[&str], bool)] = &[
    (&[" is speaking"], true),
    (&[" stopped speaking"], false),
    (&["正在发言", "正在说话", "正在讲话"], true),
    (
        &[
            "已停止发言",
            "停止了发言",
            "已停止说话",
            "停止了说话",
            "停止发言",
            "停止说话",
        ],
        false,
    ),
];

/// Extract `(speaker, is_speaking)` from a Teams live-region text.
///
/// English patterns: "Alex Smith is speaking" / "Alex Smith stopped
/// speaking". Chinese (zh-CN) patterns: "张三 正在发言" / "张三 已停止发言".
fn parse_speaker_text(text: &str) -> Option<(String, bool)> {
    let trimmed = text.trim();
    for (suffixes, is_speaking) in SPEAKER_SUFFIXES {
        for suffix in *suffixes {
            if let Some(name) = trimmed.strip_suffix(suffix) {
                let name = name.trim();
                if !name.is_empty() {
                    return Some((name.to_string(), *is_speaking));
                }
            }
        }
    }
    None
}

/// Only explicit speech markers count. Selection, focus and spotlight do not.
fn tile_speaking_status(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "speaking" | "active speaker" | "正在发言" | "正在讲话" | "正在说话" => Some(true),
        "not speaking" | "stopped speaking" | "已停止发言" => Some(false),
        _ => None,
    }
}

fn aria_label(properties: &str) -> Option<&str> {
    properties.split(';').find_map(|field| {
        let (key, value) = field.split_once('=')?;
        key.trim().eq_ignore_ascii_case("label").then_some(value.trim())
    })
}

fn teams_announcement(name: &str, changed: Option<&str>) -> Option<(String, bool)> {
    if let Some(value) = changed {
        let label = aria_label(value).or_else(|| (!value.contains('=')).then_some(value));
        if let Some(label) = label {
            if let (Some((name, _, _)), Some(active)) = (parse_tile_speaker(name), tile_speaking_status(label)) {
                return Some((name, active));
            }
            if parse_tile_speaker(label).is_none() {
                if let Some(state) = parse_speaker_text(label) { return Some(state); }
            }
        }
    }
    if let Some((participant, _, _)) = parse_tile_speaker(name) {
        return Some((participant, name.split(", ").skip(1).find_map(tile_speaking_status)?));
    }
    parse_speaker_text(name)
}

/// Gallery-tile metadata tokens proving a MenuItem/Image name is a roster
/// tile rather than an unrelated menu entry. Matched case-insensitively
/// against comma-separated segments; zh-CN variants mirror the English ones.
///
/// Real Teams tile names observed in the wild:
/// - "John Chen, video is on, Unmuted" (legacy builds)
/// - "David Zhuang, Has control of production tools, Context menu is
///   available" (current builds: an unmuted tile carries no mic token at all)
/// - "Jazz Zhang, Has control of production tools, muted, Context menu is
///   available" (only muted tiles name their mic state)
/// - self tile: "Myself video, Kevin Cheng, ..., Muted, Has context menu"
///
/// Deliberately excludes the generic "Has context menu" / "Context menu is
/// available" suffix: UIA appends it to any context-menu element, so honoring
/// it would leak unrelated MenuItem/Image controls in as participants. The
/// local user's tile is instead accepted by its "Myself video" prefix (see
/// [`parse_tile_speaker`]), which no other element carries.
const TILE_METADATA_TOKENS: &[&str] = &[
    "video is on",
    "video is off",
    "unmuted",
    "muted",
    // Odd but confirmed phrasing Teams leaks into tile accessibility names.
    "has control of production tools",
    "视频已打开",
    "视频已关闭",
    "已取消静音",
    "已静音",
];

/// Extract `(participant, mic_open, is_self)` from a Teams gallery-tile
/// name.
///
/// The display name is the first comma-separated segment (after the optional
/// "Myself video" prefix on the local user's tile — `is_self` reports whether
/// that prefix was present). A name is accepted when the "Myself video"
/// prefix is present, or when a later segment hits a
/// [`TILE_METADATA_TOKENS`] entry, so unrelated menu items cannot leak in as
/// participants. The prefix alone is proof enough: on current Teams an
/// unmuted self tile may carry no mic token and only the generic
/// "Has context menu" suffix, which is not a usable token.
///
/// `mic_open` semantics: Teams only labels tiles explicitly
/// ("Unmuted"/"muted") and current builds mark only the muted ones, so a
/// roster tile without any mic token counts as open. Note mic open is *not*
/// speech: [`roster_transitions`] only treats a muted -> open transition as
/// the start of a speaking span.
fn parse_tile_speaker(text: &str) -> Option<(String, bool, bool)> {
    let mut tokens: Vec<&str> = text.trim().split(", ").collect();
    let mut is_self = false;
    if let Some(first) = tokens.first() {
        if first.eq_ignore_ascii_case("myself video") {
            is_self = true;
            tokens.remove(0);
        }
    }
    // The display name is always the first segment; every later segment is
    // Teams metadata (mic/camera state, "Has control of production tools",
    // "Context menu", ...). (A display name containing ", " would be
    // truncated — accepted tradeoff, it is how Teams itself delimits tile
    // metadata.)
    let name = tokens.first()?.trim().to_string();
    let mut is_speaking = true;
    let mut saw_metadata = is_self;
    for token in tokens.iter().skip(1) {
        let lower = token.trim().to_lowercase();
        if TILE_METADATA_TOKENS.contains(&lower.as_str()) {
            saw_metadata = true;
        }
        match lower.as_str() {
            "muted" | "已静音" => is_speaking = false,
            "unmuted" | "已取消静音" => is_speaking = true,
            _ => {}
        }
    }
    if !saw_metadata || name.is_empty() {
        return None;
    }
    Some((name, is_speaking, is_self))
}

/// Scan the meeting window subtree for gallery-tile participants, deduped by
/// display name (gallery and spotlight views duplicate tiles). Participant
/// tiles are MenuItems, except the local user's own tile which some Teams
/// builds expose as an Image ("Myself video, ..."). Each entry is
/// `(name, mic_open, is_self)`.
unsafe fn scan_tile_roster(
    automation: &IUIAutomation,
    root: &IUIAutomationElement,
    mut on_highlight: impl FnMut(&str, bool, bool),
) -> Result<Vec<(String, bool, bool)>> {
    let menu_cond = automation
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_MenuItemControlTypeId.0),
        )
        .map_err(|e| anyhow!("CreatePropertyCondition(ControlType) failed: {e}"))?;
    let image_cond = automation
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_ImageControlTypeId.0),
        )
        .map_err(|e| anyhow!("CreatePropertyCondition(ControlType) failed: {e}"))?;
    let tiles = automation
        .CreateOrCondition(&menu_cond, &image_cond)
        .map_err(|e| anyhow!("CreateOrCondition(MenuItem, Image) failed: {e}"))?;
    let matches = root
        .FindAll(TreeScope_Descendants, &tiles)
        .map_err(|e| anyhow!("FindAll(MenuItem) failed: {e}"))?;
    // Teams may put the speaking badge inside the tile instead of on the
    // participant's accessible name. Scope badge names to their own tile.
    let mut badge = automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from("Speaking"))?;
    for name in ["Active speaker", "正在讲话", "正在发言", "正在说话"] {
        let variant = automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(name))?;
        badge = automation.CreateOrCondition(&badge, &variant)?;
    }
    let mut roster: Vec<(String, bool, bool)> = Vec::new();
    for i in 0..matches.Length().unwrap_or(0) {
        let Ok(item) = matches.GetElement(i) else {
            continue;
        };
        let Ok(name) = item.CurrentName() else {
            continue;
        };
        let text = name.to_string();
        if let Some((speaker, speaking, is_self)) = parse_tile_speaker(&text) {
            let status = text.split(", ").skip(1).find_map(tile_speaking_status)
                .or_else(|| item.CurrentItemStatus().ok().and_then(|v| tile_speaking_status(&v.to_string())))
                .or_else(|| item.CurrentAriaProperties().ok().and_then(|v| {
                    let (who, active) = teams_announcement(&text, Some(&v.to_string()))?;
                    (who == speaker).then_some(active)
                }))
                .or_else(|| item.FindFirst(TreeScope_Descendants, &badge).ok().map(|_| true));
            if let Some(active) = status { on_highlight(&speaker, active, is_self); }
            match roster.iter_mut().find(|(known, _, _)| known == &speaker) {
                Some((_, known_speaking, known_self)) => {
                    *known_speaking |= speaking;
                    *known_self |= is_self;
                }
                None => roster.push((speaker, speaking, is_self)),
            }
        }
    }
    Ok(roster)
}

/// The sole remote participant of a roster, when the layout exposes exactly
/// one and its microphone is open.
///
/// A compact Teams layout (a 1:1 call, or the single tile Teams shows beside
/// shared content) carries no speaking badge, so the announce and badge
/// channels stay silent and every remote line falls back to `Speaker N`. With
/// only one remote possible, an open microphone on it is the only candidate
/// for remote speech. Two or more remotes carry no such evidence — the tile
/// order says nothing about who is talking.
fn sole_open_remote(roster: &[(String, bool, bool)]) -> Option<&str> {
    let mut remotes = roster.iter().filter(|(_, _, is_self)| !*is_self);
    match (remotes.next(), remotes.next()) {
        (Some((name, true, _)), None) => Some(name.as_str()),
        _ => None,
    }
}

/// Poll the gallery tiles once and emit `SpeakerEvent`s for mic-state
/// transitions since the previous poll. Returns how many participant tiles
/// the scan saw (0 also covers scan failures) — the worker uses that as the
/// "the gallery moved elsewhere" re-bind signal.
fn emit_roster_transitions(
    reg: &UiaRegistration,
    tx: &mpsc::Sender<SpeakerEvent>,
    t0: Instant,
    prev_open: &mut HashMap<String, (bool, bool)>,
    previous_highlights: &mut HashMap<String, bool>,
) -> usize {
    let mut highlights = HashMap::new();
    let roster = unsafe {
        scan_tile_roster(&reg.automation, &reg.element, |name, active, is_self| {
            if active { highlights.insert(name.to_owned(), is_self); }
        })
    };
    // A compact layout (a 1:1 call, or the single tile Teams shows beside
    // shared content) carries no speaking badge, so the announce and badge
    // channels stay silent and every remote line would fall back to
    // `Speaker N`. With exactly one remote visible, its open microphone is
    // the only possible source of far-end speech, so treat that tile as the
    // active speaker: the session names its lines live and the auto-namer
    // scores the same evidence. Two or more remotes give the tile order no
    // such meaning, and no visible remote gives no evidence at all.
    if let Ok(roster) = &roster {
        if let Some(name) = sole_open_remote(roster) {
            highlights.insert(name.to_owned(), false);
        }
    }
    let now_ms = t0.elapsed().as_millis() as u64;
    for (name, is_self, active) in previous_highlights.iter()
        .filter(|(name, _)| !highlights.contains_key(*name))
        .map(|(n, s)| (n, s, false))
        .chain(highlights.iter().map(|(n, s)| (n, s, true))) {
        if previous_highlights.contains_key(name) != active {
            log::debug!("Teams speaker highlight: {name}, active={active}");
        }
        let _ = tx.blocking_send(SpeakerEvent {
            timestamp_ms: now_ms, speaker_name: name.clone(), is_speaking: active,
            is_self: *is_self, signal: SpeakerSignal::ActiveSpeaker,
        });
    }
    *previous_highlights = highlights;
    let Ok(roster) = roster else {
        // The bound window is gone: close the spans its tiles left open.
        let now_ms = t0.elapsed().as_millis() as u64;
        send_tile_events(tx, close_open_spans(prev_open, now_ms));
        return 0;
    };
    // Steady-state breadcrumb: without this, "no speaker names" reports
    // cannot distinguish an empty scan from a zero-transition roster.
    if !roster.is_empty() {
        let listed = roster
            .iter()
            .map(|(name, open, is_self)| {
                let state = if *open { "open" } else { "muted" };
                if *is_self {
                    format!("{name}=self,{state}")
                } else {
                    format!("{name}={state}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        log::debug!("UIA roster poll: {listed}");
    }
    let now_ms = t0.elapsed().as_millis() as u64;
    send_tile_events(tx, roster_transitions(&roster, prev_open, now_ms));
    roster.len()
}

/// Pure mic-transition diff (unit-testable). `roster` entries are
/// `(name, mic_open, is_self)`; `prev_open` maps name -> `(mic_open,
/// is_self)` from the previous poll, updated in place.
///
/// A span may open on a muted -> open transition and on the first sighting
/// of an open mic: new Teams labels only muted tiles, so most participants
/// are born "open" and a meeting without any mute toggle would otherwise
/// never produce a single event — every segment would fall back to Unknown
/// Speaker. Open events are backdated by one poll interval: the state
/// actually arose somewhere inside `(last_poll, now]`. The open span is a
/// candidate, not proof of speech; later transitions and leaves refine
/// attribution. Close events (muted, or tile left) use the poll time —
/// trailing silence wrongly attributed is far less harmful than clipping
/// the span start.
///
/// A muted tile on first sight emits a zero-length "stopped" event: it
/// opens no span but names the tile once. For the local user that names
/// them, which the near/far side rule and the auto mic gate both start
/// from — a session that begins muted would otherwise record the mic
/// until the first unmute. For a remote it records a silently present
/// participant, so the roster the app builds to know who was in the
/// meeting is complete.
fn roster_transitions(
    roster: &[(String, bool, bool)],
    prev_open: &mut HashMap<String, (bool, bool)>,
    now_ms: u64,
) -> Vec<SpeakerEvent> {
    let started_at = now_ms.saturating_sub(ROSTER_POLL_MS);
    let mut events = Vec::new();
    for (name, open, is_self) in roster {
        match prev_open.get(name) {
            // First sighting of an open mic: open a backdated span.
            None if *open => events.push(SpeakerEvent {
                signal: SpeakerSignal::Microphone,
                timestamp_ms: started_at,
                speaker_name: name.clone(),
                is_speaking: true,
                is_self: *is_self,
            }),
            // First sighting while muted (self or remote): report once so the
            // roster names every participant, silently present ones included
            // (the participants list is built from these). It opens no span,
            // so attribution is unchanged; for the local user it also names
            // them, which the near/far side rule and the auto mic gate both
            // start from — a session that begins muted would otherwise record
            // the mic until the first unmute.
            None => events.push(SpeakerEvent {
                signal: SpeakerSignal::Microphone,
                timestamp_ms: now_ms,
                speaker_name: name.clone(),
                is_speaking: false,
                is_self: *is_self,
            }),
            Some(&(false, _)) if *open => events.push(SpeakerEvent {
                signal: SpeakerSignal::Microphone,
                timestamp_ms: started_at,
                speaker_name: name.clone(),
                is_speaking: true,
                is_self: *is_self,
            }),
            Some(&(true, _)) if !*open => events.push(SpeakerEvent {
                signal: SpeakerSignal::Microphone,
                timestamp_ms: now_ms,
                speaker_name: name.clone(),
                is_speaking: false,
                is_self: *is_self,
            }),
            _ => {}
        }
        prev_open.insert(name.clone(), (*open, *is_self));
    }
    for (name, &(open, is_self)) in prev_open.iter() {
        if open && !roster.iter().any(|(known, _, _)| known == name) {
            events.push(SpeakerEvent {
                signal: SpeakerSignal::Microphone,
                timestamp_ms: now_ms,
                speaker_name: name.clone(),
                is_speaking: false,
                is_self,
            });
        }
    }
    prev_open.retain(|name, _| roster.iter().any(|(known, _, _)| known == name));
    events
}

/// Close every span still open in `prev_open` at `now_ms` and reset the
/// baseline, as if every tile left at once. For when the bound window's
/// tiles stop being observable — the window vanished (its scans fail) or
/// observation re-binds to another window: their mute/leave transitions
/// will never be seen, so the spans would otherwise stay open until the
/// session ends and win every later segment.
fn close_open_spans(
    prev_open: &mut HashMap<String, (bool, bool)>,
    now_ms: u64,
) -> Vec<SpeakerEvent> {
    roster_transitions(&[], prev_open, now_ms)
}

/// Log and forward tile events to the session.
fn send_tile_events(tx: &mpsc::Sender<SpeakerEvent>, events: Vec<SpeakerEvent>) {
    for event in events {
        log::info!(
            "UIA tile event: {} {}",
            event.speaker_name,
            if event.is_speaking {
                "unmuted"
            } else {
                "muted or left"
            }
        );
        let _ = tx.blocking_send(event);
    }
}

/// Registration state kept alive for the whole observe session so the
/// handlers stay referenced and can be removed on shutdown.
struct UiaRegistration {
    automation: IUIAutomation,
    element: IUIAutomationElement,
    event_handler: IUIAutomationEventHandler,
    prop_handler: IUIAutomationPropertyChangedEventHandler,
    prop_registered: bool,
}

/// Runs on a dedicated OS thread: COM setup, meeting window lookup, handler
/// registration, then waits until the session drops the event receiver.
/// Sends exactly one message on `ready_tx`: `Ok(())` once observation is
/// live, or `Err` on any setup failure.
unsafe fn observe_worker(
    process_id: u32,
    tx: mpsc::Sender<SpeakerEvent>,
    t0: Instant,
    ready_tx: tokio::sync::oneshot::Sender<Result<()>>,
) {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

    match register_observation(process_id, tx.clone(), t0) {
        Ok(mut reg) => {
            let _ = ready_tx.send(Ok(()));
            // Stay registered until the session drops its event receiver.
            // The announce channels stay silent in many layouts, so poll the
            // gallery tiles meanwhile and emit unmuted/muted transitions.
            // Seeding the deadline with one full interval makes the first
            // poll fire immediately.
            let mut last_roster_poll = Instant::now() - Duration::from_millis(ROSTER_POLL_MS);
            let mut last_window_rescan = Instant::now();
            let mut prev_open: HashMap<String, (bool, bool)> = HashMap::new();
            let mut highlights = HashMap::new();
            while !tx.is_closed() {
                std::thread::sleep(Duration::from_millis(OBSERVER_POLL_MS));
                if last_roster_poll.elapsed() < Duration::from_millis(ROSTER_POLL_MS) {
                    continue;
                }
                last_roster_poll = Instant::now();
                let tiles = emit_roster_transitions(&reg, &tx, t0, &mut prev_open, &mut highlights);
                // Two re-bind triggers, both throttled: (a) the session may
                // start on a tile-less window (pre-join screen or the Teams
                // main window) before the meeting window exists; (b) once
                // bound, the bound window loses its tiles when Teams moves
                // the gallery into a different window (e.g. the compact
                // floating window Teams pops up while content is shared).
                // Either way a zero-tile poll means discovery must re-run so
                // observation follows the gallery's current window.
                if last_window_rescan.elapsed() < Duration::from_millis(WINDOW_RESCAN_MS)
                    || tiles > 0
                {
                    continue;
                }
                last_window_rescan = Instant::now();
                match find_process_element(&reg.automation, process_id) {
                    Ok(element) if !same_element(&element, &reg.element) => {
                        // Register the new window first; only on success
                        // drop the old handlers (failed migration keeps the
                        // current registration intact).
                        match register_on_element(&reg.automation, &element, process_id, tx.clone(), t0) {
                            Ok(new_reg) => {
                                log::info!("UIA re-bound observation to the meeting window");
                                unregister_observation(&reg);
                                reg = new_reg;
                                // Fresh window: close what the old one left
                                // open, then seed a new tile baseline.
                                let now_ms = t0.elapsed().as_millis() as u64;
                                send_tile_events(&tx, close_open_spans(&mut prev_open, now_ms));
                            }
                            Err(e) => log::warn!("UIA window re-bind failed: {e:#}"),
                        }
                    }
                    Ok(_) => {}
                    Err(e) => log::debug!("UIA window rescan failed: {e:#}"),
                }
            }
            unregister_observation(&reg);
        }
        Err(e) => {
            let _ = ready_tx.send(Err(e));
        }
    }
}

unsafe fn register_observation(
    process_id: u32,
    tx: mpsc::Sender<SpeakerEvent>,
    t0: Instant,
) -> Result<UiaRegistration> {
    let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        .map_err(|e| anyhow!("CoCreateInstance(CUIAutomation) failed: {e}"))?;
    let element = find_process_element(&automation, process_id)?;
    register_on_element(&automation, &element, process_id, tx, t0)
}

/// Register the announce handlers on an already-located window element.
/// Split from [`register_observation`] so the worker can re-bind to the
/// meeting window when it appears after the session started.
unsafe fn register_on_element(
    automation: &IUIAutomation,
    element: &IUIAutomationElement,
    process_id: u32,
    tx: mpsc::Sender<SpeakerEvent>,
    t0: Instant,
) -> Result<UiaRegistration> {
    let window_name = element
        .CurrentName()
        .map(|n| n.to_string())
        .unwrap_or_else(|_| "<unnamed>".into());
    log::info!("UIA observing process {process_id} window {window_name:?}");

    let shared = Arc::new(HandlerShared {
        tx,
        t0,
        self_mic: AtomicU8::new(0),
    });
    let event_handler: IUIAutomationEventHandler = UiaEventHandler {
        shared: shared.clone(),
    }
    .into();
    let prop_handler: IUIAutomationPropertyChangedEventHandler = UiaEventHandler { shared }.into();

    automation
        .AddAutomationEventHandler(
            UIA_LiveRegionChangedEventId,
            element,
            TreeScope_Subtree,
            None,
            &event_handler,
        )
        .map_err(|e| anyhow!("AddAutomationEventHandler(LiveRegionChanged) failed: {e}"))?;

    // Property-change is best effort: the live region channel is the primary
    // signal and some Teams builds never touch ARIA properties.
    let prop_registered = match property_array(&[
        UIA_AriaPropertiesPropertyId, UIA_NamePropertyId, UIA_ItemStatusPropertyId,
    ]) {
        Ok(props) => {
            let ok = automation
                .AddPropertyChangedEventHandler(
                    element,
                    TreeScope_Subtree,
                    None,
                    &prop_handler,
                    props,
                )
                .is_ok();
            let _ = SafeArrayDestroy(props);
            ok
        }
        Err(_) => false,
    };
    log::info!(
        "UIA channels registered on process {process_id}: LiveRegionChanged=yes, \
         speaking properties={}",
        if prop_registered { "yes" } else { "no" }
    );

    Ok(UiaRegistration {
        automation: automation.clone(),
        element: element.clone(),
        event_handler,
        prop_handler,
        prop_registered,
    })
}

/// Remove the announce handlers of a previous registration.
unsafe fn unregister_observation(reg: &UiaRegistration) {
    let _ = reg.automation.RemoveAutomationEventHandler(
        UIA_LiveRegionChangedEventId,
        &reg.element,
        &reg.event_handler,
    );
    if reg.prop_registered {
        let _ = reg
            .automation
            .RemovePropertyChangedEventHandler(&reg.element, &reg.prop_handler);
    }
}

/// Whether two UIA elements point at the same window. Prefers the stable
/// native window handle; WebView2 hosts do not always expose one, so the
/// accessible name is the fallback.
fn same_element(a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
    let handle = |el: &IUIAutomationElement| unsafe { el.CurrentNativeWindowHandle() }.ok();
    if let (Some(x), Some(y)) = (handle(a), handle(b)) {
        return x == y;
    }
    let name =
        |el: &IUIAutomationElement| unsafe { el.CurrentName() }.ok().map(|n| n.to_string());
    match (name(a), name(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Build the VT_I4 SAFEARRAY of property ids that
/// `IUIAutomation::AddPropertyChangedEventHandler` expects. The caller owns
/// the returned array and must `SafeArrayDestroy` it.
unsafe fn property_array(ids: &[UIA_PROPERTY_ID]) -> Result<*mut SAFEARRAY> {
    let psa = SafeArrayCreateVector(VT_I4, 0, ids.len() as u32);
    if psa.is_null() {
        bail!("SafeArrayCreateVector failed");
    }
    for (i, id) in ids.iter().enumerate() {
        let index = i as i32;
        let value = id.0;
        let hr = SafeArrayPutElement(psa, &index, &value as *const i32 as *const c_void);
        if hr.is_err() {
            let _ = SafeArrayDestroy(psa);
            bail!("SafeArrayPutElement failed: {hr:?}");
        }
    }
    Ok(psa)
}

/// Locate the top-level window of the meeting process in the UIA tree.
unsafe fn find_process_element(
    automation: &IUIAutomation,
    process_id: u32,
) -> Result<IUIAutomationElement> {
    let root = automation
        .GetRootElement()
        .map_err(|e| anyhow!("GetRootElement failed: {e}"))?;
    let by_pid = automation
        .CreatePropertyCondition(UIA_ProcessIdPropertyId, &VARIANT::from(process_id as i32))
        .map_err(|e| anyhow!("CreatePropertyCondition(ProcessId) failed: {e}"))?;
    // A process can own several top-level windows (Teams: meeting window +
    // main window + Calendar + sharing bar) and neither Z-order nor raw
    // subtree size identifies the meeting (the Calendar window can dwarf a
    // compact meeting view). Pick the window that actually hosts gallery
    // tiles; fall back to the largest subtree when none parses any tile.
    let true_cond = automation
        .CreateTrueCondition()
        .map_err(|e| anyhow!("CreateTrueCondition failed: {e}"))?;
    // Top-level windows are children of the desktop root; descendants is the
    // slower fallback for apps that host their window deeper (e.g. WebView2).
    let mut candidates: Vec<IUIAutomationElement> = Vec::new();
    let collect = |scope: TreeScope, out: &mut Vec<IUIAutomationElement>| {
        if let Ok(arr) = root.FindAll(scope, &by_pid) {
            for i in 0..arr.Length().unwrap_or(0) {
                if let Ok(el) = arr.GetElement(i) {
                    out.push(el);
                }
            }
        }
    };
    collect(TreeScope_Children, &mut candidates);
    if candidates.is_empty() {
        collect(TreeScope_Descendants, &mut candidates);
    }
    if candidates.is_empty() {
        bail!("no window for process {process_id} found in the UIA tree");
    }

    let mut best: Option<(i32, i32, IUIAutomationElement)> = None;
    for (i, el) in candidates.into_iter().enumerate() {
        let name = el
            .CurrentName()
            .map(|n| n.to_string())
            .unwrap_or_else(|_| "<unnamed>".into());
        let descendants = el
            .FindAll(TreeScope_Descendants, &true_cond)
            .and_then(|found| found.Length())
            .unwrap_or(0);
        let tiles = unsafe { scan_tile_roster(automation, &el, |_, _, _| {}) }
            .map(|roster| roster.len() as i32)
            .unwrap_or(0);
        log::debug!(
            "UIA window candidate {i} for pid {process_id}: {name:?} descendants={descendants} tiles={tiles}"
        );
        if best.as_ref().map_or(true, |(bt, bd, _)| {
            tiles > *bt || (tiles == *bt && descendants > *bd)
        }) {
            best = Some((tiles, descendants, el));
        }
    }
    best.map(|(_, _, el)| el)
        .ok_or_else(|| anyhow!("no suitable window for process {process_id} found"))
}

/// Synchronous roster query; runs on a blocking thread because the caller is
/// async and the current thread may not be COM-initialized.
unsafe fn query_participants_sync(process_id: u32) -> Result<Vec<String>> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        .map_err(|e| anyhow!("CoCreateInstance(CUIAutomation) failed: {e}"))?;
    let element = find_process_element(&automation, process_id)?;
    let text_only = automation
        .CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_TextControlTypeId.0),
        )
        .map_err(|e| anyhow!("CreatePropertyCondition(ControlType) failed: {e}"))?;
    let matches = element
        .FindAll(TreeScope_Descendants, &text_only)
        .map_err(|e| anyhow!("FindAll(Text) failed: {e}"))?;

    // V1 roster heuristic: announcing speakers from live-region texts plus
    // currently unmuted gallery tiles (per-app panel parsing per design.md
    // §6.4).
    let mut names: Vec<String> = Vec::new();
    for i in 0..matches.Length().unwrap_or(0) {
        let Ok(item) = matches.GetElement(i) else {
            continue;
        };
        let Ok(name) = item.CurrentName() else {
            continue;
        };
        if let Some((speaker, true)) = parse_speaker_text(&name.to_string()) {
            if !names.contains(&speaker) {
                names.push(speaker);
            }
        }
    }
    for (name, speaking, _) in unsafe { scan_tile_roster(&automation, &element, |_, _, _| {}) }? {
        if speaking && !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// Reads Microsoft Teams accessibility signals, never another app's UI.
pub(super) struct TeamsObserver;

#[async_trait]
impl MeetingObserver for TeamsObserver {
    async fn observe(
        &self,
        process_id: u32,
        event_tx: mpsc::Sender<SpeakerEvent>,
    ) -> Result<()> {
        // Ready handshake mirrors the loopback adapter: observe() only
        // resolves once observation is live (or setup failed), then keeps
        // running until the session drops `event_tx`, which makes it usable
        // as the shutdown wait on the session side.
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<Result<()>>();
        let t0 = Instant::now();

        let worker = std::thread::Builder::new()
            .name("listen-uia-observer".into())
            .spawn(move || unsafe { observe_worker(process_id, event_tx, t0, ready_tx) })
            .map_err(|e| anyhow!("failed to spawn UIA observer worker: {e}"))?;

        ready_rx
            .await
            .map_err(|_| anyhow!("UIA observer worker died before observation started"))??;

        let _ = tokio::task::spawn_blocking(move || worker.join()).await;
        Ok(())
    }

    async fn query_visible_participants(&self, process_id: u32) -> Result<Vec<String>> {
        tokio::task::spawn_blocking(move || unsafe { query_participants_sync(process_id) })
            .await
            .map_err(|e| anyhow!("UIA roster query panicked: {e}"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_aria_update_uses_the_changed_label_not_the_mic_state() {
        let tile = "Alex, Unmuted, video is on";
        assert_eq!(teams_announcement(tile, Some("live=polite;label=Alex is speaking")), Some(("Alex".into(), true)));
        assert_eq!(teams_announcement(tile, Some("label=已停止发言")), Some(("Alex".into(), false)));
        assert_eq!(teams_announcement(tile, Some("selected=true;label=Unmuted")), None);
        assert_eq!(teams_announcement(tile, Some("description=Alex is speaking")), None);
        assert_eq!(teams_announcement("Alex, video is on, Speaking", None), Some(("Alex".into(), true)));
    }

    #[test]
    fn parses_speaking_suffix() {
        assert_eq!(
            parse_speaker_text("Alex Smith is speaking"),
            Some(("Alex Smith".to_string(), true))
        );
    }

    #[test]
    fn parses_stopped_suffix() {
        assert_eq!(
            parse_speaker_text("  Alex Smith stopped speaking "),
            Some(("Alex Smith".to_string(), false))
        );
    }

    #[test]
    fn parses_chinese_speaking_suffixes() {
        assert_eq!(
            parse_speaker_text("张三 正在发言"),
            Some(("张三".to_string(), true))
        );
        assert_eq!(
            parse_speaker_text("李四正在说话"),
            Some(("李四".to_string(), true))
        );
    }

    #[test]
    fn parses_gallery_tile() {
        assert_eq!(
            parse_tile_speaker("John Chen, video is on, Unmuted"),
            Some(("John Chen".to_string(), true, false))
        );
        assert_eq!(
            parse_tile_speaker("John Chen, video is off, Muted"),
            Some(("John Chen".to_string(), false, false))
        );
    }

    #[test]
    fn parses_current_teams_tiles_without_mic_token() {
        // Real names dumped from a live Teams meeting: unmuted remote tiles
        // carry no mic token at all, only muted tiles name their state.
        assert_eq!(
            parse_tile_speaker(
                "David Zhuang, Has control of production tools, Context menu is available"
            ),
            Some(("David Zhuang".to_string(), true, false))
        );
        assert_eq!(
            parse_tile_speaker(
                "Jazz Zhang, Has control of production tools, muted, Context menu is available"
            ),
            Some(("Jazz Zhang".to_string(), false, false))
        );
    }

    #[test]
    fn parses_self_gallery_tile() {
        assert_eq!(
            parse_tile_speaker("Myself video, Kevin Cheng, Unmuted, video is on"),
            Some(("Kevin Cheng".to_string(), true, true))
        );
        assert_eq!(
            parse_tile_speaker(
                "Myself video, Kevin Cheng, Has control of production tools, Muted, Has context menu"
            ),
            Some(("Kevin Cheng".to_string(), false, true))
        );
        // Current Teams: an unmuted self tile keeps only the generic
        // "Has context menu" suffix, which is not a metadata token. The
        // "Myself video" prefix alone must still admit it as an open self
        // tile — otherwise it would be dropped and the mic badge would stay
        // stuck on "muted".
        assert_eq!(
            parse_tile_speaker("Myself video, Kevin Cheng, Has context menu"),
            Some(("Kevin Cheng".to_string(), true, true))
        );
    }

    #[test]
    fn drops_metadata_segments_after_name() {
        assert_eq!(
            parse_tile_speaker("Kevin Cheng, Has control of production tools, Unmuted"),
            Some(("Kevin Cheng".to_string(), true, false))
        );
    }

    #[test]
    fn rejects_tile_without_state_tokens() {
        assert_eq!(parse_tile_speaker("John Chen"), None);
        assert_eq!(parse_tile_speaker("Unmute mic (Ctrl+Shift+M)"), None);
        // The generic context-menu suffix alone must not admit a non-self
        // element as a participant.
        assert_eq!(parse_tile_speaker("Share, Has context menu"), None);
    }

    #[test]
    fn sole_open_remote_only_names_a_lone_unmuted_participant() {
        let me = ("Kevin Cheng".to_string(), true, true);
        let remote = |name: &str, open: bool| (name.to_string(), open, false);
        // Exactly one remote, unmuted: the only possible far-end talker.
        assert_eq!(
            sole_open_remote(&[me.clone(), remote("David", true)]),
            Some("David")
        );
        // The lone remote is muted: no evidence names it.
        assert_eq!(sole_open_remote(&[me.clone(), remote("David", false)]), None);
        // Two remotes: the tile order says nothing about who talks.
        assert_eq!(
            sole_open_remote(&[me.clone(), remote("David", true), remote("Lucy", true)]),
            None
        );
        // Only the local user: no remote to name.
        assert_eq!(sole_open_remote(&[me]), None);
    }

    // --- roster_transitions ---

    fn roster(entries: &[(&str, bool)]) -> Vec<(String, bool, bool)> {
        entries
            .iter()
            .map(|(name, open)| (name.to_string(), *open, false))
            .collect()
    }

    fn event(name: &str, speaking: bool, at: u64) -> SpeakerEvent {
        SpeakerEvent {
            signal: SpeakerSignal::Microphone,
            timestamp_ms: at,
            speaker_name: name.to_string(),
            is_speaking: speaking,
            is_self: false,
        }
    }

    #[test]
    fn first_sighting_opens_backdated_span() {
        // New Teams labels only muted tiles, so an open mic on the first
        // poll must still open a (backdated) span; a muted tile opens none
        // but still reports once so the roster names it.
        let mut prev = HashMap::new();
        let events = roster_transitions(&roster(&[("Kevin", true), ("Jazz", false)]), &mut prev, 5_000);
        assert_eq!(
            events,
            vec![
                event("Kevin", true, 5_000 - ROSTER_POLL_MS),
                event("Jazz", false, 5_000),
            ]
        );
        assert_eq!(prev.get("Kevin"), Some(&(true, false)));
        assert_eq!(prev.get("Jazz"), Some(&(false, false)));
        // The steady muted state stays quiet afterwards.
        assert!(roster_transitions(&roster(&[("Kevin", true), ("Jazz", false)]), &mut prev, 7_000).is_empty());
    }

    #[test]
    fn muted_self_first_sighting_names_the_local_user() {
        // A muted self tile opens no span, but its first sighting must still
        // name the local user: the near/far side rule and the auto mic gate
        // both start from "who is me", and a session that begins muted would
        // otherwise record the mic until the first unmute. The muted remote
        // reports too (a silently present participant), opening no span.
        let mut prev = HashMap::new();
        let roster = vec![
            ("Kevin".to_string(), false, true),
            ("Jazz".to_string(), false, false),
        ];
        let events = roster_transitions(&roster, &mut prev, 5_000);
        assert_eq!(
            events,
            vec![
                SpeakerEvent {
                    is_self: true,
                    ..event("Kevin", false, 5_000)
                },
                event("Jazz", false, 5_000),
            ]
        );
        // The steady muted state stays quiet.
        assert!(roster_transitions(&roster, &mut prev, 7_000).is_empty());
    }

    #[test]
    fn muted_to_open_opens_backdated_span() {
        let mut prev = HashMap::from([("Moon".to_string(), (false, false))]);
        let events = roster_transitions(&roster(&[("Moon", true)]), &mut prev, 10_000);
        assert_eq!(events, vec![event("Moon", true, 10_000 - ROSTER_POLL_MS)]);
    }

    #[test]
    fn open_to_muted_closes_span_at_poll_time() {
        let mut prev = HashMap::from([("Moon".to_string(), (true, false))]);
        let events = roster_transitions(&roster(&[("Moon", false)]), &mut prev, 10_000);
        assert_eq!(events, vec![event("Moon", false, 10_000)]);
    }

    #[test]
    fn steady_open_emits_nothing() {
        let mut prev = HashMap::from([("Kevin".to_string(), (true, false))]);
        let events = roster_transitions(&roster(&[("Kevin", true)]), &mut prev, 10_000);
        assert!(events.is_empty());
    }

    #[test]
    fn vanished_open_tile_closes_span() {
        let mut prev = HashMap::from([
            ("Moon".to_string(), (true, false)),
            ("Jazz".to_string(), (false, false)),
        ]);
        let events = roster_transitions(&roster(&[("Jazz", false)]), &mut prev, 10_000);
        assert_eq!(events, vec![event("Moon", false, 10_000)]);
        assert!(!prev.contains_key("Moon"));
    }

    #[test]
    fn backdate_saturates_at_zero() {
        let mut prev = HashMap::from([("Moon".to_string(), (false, false))]);
        let events = roster_transitions(&roster(&[("Moon", true)]), &mut prev, 1_000);
        assert_eq!(events, vec![event("Moon", true, 0)]);
    }

    #[test]
    fn lost_window_closes_every_open_span_at_poll_time() {
        // Meeting #11: the meeting window vanished with two remote mics
        // open; their spans dangled until the session ended and won every
        // later segment.
        let mut prev = HashMap::from([
            ("CN TJ".to_string(), (true, false)),
            ("David".to_string(), (true, false)),
            ("Jazz".to_string(), (false, false)),
            ("Kevin".to_string(), (true, true)),
        ]);
        let mut events = close_open_spans(&mut prev, 20_000);
        events.sort_by(|a, b| a.speaker_name.cmp(&b.speaker_name));
        assert_eq!(
            events,
            vec![
                event("CN TJ", false, 20_000),
                event("David", false, 20_000),
                SpeakerEvent {
                    is_self: true,
                    ..event("Kevin", false, 20_000)
                },
            ]
        );
        assert!(prev.is_empty());
    }

    #[test]
    fn rebound_window_starts_fresh_spans() {
        // Kevin's tile reappears open on the new window: his span restarts
        // there, while CN TJ, absent from it, stays closed.
        let mut prev = HashMap::new();
        roster_transitions(
            &roster(&[("CN TJ", true), ("Kevin", true)]),
            &mut prev,
            10_000,
        );
        let mut closed = close_open_spans(&mut prev, 20_000);
        closed.sort_by(|a, b| a.speaker_name.cmp(&b.speaker_name));
        assert_eq!(
            closed,
            vec![event("CN TJ", false, 20_000), event("Kevin", false, 20_000)]
        );
        let events = roster_transitions(&roster(&[("Kevin", true)]), &mut prev, 30_000);
        assert_eq!(events, vec![event("Kevin", true, 30_000 - ROSTER_POLL_MS)]);
    }

    #[test]
    fn parses_chinese_stopped_suffixes() {
        assert_eq!(
            parse_speaker_text("张三 已停止发言"),
            Some(("张三".to_string(), false))
        );
        assert_eq!(
            parse_speaker_text("李四停止了说话"),
            Some(("李四".to_string(), false))
        );
    }

    #[test]
    fn rejects_unrelated_text() {
        assert_eq!(parse_speaker_text("Weekly sync"), None);
        assert_eq!(parse_speaker_text(""), None);
    }

    #[test]
    fn rejects_empty_speaker_name() {
        assert_eq!(parse_speaker_text("is speaking"), None);
    }
}
