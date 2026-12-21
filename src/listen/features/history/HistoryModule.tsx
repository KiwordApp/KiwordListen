// History module (FR-11): finished-session list, transcript detail with the
// dual tracks interleaved on the capture timeline, full-text search, and
// cascading delete. The detail view renders the shared record tabs
// (Transcript / My Note / AI Summary / Todo List) from features/record.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { save } from "@tauri-apps/plugin-dialog";
import { SkillPicker } from "@listen/features/skills/SkillPicker";
import {
  ArrowDownToLine,
  ArrowLeft,
  Bookmark,
  CheckCircle2,
  Circle,
  Download,
  Loader2,
  Pencil,
  Search,
  Trash2,
  UserPlus,
} from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { commands } from "@/bindings";
import type {
  MeetingDetail,
  MeetingSpeaker,
  MeetingSummary,
  StoredSegment,
} from "@/bindings";
import { Modal } from "@listen/ui/components/Modal";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { ListenAudioPlayer } from "@listen/ui/components/ListenAudioPlayer";
import type { ListenAudioPlayerHandle } from "@listen/ui/components/ListenAudioPlayer";
import { cn } from "@listen/ui/utils/cn";
import { RecordActionItems } from "@listen/features/record/RecordActionItems";
import { RecordNote } from "@listen/features/record/RecordNote";
import { RecordSummary } from "@listen/features/record/RecordSummary";
import { RecordTabs } from "@listen/features/record/RecordTabs";
import type { RecordTabId } from "@listen/features/record/RecordTabs";
import {
  MeetingSpeakers,
  SpeakerAssignDialog,
  SpeakerRenameDialog,
  useMeetingSpeakers,
} from "@listen/features/history/MeetingSpeakers";
import { formatTimestamp } from "@listen/ui/utils/formatTimestamp";

// The mode strings stored in the DB ("meeting"/"lecture"/"dictation") reuse
// the status overlay's labels instead of a second set of keys.
function modeLabelKey(mode: string): string {
  const pascal = mode.charAt(0).toUpperCase() + mode.slice(1);
  return `listen.statusOverlay.mode${pascal}`;
}

function formatDateTime(ms: number): string {
  return new Date(ms).toLocaleString(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  });
}

function formatDuration(startMs: number, endMs: number | null): string {
  if (endMs === null) return "--:--";
  const total = Math.max(0, Math.floor((endMs - startMs) / 1000));
  const h = Math.floor(total / 3600);
  const m = String(Math.floor((total % 3600) / 60)).padStart(2, "0");
  const s = String(total % 60).padStart(2, "0");
  return h > 0 ? `${h}:${m}:${s}` : `${m}:${s}`;
}

