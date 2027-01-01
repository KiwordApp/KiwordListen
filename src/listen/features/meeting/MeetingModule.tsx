// Meeting module (openspec: add-listen-meeting-session-controls): preflight
// process picker plus session lifecycle controls. The backend session state
// (`getListenSessionState` + `listen-session-state-event`) is the single
// source of truth; local state is limited to the fetched process list, the
// selected source, the in-flight action, and a transient error line.

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import {
  ArrowLeft,
  FileAudio,
  HelpCircle,
  Loader2,
  Pause,
  Play,
  Square,
} from "lucide-react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { captureSourceLabel } from "@listen/ui/utils/captureSource";
import { commands, events } from "@/bindings";
import type {
  CaptureProcess,
  ListenSessionStateEvent,
  ListenTranscriptEvent,
  SessionMode,
  SessionState,
} from "@/bindings";
import { AppWindowControls } from "@listen/ui/components/AppWindowChrome";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";
import { TranscriptLine } from "@listen/ui/components/TranscriptLine";
import { cn } from "@listen/ui/utils/cn";
import {
  persistedSpeaker,
  stampCaptionSpeaker,
} from "@listen/ui/utils/captionSpeaker";
import { ApplicationPicker } from "./ApplicationPicker";
import { CustomWordsCard } from "./CustomWords";
import { RecordActionItems } from "@listen/features/record/RecordActionItems";
import { RecordNote } from "@listen/features/record/RecordNote";
import { RecordSummary } from "@listen/features/record/RecordSummary";
import { RecordTabs } from "@listen/features/record/RecordTabs";
import type { RecordTabId } from "@listen/features/record/RecordTabs";

// Actions mapping 1:1 onto the lifecycle commands; `pending` gates every
// control so a double click cannot fire a second command while the first
// is still in flight (each success releases the gate via a state event).
type PendingAction =
  "start" | "import" | "pause" | "resume" | "stop" | "cancel";

// The file picker offers every format the backend decoder accepts. A dropped
// file of any type is still tried, so the filter only shapes the dialog.
const IMPORT_EXTENSIONS = [
  "mp3",
  "m4a",
  "aac",
  "wav",
  "flac",
  "ogg",
  "oga",
  "opus",
  "aif",
  "aiff",
  "mp4",
  "m4v",
  "mov",
  "webm",
];

interface MeetingModuleProps {
  /** Called once per completed session with its meeting id so ListenApp can
   *  open that meeting's transcript. `null` when the session never revealed an
   *  id (nothing persisted), which falls back to the History list. */
  onSessionComplete?: (meetingId: number | null) => void;
  /** Opens Settings → Models so the user can download a speech model. */
  onOpenModelSettings?: () => void;
  /** A file path dropped onto the app, to import as an offline session
   *  (openspec: add-listen-audio-import). The shell sets it on a window drop
   *  and the module consumes it once, the same one-shot hand-off History uses
   *  for `openMeetingId`. */
  pendingImportPath?: string | null;
  /** Called once the pending import has been handled, so the shell can clear
   *  it. */
  onImportPathConsumed?: () => void;
  /** Reports whether a live session is on screen, so the shell can hide its
   *  navigation and give the transcript the full width. */
  onImmersiveChange?: (immersive: boolean) => void;
  /** Closes the dictation view and returns to the Home list. Provided when the
   *  module is hosted as a Home sub-view; a live session keeps recording in
   *  the background, so leaving only detaches the view. */
  onBack?: () => void;
  /** The Space a session started here is filed into (`null` = "My Notes").
   *  Set when the user opens a Space before starting a new meeting. */
  initialFolderId?: number | null;
}

