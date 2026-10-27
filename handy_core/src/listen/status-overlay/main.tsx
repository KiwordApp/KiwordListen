import React, { useEffect, useRef, useState } from "react";
import ReactDOM from "react-dom/client";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { Mic, MicOff } from "lucide-react";
import { useTranslation } from "react-i18next";
import "@/i18n";
import "@listen/ui/theme/variables.css";
import "@listen/ui/theme/listen.css";
import { TranscriptLine } from "@listen/ui/components/TranscriptLine";

// Mirrors listen::session::{SessionState, SessionMode} and the
// ListenSessionStateEvent payload (bindings are regenerated in 4.6).
type SessionState = "idle" | "recording" | "paused" | "finalizing" | "done";
type SessionMode = "meeting" | "lecture" | "dictation";

interface ListenSessionStateEvent {
  state: SessionState;
  mode?: SessionMode;
  mic_gated?: boolean | null;
  mic_auto_suspended?: boolean | null;
}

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

// Session / dismissal commands used by the meeting prompt card (task 3.2).
// Hand-written for the same bundle-isolation reason; parameter names are
// camelCased per the generated bindings (e.g. startListenSession).
const startListenSession = (
  mode: SessionMode,
  processId: number | null,
): Promise<unknown> => invoke("start_listen_session", { mode, processId });
const stopListenSession = (): Promise<unknown> =>
  invoke("stop_listen_session");
const dismissMeetingPrompt = (
  providerId: string,
  processId: number,
): Promise<void> => invoke("dismiss_meeting_prompt", { providerId, processId });
// Authoritative session snapshot (bindings.ts getListenSessionState).
// Hand-written invoke, same bundle-isolation rationale as the mirrors above.
const getListenSessionState = (): Promise<ListenSessionStateEvent> =>
  invoke("get_listen_session_state");

// Manual mic-gate toggle (bindings.ts setListenMicGate): the mic badge
// click. Backend re-emits ListenMicGateEvent, so the UI updates via the
// subscription below; hand-written for the same bundle-isolation reason.
const setListenMicGate = (gated: boolean): Promise<void> =>
  invoke("set_listen_mic_gate", { gated });

// Transcript buffer cap shown in the expanded panel (FR-5); display-only,
// the meeting record keeps every segment.
const TRANSCRIPT_BUFFER_LIMIT = 50;

const MODE_I18N_KEY: Record<SessionMode, string> = {
  meeting: "listen.statusOverlay.modeMeeting",
  lecture: "listen.statusOverlay.modeLecture",
  dictation: "listen.statusOverlay.modeDictation",
};

