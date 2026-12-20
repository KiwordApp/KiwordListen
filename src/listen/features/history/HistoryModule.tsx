// History module (FR-11): finished-session list, transcript detail with the
// dual tracks interleaved on the capture timeline, full-text search, and
// cascading delete. The detail view renders the shared record tabs
// (Transcript / My Note / AI Summary / Todo List) from features/record.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { SkillLibrary } from "@listen/features/skills/SkillLibrary";
import { ArrowDownToLine, ArrowLeft, Bookmark, Search, Trash2 } from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { commands } from "@/bindings";
import type { MeetingDetail, MeetingSummary, StoredSegment } from "@/bindings";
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
import { MeetingSpeakers } from "@listen/features/history/MeetingSpeakers";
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

function MeetingList({
  meetings,
  hasQuery,
  onOpen,
  onDelete,
}: {
  meetings: MeetingSummary[] | null;
  hasQuery: boolean;
  onOpen: (meetingId: number) => void;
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

// Transcript panel with sound sync. Owns the player so a line click can drive
// the playhead: audio t=0 is the meeting's start, and a segment's offset is
// `start_ms - started_at` (segments carry the absolute capture time). While
// playing, the line under the playhead is emphasised and scrolled into view;
// pausing clears it. Each line can be bookmarked, and a filter narrows the
// list to bookmarks only.
function TranscriptTab({
  detail,
  onChanged,
}: {
  detail: MeetingDetail;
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
  const [error, setError] = useState<string | null>(null);

  const audioSrc = detail.audio
    ? convertFileSrc(detail.audio.path, "asset")
    : null;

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
    <>
      <MeetingSpeakers meetingId={detail.id} onChanged={onChanged} />
      <div
        ref={listRef}
        className="mx-auto flex max-w-3xl flex-col gap-3"
      >
        {error && (
          <p
            role="alert"
            className="rounded-kw-md bg-kw-error/10 p-3 text-sm text-kw-error"
          >
            {t("listen.history.loadError")} ({error})
          </p>
        )}
        {audioSrc && (
          <div className="flex items-center gap-2 rounded-kw-xl border border-kw-border bg-kw-bg-card px-3 py-2 shadow-kw-sm">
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
        <div className="flex items-center">
          <KiwordButton
            variant={highlightsOnly ? "default" : "outline"}
            size="sm"
            aria-pressed={highlightsOnly}
            onClick={() => setHighlightsOnly((prev) => !prev)}
          >
            <Bookmark className="mr-1 h-4 w-4" aria-hidden="true" />
            {t("listen.history.highlight.only")}
          </KiwordButton>
        </div>
        {visibleSegments.length === 0 ? (
          <p className="py-16 text-center text-sm text-kw-text-secondary">
            {t(
              highlightsOnly && detail.segments.length > 0
                ? "listen.history.highlight.none"
                : "listen.history.noSegments",
            )}
          </p>
        ) : (
          visibleSegments.map((seg) => (
            <KiwordCard
              key={seg.id}
              ref={(el) => {
                if (el) lineRefs.current.set(seg.id, el);
                else lineRefs.current.delete(seg.id);
              }}
              className={cn(
                "p-4 transition-colors",
                seg.highlighted && "border-kw-warning/60 bg-kw-warning/10",
                activeId === seg.id && "ring-2 ring-kw-primary-500",
              )}
            >
              <div className="flex flex-wrap items-center gap-2 text-xs text-kw-text-secondary">
                {/* Joint attribution label (P3) takes precedence over the name. */}
                <span className="font-medium text-kw-text-primary">
                  {seg.speaker_label ??
                    seg.speaker_name ??
                    t("listen.history.unknownSpeaker")}
                </span>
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
              </div>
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
            </KiwordCard>
          ))
        )}
        {/* Shown once the user has scrolled by hand: playback no longer drags
            the list, but this floats them back to the playing line on demand. */}
        {!followPlayhead && activeId !== null && (
          <div className="sticky bottom-4 z-10 flex justify-end">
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
    </>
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
  const { t } = useTranslation();
  const [skills, setSkills] = useState(false);
  const [tab, setTab] = useState<RecordTabId>("transcript");
  return (
    <><KiwordButton variant="ghost" onClick={() => setSkills(!skills)}>{t(skills ? "listen.skills.back" : "listen.skills.use")}</KiwordButton>
    {skills ? <SkillLibrary recording={detail} /> : <RecordTabs
      active={tab}
      onChange={setTab}
      panels={{
        transcript: <TranscriptTab detail={detail} onChanged={onChanged} />,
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
    />}</>
  );
}

export function HistoryModule({
  openMeetingId = null,
  onMeetingOpened,
}: {
  /** A meeting the People page asked to open (D7); consumed once. */
  openMeetingId?: number | null;
  onMeetingOpened?: () => void;
}) {
  const { t } = useTranslation();
  const [meetings, setMeetings] = useState<MeetingSummary[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [detail, setDetail] = useState<MeetingDetail | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<MeetingSummary | null>(null);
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

      <div className="flex-1 overflow-y-auto p-6">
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
            onOpen={(id) => void openDetail(id)}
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
            <KiwordButton variant="outline" onClick={() => setDeleteTarget(null)}>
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