export function MeetingModule({
  onSessionComplete,
  onOpenModelSettings,
  pendingImportPath = null,
  onImportPathConsumed,
  onImmersiveChange,
  onBack,
  initialFolderId = null,
}: MeetingModuleProps) {
  const { t } = useTranslation();

  // `null` session means "not initialized yet"; the first
  // getListenSessionState response or event fills it in.
  const [session, setSession] = useState<ListenSessionStateEvent | null>(null);
  const [processes, setProcesses] = useState<CaptureProcess[] | null>(null);
  const [selectedPid, setSelectedPid] = useState<string>("");
  const [changingOverlay, setChangingOverlay] = useState(false);
  const [pending, setPending] = useState<PendingAction | null>(null);
  const [error, setError] = useState<string | null>(null);
  // No downloaded speech model: shown as a guided block with a shortcut to
  // Settings → Models instead of the backend's internal error string.
  const [modelMissing, setModelMissing] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  // Hover/focus tooltip listing the file formats the import decoder accepts.
  const [showImportFormats, setShowImportFormats] = useState(false);
  const [micEnabled, setMicEnabled] = useState(true);
  const [appEnabled, setAppEnabled] = useState(true);
  const mode: SessionMode = appEnabled
    ? micEnabled
      ? "meeting"
      : "lecture"
    : "dictation";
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
  // The live stream lost its audio feed (StreamStallEvent, e.g. a headset
  // disconnected); cleared when audio resumes and when the session ends.
  const [audioStalled, setAudioStalled] = useState(false);
  // Active meeting id, revealed by the first transcript event or by
  // rehydration; null until then. State (not a ref) so the record panels
  // re-render and start fetching their own slices once the id exists.
  const [meetingId, setMeetingId] = useState<number | null>(null);
  // Selected record tab; a fresh session resets it to Transcript.
  const [tab, setTab] = useState<RecordTabId>("transcript");

  const state = session?.state ?? null;
  const activeState = state === "recording" || state === "paused";
  const activeMode =
    (activeState || state === "finalizing" ? session?.mode : mode) ?? mode;
  // An import feeds the decoder far faster than real time, so the audio is
  // fully decoded and segmented long before the single-engine ASR queue
  // drains: the session flips to `Finalizing` while the last segments are
  // still being transcribed. Keep the live transcript view (instead of the
  // finalizing spinner) so those trailing lines stay visible until `done`.
  // Live capture produces audio in real time, so its queue never backs up
  // and it keeps the plain spinner.
  const importFinalizing = state === "finalizing" && activeMode === "import";
  const busy = pending !== null || session === null;
  // Only Lecture hard-requires a target app (design D5). Meeting may start
  // without one and record the system mix instead, so its selection stays
  // optional and simply tracks the picker visibility.
  const requiresProcess = mode === "lecture";
  const selected = appEnabled
    ? (processes?.find((p) => String(p.process_id) === selectedPid) ?? null)
    : null;
  const sourceLabel = captureSourceLabel(
    t,
    activeMode,
    session?.capture_source,
    true,
    session?.mic_unavailable,
  );
  // A live session (recording/paused/finalizing) is a focused, second-level
  // view: report it so the shell hides its navigation while the transcript
  // owns the window.
  useLayoutEffect(() => {
    onImmersiveChange?.(activeState || state === "finalizing");
  }, [activeState, state, onImmersiveChange]);

  // Initialize from the backend so a session started elsewhere (or before
  // a remount) is reflected immediately.
  useEffect(() => {
    void commands.getListenSessionState().then(setSession);
  }, []);

  useEffect(() => {
    const subscription = listen<boolean>(
      "listen-overlay-visibility",
      ({ payload }) =>
        setSession(
          (current) => current && { ...current, overlay_visible: payload },
        ),
    );
    return () => {
      void subscription.then((dispose) => dispose());
    };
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

      // Fire the completion hand-off iff the transition was
      // finalizing → done. Anything else (a remount with state already
      // `done`, idle → recording, cancel → idle, …) must NOT redirect
      // so users can start a second meeting without a loop. The meeting id
      // lets ListenApp open the finished transcript instead of the list.
      if (prev === "finalizing" && event.payload.state === "done") {
        onSessionComplete?.(meetingId);
      }

      // Terminal states end the roster stream; drop the stale label so a
      // new session starts clean.
      if (event.payload.state === "idle" || event.payload.state === "done") {
        activeSpeakerRef.current = null;
        setLoopbackSilent(false);
        setAudioStalled(false);
      }

      setSession(event.payload);
      setPending(null);
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, [onSessionComplete, meetingId]);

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
        // appending a fragmented twin. Rows carry the stable segment id,
        // which is the reliable key; start/speaker only serves rows that
        // predate ids.
        const payload = event.payload;
        const idx = prev.findIndex((tr) =>
          payload.segment_id != null && tr.segment_id != null
            ? tr.segment_id === payload.segment_id
            : tr.start_ms === payload.start_ms &&
              (tr.speaker ?? "") === (payload.speaker ?? ""),
        );
        if (idx >= 0) {
          const copy = prev.slice();
          copy[idx] = payload;
          return copy;
        }
        return [...prev.slice(-199), payload];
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
        // Stable row id so a later listen-segment-updated patch can find
        // this line without relying on start/speaker heuristics.
        segment_id: seg.id,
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

  // A speaker's name changes while recording: the app names a voice cluster from the
  // Teams mic state, or the user renames one in History. The rows are already rewritten
  // in storage; swap the name on the lines the list holds instead of leaving each with
  // the label it was first shown under. Lines keep their place; only `speaker` changes.
  const meetingIdRef = useRef<number | null>(null);
  meetingIdRef.current = meetingId;
  useEffect(() => {
    const unlisten = events.listenSpeakersChangedEvent.listen((event) => {
      if (event.payload.meeting_id !== meetingIdRef.current) return;
      void (async () => {
        const detail = await commands.getListenMeeting(
          event.payload.meeting_id,
        );
        if (detail.status !== "ok" || detail.data === null) return;
        const names = new Map(
          detail.data.segments.map((seg) => [
            seg.start_ms,
            seg.speaker_label ?? seg.speaker_name ?? "",
          ]),
        );
        setTranscripts((prev) =>
          prev.map((line) => {
            const name = names.get(line.start_ms);
            return name === undefined || name === (line.speaker ?? "")
              ? line
              : { ...line, speaker: name };
          }),
        );
      })();
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // A committed correction replaces one persisted row's text (design
  // decision 2). Patch the matching line in place; rows that no longer
  // match (deleted, re-attributed or already replaced) are left alone,
  // so a late result can never overwrite newer speech (spec: 迟到结果).
  useEffect(() => {
    const unlisten = events.listenSegmentUpdated.listen((event) => {
      if (event.payload.meeting_id !== meetingIdRef.current) return;
      setTranscripts((prev) => {
        const idx = prev.findIndex(
          (tr) => tr.segment_id === event.payload.segment_id,
        );
        if (idx < 0) return prev;
        const copy = prev.slice();
        copy[idx] = { ...copy[idx], text: event.payload.text };
        return copy;
      });
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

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
          // live talker while it is first spoken. The stamp sticks (see
          // stampCaptionSpeaker) and a final line shows its persisted row.
          speaker: stampCaptionSpeaker(
            speaker,
            idx >= 0 ? prev[idx].speaker : undefined,
            text ?? "",
            activeSpeakerRef.current,
          ),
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

  // The live stream stopped receiving audio (device lost, capture died).
  useEffect(() => {
    const unlisten = events.streamStallEvent.listen((event) => {
      setAudioStalled(event.payload.stalled);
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
    if (mode === "dictation") return;
    const kind = "All";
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
    if (busy || (!micEnabled && !appEnabled)) return;
    if (requiresProcess && !selected) return;
    setPending("start");
    setError(null);
    setModelMissing(false);
    // A session cannot transcribe without a downloaded model. Probe up front
    // so a missing model is surfaced as actionable guidance instead of the
    // backend's internal "no downloaded transcription model available" error.
    const models = await commands.getAvailableModels();
    if (models.status === "ok" && !models.data.some((m) => m.is_downloaded)) {
      setPending(null);
      setModelMissing(true);
      return;
    }
    // Lecture always has a selection here (gated above); Meeting and
    // dictation pass the picked app only when one is selected — without
    // one, Meeting records the system mix (design D5).
    // A Space opened before starting a new meeting files it there (task 4.3);
    // otherwise the session starts unfiled ("My Notes").
    const pid = selected?.process_id ?? null;
    const res = await commands.startListenSession(mode, pid, initialFolderId);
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
      } else if (res.error.includes("no downloaded transcription model")) {
        // The model disappeared between the probe above and the start.
        setModelMissing(true);
      } else {
        setError(`${t("listen.meeting.startError")} (${res.error})`);
      }
      return;
    }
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

  // Import a local audio or video file as an offline session (openspec:
  // add-listen-audio-import): the backend decodes it to 16 kHz mono and drives
  // it through the same pipeline a Meeting uses, so progress and the outcome
  // arrive on the existing session-state event exactly like a live session.
  // The caller holds the pending gate.
  const runImport = useCallback(
    async (path: string) => {
      setError(null);
      setModelMissing(false);
      setPending("import");
      // A session cannot transcribe without a downloaded model; probe up front
      // so a missing model is surfaced as actionable guidance (same as onStart).
      const models = await commands.getAvailableModels();
      if (models.status === "ok" && !models.data.some((m) => m.is_downloaded)) {
        setPending(null);
        setModelMissing(true);
        return;
      }
      const res = await commands.startListenImportSession(path);
      if (res.status === "error") {
        setPending(null);
        if (res.error.includes("no downloaded transcription model")) {
          setModelMissing(true);
        } else {
          setError(`${t("listen.meeting.importError")} (${res.error})`);
        }
        return;
      }
      setTranscripts([]);
      setCaptions([]);
      setTranscriptError(null);
      setLoopbackSilent(false);
      setTab("transcript");
      setMeetingId(null);
      historyCutoffRef.current = 0;
      // Pending releases when the Recording event arrives.
    },
    [t],
  );

  const onImport = async () => {
    if (busy) return;
    // Gate the controls while the native picker is open too, so a second
    // click cannot slip a start in behind the dialog.
    setPending("import");
    const picked = await open({
      multiple: false,
      directory: false,
      filters: [
        {
          name: t("listen.meeting.importFilter"),
          extensions: IMPORT_EXTENSIONS,
        },
      ],
    });
    if (typeof picked !== "string") {
      setPending(null);
      return;
    }
    await runImport(picked);
  };

  // A file dropped onto the app imports through the same path as the picker.
  // The shell hands the path over once; wait for the first session state (so
  // the guards are meaningful), then consume it. A live or in-flight session
  // owns the controls, so a drop then would only be rejected by the backend.
  const onImportPathConsumedRef = useRef(onImportPathConsumed);
  onImportPathConsumedRef.current = onImportPathConsumed;
  useEffect(() => {
    if (pendingImportPath === null) return;
    if (session === null) return;
    onImportPathConsumedRef.current?.();
    if (pending !== null || activeState || state === "finalizing") return;
    void runImport(pendingImportPath);
  }, [pendingImportPath, session, pending, activeState, state, runImport]);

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
  const toggleFloatingWindow = async () => {
    if (!session || changingOverlay) return;
    const visible = !session.overlay_visible;
    setChangingOverlay(true);
    try {
      await invoke("set_listen_status_overlay_visible", { visible });
      setSession(
        (current) => current && { ...current, overlay_visible: visible },
      );
    } catch (error) {
      setError(String(error));
    } finally {
      setChangingOverlay(false);
    }
  };
  const onDiscard = () => {
    setConfirmDiscard(false);
    void act("cancel", "listen.meeting.cancelError", () =>
      commands.cancelListenSession(),
    );
  };

  return (
    <div className="flex h-full flex-col">
      <header
        data-tauri-drag-region="deep"
        className="flex h-14 shrink-0 items-center gap-3 border-b border-kw-border bg-kw-bg-card pl-6"
      >
        {onBack && (
          <KiwordButton
            variant="ghost"
            size="sm"
            onClick={onBack}
            aria-label={t("listen.history.back")}
          >
            <ArrowLeft className="h-4 w-4" aria-hidden="true" />
            {t("listen.history.back")}
          </KiwordButton>
        )}
        <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {t("listen.app.nav.dictation")}
        </h2>
        {(activeState || state === "finalizing") && (
          <KiwordButton
            variant="outline"
            className="ms-auto"
            disabled={changingOverlay}
            aria-busy={changingOverlay}
            onClick={toggleFloatingWindow}
          >
            {t(
              session?.overlay_visible
                ? "listen.capture.hide"
                : "listen.capture.show",
            )}
          </KiwordButton>
        )}
        <AppWindowControls
          className={
            activeState || state === "finalizing" ? undefined : "ms-auto"
          }
        />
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

        {modelMissing && (
          <div
            role="alert"
            className="mb-4 w-full max-w-xl rounded-kw-md bg-kw-error/10 p-3 text-sm"
          >
            <p className="font-medium text-kw-error">
              {t("listen.meeting.modelMissingTitle")}
            </p>
            <p className="mt-1 text-kw-text-secondary">
              {t("listen.meeting.modelMissingHint")}
            </p>
            {onOpenModelSettings && (
              <KiwordButton
                variant="secondary"
                size="sm"
                className="mt-3"
                onClick={onOpenModelSettings}
              >
                {t("listen.meeting.modelMissingAction")}
              </KiwordButton>
            )}
          </div>
        )}

        {activeState || importFinalizing ? (
          <KiwordCard className="w-full max-w-4xl p-6">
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
                {t(`listen.statusOverlay.${state}`)} · {sourceLabel}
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
                      className="h-[clamp(12rem,48vh,42rem)] select-text overflow-y-auto rounded-kw-md border border-kw-border bg-kw-bg-page p-3"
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
                                    (tr) =>
                                      tr.end_ms <= historyCutoffRef.current,
                                  )
                                : transcripts;
                            const lines = [...history, ...captions];
                            // A final caption shows the name of the persisted
                            // row that covers it, not its live stamp.
                            const nameOf = (l: (typeof lines)[number]) =>
                              "line_id" in l && l.is_final
                                ? (persistedSpeaker(transcripts, l.start_ms) ??
                                  l.speaker)
                                : (l.speaker ?? "");
                            return lines.map((line, i) => {
                              const prev = lines[i - 1];
                              const curr = line;
                              const speaker = nameOf(curr);
                              const currSp = speaker.trim();
                              const prevSp = prev ? nameOf(prev).trim() : "";
                              const isChange =
                                i === 0 ||
                                (currSp.length === 0 && prevSp.length === 0
                                  ? false
                                  : currSp !== prevSp);
                              const start =
                                "start_ms" in curr ? curr.start_ms : 0;
                              const text = "text" in curr ? curr.text : "";
                              const isTentative =
                                "is_final" in curr ? !curr.is_final : false;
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
            {audioStalled && (
              <div
                role="alert"
                className="mt-3 rounded-kw-md bg-kw-warning/10 p-3"
              >
                <p className="text-xs font-medium text-kw-warning">
                  {t("listen.meeting.audioStalledTitle")}
                </p>
                <p className="mt-1 text-xs text-kw-text-secondary">
                  {t("listen.meeting.audioStalledHint")}
                </p>
              </div>
            )}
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
            {importFinalizing ? (
              // The import feed is already done and the backend is draining
              // the ASR queue, so stop/discard no longer apply; show progress
              // instead of dead controls while the last lines land.
              <div className="mt-6 flex items-center gap-3" aria-live="polite">
                <Loader2
                  className="h-4 w-4 shrink-0 animate-spin text-kw-primary-500 dark:text-kw-primary-400"
                  aria-hidden="true"
                />
                <p className="text-sm text-kw-text-secondary">
                  {t("listen.statusOverlay.finalizing")}
                </p>
              </div>
            ) : (
              <div className="mt-6 flex items-center gap-2">
                {/* An import is not live capture, so pausing it is meaningless
                  (and would strand the decoder); offer stop/discard only. */}
                {activeMode === "import" ? null : state === "recording" ? (
                  <KiwordButton
                    variant="secondary"
                    onClick={onPause}
                    disabled={busy}
                    aria-busy={pending === "pause"}
                  >
                    {pending === "pause" ? (
                      <Loader2
                        className="h-4 w-4 animate-spin"
                        aria-hidden="true"
                      />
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
                      <Loader2
                        className="h-4 w-4 animate-spin"
                        aria-hidden="true"
                      />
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
                    <Loader2
                      className="h-4 w-4 animate-spin"
                      aria-hidden="true"
                    />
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
            )}
          </KiwordCard>
        ) : state === "finalizing" ? (
          <KiwordCard className="w-full max-w-xl p-6">
            <div aria-live="polite" className="flex items-center gap-3">
              <Loader2
                className="h-5 w-5 shrink-0 animate-spin text-kw-primary-500 dark:text-kw-primary-400"
                aria-hidden="true"
              />
              <p className="text-sm text-kw-text-secondary">
                {t("listen.statusOverlay.finalizing")} · {sourceLabel}
              </p>
            </div>
          </KiwordCard>
        ) : (
          <KiwordCard className="flex min-h-0 max-h-full w-full max-w-xl flex-col p-6">
            <div className="flex min-h-0 flex-col gap-6 [&>button]:shrink-0 [&>p]:shrink-0">
              <fieldset disabled={busy} className="shrink-0 space-y-3">
                <legend className="mb-2 font-medium">
                  {t("listen.capture.tracks")}
                </legend>
                {(
                  [
                    ["mic", micEnabled, setMicEnabled],
                    ["app", appEnabled, setAppEnabled],
                  ] as const
                ).map(([key, checked, toggle]) => (
                  <label
                    key={key}
                    className="flex cursor-pointer items-center gap-3"
                  >
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={(e) => toggle(e.target.checked)}
                      className="size-4 accent-kw-primary-600"
                    />
                    <span>{t(`listen.capture.${key}`)}</span>
                  </label>
                ))}
              </fieldset>
              {appEnabled && (
                <ApplicationPicker
                  processes={processes}
                  selected={selected}
                  disabled={busy}
                  onSelect={(pid) => setSelectedPid(String(pid))}
                  onRefresh={loadProcesses}
                />
              )}
              {!micEnabled && !appEnabled && (
                <p role="status">{t("listen.capture.chooseTrack")}</p>
              )}
              {(selected || (!appEnabled && micEnabled)) && (
                <p role="status" className="text-sm text-kw-text-secondary">
                  {t("listen.capture.willCapture", {
                    source: captureSourceLabel(t, mode, selected, true),
                  })}
                </p>
              )}
              {appEnabled && mode === "meeting" && !selected && (
                <p role="status" className="text-sm text-kw-text-secondary">
                  {t("listen.capture.systemMixDisclosure")}
                </p>
              )}
              <KiwordButton
                className="w-full"
                onClick={() => void onStart()}
                disabled={
                  busy ||
                  (!micEnabled && !appEnabled) ||
                  (requiresProcess && !selected)
                }
                aria-busy={pending === "start"}
              >
                {pending === "start" && (
                  <Loader2
                    className="h-4 w-4 animate-spin"
                    aria-hidden="true"
                  />
                )}
                {t("listen.capture.start")}
              </KiwordButton>
              <div className="flex items-center gap-2">
                <KiwordButton
                  variant="outline"
                  className="flex-1"
                  onClick={() => void onImport()}
                  disabled={busy}
                  aria-busy={pending === "import"}
                >
                  {pending === "import" ? (
                    <Loader2
                      className="h-4 w-4 animate-spin"
                      aria-hidden="true"
                    />
                  ) : (
                    <FileAudio className="h-4 w-4" aria-hidden="true" />
                  )}
                  {t("listen.meeting.import")}
                </KiwordButton>
                {/* The accepted formats are not obvious from the label, so a
                    "?" reveals them on hover or keyboard focus. */}
                <div className="relative">
                  <KiwordButton
                    variant="outline"
                    size="icon"
                    aria-label={t("listen.meeting.importFormatsLabel")}
                    aria-describedby="listen-import-formats-hint"
                    onMouseEnter={() => setShowImportFormats(true)}
                    onMouseLeave={() => setShowImportFormats(false)}
                    onFocus={() => setShowImportFormats(true)}
                    onBlur={() => setShowImportFormats(false)}
                  >
                    <HelpCircle className="h-4 w-4" aria-hidden="true" />
                  </KiwordButton>
                  {showImportFormats && (
                    <div
                      id="listen-import-formats-hint"
                      role="tooltip"
                      className="absolute bottom-full right-0 z-20 mb-2 w-64 rounded-kw-md border border-kw-border bg-kw-bg-card p-3 text-xs text-kw-text-secondary shadow-kw-sm"
                    >
                      {t("listen.meeting.importFormats", {
                        formats: IMPORT_EXTENSIONS.map((ext) =>
                          ext.toUpperCase(),
                        ).join(", "),
                      })}
                    </div>
                  )}
                </div>
              </div>
            </div>
          </KiwordCard>
        )}

        {/* The custom-vocabulary editor lives on the Dictation page now, next
            to the recording controls, so it is only shown when no session is
            active (idle/done). It replaced the standalone Home page. */}
        {!activeState && state !== "finalizing" && (
          <CustomWordsCard className="mt-4 w-full max-w-xl" />
        )}
      </div>

      <Modal
        isOpen={confirmDiscard}
        label={t("listen.meeting.discardConfirmTitle")}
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
