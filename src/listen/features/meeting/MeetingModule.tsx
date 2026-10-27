// Meeting module (openspec: add-listen-meeting-session-controls): preflight
// process picker plus session lifecycle controls. The backend session state
// (`getListenSessionState` + `listen-session-state-event`) is the single
// source of truth; local state is limited to the fetched process list, the
// selected source, the in-flight action, and a transient error line.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  Info,
  Loader2,
  Mic,
  Pause,
  Play,
  Presentation,
  RefreshCw,
  Square,
  Users,
  Volume2,
} from "lucide-react";
import { commands, events } from "@/bindings";
import type {
  CaptureProcess,
  ListenSessionStateEvent,
  ListenTranscriptEvent,
  SessionMode,
  SessionState,
} from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";
import { TranscriptLine } from "@listen/ui/components/TranscriptLine";
import { cn } from "@listen/ui/utils/cn";
import { RecordActionItems } from "@listen/features/record/RecordActionItems";
import { RecordNote } from "@listen/features/record/RecordNote";
import { RecordSummary } from "@listen/features/record/RecordSummary";
import { RecordTabs } from "@listen/features/record/RecordTabs";
import type { RecordTabId } from "@listen/features/record/RecordTabs";

// Actions mapping 1:1 onto the lifecycle commands; `pending` gates every
// control so a double click cannot fire a second command while the first
// is still in flight (each success releases the gate via a state event).
type PendingAction = "start" | "pause" | "resume" | "stop" | "cancel";

// Module-level cache so the active source label survives an unmount when
// the user navigates away and back mid-session. Display-only: session
// truth stays in the backend.
let lastSource: CaptureProcess | null = null;

// Module-level cache for the mode picker selection; keeps the last chosen
// mode across unmounts so dictation/lecture users don't have to
// re-pick a mode every time they switch to History and back.
let lastMode: SessionMode = "meeting";

interface MeetingModuleProps {
  /** Initial mode when the user enters via a sidebar nav entry such as
   *  the standalone "Lecture" or "Dictation" item. Passing undefined falls
   *  back to the user's last successful choice or "meeting". */
  initialMode?: SessionMode;
  /** Called once per completed session so ListenApp can route to History. */
  onSessionComplete?: () => void;
}

// UI states we consider "preflight" (pick a source and start a new
// session). `done` from a previous session is treated as preflight: the
// backend keeps the session slot populated (speaker attribution runs
// during `stop_with`) so the user can start fresh without the module
// redirecting on remount.
//
// `finalizing` is also treated as preflight here. The backend slot can
// linger in `Finalizing` when stop-time persistence bailed out (transient
// DB errors, segment retries still failing): the runtime resources were
// already torn down by `stop_with`, so the only remaining action is to
// either retry stop or reclaim the slot by starting a new session.
// Treating Finalizing as preflight here lets the user recover from a
// persist failure instead of being trapped in a spinner with no start
// button.
function isPreflight(state: SessionState | null): boolean {
  return (
    state === null ||
    state === "idle" ||
    state === "done" ||
    state === "finalizing"
  );
}