function formatElapsed(totalSeconds: number): string {
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

// Meeting prompt card (task 3.2): shared shell for the start prompt and
// the end-hint variant. Hand-styled on kw-* tokens (see .prompt-card in
// index.html); the overlay bundle cannot import KiwordButton.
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
        <button type="button" className="prompt-btn primary" onClick={onPrimary}>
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
  const [segments, setSegments] = useState<ListenTranscriptEventMirror[]>([]);
  const [captions, setCaptions] = useState<StreamCaptionEventMirror[]>([]);
  // Live talker label (ListenSpeakerActiveEvent): used to stamp incoming
  // caption lines, which arrive speaker-less. Not shown in the pill — long
  // names overflow the compact overlay.
  const activeSpeakerRef = useRef<string | null>(null);
  // Meeting prompt card state (task 3.2). The backend emits the detection
  // events unconditionally but only drives the native window for the real
  // card, so the webview mirrors the same gating: the start prompt shows
  // only while Idle, the end hint only while a session this overlay started
  // is recording that process (the event carries no session PID, and a
  // session started from the main-window picker must never get a false
  // hint here).
  const [meetingPrompt, setMeetingPrompt] =
    useState<MeetingDetectedEventMirror | null>(null);
  const [endHint, setEndHint] = useState<MeetingEndedEventMirror | null>(null);
  // Latest session state for the event handlers (their closures register
  // once, so they read through refs instead of the hook state).
  const stateRef = useRef<SessionState>("idle");
  // PID of the session started from this overlay's Start button; null when
  // the session was started elsewhere (or not at all).
  const overlaySessionPidRef = useRef<number | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const pinnedRef = useRef(true);

  // Apply a session-state payload to the UI; shared by the live event and
  // the mount-time snapshot so both paths stay in sync.
  const applySessionState = (payload: ListenSessionStateEvent) => {
    // The terminal states reset the timer, drop the transcript buffer and
    // collapse the panel so the next session starts fresh. The native
    // window reset is owned by the Rust side (set_session_state), so we
    // deliberately do NOT call the expanded command here (design D3).
    if (payload.state === "idle" || payload.state === "done") {
      setElapsed(0);
      setMode(null);
      setMicGate(null);
      setExpanded(false);
      setSegments([]);
      setCaptions([]);
      pinnedRef.current = true;
      activeSpeakerRef.current = null;
      overlaySessionPidRef.current = null;
      setMeetingPrompt(null);
      setEndHint(null);
    } else {
      // Session wins: any live session retires a visible meeting card
      // (task 6.2d); the Rust side already reset the native form.
      setMeetingPrompt(null);
      setEndHint(null);
    }
    if (payload.state === "recording" && payload.mode) {
      setMode(payload.mode);
    }
    // Sync the badge from the authoritative snapshot (event payloads omit
    // the fields for gateless sessions, which normalizes to null here).
    setMicGate(
      payload.mic_gated == null
        ? null
        : { gated: payload.mic_gated, auto: payload.mic_auto_suspended ?? false },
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
    // Live transcript segments; already broadcast to every webview by the
    // session collector, so this is a plain subscription (design D4).
    const unlistenTranscript = listen<ListenTranscriptEventMirror>(
      "listen-transcript-event",
      (event) => {
        const segment = event.payload;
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
            // live talker (restamped on every tentative rewrite).
            speaker: cap.speaker?.trim() || activeSpeakerRef.current || "",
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
    // Meeting detection cards (task 3.2): start prompt while Idle, end
    // hint while this overlay's session records the ended process. The
    // MeetingEndedEvent arrives for every meeting, so a stale start prompt
    // for the same anchor is dropped in all cases.
    const unlistenDetected = listen<MeetingDetectedEventMirror>(
      "meeting-detected-event",
      (event) => {
        if (stateRef.current !== "idle") return;
        setEndHint(null);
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
        if (
          (stateRef.current === "recording" ||
            stateRef.current === "paused") &&
          overlaySessionPidRef.current === event.payload.process_id
        ) {
          setEndHint(event.payload);
        }
      },
    );
    // Authoritative snapshot on mount: state events are one-shot, so one
    // emitted before these listeners registered (fast session start, webview
    // reload) would otherwise leave the pill stuck on a stale label forever.
    void getListenSessionState()
      .then(applySessionState)
      .catch(() => {});
    return () => {
      unlistenState.then((dispose) => dispose());
      unlistenSpeaker.then((dispose) => dispose());
      unlistenMicGate.then((dispose) => dispose());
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

  // Re-pin when within ~a line of the bottom; unpin otherwise (FR-4).
  const handleScroll = () => {
    const el = listRef.current;
    if (!el) return;
    pinnedRef.current =
      el.scrollHeight - el.scrollTop - el.clientHeight <= 24;
  };

  const toggleExpanded = () => {
    const next = !expanded;
    setExpanded(next);
    // Rust owns the native resize/reposition; the Idle/Done reset is handled
    // Rust-side only, so the terminal path never reaches this call.
    void setListenStatusOverlayExpanded(next).catch(() => {});
  };

  // Idle/done fall through to "starting": the pill is hidden in terminal
  // states, so that branch only renders in the start-up gap between the
  // Start click and the Recording event.
  const label =
    state === "recording"
      ? t("listen.statusOverlay.recording")
      : state === "paused"
        ? t("listen.statusOverlay.paused")
        : state === "finalizing"
          ? t("listen.statusOverlay.finalizing")
          : t("listen.statusOverlay.starting");

  const expandLabel = expanded
    ? t("listen.statusOverlay.collapseTranscript")
    : t("listen.statusOverlay.expandTranscript");

  // Mic badge (meeting mode): mic icon while the mic feeds the mix, mic-off
  // while suspended by meeting self-mute detection or a manual toggle.
  // Clicking toggles the gate (backend re-emits the gate event).
  const micBadge = micGate ? (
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

  // Meeting card (start prompt or end hint) replaces the whole session UI;
  // the native window is already sized for the Prompt form Rust-side.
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
          overlaySessionPidRef.current = prompt.process_id;
          void startListenSession("meeting", prompt.process_id).catch(
            () => {},
          );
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
  if (endHint) {
    const hint = endHint;
    return (
      <PromptCard
        eyebrow={t("listen.statusOverlay.meetingEnded")}
        subject={hint.meeting_title}
        primaryLabel={t("listen.statusOverlay.stopTranscription")}
        onPrimary={() => {
          setEndHint(null);
          void stopListenSession().catch(() => {});
        }}
        secondaryLabel={t("listen.statusOverlay.continueRecording")}
        onSecondary={() => {
          setEndHint(null);
          void dismissMeetingPrompt(hint.provider_id, hint.process_id).catch(
            () => {},
          );
        }}
      />
    );
  }

  return (
    <div className="overlay-root" data-expanded={expanded}>
      {expanded && (
        <div
          className="transcript-panel"
          ref={listRef}
          onScroll={handleScroll}
          aria-live="polite"
          aria-label={t("listen.statusOverlay.expandTranscript")}
        >
          {(() => {
            // Prefer streaming captions (low-latency) when they exist; else
            // fall back to the historical per-segment events.
            const lines = captions.length > 0 ? captions : segments;
            if (lines.length === 0) {
              return (
                <div className="transcript-empty">
                  {t("listen.statusOverlay.transcriptEmpty")}
                </div>
              );
            }
            return lines.map((line, index) => {
              const prev = lines[index - 1];
              const currSp = line.speaker?.trim() ?? "";
              const prevSp = prev?.speaker?.trim() ?? "";
              const isChange =
                index === 0 ||
                (currSp.length === 0 && prevSp.length === 0
                  ? false
                  : currSp !== prevSp);
              const start = "start_ms" in line ? line.start_ms : 0;
              const speaker = "speaker" in line ? line.speaker ?? "" : "";
              const text = "text" in line ? line.text : "";
              const isTentative = "is_final" in line ? !line.is_final : false;
              const key =
                "meeting_id" in line
                  ? `${line.meeting_id}-${line.start_ms}-${index}`
                  : `cap-${"line_id" in line ? line.line_id : 0}-${index}`;
              return (
                <TranscriptLine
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
      )}
      <button
        type="button"
        className="status-pill"
        aria-label={expandLabel}
        title={expandLabel}
        onClick={toggleExpanded}
      >
        <span className={`status-dot ${state}`} />
        {micBadge}
        <span className="status-label">{label}</span>
        {state !== "finalizing" && (
          <span className="status-time">{formatElapsed(elapsed)}</span>
        )}
        {mode && <span className="status-mode">{t(MODE_I18N_KEY[mode])}</span>}
      </button>
    </div>
  );
};

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <StatusOverlay />
  </React.StrictMode>,
);
