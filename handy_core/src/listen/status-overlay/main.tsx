import React, { useEffect, useRef, useState } from "react";
import ReactDOM from "react-dom/client";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import type { CaptureProcess } from "@/bindings";
import { captureSourceLabel } from "@listen/ui/utils/captureSource";
import { CaptureAppIcon } from "@listen/ui/components/CaptureAppIcon";
import { AppWindow, ArrowDown, FileAudio, Mic, MicOff, Plus, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import "@/i18n";
import "@listen/ui/theme/variables.css";
import "@listen/ui/theme/listen.css";
import { TranscriptLine } from "@listen/ui/components/TranscriptLine";
import {
  persistedSpeaker,
  stampCaptionSpeaker,
} from "@listen/ui/utils/captionSpeaker";

// Mirrors listen::session::{SessionState, SessionMode} and the
// ListenSessionStateEvent payload (bindings are regenerated in 4.6).
type SessionState = "idle" | "recording" | "paused" | "finalizing" | "done";
type SessionMode = "meeting" | "lecture" | "dictation" | "import";

interface ListenSessionStateEvent {
  mic_unavailable?: boolean;
  capture_source?: CaptureProcess | null;
  state: SessionState;
  mode?: SessionMode;
  mic_gated?: boolean | null;
  mic_auto_suspended?: boolean | null;
  // Edge the native window is anchored to; drives the expanded panel's
  // growth direction (Bottom pill pops the panel up, Top pops it down).
  overlay_position?: OverlayPositionMirror;
}

type OverlayPositionMirror = "top" | "bottom";

// Mirrors listen::session::ListenMicGateEvent (bindings.ts). Broadcast on
// every mic-gate transition (meeting self-mute auto-suspension or manual
// badge toggle) so the pill badge stays in sync with the actual mix.
interface ListenMicGateEventMirror {
  gated: boolean;
  auto_suspended: boolean;
}

// Mirrors listen::session::ListenTranscriptEvent (bindings.ts). Hand-written
// to keep this overlay bundle free of the full bindings module.
interface ListenTranscriptEventMirror {
  meeting_id: number;
  start_ms: number;
  end_ms: number;
  text: string;
  speaker?: string | null;
}

// Mirrors managers::transcription::StreamCaptionEvent (bindings.ts).
// Produced by `run_stream_worker` at every update/commit, so UIs stay below
// ~1 s of speech latency instead of waiting for an endpointer-closed segment.
interface StreamCaptionEventMirror {
  line_id: number;
  speaker: string;
  text: string;
  start_ms: number;
  is_final: boolean;
}

// Mirrors managers::transcription::StreamStallEvent (bindings.ts). True while
// no audio reaches the live stream worker; the backend repeats it on every
// further timeout and sends false once audio resumes or the stream ends.
interface StreamStallEventMirror {
  stalled: boolean;
}

// Mirrors listen::session::ListenSpeakerActiveEvent (bindings.ts). The
// streaming caption worker never carries speaker names, so the overlay
// tracks the live talker separately and stamps caption lines on arrival.
interface ListenSpeakerActiveEventMirror {
  speaker?: string | null;
}

// Mirrors adapters::meeting_detection::win_monitor::MeetingDetectedEvent
// (bindings.ts). Same hand-written rationale as the mirrors above.
interface MeetingDetectedEventMirror {
  provider_id: string;
  process_id: number;
  meeting_title: string;
  user_identity?: string | null;
}

// Mirrors adapters::meeting_detection::win_monitor::MeetingEndedEvent.
interface MeetingEndedEventMirror {
  provider_id: string;
  process_id: number;
  meeting_title: string;
}

// Mirrors the Rust command set_listen_status_overlay_expanded (bindings.ts
// exposes it as setListenStatusOverlayExpanded). Hand-written invoke, same
// bundle rationale as the mirrored types above.
const setListenStatusOverlayExpanded = (expanded: boolean): Promise<void> =>
  invoke("set_listen_status_overlay_expanded", { expanded });

// Reports the overlay's interactive region (CSS px, relative to the overlay
// viewport) so the native click-through poll keeps only that area
// mouse-interactive; the rest of the transparent window passes clicks through
// (bindings.ts setListenStatusOverlayHitRect). Hand-written invoke, same
// bundle-isolation rationale as the mirrored types above.
const setListenStatusOverlayHitRect = (
  x: number,
  y: number,
  width: number,
  height: number,
): Promise<void> =>
  invoke("set_listen_status_overlay_hit_rect", { x, y, width, height });

// Session / dismissal commands used by the meeting prompt card (task 3.2).
// Hand-written for the same bundle-isolation reason; parameter names are
// camelCased per the generated bindings (e.g. startListenSession).
const startListenSession = (
  mode: SessionMode,
  processId: number | null,
): Promise<unknown> => invoke("start_listen_session", { mode, processId });
const dismissMeetingPrompt = (
  providerId: string,
  processId: number,
): Promise<void> => invoke("dismiss_meeting_prompt", { providerId, processId });
// Authoritative session snapshot (bindings.ts getListenSessionState).
// Hand-written invoke, same bundle-isolation rationale as the mirrors above.
const getListenSessionState = (): Promise<ListenSessionStateEvent> =>
  invoke("get_listen_session_state");
// Snapshot of the visible detection card (bindings.ts getPendingMeetingPrompt),
// same hand-written invoke / bundle-isolation rationale.
const getPendingMeetingPrompt =
  (): Promise<MeetingDetectedEventMirror | null> =>
    invoke("get_pending_meeting_prompt");

// Manual mic-gate toggle (bindings.ts setListenMicGate): the mic badge
// click. Backend re-emits ListenMicGateEvent, so the UI updates via the
// subscription below; hand-written for the same bundle-isolation reason.
const setListenMicGate = (gated: boolean): Promise<void> =>
  invoke("set_listen_mic_gate", { gated });

// Bring the main Handy window to the foreground (bindings.ts
// showMainWindowCommand wraps show_main_window). Used by the pill's
// double-click escape hatch so a session can return to the full app UI;
// hand-written for the same bundle-isolation reason as the mirrors above.
const showMainWindow = (): Promise<void> => invoke("show_main_window_command");

// One page of stored segments immediately older than `beforeStartMs`, oldest
// first (bindings.ts getListenTranscriptPage). Drives the expanded panel's
// scroll-back history; hand-written for the same bundle-isolation reason as
// the mirrors above.
const getListenTranscriptPage = (
  meetingId: number,
  beforeStartMs: number,
  limit: number,
): Promise<ListenTranscriptEventMirror[]> =>
  invoke("get_listen_transcript_page", { meetingId, beforeStartMs, limit });

// Transcript buffer cap shown in the expanded panel (FR-5). The expanded
// panel now spans the full work-area height, so a small cap left almost
// nothing to scroll back to; keep the whole session's lines (roomy enough
// for a long meeting) so the reader can scroll back to the first line. Still
// bounded as a memory guard. Display-only: the meeting record keeps every
// segment.
const TRANSCRIPT_BUFFER_LIMIT = 1000;

// Memoized transcript row: the panel can hold the whole session's lines, and
// a row only changes when its own text/speaker/tentative state does, so skip
// re-rendering the untouched majority on each streaming update or scroll.
const TranscriptRow = React.memo(TranscriptLine);

// Stable row identity shared by the renderer and the history dedupe: stored
// segments are unique per (meeting, start, speaker); live captions add
// start_ms because line_id restarts each streaming run. No array index, so
// trimming or prepending the buffer never re-keys (and remounts) untouched
// rows.
const lineKey = (
  line: StreamCaptionEventMirror | ListenTranscriptEventMirror,
): string =>
  "meeting_id" in line
    ? `${line.meeting_id}-${line.start_ms}-${line.speaker ?? ""}`
    : `cap-${line.line_id}-${line.start_ms}`;

// One scroll-back page: enough rows to fill a couple of screens without a
// visible hitch, and small enough that the query stays cheap.
const HISTORY_PAGE_SIZE = 200;

// Scroll offset (px) counted as "reached the top", which pulls an older page.
const HISTORY_LOAD_THRESHOLD_PX = 48;

// Short delay used to disambiguate the pill's single click (toggle the
// transcript panel) from a double click (open the main window). Kept below
// the OS double-click threshold so a fast double-click never flashes the
// panel open first.
const PILL_CLICK_DISAMBIGUATION_MS = 250;

function formatElapsed(totalSeconds: number): string {
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

// Meeting prompt card (task 3.2): the meeting-start prompt. Hand-styled on
// kw-* tokens (see .prompt-card in index.html); the overlay bundle cannot
// import KiwordButton.
interface PromptCardProps {
  eyebrow: string;
  subject: string;
  identity?: string | null;
  primaryLabel: string;
  onPrimary: () => void;
  secondaryLabel: string;
  onSecondary: () => void;
}

const PromptCard: React.FC<PromptCardProps> = ({
  eyebrow,
  subject,
  identity,
  primaryLabel,
  onPrimary,
  secondaryLabel,
  onSecondary,
}) => (
  <div className="overlay-root" data-expanded={false}>
    <div className="prompt-card" role="dialog" aria-label={eyebrow}>
      <div className="prompt-eyebrow">{eyebrow}</div>
      <div className="prompt-subject">{subject}</div>
      {identity && <div className="prompt-identity">{identity}</div>}
      <div className="prompt-actions">
        <button
          type="button"
          className="prompt-btn primary"
          onClick={onPrimary}
        >
          {primaryLabel}
        </button>
        <button
          type="button"
          className="prompt-btn secondary"
          onClick={onSecondary}
        >
          {secondaryLabel}
        </button>
      </div>
    </div>
  </div>
);

const StatusOverlay: React.FC = () => {
  const { t } = useTranslation();
  const [micUnavailable, setMicUnavailable] = useState(false);
  const [source, setSource] = useState<CaptureProcess | null>(null);
  const [warning, setWarning] = useState<string | null>(null);
  const [state, setState] = useState<SessionState>("idle");
  const [mode, setMode] = useState<SessionMode | null>(null);
  // Mic-gate badge state (meeting mode only): null when the session has no
  // gateable mic track, else the gate state plus whether it was caused by
  // meeting self-mute detection (drives the badge tooltip wording).
  const [micGate, setMicGate] = useState<{
    gated: boolean;
    auto: boolean;
  } | null>(null);
  const [elapsed, setElapsed] = useState(0);
  const [expanded, setExpanded] = useState(false);
  // Which screen edge the native window sits on; the panel grows away from
  // it. Kept in sync with the Rust side via the session-state event.
  const [overlayPosition, setOverlayPosition] =
    useState<OverlayPositionMirror>("bottom");
  // True while the reader is scrolled up (not pinned to the bottom) and fresh
  // content is arriving, so the transcript shows a "jump to latest" affordance
  // instead of yanking the view back down (Doubao-style).
  const [showJumpToLatest, setShowJumpToLatest] = useState(false);
  const [segments, setSegments] = useState<ListenTranscriptEventMirror[]>([]);
  const [captions, setCaptions] = useState<StreamCaptionEventMirror[]>([]);
  // Older segments pulled from the meeting record as the reader scrolls to
  // the top, so the expanded panel can walk back past the live buffer without
  // bound (FR-5 lazy history). Display-only; the record keeps every segment.
  const [history, setHistory] = useState<ListenTranscriptEventMirror[]>([]);
  // The live stream lost its audio feed (e.g. a headset disconnected): the
  // pill turns amber and says so until audio resumes.
  const [audioStalled, setAudioStalled] = useState(false);
  // Live talker label (ListenSpeakerActiveEvent): used to stamp incoming
  // caption lines, which arrive speaker-less. Not shown in the pill — long
  // names overflow the compact overlay.
  const activeSpeakerRef = useRef<string | null>(null);
  // Meeting prompt card state (task 3.2). The backend emits the detection
  // events unconditionally but only drives the native window for the real
  // card, so the webview mirrors the same gating: the start prompt shows
  // only while Idle (meeting end auto-stops the session backend-side).
  const [meetingPrompt, setMeetingPrompt] =
    useState<MeetingDetectedEventMirror | null>(null);
  // Latest session state for the event handlers (their closures register
  // once, so they read through refs instead of the hook state).
  const stateRef = useRef<SessionState>("idle");
  const listRef = useRef<HTMLDivElement | null>(null);
  const pinnedRef = useRef(true);
  // Meeting backing the live session: only the transcript events carry it, so
  // it doubles as the cursor id for scroll-back pages.
  const meetingIdRef = useRef<number | null>(null);
  // Reached the start of the meeting record: stop asking for older pages.
  const historyExhaustedRef = useRef(false);
  // A page request is in flight; block parallel loads from scroll bursts.
  const loadingOlderRef = useRef(false);
  // Pending single-click toggle, held briefly so a double-click can cancel
  // it and open the main window instead (see the handlers below).
  const pillClickTimer = useRef<number | null>(null);

  // Apply a session-state payload to the UI; shared by the live event and
  // the mount-time snapshot so both paths stay in sync.
  const applySessionState = (payload: ListenSessionStateEvent) => {
    // The terminal states reset the timer, drop the transcript buffer and
    // collapse the panel so the next session starts fresh. The native
    // window reset is owned by the Rust side (set_session_state), so we
    // deliberately do NOT call the expanded command here (design D3).
    if (payload.state === "idle" || payload.state === "done") {
      setWarning(null);
      setAudioStalled(false);
      setElapsed(0);
      setMode(null);
      setMicGate(null);
      setExpanded(false);
      setSegments([]);
      setCaptions([]);
      setHistory([]);
      pinnedRef.current = true;
      setShowJumpToLatest(false);
      activeSpeakerRef.current = null;
      meetingIdRef.current = null;
      historyExhaustedRef.current = false;
      setMeetingPrompt(null);
    } else {
      // Session wins: any live session retires a visible meeting card
      // (task 6.2d); the Rust side already reset the native form.
      setMeetingPrompt(null);
    }
    setMicUnavailable(Boolean(payload.mic_unavailable));
    setSource(payload.capture_source ?? null);
    // Track the anchored edge so an Overlay-position change re-lays out the
    // expanded panel without a reload.
    if (payload.overlay_position) setOverlayPosition(payload.overlay_position);
    if (payload.state !== "done" && payload.state !== "idle" && payload.mode) {
      setMode(payload.mode);
    }
    // Sync the badge from the authoritative snapshot (event payloads omit
    // the fields for gateless sessions, which normalizes to null here).
    setMicGate(
      payload.mic_gated == null
        ? null
        : {
            gated: payload.mic_gated,
            auto: payload.mic_auto_suspended ?? false,
          },
    );
    stateRef.current = payload.state;
    setState(payload.state);
  };

  useEffect(() => {
    const unlistenState = listen<ListenSessionStateEvent>(
      "listen-session-state-event",
      (event) => applySessionState(event.payload),
    );
    // Live talker transitions from the meeting observer (FR-5 live view).
    const unlistenError = listen("listen-transcript-failed", () =>
      setWarning("listen.meeting.transcriptErrorTitle"),
    );
    const unlistenSilent = listen("listen-loopback-silent-event", () =>
      setWarning("listen.meeting.loopbackSilentTitle"),
    );
    const unlistenSpeaker = listen<ListenSpeakerActiveEventMirror>(
      "listen-speaker-active-event",
      (event) => {
        const name = event.payload.speaker?.trim() || null;
        activeSpeakerRef.current = name;
      },
    );
    // Mic-gate transitions (meeting self-mute auto-suspension and manual
    // badge toggles): keep the mic badge in sync with the actual mix.
    const unlistenMicGate = listen<ListenMicGateEventMirror>(
      "listen-mic-gate-event",
      (event) => {
        setMicGate({
          gated: event.payload.gated,
          auto: event.payload.auto_suspended,
        });
      },
    );
    // Audio feed lost / restored (StreamStallEvent).
    const unlistenStall = listen<StreamStallEventMirror>(
      "stream-stall-event",
      (event) => setAudioStalled(event.payload.stalled),
    );
    // Live transcript segments; already broadcast to every webview by the
    // session collector, so this is a plain subscription (design D4).
    const unlistenTranscript = listen<ListenTranscriptEventMirror>(
      "listen-transcript-event",
      (event) => {
        setWarning((current) =>
          current === "listen.meeting.transcriptErrorTitle" ? null : current,
        );
        const segment = event.payload;
        // A changed meeting_id means a new session: start fresh buffers,
        // including the scroll-back history (FR-6 session boundary without
        // an Idle/Done in between).
        if (
          meetingIdRef.current != null &&
          meetingIdRef.current !== segment.meeting_id
        ) {
          setHistory([]);
          historyExhaustedRef.current = false;
        }
        meetingIdRef.current = segment.meeting_id;
        setSegments((prev) => {
          // A changed meeting_id means a new session: start a fresh buffer
          // (FR-6 session boundary without an Idle/Done in between).
          const base =
            prev.length > 0 &&
            prev[prev.length - 1].meeting_id !== segment.meeting_id
              ? []
              : prev;
          // Same-speaker fragments are merged by the backend into the
          // previous row: the merged event reuses that row's start_ms and
          // speaker, so an exact match replaces the line in place.
          const idx = base.findIndex(
            (s) =>
              s.start_ms === segment.start_ms &&
              (s.speaker ?? "") === (segment.speaker ?? ""),
          );
          if (idx >= 0) {
            const copy = base.slice();
            copy[idx] = segment;
            return copy;
          }
          return [...base, segment].slice(-TRANSCRIPT_BUFFER_LIMIT);
        });
      },
    );
    // Streaming caption events — the real-time incremental path (sub-1 s).
    // Same rewrite semantics as the meeting main view: same `line_id`
    // updates in place until `is_final`, at which point it becomes a stable
    // transcript line.
    const unlistenCaptions = listen<StreamCaptionEventMirror>(
      "stream-caption-event",
      (event) => {
        const cap = event.payload;
        setCaptions((prev) => {
          const idx = prev.findIndex((c) => c.line_id === cap.line_id);
          const next: StreamCaptionEventMirror = {
            line_id: cap.line_id,
            // The caption worker sends no name; stamp the line with the
            // live talker while it is first spoken. The stamp sticks (see
            // stampCaptionSpeaker) and a final line shows its persisted row.
            speaker: stampCaptionSpeaker(
              cap.speaker,
              idx >= 0 ? prev[idx].speaker : undefined,
              cap.text ?? "",
              activeSpeakerRef.current,
            ),
            text: cap.text ?? "",
            start_ms: cap.start_ms ?? 0,
            is_final: cap.is_final ?? false,
          };
          if (idx >= 0) {
            const copy = prev.slice();
            copy[idx] = next;
            if (next.is_final && (next.text ?? "").trim().length === 0) {
              copy.splice(idx, 1);
            }
            return copy.slice(-TRANSCRIPT_BUFFER_LIMIT);
          }
          return [...prev, next].slice(-TRANSCRIPT_BUFFER_LIMIT);
        });
      },
    );
    // Meeting detection card (task 3.2): start prompt while Idle. The
    // MeetingEndedEvent arrives for every meeting, so a stale start prompt
    // for the same anchor is dropped in all cases.
    const unlistenDetected = listen<MeetingDetectedEventMirror>(
      "meeting-detected-event",
      (event) => {
        if (stateRef.current !== "idle") return;
        setMeetingPrompt(event.payload);
      },
    );
    const unlistenEnded = listen<MeetingEndedEventMirror>(
      "meeting-ended-event",
      (event) => {
        setMeetingPrompt((prev) =>
          prev &&
          prev.provider_id === event.payload.provider_id &&
          prev.process_id === event.payload.process_id
            ? null
            : prev,
        );
      },
    );
    // Authoritative snapshot on mount: state events are one-shot, so one
    // emitted before these listeners registered (fast session start, webview
    // reload) would otherwise leave the pill stuck on a stale label forever.
    void getListenSessionState()
      .then(applySessionState)
      .catch(() => {});
    // Same race applies to the detection card: the native window may
    // already show the Prompt form while the one-shot event was lost.
    void getPendingMeetingPrompt()
      .then((prompt) => {
        if (prompt && stateRef.current === "idle") setMeetingPrompt(prompt);
      })
      .catch(() => {});
    return () => {
      unlistenState.then((dispose) => dispose());
      unlistenError.then((dispose) => dispose());
      unlistenSilent.then((dispose) => dispose());
      unlistenSpeaker.then((dispose) => dispose());
      unlistenMicGate.then((dispose) => dispose());
      unlistenStall.then((dispose) => dispose());
      unlistenTranscript.then((dispose) => dispose());
      unlistenCaptions.then((dispose) => dispose());
      unlistenDetected.then((dispose) => dispose());
      unlistenEnded.then((dispose) => dispose());
    };
  }, []);

  // Tick only while actively recording; pause freezes the count.
  useEffect(() => {
    if (state !== "recording") return;
    const id = window.setInterval(() => setElapsed((v) => v + 1), 1000);
    return () => window.clearInterval(id);
  }, [state]);

  // Stick to the bottom as segments arrive — but only while pinned, so a
  // user who scrolled up to read history isn't yanked back down (FR-4).
  useEffect(() => {
    const el = listRef.current;
    if (!el || !pinnedRef.current) return;
    el.scrollTop = el.scrollHeight;
  }, [segments, captions, expanded]);

  // Live tail: prefer streaming captions (low latency) when they exist, else
  // fall back to the historical per-segment events.
  const liveLines: (StreamCaptionEventMirror | ListenTranscriptEventMirror)[] =
    captions.length > 0 ? captions : segments;
  // Loaded history (oldest first) prepended to the live tail. Pages are always
  // fetched strictly older than the oldest loaded line, so this is normally a
  // plain concat; the dedupe only guards the page boundary.
  const displayLines: (
    StreamCaptionEventMirror | ListenTranscriptEventMirror
  )[] = (() => {
    if (history.length === 0) return liveLines;
    const seen = new Set<string>();
    const merged: typeof liveLines = [];
    for (const line of [...history, ...liveLines]) {
      const key = lineKey(line);
      if (seen.has(key)) continue;
      seen.add(key);
      merged.push(line);
    }
    return merged;
  })();

  // Pull one older page when the reader reaches the top. The prepend is
  // scroll-anchored so the line under the viewport stays put (FR-5).
  const loadOlder = async () => {
    const el = listRef.current;
    const meetingId = meetingIdRef.current;
    if (!el || meetingId == null) return;
    if (loadingOlderRef.current || historyExhaustedRef.current) return;
    const cursor = displayLines[0]?.start_ms;
    if (cursor == null) return;
    loadingOlderRef.current = true;
    const prevHeight = el.scrollHeight;
    const prevTop = el.scrollTop;
    try {
      const page = await getListenTranscriptPage(
        meetingId,
        cursor,
        HISTORY_PAGE_SIZE,
      );
      if (page.length < HISTORY_PAGE_SIZE) historyExhaustedRef.current = true;
      if (page.length > 0) setHistory((prev) => [...page, ...prev]);
    } catch {
      // A failed page just leaves the loaded history in place; a later scroll
      // can retry.
    } finally {
      loadingOlderRef.current = false;
      // Absorb the height the prepend added so the viewport does not jump.
      requestAnimationFrame(() => {
        const node = listRef.current;
        if (node) node.scrollTop = prevTop + (node.scrollHeight - prevHeight);
      });
    }
  };

  // Re-pin when within ~a line of the bottom; unpin otherwise (FR-4). The
  // unpinned state surfaces the "jump to latest" button so new content never
  // steals the reader's position.
  const handleScroll = () => {
    const el = listRef.current;
    if (!el) return;
    const pinned = el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
    pinnedRef.current = pinned;
    setShowJumpToLatest(!pinned);
    // At the top of the loaded history (and actually scrollable): pull an
    // older page. The gate keeps a short panel from auto-loading its whole
    // record while pinned at the bottom.
    if (
      el.scrollHeight > el.clientHeight &&
      el.scrollTop <= HISTORY_LOAD_THRESHOLD_PX
    ) {
      void loadOlder();
    }
  };

  // Return to the live edge: re-pin and scroll to the newest line.
  const jumpToLatest = () => {
    const el = listRef.current;
    if (!el) return;
    pinnedRef.current = true;
    setShowJumpToLatest(false);
    el.scrollTop = el.scrollHeight;
  };

  const toggleExpanded = () => {
    const next = !expanded;
    setExpanded(next);
    // Rust owns the native resize/reposition; the Idle/Done reset is handled
    // Rust-side only, so the terminal path never reaches this call.
    void setListenStatusOverlayExpanded(next).catch(() => {});
  };

  // The pill carries two gestures: a single click toggles the transcript
  // panel, a double click opens the main window. Hold the single-click
  // toggle briefly so a fast double click cancels it instead of flashing
  // the panel open and immediately closed.
  const handlePillClick = () => {
    if (pillClickTimer.current != null) return;
    pillClickTimer.current = window.setTimeout(() => {
      pillClickTimer.current = null;
      toggleExpanded();
    }, PILL_CLICK_DISAMBIGUATION_MS);
  };

  const handlePillDoubleClick = () => {
    if (pillClickTimer.current != null) {
      window.clearTimeout(pillClickTimer.current);
      pillClickTimer.current = null;
    }
    void showMainWindow().catch(() => {});
  };

  // Drop any pending toggle if the overlay unmounts mid-gesture.
  useEffect(
    () => () => {
      if (pillClickTimer.current != null) {
        window.clearTimeout(pillClickTimer.current);
      }
    },
    [],
  );

  // Keep the native click-through hit region aligned with the visible
  // interactive content. The window is transparent but still a real OS window,
  // so without this its empty margins swallow clicks meant for whatever sits
  // behind it (the right-aligned window is far wider/taller than the pill).
  // The selector spans the collapsed pill, the expanded transcript panel and
  // the meeting prompt card; every layout change is driven by a re-render, so
  // measuring after each render covers content-driven width changes too. The
  // dedupe key keeps the invoke off the hot streaming path.
  const hitRectRef = useRef("");
  useEffect(() => {
    const measure = () => {
      const nodes = document.querySelectorAll(
        ".status-pill, .transcript-panel, .prompt-card",
      );
      let left = Infinity;
      let top = Infinity;
      let right = -Infinity;
      let bottom = -Infinity;
      nodes.forEach((node) => {
        const rect = node.getBoundingClientRect();
        left = Math.min(left, rect.left);
        top = Math.min(top, rect.top);
        right = Math.max(right, rect.right);
        bottom = Math.max(bottom, rect.bottom);
      });
      const x = nodes.length > 0 ? left : 0;
      const y = nodes.length > 0 ? top : 0;
      const width = nodes.length > 0 ? right - left : 0;
      const height = nodes.length > 0 ? bottom - top : 0;
      const key = `${x},${y},${width},${height}`;
      if (key === hitRectRef.current) return;
      hitRectRef.current = key;
      void setListenStatusOverlayHitRect(x, y, width, height).catch(() => {});
    };
    measure();
    // The native window changes size on every form switch (Pill <-> Prompt
    // <-> Expanded) and Rust lays it out *after* the webview has rendered, so
    // a rect measured against the old viewport stays stale otherwise: the
    // meeting prompt card is measured in the compact Pill window, then the
    // window grows to the Prompt form without a re-render, leaving the card
    // area click-through. A viewport resize re-measures against the new
    // geometry; the dedupe keeps it off the hot path.
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  });

  // Idle/done fall through to no label: the pill is hidden in terminal
  // states, and the state itself is conveyed by the colored status dot
  // (Recording/Paused/Finalizing/Stalled) rather than a text word — only a
  // real warning (transcription failed / loopback silent) still shows text.
  const expandLabel = expanded
    ? t("listen.statusOverlay.collapseTranscript")
    : t("listen.statusOverlay.expandTranscript");

  // Mic badge (meeting mode): mic icon while the mic feeds the mix, mic-off
  // while suspended by meeting self-mute detection or a manual toggle.
  // Clicking toggles the gate (backend re-emits the gate event).
  const micBadge =
    micGate && !micUnavailable ? (
      <span
        role="button"
        tabIndex={0}
        className={`mic-badge ${micGate.gated ? "gated" : "open"}`}
        aria-label={
          micGate.gated
            ? micGate.auto
              ? t("listen.statusOverlay.micAutoSuspended")
              : t("listen.statusOverlay.micSuspended")
            : t("listen.statusOverlay.micRecording")
        }
        title={
          micGate.gated
            ? micGate.auto
              ? t("listen.statusOverlay.micAutoSuspended")
              : t("listen.statusOverlay.micSuspended")
            : t("listen.statusOverlay.micRecording")
        }
        onClick={(e) => {
          // The pill itself toggles expand/collapse; the badge must not.
          e.stopPropagation();
          void setListenMicGate(!micGate.gated).catch(() => {});
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            e.stopPropagation();
            void setListenMicGate(!micGate.gated).catch(() => {});
          }
        }}
      >
        {micGate.gated ? <MicOff size={13} /> : <Mic size={13} />}
      </span>
    ) : null;

  // An import transcribes a decoded file rather than a live capture: it has
  // no microphone or app track, so the pill shows a single file icon instead
  // of the mic/app pair (which would wrongly read as "recording").
  const isImport = mode === "import";
  const hasMic = !isImport && mode != null && mode !== "lecture";
  const hasApp =
    !isImport && mode != null && (mode !== "dictation" || source != null);
  const sourceLabel = mode
    ? captureSourceLabel(t, mode, source, true, micUnavailable)
    : "";

  // Meeting start prompt replaces the whole session UI; the native window
  // is already sized for the Prompt form Rust-side.
  if (meetingPrompt) {
    const prompt = meetingPrompt;
    return (
      <PromptCard
        eyebrow={t("listen.statusOverlay.meetingDetected")}
        subject={prompt.meeting_title}
        identity={prompt.user_identity}
        primaryLabel={t("listen.statusOverlay.startTranscription")}
        onPrimary={() => {
          setMeetingPrompt(null);
          void startListenSession("meeting", prompt.process_id).catch(() => {});
        }}
        secondaryLabel={t("listen.statusOverlay.dismiss")}
        onSecondary={() => {
          setMeetingPrompt(null);
          void dismissMeetingPrompt(
            prompt.provider_id,
            prompt.process_id,
          ).catch(() => {});
        }}
      />
    );
  }

  return (
    <div
      className="overlay-root"
      data-expanded={expanded}
      data-position={overlayPosition}
    >
      {expanded && (
        <div className="transcript-wrap">
          <div
            className="transcript-panel"
            ref={listRef}
            onScroll={handleScroll}
            aria-live="polite"
            aria-label={t("listen.statusOverlay.expandTranscript")}
          >
            {(() => {
              // Loaded scroll-back history prepended to the live tail
              // (captions when present, else segments).
              const lines = displayLines;
              if (lines.length === 0) {
                return (
                  <div className="transcript-empty">
                    {t("listen.statusOverlay.transcriptEmpty")}
                  </div>
                );
              }
              // A final caption shows the name of the persisted row that
              // covers it, not its live stamp.
              const nameOf = (
                l: StreamCaptionEventMirror | ListenTranscriptEventMirror,
              ) =>
                "line_id" in l && l.is_final
                  ? (persistedSpeaker(segments, l.start_ms) ?? l.speaker)
                  : (l.speaker ?? "");
              return lines.map((line, index) => {
                const prev = lines[index - 1];
                const speaker = nameOf(line);
                const currSp = speaker.trim();
                const prevSp = prev ? nameOf(prev).trim() : "";
                const isChange =
                  index === 0 ||
                  (currSp.length === 0 && prevSp.length === 0
                    ? false
                    : currSp !== prevSp);
                const start = "start_ms" in line ? line.start_ms : 0;
                const text = "text" in line ? line.text : "";
                const isTentative = "is_final" in line ? !line.is_final : false;
                // Stable identity (no array index): trimming the head of the
                // buffer must not re-key — and thus remount — every row.
                const key = lineKey(line);
                return (
                  <TranscriptRow
                    key={key}
                    startMs={start}
                    speaker={speaker}
                    text={text}
                    isSpeakerChange={isChange}
                    isTentative={isTentative}
                    animateIn={index === lines.length - 1}
                  />
                );
              });
            })()}
          </div>
          {showJumpToLatest && (
            <button
              type="button"
              className="jump-latest"
              aria-label={t("listen.statusOverlay.jumpToLatest")}
              title={t("listen.statusOverlay.jumpToLatest")}
              onClick={jumpToLatest}
            >
              <ArrowDown size={16} aria-hidden="true" />
            </button>
          )}
        </div>
      )}
      <div className="status-pill" onDoubleClick={handlePillDoubleClick}>
        <button
          type="button"
          className="pill-action"
          aria-label={expandLabel}
          title={
            audioStalled
              ? t("listen.statusOverlay.audioStalledHint")
              : expandLabel
          }
          onClick={handlePillClick}
        >
          <span
            className={`status-dot ${state}${audioStalled ? " stalled" : ""}`}
          />
          {/* No state word: the dot's color/pulse carries the state. Only a
              real warning keeps its text so failures stay legible. */}
          {warning && <span className="status-label">{t(warning)}</span>}
          {state !== "finalizing" && (
            <span className="status-time">{formatElapsed(elapsed)}</span>
          )}
        </button>
        {mode && (
          <span
            className="capture-icons"
            role="group"
            aria-label={sourceLabel}
            title={sourceLabel}
          >
            {isImport ? (
              <FileAudio size={16} aria-hidden="true" />
            ) : (
              <>
                {hasMic &&
                  (micBadge ??
                    (micUnavailable ? <MicOff size={16} /> : <Mic size={16} />))}
                {hasMic && hasApp && <Plus size={10} aria-hidden="true" />}
                {hasApp &&
                  (source ? (
                    <CaptureAppIcon app={source} size={19} />
                  ) : (
                    <AppWindow size={18} />
                  ))}
              </>
            )}
          </span>
        )}
        <button
          type="button"
          className="pill-close"
          aria-label={t("listen.capture.hide")}
          title={t("listen.capture.hide")}
          onClick={() =>
            void invoke("set_listen_status_overlay_visible", {
              visible: false,
            }).catch(console.error)
          }
        >
          <X size={15} aria-hidden="true" />
        </button>
      </div>
    </div>
  );
};

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <StatusOverlay />
  </React.StrictMode>,
);