// A meeting title becomes the export's file name, so characters Windows and
// macOS forbid are replaced and an empty title still yields a usable name.
function safeFileName(title: string): string {
  const cleaned = title.replace(/[\\/:*?"<>|]/g, "_").trim();
  return cleaned.length > 0 ? cleaned : "meeting";
}

// One meeting as a self-contained markdown document: metadata, then the AI
// summary, transcript, user note and action items that exist. Headers are
// translated so the file matches the app's current UI language.
function buildMeetingMarkdown(detail: MeetingDetail, t: TFunction): string {
  const lines: string[] = [`# ${detail.title}`, ""];
  lines.push(
    [
      t(modeLabelKey(detail.mode)),
      formatDateTime(detail.started_at),
      formatDuration(detail.started_at, detail.ended_at),
    ].join(" · "),
    "",
  );

  const summary = detail.enhanced_summary ?? [];
  if (summary.length > 0) {
    lines.push(`## ${t("listen.record.tabs.aiSummary")}`, "");
    for (const section of summary) {
      lines.push(`### ${section.title}`, "", section.content, "");
    }
  }

  if (detail.segments.length > 0) {
    lines.push(`## ${t("listen.record.tabs.transcript")}`, "");
    for (const seg of detail.segments) {
      const speaker =
        seg.speaker_name ??
        seg.speaker_label ??
        t("listen.history.unknownSpeaker");
      lines.push(`**${speaker}** ${formatTimestamp(seg.start_ms)}`, "", seg.text, "");
    }
  }

  const note = (detail.user_scratchpad ?? "").trim();
  if (note.length > 0) {
    lines.push(`## ${t("listen.record.tabs.myNote")}`, "", note, "");
  }

  const items = detail.action_items ?? [];
  if (items.length > 0) {
    lines.push(`## ${t("listen.record.tabs.todoList")}`, "");
    for (const item of items) {
      const box = item.status === "done" ? "x" : " ";
      const assignee = item.assignee ? ` — ${item.assignee}` : "";
      lines.push(`- [${box}] ${item.task}${assignee}`);
    }
    lines.push("");
  }

  return `${lines.join("\n").trimEnd()}\n`;
}

function MeetingList({
  meetings,
  hasQuery,
  exportingId,
  onOpen,
  onExport,
  onDelete,
}: {
  meetings: MeetingSummary[] | null;
  hasQuery: boolean;
  exportingId: number | null;
  onOpen: (meetingId: number) => void;
  onExport: (meeting: MeetingSummary) => void;
  onDelete: (meeting: MeetingSummary) => void;
}) {
  const { t } = useTranslation();
  if (meetings === null) return null;
  if (meetings.length === 0) {
    return (
      <p className="py-16 text-center text-sm text-kw-text-secondary">
        {t(hasQuery ? "listen.history.noResults" : "listen.history.empty")}
      </p>
    );
  }
  return (
    <div className="mx-auto flex max-w-3xl flex-col gap-3">
      {meetings.map((m) => (
        <KiwordCard key={m.id} className="flex items-center gap-2 p-2">
          <KiwordButton
            variant="ghost"
            onClick={() => onOpen(m.id)}
            className="h-auto min-w-0 flex-1 flex-col items-start gap-1 rounded-kw-lg px-3 py-2 text-left"
          >
            <span className="flex w-full items-center gap-2">
              <span className="truncate text-sm font-medium text-kw-text-primary">
                {m.title}
              </span>
              <span className="shrink-0 rounded-kw-full bg-kw-bg-hover px-2 py-0.5 text-xs text-kw-text-secondary">
                {t(modeLabelKey(m.mode))}
              </span>
            </span>
            <span className="text-xs text-kw-text-secondary">
              {formatDateTime(m.started_at)}
              {" · "}
              {formatDuration(m.started_at, m.ended_at)}
              {" · "}
              {t("listen.history.segmentsCount", { count: m.segment_count })}
            </span>
          </KiwordButton>
          <KiwordButton
            variant="ghost"
            size="icon"
            onClick={() => onExport(m)}
            disabled={exportingId !== null}
            aria-label={t("listen.history.export")}
            aria-busy={exportingId === m.id}
            className="shrink-0"
          >
            {exportingId === m.id ? (
              <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
            ) : (
              <Download className="h-4 w-4" aria-hidden="true" />
            )}
          </KiwordButton>
          <KiwordButton
            variant="ghost"
            size="icon"
            onClick={() => onDelete(m)}
            aria-label={t("listen.history.delete")}
            className="shrink-0"
          >
            <Trash2 className="h-4 w-4" aria-hidden="true" />
          </KiwordButton>
        </KiwordCard>
      ))}
    </div>
  );
}

/// A line click seeks to the segment's start; the playhead can read back a
/// hair before that through the ms<->s round-trip, so the lookup gets a small
/// forward bias and a click on line N keeps line N lit.
const SEEK_TOLERANCE_S = 0.05;
/// A scroll event within this window of our own `scrollIntoView` is its echo,
/// not the user taking over.
const SCROLL_ECHO_MS = 800;

// The nearest ancestor that actually scrolls the transcript (the page owns the
// scrollbar, not the list), so a manual scroll can be told apart from the
// follow-along auto-scroll.
function scrollableParent(node: HTMLElement | null): HTMLElement | null {
  for (let el = node?.parentElement ?? null; el; el = el.parentElement) {
    const overflowY = getComputedStyle(el).overflowY;
    if (overflowY === "auto" || overflowY === "scroll") return el;
  }
  return null;
}

// The transcript panel: reading the transcript while naming or batch-assigning
// the speakers of a line, plus sound sync. Owns the player so a line click can
// drive the playhead (audio t=0 is the meeting's start, a segment's offset is
// `start_ms - started_at`); while playing, the line under the playhead is
// emphasised and scrolled into view, clearing on pause. Each line can be
// highlighted, and a filter narrows the list to highlights only.
function DetailSegments({
  detail,
  speakers,
  onChanged,
}: {
  detail: MeetingDetail;
  speakers: MeetingSpeaker[];
  onChanged: () => void;
}) {
  const { t } = useTranslation();
  const playerRef = useRef<ListenAudioPlayerHandle>(null);
  const lineRefs = useRef(new Map<number, HTMLElement>());
  const listRef = useRef<HTMLDivElement>(null);
  const programmaticScrollAt = useRef(0);
  const [playhead, setPlayhead] = useState<number | null>(null);
  const [highlightsOnly, setHighlightsOnly] = useState(false);
  const [followPlayhead, setFollowPlayhead] = useState(true);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [renameTarget, setRenameTarget] = useState<MeetingSpeaker | null>(null);
  const [assignIds, setAssignIds] = useState<number[] | null>(null);
  const [selecting, setSelecting] = useState(false);
  const [selected, setSelected] = useState<Set<number>>(() => new Set());
  const [error, setError] = useState<string | null>(null);

  const audioSrc = detail.audio
    ? convertFileSrc(detail.audio.path, "asset")
    : null;
  const byCluster = useMemo(
    () => new Map(speakers.map((s) => [s.cluster_key, s])),
    [speakers],
  );

  // A line the clustering left unresolved carries no cluster to name; it can
  // still be pinned to a person. This is the backend's own test, so a line that
  // a name was once written onto without a cluster stays assignable. These are
  // the lines batch assignment works on, since they often all come from the
  // same speaker.
  const isAssignable = useCallback(
    (seg: MeetingDetail["segments"][number]) => seg.cluster_key === null,
    [],
  );
  const assignableIds = useMemo(
    () => detail.segments.filter(isAssignable).map((seg) => seg.id),
    [detail.segments, isAssignable],
  );

  const toggle = (id: number) =>
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  const allSelected =
    assignableIds.length > 0 && selected.size === assignableIds.length;

  const visibleSegments = highlightsOnly
    ? detail.segments.filter((seg) => seg.highlighted)
    : detail.segments;

  // The line the playhead sits inside. Compared in seconds on the player's own
  // timeline (offset from the meeting start) so a click on line N — which
  // seeks to that line's start — keeps line N lit instead of the line before
  // it, which the ms<->s round-trip could otherwise select.
  const activeId = useMemo(() => {
    if (playhead === null) return null;
    const at = playhead + SEEK_TOLERANCE_S;
    return (
      detail.segments.find(
        (seg) =>
          at >= (seg.start_ms - detail.started_at) / 1000 &&
          at < (seg.end_ms - detail.started_at) / 1000,
      )?.id ?? null
    );
  }, [playhead, detail.segments, detail.started_at]);

  const scrollLineIntoView = useCallback((id: number) => {
    const el = lineRefs.current.get(id);
    if (!el) return;
    programmaticScrollAt.current = performance.now();
    el.scrollIntoView({ block: "center", behavior: "smooth" });
  }, []);

  // Hand control back to the user the moment they scroll the list themselves,
  // so playback stops yanking the list back to the playhead.
  useEffect(() => {
    const scroller = scrollableParent(listRef.current);
    if (!scroller) return;
    const onScroll = () => {
      if (performance.now() - programmaticScrollAt.current < SCROLL_ECHO_MS) {
        return;
      }
      setFollowPlayhead(false);
    };
    scroller.addEventListener("scroll", onScroll, { passive: true });
    return () => scroller.removeEventListener("scroll", onScroll);
  }, []);

  useEffect(() => {
    if (activeId === null || !followPlayhead) return;
    scrollLineIntoView(activeId);
  }, [activeId, followPlayhead, scrollLineIntoView]);

  const jumpToPlayhead = () => {
    setFollowPlayhead(true);
    if (activeId !== null) scrollLineIntoView(activeId);
  };

  const seekTo = (startMs: number) => {
    const player = playerRef.current;
    if (!player) return;
    player.seek(Math.max(0, (startMs - detail.started_at) / 1000));
    player.play();
  };

  const toggleHighlight = async (seg: StoredSegment) => {
    const res = await commands.setListenSegmentHighlight(
      seg.id,
      !seg.highlighted,
    );
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    setError(null);
    onChanged();
  };

  const deleteRecording = async () => {
    const res = await commands.deleteListenMeetingAudio(detail.id);
    setDeleteOpen(false);
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    playerRef.current?.pause();
    setPlayhead(null);
    onChanged();
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Fixed above the transcript: playback, naming a line, or acting on a
          selection never means scrolling back up to the Speakers card. Only
          the lines below this block scroll. */}
      <div className="shrink-0 pb-3">
        <MeetingSpeakers meetingId={detail.id} speakers={speakers} />
        {audioSrc && (
          <div className="mx-auto mt-3 flex max-w-3xl items-center gap-2 rounded-kw-xl border border-kw-border bg-kw-bg-card px-3 py-2 shadow-kw-sm">
            <ListenAudioPlayer
              ref={playerRef}
              src={audioSrc}
              onTimeUpdate={setPlayhead}
              onPlayingChange={(playing) => {
                if (!playing) setPlayhead(null);
              }}
              className="min-w-0 flex-1"
            />
            <KiwordButton
              variant="ghost"
              size="icon"
              onClick={() => setDeleteOpen(true)}
              aria-label={t("listen.history.deleteRecording")}
            >
              <Trash2 className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
          </div>
        )}
        {detail.segments.length > 0 && (
          <div className="mx-auto mt-3 flex max-w-3xl flex-wrap items-center justify-end gap-2">
            <KiwordButton
              variant={highlightsOnly ? "default" : "outline"}
              size="sm"
              aria-pressed={highlightsOnly}
              onClick={() => setHighlightsOnly((prev) => !prev)}
              className="mr-auto"
            >
              <Bookmark className="mr-1 h-4 w-4" aria-hidden="true" />
              {t("listen.history.highlight.only")}
            </KiwordButton>
            {assignableIds.length > 0 &&
              (selecting ? (
                <>
                  <span className="text-xs text-kw-text-secondary">
                    {t("listen.history.speakers.selectedCount", {
                      count: selected.size,
                    })}
                  </span>
                  <KiwordButton
                    variant="ghost"
                    size="sm"
                    onClick={() =>
                      setSelected(
                        allSelected ? new Set() : new Set(assignableIds),
                      )
                    }
                  >
                    {t(
                      allSelected
                        ? "listen.history.speakers.selectNone"
                        : "listen.history.speakers.selectAll",
                    )}
                  </KiwordButton>
                  <KiwordButton
                    size="sm"
                    disabled={selected.size === 0}
                    onClick={() => setAssignIds([...selected])}
                  >
                    {t("listen.history.speakers.assignSelected")}
                  </KiwordButton>
                  <KiwordButton
                    variant="ghost"
                    size="sm"
                    onClick={() => {
                      setSelecting(false);
                      setSelected(new Set());
                    }}
                  >
                    {t("listen.history.speakers.selectCancel")}
                  </KiwordButton>
                </>
              ) : (
                <KiwordButton
                  variant="ghost"
                  size="sm"
                  onClick={() => setSelecting(true)}
                >
                  {t("listen.history.speakers.selectStart")}
                </KiwordButton>
              ))}
          </div>
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto">
        {error && (
          <p
            role="alert"
            className="mx-auto mb-4 max-w-3xl rounded-kw-md bg-kw-error/10 p-3 text-sm text-kw-error"
          >
            {t("listen.history.loadError")} ({error})
          </p>
        )}
        <div
          ref={listRef}
          className="mx-auto flex w-full max-w-3xl flex-col gap-3"
        >
          {visibleSegments.length === 0 ? (
            <p className="w-full py-16 text-center text-sm text-kw-text-secondary">
              {t(
                highlightsOnly && detail.segments.length > 0
                  ? "listen.history.highlight.none"
                  : "listen.history.noSegments",
              )}
            </p>
          ) : (
            visibleSegments.map((seg) => {
              // A line that belongs to a voice cluster is named right here, so
              // reading down the transcript never means scrolling back to the card.
              const speaker =
                seg.cluster_key === null
                  ? undefined
                  : byCluster.get(seg.cluster_key);
              const label = seg.speaker_label ?? seg.speaker_name;
              const canAssign = isAssignable(seg);
              const picking = selecting && canAssign;
              const isSelected = selected.has(seg.id);
              return (
                <KiwordCard
                  key={seg.id}
                  ref={(el) => {
                    if (el) lineRefs.current.set(seg.id, el);
                    else lineRefs.current.delete(seg.id);
                  }}
                  role={picking ? "checkbox" : undefined}
                  aria-checked={picking ? isSelected : undefined}
                  aria-label={
                    picking ? t("listen.history.speakers.selectLine") : undefined
                  }
                  tabIndex={picking ? 0 : undefined}
                  onClick={picking ? () => toggle(seg.id) : undefined}
                  onKeyDown={
                    picking
                      ? (e) => {
                          if (e.key === " " || e.key === "Enter") {
                            e.preventDefault();
                            toggle(seg.id);
                          }
                        }
                      : undefined
                  }
                  className={cn(
                    "p-4 transition-colors",
                    seg.highlighted && "border-kw-warning/60 bg-kw-warning/10",
                    picking && "cursor-pointer",
                    picking && isSelected && "ring-2 ring-kw-primary-500",
                    !picking && activeId === seg.id && "ring-2 ring-kw-primary-500",
                    selecting && !canAssign && "opacity-50",
                  )}
                >
                  <div className="flex flex-wrap items-center gap-2 text-xs text-kw-text-secondary">
                    {/* In selection mode the line toggles instead of opening a dialog. */}
                    {picking ? (
                      <span className="flex items-center gap-1 text-xs font-medium text-kw-text-primary">
                        {isSelected ? (
                          <CheckCircle2
                            className="h-4 w-4 text-kw-primary-500"
                            aria-hidden="true"
                          />
                        ) : (
                          <Circle className="h-4 w-4" aria-hidden="true" />
                        )}
                        {label ?? t("listen.history.unknownSpeaker")}
                      </span>
                    ) : speaker ? (
                      <KiwordButton
                        variant="ghost"
                        onClick={() => setRenameTarget(speaker)}
                        aria-label={t("listen.history.speakers.rename")}
                        className="h-auto gap-1 rounded-kw-full bg-kw-bg-hover px-2 py-0.5 text-xs font-medium text-kw-text-primary"
                      >
                        {speaker.display_name}
                        <Pencil className="h-3 w-3" aria-hidden="true" />
                      </KiwordButton>
                    ) : canAssign ? (
                      <KiwordButton
                        variant="ghost"
                        onClick={() => setAssignIds([seg.id])}
                        aria-label={t("listen.history.speakers.assign")}
                        className="h-auto gap-1 rounded-kw-full bg-kw-bg-hover px-2 py-0.5 text-xs font-medium text-kw-text-primary"
                      >
                        {label ?? t("listen.history.unknownSpeaker")}
                        <UserPlus className="h-3 w-3" aria-hidden="true" />
                      </KiwordButton>
                    ) : (
                      <span className="font-medium text-kw-text-primary">
                        {label ?? t("listen.history.unknownSpeaker")}
                      </span>
                    )}
                    {seg.chapter_title && (
                      <span className="rounded-kw-full bg-kw-bg-hover px-2 py-0.5">
                        {seg.chapter_title}
                      </span>
                    )}
                    {seg.is_overlapping && (
                      <span className="rounded-kw-full bg-kw-bg-hover px-2 py-0.5">
                        {t("listen.history.overlapping")}
                      </span>
                    )}
                    <span className="ml-auto tabular-nums">
                      {formatTimestamp(seg.start_ms)}
                    </span>
                    {!picking && (
                      <KiwordButton
                        variant="ghost"
                        size="icon"
                        aria-pressed={seg.highlighted}
                        aria-label={t(
                          seg.highlighted
                            ? "listen.history.highlight.unmark"
                            : "listen.history.highlight.mark",
                        )}
                        onClick={() => void toggleHighlight(seg)}
                      >
                        <Bookmark
                          className={cn(
                            "h-4 w-4",
                            seg.highlighted && "text-kw-warning",
                          )}
                          aria-hidden="true"
                        />
                      </KiwordButton>
                    )}
                  </div>
                  {picking ? (
                    <p className="mt-2 whitespace-pre-wrap text-sm leading-relaxed text-kw-text-primary">
                      {seg.text}
                    </p>
                  ) : (
                    <button
                      type="button"
                      disabled={!audioSrc}
                      onClick={() => seekTo(seg.start_ms)}
                      className={cn(
                        "mt-2 block w-full rounded-kw-md text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-kw-primary-500",
                        audioSrc && "cursor-pointer hover:bg-kw-bg-hover",
                      )}
                    >
                      <span className="block whitespace-pre-wrap text-sm leading-relaxed text-kw-text-primary">
                        {seg.text}
                      </span>
                    </button>
                  )}
                </KiwordCard>
              );
            })
          )}
        </div>
        {/* Shown once the user has scrolled by hand: playback no longer drags
            the list, but this floats them back to the playing line on demand. */}
        {!followPlayhead && activeId !== null && (
          <div className="sticky bottom-4 z-10 mx-auto flex max-w-3xl justify-end">
            <KiwordButton
              variant="default"
              size="sm"
              onClick={jumpToPlayhead}
              className="shadow-kw-md"
            >
              <ArrowDownToLine className="mr-1 h-4 w-4" aria-hidden="true" />
              {t("listen.history.playback.jumpToPlayhead")}
            </KiwordButton>
          </div>
        )}
      </div>
      {renameTarget && (
        <SpeakerRenameDialog
          meetingId={detail.id}
          speaker={renameTarget}
          onClose={() => setRenameTarget(null)}
        />
      )}
      {assignIds !== null && (
        <SpeakerAssignDialog
          meetingId={detail.id}
          segmentIds={assignIds}
          onClose={() => {
            setAssignIds(null);
            setSelected(new Set());
            setSelecting(false);
          }}
        />
      )}
      <Modal
        isOpen={deleteOpen}
        label={t("listen.history.deleteRecordingConfirmTitle")}
        onClose={() => setDeleteOpen(false)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.history.deleteRecordingConfirmTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.history.deleteRecordingConfirmBody", {
              title: detail.title,
            })}
          </p>
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              variant="outline"
              onClick={() => setDeleteOpen(false)}
            >
              {t("listen.history.cancel")}
            </KiwordButton>
            <KiwordButton variant="danger" onClick={() => void deleteRecording()}>
              {t("listen.history.deleteRecordingConfirmAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}

// Detail view over the shared record tabs. Panels receive the already-loaded
// `detail` fields as initial data, so opening a meeting still issues exactly
// one `getListenMeeting`; only the active tab's panel is mounted. Keyed by
// meeting id at the call site so switching meetings resets to Transcript.
function RecordDetailView({
  detail,
  onChanged,
}: {
  detail: MeetingDetail;
  onChanged: () => void;
}) {
  const [tab, setTab] = useState<RecordTabId>("transcript");
  // Owned here so the Speakers card and the transcript lines read the same list
  // and a rename from either refreshes both through one event.
  const speakers = useMeetingSpeakers(detail.id, onChanged);
  return (
    <RecordTabs
      active={tab}
      onChange={setTab}
      fillHeight
      panels={{
        transcript: (
          <DetailSegments
            detail={detail}
            speakers={speakers}
            onChanged={onChanged}
          />
        ),
        myNote: (
          <RecordNote
            meetingId={detail.id}
            initialMarkdown={detail.user_scratchpad}
          />
        ),
        aiSummary: (
          <RecordSummary
            meetingId={detail.id}
            initialSections={detail.enhanced_summary}
          />
        ),
        todoList: (
          <RecordActionItems
            meetingId={detail.id}
            initialItems={detail.action_items}
          />
        ),
      }}
    />
  );
}

export function HistoryModule({
  openMeetingId = null,
  onMeetingOpened,
  onOpenSkills,
}: {
  /** A meeting the People page asked to open (D7); consumed once. */
  openMeetingId?: number | null;
  onMeetingOpened?: () => void;
  /** Opens the Skills plaza from the detail view's skill picker. */
  onOpenSkills?: () => void;
}) {
  const { t } = useTranslation();
  const [meetings, setMeetings] = useState<MeetingSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [detail, setDetail] = useState<MeetingDetail | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<MeetingSummary | null>(null);
  const [exportingId, setExportingId] = useState<number | null>(null);
  const requestId = useRef(0);

  const refresh = useCallback(async (search: string) => {
    const currentRequest = ++requestId.current;
    const trimmed = search.trim();
    const res = trimmed
      ? await commands.searchListenMeetings(trimmed)
      : await commands.listListenMeetings();
    if (currentRequest !== requestId.current) return;
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    setError(null);
    setMeetings(res.data);
  }, []);

  // Re-run on every query change; FTS over a local SQLite DB is fast enough
  // for as-you-type search. Runs in an effect so re-renders triggered by the
  // IPC response (or unrelated state) never fire another refresh.
  useEffect(() => {
    void refresh(query);
  }, [refresh, query]);

  const openDetail = async (meetingId: number) => {
    const res = await commands.getListenMeeting(meetingId);
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    if (res.data === null) {
      // Deleted out from under us; fall back to a fresh list.
      void refresh(query);
      return;
    }
    setError(null);
    setDetail(res.data);
  };

  // The People page can ask History to open one meeting (D7). Kept in refs so
  // the effect depends only on the requested id, and the request is consumed
  // once it has been opened.
  const openDetailRef = useRef(openDetail);
  openDetailRef.current = openDetail;
  const onMeetingOpenedRef = useRef(onMeetingOpened);
  onMeetingOpenedRef.current = onMeetingOpened;
  useEffect(() => {
    if (openMeetingId === null) return;
    void openDetailRef.current(openMeetingId);
    onMeetingOpenedRef.current?.();
  }, [openMeetingId]);

  const confirmDelete = async () => {
    if (!deleteTarget) return;
    const res = await commands.deleteListenMeeting(deleteTarget.id);
    setDeleteTarget(null);
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    if (detail?.id === deleteTarget.id) setDetail(null);
    void refresh(query);
  };

  // One meeting as a markdown file (FR-11): load the full detail, build the
  // document, then let the user choose where the native save dialog writes it.
  const exportMeeting = async (meetingId: number, title: string) => {
    if (exportingId !== null) return;
    setExportingId(meetingId);
    try {
      const res = await commands.getListenMeeting(meetingId);
      if (res.status === "error") {
        setError(res.error);
        return;
      }
      if (res.data === null) {
        void refresh(query);
        return;
      }
      const path = await save({
        defaultPath: `${safeFileName(title)}.md`,
        filters: [{ name: "Markdown", extensions: ["md"] }],
      });
      if (path === null) return;
      const written = await commands.saveListenExportFile(
        path,
        buildMeetingMarkdown(res.data, t),
      );
      if (written.status === "error") {
        setError(`${t("listen.history.exportError")} (${written.error})`);
      }
    } finally {
      setExportingId(null);
    }
  };

  return (
    <div className="flex h-full flex-col">
      <header className="flex shrink-0 items-center gap-3 border-b border-kw-border bg-kw-bg-card px-6 py-4">
        {detail ? (
          <>
            <KiwordButton
              variant="ghost"
              size="sm"
              onClick={() => setDetail(null)}
              aria-label={t("listen.history.back")}
            >
              <ArrowLeft className="h-4 w-4" aria-hidden="true" />
              {t("listen.history.back")}
            </KiwordButton>
            <div className="min-w-0">
              <h2 className="truncate font-kw-display text-lg font-semibold text-kw-text-primary">
                {detail.title}
              </h2>
              <p className="text-xs text-kw-text-secondary">
                {t(modeLabelKey(detail.mode))}
                {" · "}
                {formatDateTime(detail.started_at)}
                {" · "}
                {formatDuration(detail.started_at, detail.ended_at)}
              </p>
            </div>
            <div className="ml-auto flex items-center gap-2">
              {onOpenSkills && (
                <SkillPicker recording={detail} onOpenSkills={onOpenSkills} />
              )}
              <KiwordButton
                variant="ghost"
                size="icon"
                onClick={() => void exportMeeting(detail.id, detail.title)}
                disabled={exportingId !== null}
                aria-label={t("listen.history.export")}
                aria-busy={exportingId === detail.id}
                className="shrink-0"
              >
                {exportingId === detail.id ? (
                  <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                ) : (
                  <Download className="h-4 w-4" aria-hidden="true" />
                )}
              </KiwordButton>
            </div>
          </>
        ) : (
          <>
            <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
              {t("listen.app.nav.history")}
            </h2>
            <div className="relative ml-auto w-72">
              <Search
                className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-kw-text-secondary"
                aria-hidden="true"
              />
              <input
                type="search"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t("listen.history.searchPlaceholder")}
                aria-label={t("listen.history.searchAriaLabel")}
                className="h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page pl-9 pr-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500"
              />
            </div>
          </>
        )}
      </header>

      {/* The detail view manages its own scroll (the transcript's line list is
          the only scroll area), so this wrapper only scrolls the list view. */}
      <div
        className={cn(
          "flex-1 min-h-0 p-6",
          detail ? "flex flex-col overflow-hidden" : "overflow-y-auto",
        )}
      >
        {error && (
          <p
            role="alert"
            className="mx-auto mb-4 max-w-3xl rounded-kw-md bg-kw-error/10 p-3 text-sm text-kw-error"
          >
            {t("listen.history.loadError")} ({error})
          </p>
        )}
        {detail ? (
          <RecordDetailView
            key={detail.id}
            detail={detail}
            onChanged={() => void openDetail(detail.id)}
          />
        ) : (
          <MeetingList
            meetings={meetings}
            hasQuery={query.trim().length > 0}
            exportingId={exportingId}
            onOpen={(id) => void openDetail(id)}
            onExport={(m) => void exportMeeting(m.id, m.title)}
            onDelete={setDeleteTarget}
          />
        )}
      </div>

      <Modal
        isOpen={deleteTarget !== null}
        label={t("listen.history.deleteConfirmTitle")}
        onClose={() => setDeleteTarget(null)}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.history.deleteConfirmTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.history.deleteConfirmBody", {
              title: deleteTarget?.title ?? "",
            })}
          </p>
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              variant="outline"
              onClick={() => setDeleteTarget(null)}
            >
              {t("listen.history.cancel")}
            </KiwordButton>
            <KiwordButton variant="danger" onClick={() => void confirmDelete()}>
              {t("listen.history.deleteConfirmAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}