export function MeetingModule({
  initialMode,
  onSessionComplete,
}: MeetingModuleProps) {
  const { t } = useTranslation();

  // `null` session means "not initialized yet"; the first
  // getListenSessionState response or event fills it in.
  const [session, setSession] = useState<ListenSessionStateEvent | null>(null);
  const [processes, setProcesses] = useState<CaptureProcess[] | null>(null);
  const [selectedPid, setSelectedPid] = useState<string>("");
  const [source, setSource] = useState<CaptureProcess | null>(lastSource);
  const [pending, setPending] = useState<PendingAction | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  // User's desired session mode. The mode is pinned by the parent
  // navigation (Meeting/Lecture/Dictation tabs) rather than picked from
  // an in-page selector: design intent is "one tab = one capture mode,
  // no second step to choose 'which kind of meeting'".
  const [mode, setMode] = useState<SessionMode>(initialMode ?? lastMode);
  // Live transcript segments streamed from the backend collector; kept
  // newest-last so the list reads like a conversation transcript.
  const [transcripts, setTranscripts] = useState<ListenTranscriptEvent[]>([]);
  // Streaming caption lines produced by the streaming transcribe worker
  // (`StreamCaptionEvent`). These lines support in-place rewriting:
  // `is_final=false` events with the same `line_id` repeatedly overwrite the
  // last tentative entry so users see text well under 1 s after speech.
  interface CaptionLine {
    line_id: number;
    start_ms: number;
    speaker: string;
    text: string;
    is_final: boolean;
  }
  const [captions, setCaptions] = useState<CaptionLine[]>([]);
  // Live talker label (ListenSpeakerActiveEvent): caption lines arrive
  // speaker-less from the stream worker, so stamp them on arrival.
  const [activeSpeaker, setActiveSpeaker] = useState<string | null>(null);
  const activeSpeakerRef = useRef<string | null>(null);
  const transcriptEndRef = useRef<HTMLDivElement | null>(null);
  // Newest persisted end time (wall-clock ms) at rehydration; while the
  // caption stream owns the live tail, transcript lines at or below this
  // mark are the rehydrated history (they have no caption twin).
  const historyCutoffRef = useRef(0);
  const hydratedRef = useRef(false);
  // Latest segment failure (ListenTranscriptFailed); shown as an inline
  // strip under the record tabs (design D5). Overwritten on each failure,
  // cleared on a success event or on session start.
  const [transcriptError, setTranscriptError] = useState<string | null>(null);
  // The meeting app's call audio is invisible to per-app capture
  // (ListenLoopbackSilentEvent, e.g. Teams), so the other participants are
  // not being transcribed; kept for the rest of the session.
  const [loopbackSilent, setLoopbackSilent] = useState(false);
  // Active meeting id, revealed by the first transcript event or by
  // rehydration; null until then. State (not a ref) so the record panels
  // re-render and start fetching their own slices once the id exists.
  const [meetingId, setMeetingId] = useState<number | null>(null);
  // Selected record tab; a fresh session resets it to Transcript.
  const [tab, setTab] = useState<RecordTabId>("transcript");

  const state = session?.state ?? null;
  // If a session is already active (recording/paused/finalizing) we show
  // whatever the backend reports so a user switching tabs mid-session
  // always sees the truth; otherwise use the nav-pinned mode.
  const activeMode: SessionMode = (session?.mode ?? mode) as SessionMode;
  const preflight = isPreflight(state);
  const activeState = state === "recording" || state === "paused";
  const busy = pending !== null || session === null;
  // Meeting/Lecture require a target application before start (loopback
  // track capture). Dictation shows the same selector but optional: picking
  // an app there adds its loopback track alongside the mic.
  const requiresProcess =
    activeMode === "meeting" || activeMode === "lecture";

  const selected =
    processes?.find((p) => String(p.process_id) === selectedPid) ?? null;

  // Keep the local mode in sync with the nav-pinned initialMode so if the
  // parent navigates from Meeting → Lecture → Dictation, we switch the
  // preflight surface even without a full unmount/remount. We only
  // override while idle (doing it during recording would be a lie).
  useEffect(() => {
    if (initialMode && preflight) {
      setMode(initialMode);
      lastMode = initialMode;
    }
  }, [initialMode, preflight]);

  // Static per-mode info — no longer used to build a picker, just to drive
  // a single hero card that explains *this tab's* capture profile and
  // start-cta label.
  const modeOptions = useMemo<
    Record<
      SessionMode,
      {
        icon: typeof Users;
        label: string;
        description: string;
        scenarios: string;
        micEnabled: boolean;
        loopbackEnabled: boolean;
        startKey: string;
      }
    >
  >(
    () => ({
      meeting: {
        icon: Users,
        label: t("listen.meeting.modeMeeting"),
        description: t("listen.meeting.modeMeetingDesc"),
        scenarios: t("listen.meeting.modeMeetingScenarios"),
        micEnabled: true,
        loopbackEnabled: true,
        startKey: "listen.meeting.startMeeting",
      },
      lecture: {
        icon: Presentation,
        label: t("listen.meeting.modeLecture"),
        description: t("listen.meeting.modeLectureDesc"),
        scenarios: t("listen.meeting.modeLectureScenarios"),
        micEnabled: false,
        loopbackEnabled: true,
        startKey: "listen.meeting.startLecture",
      },
      dictation: {
        icon: Mic,
        label: t("listen.meeting.modeDictation"),
        description: t("listen.meeting.modeDictationDesc"),
        scenarios: t("listen.meeting.modeDictationScenarios"),
        micEnabled: true,
        // Selection-driven (see loopbackActive): lit only while an app is
        // picked, so this static value is never read for dictation.
        loopbackEnabled: false,
        startKey: "listen.meeting.startDictation",
      },
    }),
    [t],
  );
  const currentModeOption = modeOptions[activeMode];
  // Dictation's loopback chip lights up only once the user picked an app to
  // capture; the other modes keep their static profile.
  const loopbackActive =
    activeMode === "dictation"
      ? Boolean(selected)
      : currentModeOption.loopbackEnabled;

  const sourceLabel = source
    ? `${source.executable_name} — ${source.window_title}`
    : t(`listen.app.nav.${activeMode}`);

  const startLabel = t(currentModeOption.startKey);
  // Dictation-only labels apply while no app is being captured; with the
  // optional loopback pick the generic "recording from" labels are used.
  const statusLabelPaused =
    activeMode === "dictation" && !source
      ? t("listen.meeting.pausedDictation")
      : t("listen.meeting.pausedFrom", { source: sourceLabel });
  const statusLabelRecording =
    activeMode === "dictation" && !source
      ? t("listen.meeting.recordingDictation")
      : t("listen.meeting.recordingFrom", { source: sourceLabel });
  // Initialize from the backend so a session started elsewhere (or before
  // a remount) is reflected immediately.
  useEffect(() => {
    void commands.getListenSessionState().then(setSession);
  }, []);

  // Previous backend state so we can detect the exact transition
  // `finalizing → done` and redirect to History once per completion.
  // Keeping it in a ref avoids re-subscribing the effect on every event.
  const prevStateRef = useRef<SessionState | "init">("init");

  useEffect(() => {
    // One event per lifecycle transition; each arrival releases the
    // pending gate set by the matching command.
    const unlisten = events.listenSessionStateEvent.listen((event) => {
      const prev = prevStateRef.current;
      prevStateRef.current = event.payload.state;

      // Fire History navigation iff the transition was
      // finalizing → done. Anything else (a remount with state already
      // `done`, idle → recording, cancel → idle, …) must NOT redirect
      // so users can start a second meeting without a loop.
      if (prev === "finalizing" && event.payload.state === "done") {
        onSessionComplete?.();
      }

      // Terminal states end the roster stream; drop the stale label so a
      // new session starts clean.
      if (event.payload.state === "idle" || event.payload.state === "done") {
        activeSpeakerRef.current = null;
        setActiveSpeaker(null);
        setLoopbackSilent(false);
      }

      setSession(event.payload);
      setPending(null);
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, [onSessionComplete]);

  // Prime prevStateRef from the initial fetch so a remount mid-finalizing
  // still routes correctly. Must run AFTER the init fetch resolves, so we
  // key the effect off `session`.
  useEffect(() => {
    if (session === null || prevStateRef.current !== "init") return;
    prevStateRef.current = session.state;
  }, [session]);

  // Live transcript stream; the backend emits one event per persisted
  // final segment. Bounded to the most recent 200 entries so an
  // hours-long session cannot grow the list without limit. A success
  // event also clears any lingering failure strip (design D5).
  useEffect(() => {
    const unlisten = events.listenTranscriptEvent.listen((event) => {
      setTranscriptError(null);
      // First persisted segment reveals the active meeting id (FR-6).
      setMeetingId(event.payload.meeting_id);
      setTranscripts((prev) => {
        // Same-speaker fragments are merged by the backend into the
        // previous row: the merged event reuses that row's start_ms and
        // speaker, so an exact match replaces the line in place instead of
        // appending a fragmented twin.
        const idx = prev.findIndex(
          (tr) =>
            tr.start_ms === event.payload.start_ms &&
            (tr.speaker ?? "") === (event.payload.speaker ?? ""),
        );
        if (idx >= 0) {
          const copy = prev.slice();
          copy[idx] = event.payload;
          return copy;
        }
        return [...prev.slice(-199), event.payload];
      });
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // Rehydrate the live transcript after a remount. Switching tabs unmounts
  // this module, so the event-driven list starts empty even though the
  // backend collector keeps persisting segments. The in-progress meeting
  // row (`ended_at === null`) is the source of truth; its segment timestamps
  // are already wall-clock ms, matching the live `listen-transcript-event`
  // stream. Every live event is persisted first, so the DB snapshot is a
  // superset of anything already in memory and replacing the list is
  // lossless.
  useEffect(() => {
    if (hydratedRef.current || !activeState) return;
    hydratedRef.current = true;
    let cancelled = false;
    void (async () => {
      const meetings = await commands.listListenMeetings();
      if (meetings.status === "error" || cancelled) return;
      // Rows are ordered newest-first; the newest in-progress row is the
      // live session (reclaimed slots may leave older abandoned ones).
      const active = meetings.data.find((m) => m.ended_at === null);
      if (!active) return;
      setMeetingId(active.id);
      const detail = await commands.getListenMeeting(active.id);
      const loaded = detail.status === "ok" ? detail.data : null;
      if (loaded === null || cancelled) return;
      const lines = loaded.segments.map((seg) => ({
        meeting_id: loaded.id,
        start_ms: seg.start_ms,
        end_ms: seg.end_ms,
        text: seg.text,
        // Joint attribution label (P3) takes precedence, matching the
        // speaker field of live listen-transcript-events.
        speaker: seg.speaker_label ?? seg.speaker_name ?? "",
      }));
      historyCutoffRef.current =
        lines.length > 0 ? lines[lines.length - 1].end_ms : 0;
      setTranscripts(lines.slice(-200));
    })();
    return () => {
      cancelled = true;
    };
  }, [activeState]);

  // Streaming caption stream (`StreamCaptionEvent`) is active when the user
  // picked a streaming-capable model. It pushes tentative lines and then
  // finalises them; lines are keyed by `line_id` so rewrites happen in place
  // rather than growing a second tail. This path directly addresses the
  // user-reported 10 s lag issue.
  useEffect(() => {
    const unlisten = events.streamCaptionEvent.listen((event) => {
      setTranscriptError(null);
      const { line_id, start_ms, speaker, text, is_final } = event.payload;
      setCaptions((prev) => {
        const idx = prev.findIndex((c) => c.line_id === line_id);
        const next: CaptionLine = {
          line_id,
          start_ms,
          // The caption worker sends no name; stamp the line with the
          // live talker (restamped on every tentative rewrite).
          speaker: speaker?.trim() || activeSpeakerRef.current || "",
          text: text ?? "",
          is_final,
        };
        if (idx >= 0) {
          const copy = prev.slice();
          copy[idx] = next;
          // Drop empty final tail lines so we never leave a blank placeholder.
          if (is_final && (next.text ?? "").trim().length === 0) {
            copy.splice(idx, 1);
          }
          return copy.slice(-200);
        }
        const appended = [...prev, next];
        return appended.slice(-200);
      });
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // Live talker transitions from the meeting observer; drive the caption
  // stamp and the "speaking" chip in the session header.
  useEffect(() => {
    const unlisten = events.listenSpeakerActiveEvent.listen((event) => {
      const name = event.payload.speaker?.trim() || null;
      activeSpeakerRef.current = name;
      setActiveSpeaker(name);
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // Segment failure stream; keeps only the latest failure message so a
  // burst of failures cannot flood the UI.
  useEffect(() => {
    const unlisten = events.listenTranscriptFailed.listen((event) => {
      setTranscriptError(event.payload.error);
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // The meeting app is audibly playing while its loopback track stays silent.
  useEffect(() => {
    const unlisten = events.listenLoopbackSilentEvent.listen(() => {
      setLoopbackSilent(true);
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // Keep the newest transcript in view.
  useEffect(() => {
    transcriptEndRef.current?.scrollIntoView({ block: "end" });
  }, [transcripts, captions]);

  const loadProcesses = useCallback(async () => {
    // Meeting mode lists only conferencing apps a provider claims (FR8);
    // Lecture/Dictation keep the full eligible list.
    const kind = mode === "meeting" ? "Meeting" : "All";
    const res = await commands.listListenCaptureProcesses(kind);
    if (res.status === "error") {
      setProcesses([]);
      setError(`${t("listen.meeting.processLoadError")} (${res.error})`);
      return;
    }
    setProcesses(res.data);
    // Drop a selection whose process vanished between refreshes.
    setSelectedPid((current) =>
      res.data.some((p) => String(p.process_id) === current) ? current : "",
    );
  }, [t, mode]);

  useEffect(() => {
    void loadProcesses();
  }, [loadProcesses]);

  // Runs one lifecycle command behind the pending gate. On success the
  // gate releases when the matching state event arrives; on failure it
  // releases here together with the error line.
  const act = useCallback(
    async (
      action: PendingAction,
      failureKey: string,
      invoke: () => ReturnType<typeof commands.pauseListenSession>,
    ) => {
      if (pending !== null || session === null) return;
      setPending(action);
      setError(null);
      const res = await invoke();
      if (res.status === "error") {
        setPending(null);
        setError(`${t(failureKey)} (${res.error})`);
      }
    },
    [pending, session, t],
  );

  const onStart = async () => {
    if (busy) return;
    if (requiresProcess && !selected) return;
    lastMode = mode;
    setPending("start");
    setError(null);
    // Loopback modes always have a selection here (gated above); dictation
    // passes the picked app only when one is selected (optional loopback).
    const pid = selected?.process_id ?? null;
    const res = await commands.startListenSession(mode, pid);
    if (res.status === "error") {
      setPending(null);
      if (res.error.includes("no longer available")) {
        // Stale selection: clear it, refresh the list, explain what
        // happened (design §Error Handling).
        setSelectedPid("");
        void loadProcesses();
        setError(
          t("listen.meeting.staleProcess", {
            name: selected!.executable_name,
          }),
        );
      } else {
        setError(`${t("listen.meeting.startError")} (${res.error})`);
      }
      return;
    }
    if (selected) lastSource = selected;
    setSource(selected);
    setTranscripts([]);
    setCaptions([]);
    setTranscriptError(null);
    setLoopbackSilent(false);
    // Reset the record view for the fresh session: Transcript tab active,
    // meeting id unknown until the first segment lands.
    setTab("transcript");
    setMeetingId(null);
    // A fresh session has no rehydrated history; keep the caption stream
    // owning the whole live tail again.
    historyCutoffRef.current = 0;
    // Pending releases when the Recording event arrives.
  };

  const onPause = () =>
    void act("pause", "listen.meeting.pauseError", () =>
      commands.pauseListenSession(),
    );
  const onResume = () =>
    void act("resume", "listen.meeting.resumeError", () =>
      commands.resumeListenSession(),
    );
  const onStop = () =>
    void act("stop", "listen.meeting.stopError", () =>
      commands.stopListenSession(),
    );
  const onDiscard = () => {
    setConfirmDiscard(false);
    void act("cancel", "listen.meeting.cancelError", () =>
      commands.cancelListenSession(),
    );
  };

  return (
    <div className="flex h-full flex-col">
      <header className="flex shrink-0 items-center gap-3 border-b border-kw-border bg-kw-bg-card px-6 py-4">
        <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {t(`listen.app.nav.${activeMode}`)}
        </h2>
      </header>

      <div className="flex flex-1 flex-col items-center overflow-y-auto p-6">
        {error && (
          <p
            role="alert"
            className="mb-4 w-full max-w-xl rounded-kw-md bg-kw-error/10 p-3 text-sm text-kw-error"
          >
            {error}
          </p>
        )}

        {activeState ? (
          <KiwordCard className="w-full max-w-xl p-6">
            <div
              aria-live="polite"
              aria-label={t("listen.meeting.sessionAria")}
              className="flex items-center gap-3"
            >
              <span
                aria-hidden="true"
                className={cn(
                  "inline-block h-2.5 w-2.5 shrink-0 rounded-full",
                  state === "recording"
                    ? "animate-pulse bg-kw-error"
                    : "bg-kw-warning",
                )}
              />
              <p className="min-w-0 truncate text-sm font-medium text-kw-text-primary">
                {state === "recording" ? statusLabelRecording : statusLabelPaused}
              </p>
            </div>
            <div className="mt-6">
              <RecordTabs
                active={tab}
                onChange={setTab}
                panels={{
                  transcript: (
                    <div
                      aria-label={t("listen.meeting.transcriptTitle")}
                      aria-live="polite"
                      className="max-h-56 overflow-y-auto rounded-kw-md border border-kw-border bg-kw-bg-page p-3"
                    >
                      {transcripts.length === 0 && captions.length === 0 ? (
                        <p className="text-xs text-kw-text-secondary">
                          {t("listen.meeting.transcriptWaiting")}
                        </p>
                      ) : (
                        <div>
                          {(() => {
                            // Choose the most-available source: streaming captions
                            // (stream-caption-event) are the low-latency path and
                            // are preferred when present; otherwise we fall back to
                            // the persisted final segment events
                            // (listen-transcript-event) that arrive much later.
                            // While captions own the live tail, transcript lines up
                            // to the rehydration cutoff still render as history —
                            // after a remount they have no caption twin, and later
                            // transcript lines are the persisted twins of the live
                            // captions, so hiding them avoids duplicates. With no
                            // rehydration the cutoff is 0, which reproduces the
                            // original captions-only behaviour.
                            const history =
                              captions.length > 0
                                ? transcripts.filter(
                                    (tr) => tr.end_ms <= historyCutoffRef.current,
                                  )
                                : transcripts;
                            const lines = [...history, ...captions];
                            return lines.map((line, i) => {
                              const prev = lines[i - 1];
                              const curr = line;
                              const currSp = curr.speaker?.trim() ?? "";
                              const prevSp = prev?.speaker?.trim() ?? "";
                              const isChange =
                                i === 0 ||
                                (currSp.length === 0 && prevSp.length === 0
                                  ? false
                                  : currSp !== prevSp);
                              const start = "start_ms" in curr ? curr.start_ms : 0;
                              const text = "text" in curr ? curr.text : "";
                              const speaker = "speaker" in curr ? curr.speaker ?? "" : "";
                              const isTentative = "is_final" in curr ? !curr.is_final : false;
                              const lastIndex = lines.length - 1;
                              return (
                                <TranscriptLine
                                  key={`${start}-${i}`}
                                  startMs={start}
                                  speaker={speaker}
                                  text={text}
                                  isSpeakerChange={isChange}
                                  isTentative={isTentative}
                                  animateIn={i === lastIndex}
                                />
                              );
                            });
                          })()}
                        </div>
                      )}
                      <div ref={transcriptEndRef} aria-hidden="true" />
                    </div>
                  ),
                  // The live panels fetch their own slices: My Note keeps
                  // pre-id edits local, AI Summary / Todo List load once the
                  // id is known and refresh on tab activation / focus.
                  myNote: <RecordNote meetingId={meetingId} />,
                  aiSummary: <RecordSummary meetingId={meetingId} />,
                  todoList: <RecordActionItems meetingId={meetingId} />,
                }}
              />
            </div>
            {loopbackSilent && (
              <div
                role="status"
                className="mt-3 rounded-kw-md bg-kw-warning/10 p-3"
              >
                <p className="text-xs font-medium text-kw-warning">
                  {t("listen.meeting.loopbackSilentTitle")}
                </p>
                <p className="mt-1 text-xs text-kw-text-secondary">
                  {t("listen.meeting.loopbackSilentHint")}
                </p>
              </div>
            )}
            {transcriptError && (
              <div
                role="alert"
                className="mt-3 rounded-kw-md bg-kw-error/10 p-3"
              >
                <p className="text-xs font-medium text-kw-error">
                  {t("listen.meeting.transcriptErrorTitle")}
                </p>
                <p className="mt-1 text-xs text-kw-text-secondary">
                  {t("listen.meeting.transcriptErrorHint")}
                </p>
                <p className="mt-1 break-words text-xs text-kw-error">
                  {transcriptError}
                </p>
              </div>
            )}
            <div className="mt-6 flex items-center gap-2">
              {state === "recording" ? (
                <KiwordButton
                  variant="secondary"
                  onClick={onPause}
                  disabled={busy}
                  aria-busy={pending === "pause"}
                >
                  {pending === "pause" ? (
                    <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                  ) : (
                    <Pause className="h-4 w-4" aria-hidden="true" />
                  )}
                  {t("listen.meeting.pause")}
                </KiwordButton>
              ) : (
                <KiwordButton
                  variant="secondary"
                  onClick={onResume}
                  disabled={busy}
                  aria-busy={pending === "resume"}
                >
                  {pending === "resume" ? (
                    <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                  ) : (
                    <Play className="h-4 w-4" aria-hidden="true" />
                  )}
                  {t("listen.meeting.resume")}
                </KiwordButton>
              )}
              <KiwordButton
                onClick={onStop}
                disabled={busy}
                aria-busy={pending === "stop"}
              >
                {pending === "stop" ? (
                  <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                ) : (
                  <Square className="h-4 w-4" aria-hidden="true" />
                )}
                {t("listen.meeting.stop")}
              </KiwordButton>
              <KiwordButton
                variant="ghost"
                className="ml-auto text-kw-text-secondary"
                onClick={() => setConfirmDiscard(true)}
                disabled={busy}
              >
                {t("listen.meeting.discard")}
              </KiwordButton>
            </div>
          </KiwordCard>
        ) : state === "finalizing" ? (
          <KiwordCard className="w-full max-w-xl p-6">
            <div aria-live="polite" className="flex items-center gap-3">
              <Loader2
                className="h-5 w-5 shrink-0 animate-spin text-kw-primary-500"
                aria-hidden="true"
              />
              <p className="text-sm text-kw-text-secondary">
                {t("listen.meeting.finalizing")}
              </p>
            </div>
          </KiwordCard>
        ) : (
          // Preflight (uninitialized / idle / done). Mode is pinned by the
          // sidebar tab — this surface therefore shows ONE mode's hero
          // info card (signals + scenarios) followed by the mode-specific
          // next step (pick an app for loopback modes, or a mic hint for
          // dictation). The user never picks a "type of meeting" here.
          <KiwordCard className="w-full max-w-xl p-6">
            <div className="space-y-6">
              <div
                className={cn(
                  "relative flex flex-col gap-3 rounded-kw-md border p-4",
                  "border-kw-primary-500/50 bg-kw-bg-hover shadow-kw-sm",
                )}
              >
                <div className="flex items-start gap-3">
                  <span
                    className="flex h-9 w-9 shrink-0 items-center justify-center rounded-kw-md border border-kw-primary-500/50 bg-kw-primary-50 text-kw-primary-600"
                    aria-hidden="true"
                  >
                    <currentModeOption.icon className="h-5 w-5" />
                  </span>
                  <div className="min-w-0 flex-1">
                    <p className="font-medium text-kw-text-primary">
                      {currentModeOption.label}
                    </p>
                    <p className="mt-1 text-xs text-kw-text-secondary">
                      {currentModeOption.description}
                    </p>
                  </div>
                </div>

                {/* Signal-source chips: two fixed slots so the user can see
                 * at a glance which audio tracks this tab records. */}
                <div className="flex gap-2 text-xs">
                  <span
                    title={
                      currentModeOption.micEnabled
                        ? t("listen.meeting.signalMic")
                        : `${t("listen.meeting.signalMic")} · ${t("listen.meeting.signalOff")}`
                    }
                    className={cn(
                      "inline-flex items-center gap-1.5 rounded-kw-sm border px-2 py-0.5",
                      currentModeOption.micEnabled
                        ? "border-kw-primary-500/40 bg-kw-primary-50 text-kw-primary-700"
                        : "border-kw-border bg-kw-bg-page text-kw-text-muted line-through opacity-70",
                    )}
                  >
                    <Mic className="h-3 w-3" aria-hidden="true" />
                    {t("listen.meeting.signalMic")}
                  </span>
                  <span
                    title={
                      loopbackActive
                        ? t("listen.meeting.signalLoopback")
                        : `${t("listen.meeting.signalLoopback")} · ${t("listen.meeting.signalOff")}`
                    }
                    className={cn(
                      "inline-flex items-center gap-1.5 rounded-kw-sm border px-2 py-0.5",
                      loopbackActive
                        ? "border-kw-primary-500/40 bg-kw-primary-50 text-kw-primary-700"
                        : "border-kw-border bg-kw-bg-page text-kw-text-muted line-through opacity-70",
                    )}
                  >
                    <Volume2 className="h-3 w-3" aria-hidden="true" />
                    {t("listen.meeting.signalLoopback")}
                  </span>
                </div>

                <p className="text-xs text-kw-text-muted">
                  {currentModeOption.scenarios}
                </p>
              </div>

              {/* Mode-specific next-step block: the process picker shows
               * for every mode — required for loopback modes, optional for
               * dictation (adds the app's audio to the mic track). The mic
               * hint above applies to dictation only. */}
              {activeMode === "dictation" && (
                <div className="flex items-start gap-2 rounded-kw-md border border-kw-border bg-kw-bg-page p-3 text-xs text-kw-text-secondary">
                  <Info
                    className="mt-0.5 h-4 w-4 shrink-0 text-kw-primary-500"
                    aria-hidden="true"
                  />
                  <p>{t("listen.meeting.requiresMicHint")}</p>
                </div>
              )}
              <div className="space-y-2 border-t border-kw-border pt-4">
                <p className="text-xs text-kw-text-secondary">
                  {requiresProcess
                    ? t("listen.meeting.requiresProcess")
                    : t("listen.meeting.optionalProcess")}
                </p>
                <label
                  htmlFor="listen-meeting-process"
                  className="block text-sm font-medium text-kw-text-primary"
                >
                  {requiresProcess
                    ? t("listen.meeting.pickLabel")
                    : t("listen.meeting.pickLabelOptional")}
                </label>
                  <div className="mt-2 flex items-center gap-2">
                    <select
                      id="listen-meeting-process"
                      value={selectedPid}
                      onChange={(e) => setSelectedPid(e.target.value)}
                      disabled={processes === null || processes.length === 0}
                      className="h-10 min-w-0 flex-1 rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary focus:outline-none focus:ring-2 focus:ring-kw-primary-500 disabled:cursor-not-allowed disabled:opacity-60"
                    >
                      <option value="">
                        {processes === null
                          ? t("listen.meeting.loading")
                          : t("listen.meeting.pickPlaceholder")}
                      </option>
                      {processes?.map((p) => (
                        <option key={p.process_id} value={String(p.process_id)}>
                          {p.executable_name} — {p.window_title}
                        </option>
                      ))}
                    </select>
                    <KiwordButton
                      variant="outline"
                      size="icon"
                      onClick={() => void loadProcesses()}
                      disabled={processes === null}
                      aria-label={t("listen.meeting.refresh")}
                      title={t("listen.meeting.refresh")}
                    >
                      <RefreshCw className="h-4 w-4" aria-hidden="true" />
                    </KiwordButton>
                  </div>
                  {processes !== null && processes.length === 0 && (
                    <p className="text-xs text-kw-text-secondary">
                      {t("listen.meeting.empty")}
                    </p>
                  )}
              </div>

              <KiwordButton
                className="w-full"
                onClick={() => void onStart()}
                disabled={busy || (requiresProcess && !selected)}
                aria-busy={pending === "start"}
              >
                {pending === "start" && (
                  <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                )}
                {startLabel}
              </KiwordButton>
            </div>
          </KiwordCard>
        )}
      </div>

      <Modal
        isOpen={confirmDiscard}
        onClose={() => setConfirmDiscard(false)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.meeting.discardConfirmTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.meeting.discardConfirmBody")}
          </p>
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              variant="outline"
              onClick={() => setConfirmDiscard(false)}
            >
              {t("listen.meeting.keepRecording")}
            </KiwordButton>
            <KiwordButton variant="danger" onClick={onDiscard}>
              {t("listen.meeting.discardConfirmAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}
