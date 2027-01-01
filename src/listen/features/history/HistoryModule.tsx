// History module (FR-11): finished-session list, transcript detail with the
// dual tracks interleaved on the capture timeline, full-text search, and
// cascading delete. The detail view renders the shared record tabs
// (Transcript / My Note / AI Summary / Todo List) from features/record.

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { ReactNode, RefObject } from "react";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { save } from "@tauri-apps/plugin-dialog";
import { writeHtml } from "@tauri-apps/plugin-clipboard-manager";
import { SkillPicker } from "@listen/features/skills/SkillPicker";
import {
  ArrowDownToLine,
  ArrowLeft,
  Bookmark,
  Check,
  CheckCircle2,
  ChevronFirst,
  ChevronLast,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Circle,
  Download,
  Eye,
  EyeOff,
  FileCode,
  FileText,
  Folder,
  FolderInput,
  GraduationCap,
  ListChecks,
  Loader2,
  Mail,
  Mic,
  Pencil,
  Plus,
  Search,
  Sparkles,
  Trash2,
  UserPlus,
  Users,
  X,
} from "lucide-react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { commands, events } from "@/bindings";
import type {
  MeetingDetail,
  MeetingSearchResult,
  MeetingSpeaker,
  MeetingSummary,
  SearchHit,
  SearchHitKind,
  SessionState,
  Space,
  StoredSegment,
} from "@/bindings";
import { Modal } from "@listen/ui/components/Modal";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { KiwordDropdownMenu } from "@listen/ui/components/KiwordDropdownMenu";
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
import {
  HistoryCalendar,
  localDayKey,
} from "@listen/features/history/HistoryCalendar";
import { formatTimestamp } from "@listen/ui/utils/formatTimestamp";

/** The collection the session list is narrowed to: `null` is Home (all
 *  meetings), `"my-notes"` is the built-in folder-less collection and a number
 *  is a Space's id. Shared with the shell so one selection drives both the
 *  sidebar highlight and the list filter. */
export type SpaceFilter = number | "my-notes" | null;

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

// A session's start time only; the day it started on lives in the group
// heading, so a row never repeats the date.
function formatTime(ms: number): string {
  return new Date(ms).toLocaleTimeString(undefined, { timeStyle: "short" });
}

// Windows refuses these device names whatever the extension, so a file named
// after one can never be created; the OS's own convention is a leading prefix.
const WINDOWS_RESERVED_NAME = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\..*)?$/i;

// A meeting title becomes the export's file name, so control characters are
// dropped, characters Windows and macOS forbid are replaced, the result is
// capped at 120 characters with any trailing dot or space stripped, reserved
// device names are prefixed, and an empty title still yields a usable name.
function safeFileName(title: string): string {
  const cleaned = title
    .replace(/[\u0000-\u001f\u007f]/g, "")
    .replace(/[\\/:*?"<>|]/g, "_")
    .slice(0, 120)
    .replace(/[. ]+$/g, "");
  const guarded = WINDOWS_RESERVED_NAME.test(cleaned) ? `_${cleaned}` : cleaned;
  return guarded.length > 0 ? guarded : "meeting";
}

// The "mode · date · duration" line shared by the markdown and HTML exports.
function buildMetaLine(detail: MeetingDetail, t: TFunction): string {
  return [
    t(modeLabelKey(detail.mode)),
    formatDateTime(detail.started_at),
    formatDuration(detail.started_at, detail.ended_at),
  ].join(" · ");
}

// One-line preview shown under the detail title: the AI summary's opening
// section when present, otherwise the first transcript line, collapsed to a
// single line so the header stays predictable before a summary exists.
function detailPreviewLine(detail: MeetingDetail): string | null {
  const section = detail.enhanced_summary?.find((s) => s.content.trim());
  const raw =
    section?.content ?? detail.segments.find((s) => s.text.trim())?.text;
  if (!raw) return null;
  return raw.replace(/\s+/g, " ").trim();
}

// The sections a document can be built from: the AI summary, the transcript,
// the private note, and the action items. The first three also export on their
// own from their tab; the todo list only rides along with the whole meeting.
type ExportSectionId = "summary" | "transcript" | "note" | "todo";

// Every section, in document order (the whole-meeting export).
const ALL_SECTIONS: ExportSectionId[] = [
  "summary",
  "transcript",
  "note",
  "todo",
];

// The translated name of a section, reused for the document heading and the
// per-section export file name.
function sectionTitleKey(id: ExportSectionId): string {
  switch (id) {
    case "summary":
      return "listen.record.tabs.aiSummary";
    case "transcript":
      return "listen.record.tabs.transcript";
    case "note":
      return "listen.record.tabs.myNote";
    case "todo":
      return "listen.record.tabs.todoList";
  }
}

// Maps an open record tab to the section the header export button should
// target. Every tab maps to its own section, so the single export button
// always exports what the user is currently looking at.
function sectionForTab(tab: RecordTabId): ExportSectionId {
  switch (tab) {
    case "transcript":
      return "transcript";
    case "myNote":
      return "note";
    case "aiSummary":
      return "summary";
    case "todoList":
      return "todo";
  }
}

// Where a search hit should land inside the detail view: the exact transcript
// line / action item, or the query terms to scroll to inside an editor.
interface DetailFocus {
  segmentId?: number;
  taskId?: number;
  query?: string;
}

// The translated name of a search-hit kind, reusing the record tab labels so a
// hit badge and the tab it opens always read the same.
function hitKindLabelKey(kind: SearchHitKind): string {
  switch (kind) {
    case "transcript":
      return "listen.record.tabs.transcript";
    case "summary":
      return "listen.record.tabs.aiSummary";
    case "note":
      return "listen.record.tabs.myNote";
    case "todo":
      return "listen.record.tabs.todoList";
  }
}

function HitKindIcon({
  kind,
  className,
}: {
  kind: SearchHitKind;
  className?: string;
}) {
  const Icon =
    kind === "summary"
      ? Sparkles
      : kind === "note"
        ? Pencil
        : kind === "todo"
          ? ListChecks
          : Mic;
  return <Icon className={className} aria-hidden="true" />;
}

// Wrap every occurrence of a query term inside `text` so a hit reads at a
// glance; non-matching text stays untouched.
function HighlightMatches({ text, terms }: { text: string; terms: string[] }) {
  const escaped = [...new Set(terms)]
    .filter((term) => term.length > 0)
    .sort((a, b) => b.length - a.length)
    .map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  if (escaped.length === 0) return <>{text}</>;
  const parts = text.split(new RegExp(`(${escaped.join("|")})`, "gi"));
  return (
    <>
      {parts.map((part, index) =>
        index % 2 === 1 ? (
          <mark
            key={index}
            className="rounded-kw-sm bg-kw-warning/30 px-0.5 text-kw-text-primary"
          >
            {part}
          </mark>
        ) : (
          <span key={index}>{part}</span>
        ),
      )}
    </>
  );
}

// The AI summary as markdown: an H2 heading, then an H3 per section. Empty
// when there is none.
function buildSummaryMarkdown(detail: MeetingDetail, t: TFunction): string {
  const sections = detail.enhanced_summary ?? [];
  if (sections.length === 0) return "";
  const lines = [`## ${t("listen.record.tabs.aiSummary")}`, ""];
  for (const section of sections) {
    lines.push(`### ${section.title}`, "", section.content, "");
  }
  return lines.join("\n").trimEnd();
}

// The transcript as markdown: a speaker/time line then the text, per segment.
// Empty when there are no segments.
function buildTranscriptMarkdown(detail: MeetingDetail, t: TFunction): string {
  if (detail.segments.length === 0) return "";
  const lines = [`## ${t("listen.record.tabs.transcript")}`, ""];
  for (const seg of detail.segments) {
    const speaker =
      seg.speaker_name ??
      seg.speaker_label ??
      t("listen.history.unknownSpeaker");
    lines.push(
      `**${speaker}** ${formatTimestamp(seg.start_ms)}`,
      "",
      seg.text,
      "",
    );
  }
  return lines.join("\n").trimEnd();
}

// The user's note as markdown. Empty when there is none.
function buildNoteMarkdown(detail: MeetingDetail, t: TFunction): string {
  const note = (detail.user_scratchpad ?? "").trim();
  if (note.length === 0) return "";
  return `## ${t("listen.record.tabs.myNote")}\n\n${note}`;
}

// The action items as markdown checkboxes. Empty when there are none.
function buildTodoMarkdown(detail: MeetingDetail, t: TFunction): string {
  const items = detail.action_items ?? [];
  if (items.length === 0) return "";
  const lines = [`## ${t("listen.record.tabs.todoList")}`, ""];
  for (const item of items) {
    const box = item.status === "done" ? "x" : " ";
    const assignee = item.assignee ? ` — ${item.assignee}` : "";
    lines.push(`- [${box}] ${item.task}${assignee}`);
  }
  return lines.join("\n");
}

// One section's markdown body (its heading plus content). Empty when the
// section has nothing to show.
function buildSectionMarkdown(
  detail: MeetingDetail,
  t: TFunction,
  id: ExportSectionId,
): string {
  switch (id) {
    case "summary":
      return buildSummaryMarkdown(detail, t);
    case "transcript":
      return buildTranscriptMarkdown(detail, t);
    case "note":
      return buildNoteMarkdown(detail, t);
    case "todo":
      return buildTodoMarkdown(detail, t);
  }
}

// One section's HTML body (its heading plus content). Empty when the section
// has nothing to show.
async function buildSectionHtml(
  detail: MeetingDetail,
  t: TFunction,
  id: ExportSectionId,
): Promise<string> {
  switch (id) {
    case "summary":
      return buildSummaryHtml(detail, t);
    case "transcript":
      return buildTranscriptHtml(detail, t);
    case "note":
      return buildNoteHtml(detail, t);
    case "todo":
      return buildTodoHtml(detail, t);
  }
}

// One meeting as a self-contained markdown document: metadata, then every
// section that has content. Headers are translated so the file matches the
// app's current UI language.
function buildMeetingMarkdown(detail: MeetingDetail, t: TFunction): string {
  const head = `# ${detail.title}\n\n${buildMetaLine(detail, t)}`;
  const body = ALL_SECTIONS.map((id) => buildSectionMarkdown(detail, t, id))
    .filter((part) => part.length > 0)
    .join("\n\n");
  return body.length > 0 ? `${head}\n\n${body}\n` : `${head}\n`;
}

// Escapes a value for HTML text and attribute context. Meeting data is user-
// and AI-authored, and both the exported file and the copied email are raw
// HTML, so every interpolated string goes through here.
function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

// Inline-only styles: mail clients drop <style> blocks and ignore CSS classes,
// so the exported document and the copied email carry every rule inline, on a
// neutral light theme that reads correctly in Gmail and Outlook.
const HTML_STYLE = {
  title: "margin:0 0 4px;font-size:20px;font-weight:600;color:#111827;",
  meta: "margin:0 0 20px;font-size:13px;color:#6b7280;",
  h2: "margin:24px 0 8px;font-size:16px;font-weight:600;color:#111827;",
  h3: "margin:16px 0 6px;font-size:14px;font-weight:600;color:#374151;",
  line: "margin:0 0 10px;font-size:14px;line-height:1.6;color:#1f2937;",
  speaker: "font-weight:600;color:#374151;",
  time: "color:#9ca3af;",
} as const;

// The font stack shared by the exported file and the copied email fragment.
const HTML_FONT_STACK =
  "-apple-system,'Segoe UI',Roboto,Helvetica,Arial,sans-serif";

// Container rules applied to both the HTML file and the email fragment: a
// readable column width plus word wrapping, so long URLs / unbroken tokens
// wrap instead of stretching the layout. `overflow-wrap` is inherited, so
// this also covers the paragraphs BlockNote generates for the summary / note.
const HTML_CONTAINER =
  `max-width:720px;font-family:${HTML_FONT_STACK};font-size:14px;` +
  "line-height:1.6;color:#1f2937;overflow-wrap:break-word;word-wrap:break-word;";

// Loads the markdown/HTML codec on demand. The codec pulls BlockNote in, which
// lives in the lazy editor chunk; a static import here would defeat that, so
// the export paths await this (the module cache makes repeat calls cheap).
function loadCodec() {
  return import("@listen/ui/utils/kiwordMarkdown");
}

// The stored AI summary as HTML: an H2 heading, then each section as an H3
// plus its content parsed from the stored markdown. Empty when there is none.
async function buildSummaryHtml(
  detail: MeetingDetail,
  t: TFunction,
): Promise<string> {
  const sections = detail.enhanced_summary ?? [];
  if (sections.length === 0) return "";
  const { blocksToHTML, markdownToBlocks } = await loadCodec();
  const parts = [
    `<h2 style="${HTML_STYLE.h2}">${escapeHtml(t("listen.record.tabs.aiSummary"))}</h2>`,
  ];
  for (const section of sections) {
    if (section.title) {
      parts.push(
        `<h3 style="${HTML_STYLE.h3}">${escapeHtml(section.title)}</h3>`,
      );
    }
    if (section.content) {
      parts.push(blocksToHTML(markdownToBlocks(section.content)));
    }
  }
  return parts.join("\n");
}

// The transcript as HTML: one paragraph per line, speaker and time on the
// first line. Empty when there are no segments.
function buildTranscriptHtml(detail: MeetingDetail, t: TFunction): string {
  if (detail.segments.length === 0) return "";
  const parts = [
    `<h2 style="${HTML_STYLE.h2}">${escapeHtml(t("listen.record.tabs.transcript"))}</h2>`,
  ];
  for (const seg of detail.segments) {
    const speaker =
      seg.speaker_name ??
      seg.speaker_label ??
      t("listen.history.unknownSpeaker");
    parts.push(
      `<p style="${HTML_STYLE.line}">` +
        `<span style="${HTML_STYLE.speaker}">${escapeHtml(speaker)}</span> ` +
        `<span style="${HTML_STYLE.time}">${escapeHtml(formatTimestamp(seg.start_ms))}</span><br>` +
        `${escapeHtml(seg.text)}</p>`,
    );
  }
  return parts.join("\n");
}

// The user's note as HTML (markdown parsed to HTML). Empty when there is none.
async function buildNoteHtml(
  detail: MeetingDetail,
  t: TFunction,
): Promise<string> {
  const note = (detail.user_scratchpad ?? "").trim();
  if (note.length === 0) return "";
  const { blocksToHTML, markdownToBlocks } = await loadCodec();
  const body = blocksToHTML(markdownToBlocks(note));
  return `<h2 style="${HTML_STYLE.h2}">${escapeHtml(t("listen.record.tabs.myNote"))}</h2>\n${body}`;
}

// The action items as HTML lines: a box glyph for done/open (a real <input>
// checkbox does not render in mail), the task struck through when done, and
// the assignee after a dash. Empty when there are no items.
function buildTodoHtml(detail: MeetingDetail, t: TFunction): string {
  const items = detail.action_items ?? [];
  if (items.length === 0) return "";
  const parts = [
    `<h2 style="${HTML_STYLE.h2}">${escapeHtml(t("listen.record.tabs.todoList"))}</h2>`,
  ];
  for (const item of items) {
    const done = item.status === "done";
    const task = done
      ? `<s>${escapeHtml(item.task)}</s>`
      : escapeHtml(item.task);
    const assignee = item.assignee
      ? ` <span style="${HTML_STYLE.time}">— ${escapeHtml(item.assignee)}</span>`
      : "";
    parts.push(
      `<p style="${HTML_STYLE.line}">${done ? "☑" : "☐"} ${task}${assignee}</p>`,
    );
  }
  return parts.join("\n");
}

// The opening block every exported document and email starts with: the
// meeting title and its metadata line.
function htmlHeader(detail: MeetingDetail, t: TFunction): string {
  return (
    `<h1 style="${HTML_STYLE.title}">${escapeHtml(detail.title)}</h1>\n` +
    `<p style="${HTML_STYLE.meta}">${escapeHtml(buildMetaLine(detail, t))}</p>`
  );
}

// Wraps an inline-styled body fragment into a standalone HTML file.
function htmlDocument(title: string, body: string): string {
  return [
    "<!DOCTYPE html>",
    "<html>",
    "<head>",
    '<meta charset="utf-8">',
    `<title>${escapeHtml(title)}</title>`,
    "</head>",
    '<body style="margin:0;padding:24px;background:#ffffff;' +
      `font-family:${HTML_FONT_STACK};">`,
    `<div style="margin:0 auto;${HTML_CONTAINER}">`,
    body,
    "</div>",
    "</body>",
    "</html>",
    "",
  ].join("\n");
}

// One meeting as a standalone HTML file: the same sections as the markdown
// export, rendered so it reads in a browser and still pastes cleanly into a
// mail composer.
async function buildMeetingHtml(
  detail: MeetingDetail,
  t: TFunction,
): Promise<string> {
  const parts = [htmlHeader(detail, t)];
  for (const id of ALL_SECTIONS) {
    const part = await buildSectionHtml(detail, t, id);
    if (part.length > 0) parts.push(part);
  }
  return htmlDocument(detail.title, parts.join("\n"));
}

// One section as a standalone HTML file (meeting header plus that section),
// used by the per-tab export.
async function buildSectionFileHtml(
  detail: MeetingDetail,
  t: TFunction,
  id: ExportSectionId,
): Promise<string> {
  return htmlDocument(
    detail.title,
    [htmlHeader(detail, t), await buildSectionHtml(detail, t, id)].join("\n"),
  );
}

// The clipboard payload for a "copy as email": inline-styled HTML plus a
// plain-text fallback, for the given sections, prefixed with the meeting
// header. The HTML is wrapped in the same constrained container as the file
// export so the pasted message keeps a fixed column width and wraps long
// words; the plain-text side reuses the markdown bodies.
async function buildEmail(
  detail: MeetingDetail,
  t: TFunction,
  ids: ExportSectionId[],
): Promise<{ html: string; text: string }> {
  const htmlParts = [htmlHeader(detail, t)];
  const textParts = [detail.title, buildMetaLine(detail, t), ""];
  for (const id of ids) {
    const htmlPart = await buildSectionHtml(detail, t, id);
    if (htmlPart.length > 0) htmlParts.push(htmlPart);
    const mdPart = buildSectionMarkdown(detail, t, id);
    if (mdPart.length > 0) textParts.push(mdPart, "");
  }
  return {
    html: `<div style="${HTML_CONTAINER}">${htmlParts.join("\n")}</div>`,
    text: textParts.join("\n").trimEnd(),
  };
}

// The whole meeting's email: the AI summary and the action items (the
// transcript and note stay out to keep the message short).
function buildMeetingEmail(detail: MeetingDetail, t: TFunction) {
  return buildEmail(detail, t, ["summary", "todo"]);
}

// One section as an email (meeting header plus that section), used by the
// per-tab "copy as email".
function buildSectionEmail(
  detail: MeetingDetail,
  t: TFunction,
  id: ExportSectionId,
) {
  return buildEmail(detail, t, [id]);
}

// The two file formats the export offers; the third action copies an email.
type ExportFormat = "markdown" | "html";

// One meeting's export actions behind a single trigger: a Markdown file, an
// HTML file, or a copy-as-email. Shared by the list rows and the detail header
// so both offer the same three actions.
function ExportMenu({
  busy,
  onExportMarkdown,
  onExportHtml,
  onCopyEmail,
}: {
  /** True while an export or a copy for this meeting is running. */
  busy: boolean;
  onExportMarkdown: () => void;
  onExportHtml: () => void;
  onCopyEmail: () => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <div className="relative shrink-0">
      <KiwordButton
        variant="ghost"
        size="icon"
        onClick={() => setOpen((prev) => !prev)}
        disabled={busy}
        aria-label={t("listen.history.export")}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-busy={busy}
      >
        {busy ? (
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
        ) : (
          <Download className="h-4 w-4" aria-hidden="true" />
        )}
      </KiwordButton>
      <KiwordDropdownMenu
        isOpen={open}
        onClose={() => setOpen(false)}
        align="bottom-end"
        groups={[
          {
            items: [
              {
                id: "markdown",
                icon: FileText,
                label: t("listen.history.exportMarkdown"),
                onClick: onExportMarkdown,
              },
              {
                id: "html",
                icon: FileCode,
                label: t("listen.history.exportHtml"),
                onClick: onExportHtml,
              },
              {
                id: "email",
                icon: Mail,
                label: t("listen.history.copyEmail"),
                onClick: onCopyEmail,
              },
            ],
          },
        ]}
      />
    </div>
  );
}

// One meeting's "move to Space" actions behind a single trigger: the built-in
// "My Notes" (the NULL folder) plus every Space the meeting is not already in.
// A meeting lives in at most one Space (spec: A meeting belongs to at most one
// Space), so a move replaces its current location.
function MoveSpaceMenu({
  spaces,
  currentFolderId,
  onMove,
}: {
  spaces: Space[];
  currentFolderId: number | null;
  onMove: (spaceId: number | null) => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  // With no Space to move to there is nothing to offer.
  if (spaces.length === 0) return null;
  return (
    <div className="relative shrink-0">
      <KiwordButton
        variant="ghost"
        size="icon"
        onClick={() => setOpen((prev) => !prev)}
        aria-label={t("listen.spaces.move")}
        aria-haspopup="menu"
        aria-expanded={open}
        className="shrink-0"
      >
        <FolderInput className="h-4 w-4" aria-hidden="true" />
      </KiwordButton>
      <KiwordDropdownMenu
        isOpen={open}
        onClose={() => setOpen(false)}
        align="bottom-end"
        groups={[
          {
            items: [
              ...(currentFolderId !== null
                ? [
                    {
                      id: "my-notes",
                      icon: Folder,
                      label: t("listen.spaces.myNotes"),
                      onClick: () => onMove(null),
                    },
                  ]
                : []),
              ...spaces
                .filter((space) => space.id !== currentFolderId)
                .map((space) => ({
                  id: `space-${space.id}`,
                  icon: Folder,
                  label: space.name,
                  onClick: () => onMove(space.id),
                })),
            ],
          },
        ]}
      />
    </div>
  );
}

// One section per local day, newest day first, keeping the order sessions
// arrive in inside a day. The same `localDayKey` the calendar marks with, so a
// heading and a calendar cell always mean the same day.
function groupByLocalDay(
  meetings: MeetingSummary[],
): Array<[string, MeetingSummary[]]> {
  const groups = new Map<string, MeetingSummary[]>();
  for (const meeting of meetings) {
    const key = localDayKey(meeting.started_at);
    const bucket = groups.get(key);
    if (bucket) bucket.push(meeting);
    else groups.set(key, [meeting]);
  }
  return [...groups.entries()].sort(
    (a, b) => b[1][0].started_at - a[1][0].started_at,
  );
}

// A day key as the heading above that day's sessions, e.g. "Thu, Oct 15", in
// the user's language.
function dayHeadingLabel(key: string, locale: string | undefined): string {
  const [year, month, day] = key.split("-").map(Number);
  return new Intl.DateTimeFormat(locale, {
    weekday: "short",
    month: "short",
    day: "numeric",
  }).format(new Date(year, month - 1, day));
}

// A decorative tile marking a row's session type, mirroring the mode named in
// the meta line. Purely visual, so it stays hidden from assistive tech.
function ModeIcon({ mode }: { mode: string }) {
  const Icon =
    mode === "lecture" ? GraduationCap : mode === "dictation" ? Mic : Users;
  return (
    <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-kw-lg bg-kw-bg-hover text-kw-text-secondary">
      <Icon className="h-4 w-4" aria-hidden="true" />
    </span>
  );
}

// The small uppercase label above a run of rows, with a hairline filling the
// rest of the line. Grouping is carried by the label and the rule, not by
// another nested card, so a long list stays scannable.
function GroupHeader({ children }: { children: ReactNode }) {
  return (
    <div className="flex items-center gap-3 px-2">
      {children}
      <span className="h-px flex-1 bg-kw-border" aria-hidden="true" />
    </div>
  );
}

// One session row. A live still-recording session has no duration or segment
// count yet and no export/delete actions; everything else is shared, so the
// pinned live row and the historical rows cannot drift apart. In search
// results `hits` lists the matching places inside the meeting; each one jumps
// straight to that content.
function MeetingRow({
  meeting: m,
  live,
  exportingId,
  spaces,
  hits,
  queryTerms,
  onOpen,
  onOpenHit,
  onExport,
  onCopyEmail,
  onMove,
  onDelete,
}: {
  meeting: MeetingSummary;
  live: boolean;
  exportingId: number | null;
  spaces: Space[];
  hits?: SearchHit[];
  queryTerms?: string[];
  onOpen: () => void;
  onOpenHit?: (hit: SearchHit) => void;
  onExport?: (format: ExportFormat) => void;
  onCopyEmail?: () => void;
  onMove?: (spaceId: number | null) => void;
  onDelete?: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="group rounded-kw-lg px-2 py-1.5 transition-colors hover:bg-kw-bg-hover focus-within:bg-kw-bg-hover">
      <div className="flex items-center gap-1">
        <KiwordButton
          variant="ghost"
          onClick={onOpen}
          className="h-auto min-w-0 flex-1 items-center justify-start gap-3 rounded-kw-lg px-1 py-1 text-left hover:bg-transparent"
        >
          <ModeIcon mode={m.mode} />
          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="truncate text-sm font-medium text-kw-text-primary">
              <HighlightMatches text={m.title} terms={queryTerms ?? []} />
            </span>
            <span className="text-xs text-kw-text-secondary">
              {t(modeLabelKey(m.mode))}
              {" · "}
              {live
                ? t("listen.history.inProgress")
                : `${formatDuration(m.started_at, m.ended_at)} · ${t(
                    "listen.history.segmentsCount",
                    { count: m.segment_count },
                  )}`}
            </span>
          </span>
          <span className="shrink-0 text-xs tabular-nums text-kw-text-secondary">
            {formatTime(m.started_at)}
          </span>
        </KiwordButton>
        {!live && (
          // Kept in the tab order while hidden, so a keyboard user reveals them
          // by focusing rather than hovering.
          <div className="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100">
            <MoveSpaceMenu
              spaces={spaces}
              currentFolderId={m.folder_id}
              onMove={(spaceId) => onMove?.(spaceId)}
            />
            <ExportMenu
              busy={exportingId === m.id}
              onExportMarkdown={() => onExport?.("markdown")}
              onExportHtml={() => onExport?.("html")}
              onCopyEmail={() => onCopyEmail?.()}
            />
            <KiwordButton
              variant="ghost"
              size="icon"
              onClick={() => onDelete?.()}
              aria-label={t("listen.history.delete")}
              className="shrink-0"
            >
              <Trash2 className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
          </div>
        )}
      </div>
      {hits && hits.length > 0 && (
        <div className="mt-1 flex flex-col gap-0.5 border-t border-kw-border pl-12 pt-1">
          {hits.map((hit, index) => (
            <button
              key={`${hit.kind}-${hit.segment_id ?? hit.task_id ?? index}`}
              type="button"
              onClick={() => onOpenHit?.(hit)}
              className="flex w-full items-start gap-2 rounded-kw-md px-2 py-1.5 text-left transition-colors hover:bg-kw-bg-card focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-kw-primary-500"
            >
              <span className="mt-0.5 flex shrink-0 items-center gap-1 rounded-kw-full bg-kw-bg-hover px-2 py-0.5 text-[11px] font-medium text-kw-text-secondary">
                <HitKindIcon kind={hit.kind} className="h-3 w-3" />
                {t(hitKindLabelKey(hit.kind))}
              </span>
              <span className="min-w-0 flex-1 text-xs leading-relaxed text-kw-text-secondary">
                {hit.section_title && (
                  <span className="font-medium text-kw-text-primary">
                    {hit.section_title} ·{" "}
                  </span>
                )}
                <HighlightMatches text={hit.snippet} terms={queryTerms ?? []} />
              </span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function MeetingList({
  liveMeetings,
  meetings,
  spaces,
  hasQuery,
  hasSelectedDay,
  exportingId,
  onSelectDay,
  onOpen,
  onOpenLive,
  onNewDictation,
  onExport,
  onCopyEmail,
  onMove,
  onDelete,
  hitsByMeeting,
  queryTerms,
  onOpenHit,
}: {
  liveMeetings: MeetingSummary[];
  meetings: MeetingSummary[] | null;
  spaces: Space[];
  hasQuery: boolean;
  hasSelectedDay: boolean;
  exportingId: number | null;
  onSelectDay: (day: string) => void;
  onOpen: (meetingId: number) => void;
  onOpenLive: (meetingId: number) => void;
  onNewDictation?: () => void;
  onExport: (meeting: MeetingSummary, format: ExportFormat) => void;
  onCopyEmail: (meeting: MeetingSummary) => void;
  onMove: (meeting: MeetingSummary, spaceId: number | null) => void;
  onDelete: (meeting: MeetingSummary) => void;
  /** Matching places per meeting shown while a search query is active. */
  hitsByMeeting?: Map<number, SearchHit[]>;
  /** Query terms highlighted inside result titles and snippets. */
  queryTerms?: string[];
  onOpenHit?: (meetingId: number, hit: SearchHit) => void;
}) {
  const { t, i18n } = useTranslation();
  if (meetings === null) return null;
  if (liveMeetings.length === 0 && meetings.length === 0) {
    // A query (alone or combined with a date) reports "no matches"; a date
    // with no query and no meetings that day reports the day-specific state;
    // with neither, History simply has no sessions yet.
    const messageKey = hasQuery
      ? "listen.history.noResults"
      : hasSelectedDay
        ? "listen.history.calendar.emptyDay"
        : "listen.history.empty";
    // Only the pristine state (no active filter) is empty because nothing has
    // been recorded, so only it invites the first recording.
    const pristine = !hasQuery && !hasSelectedDay;
    return (
      <div className="mx-auto flex max-w-3xl flex-col items-center justify-center gap-4 py-20 text-center">
        <span className="flex h-12 w-12 items-center justify-center rounded-kw-full bg-kw-bg-card text-kw-text-secondary shadow-kw-sm">
          <Mic className="h-5 w-5" aria-hidden="true" />
        </span>
        <p className="max-w-xs text-sm text-kw-text-secondary">
          {t(messageKey)}
        </p>
        {pristine && onNewDictation && (
          <KiwordButton onClick={onNewDictation} className="gap-2">
            <Plus className="h-4 w-4" aria-hidden="true" />
            {t("listen.history.newDictation")}
          </KiwordButton>
        )}
      </div>
    );
  }
  const locale = i18n.language || undefined;
  return (
    <div className="mx-auto flex max-w-3xl flex-col gap-6">
      {/* A live session is pinned above every group, regardless of the day or
          query filter, so an in-progress dictation can always be reopened
          from the front of the list. */}
      {liveMeetings.length > 0 && (
        <section className="flex flex-col gap-2">
          <GroupHeader>
            <span className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wide text-kw-text-secondary">
              <span
                aria-hidden="true"
                className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-kw-error"
              />
              {t("listen.history.inProgress")}
            </span>
          </GroupHeader>
          <KiwordCard className="p-1.5">
            <div className="flex flex-col">
              {liveMeetings.map((m) => (
                <MeetingRow
                  key={m.id}
                  meeting={m}
                  live
                  exportingId={exportingId}
                  spaces={spaces}
                  onOpen={() => onOpenLive(m.id)}
                />
              ))}
            </div>
          </KiwordCard>
        </section>
      )}
      {groupByLocalDay(meetings).map(([day, dayMeetings]) => {
        const heading = dayHeadingLabel(day, locale);
        return (
          <section key={day} className="flex flex-col gap-2">
            {/* The heading filters the list to its own day, exactly as picking
                that day in the calendar does. */}
            <GroupHeader>
              <KiwordButton
                variant="ghost"
                onClick={() => onSelectDay(day)}
                aria-label={t("listen.history.group.showDay", {
                  date: heading,
                })}
                className="h-auto shrink-0 px-1.5 py-0.5 text-xs font-semibold uppercase tracking-wide text-kw-text-secondary hover:bg-transparent hover:text-kw-text-primary"
              >
                {heading}
              </KiwordButton>
            </GroupHeader>
            <KiwordCard className="p-1.5">
              <div className="flex flex-col">
                {dayMeetings.map((m) => (
                  <MeetingRow
                    key={m.id}
                    meeting={m}
                    live={false}
                    exportingId={exportingId}
                    spaces={spaces}
                    hits={hitsByMeeting?.get(m.id)}
                    queryTerms={queryTerms}
                    onOpen={() => onOpen(m.id)}
                    onOpenHit={(hit) => onOpenHit?.(m.id, hit)}
                    onExport={(format) => onExport(m, format)}
                    onCopyEmail={() => onCopyEmail(m)}
                    onMove={(spaceId) => onMove(m, spaceId)}
                    onDelete={() => onDelete(m)}
                  />
                ))}
              </div>
            </KiwordCard>
          </section>
        );
      })}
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
// the speakers of a line, plus sound sync. The player itself lives in the
// detail view (its bar stays mounted across tabs), so this panel only reads the
// playhead and drives the same player (audio t=0 is the meeting's start, a
// segment's offset is `start_ms - started_at`); while playing, the line under
// the playhead is emphasised and scrolled into view, clearing on pause. Each
// line can be highlighted, and a filter narrows the list to highlights only.
function DetailSegments({
  detail,
  speakers,
  onChanged,
  audioSrc,
  playhead,
  playerRef,
  deleteModalOpen,
  assignModalOpen,
  highlightsOnly,
  selecting,
  selected,
  onToggleSelect,
  onAssignLines,
  speakersOpen,
  focusSegmentId,
}: {
  detail: MeetingDetail;
  speakers: MeetingSpeaker[];
  onChanged: () => void;
  /** The detail view's resolved audio URL, or null when the meeting has none. */
  audioSrc: string | null;
  /** The detail view's playhead, in seconds, so the transcript can light the
   *  line under it. Playback itself is driven through `playerRef`. */
  playhead: number | null;
  /** The detail view's player handle, so a line click can seek the shared bar. */
  playerRef: RefObject<ListenAudioPlayerHandle | null>;
  /** The recording-delete dialog is owned by the detail view; while it is open
   *  the review hotkeys stand down. */
  deleteModalOpen: boolean;
  /** Same for the assign dialog, which is also owned by the detail view. */
  assignModalOpen: boolean;
  /** The transcript filters live in the tab row (the detail view's `actions`),
   *  so their state is owned there and read here while rendering the lines. */
  highlightsOnly: boolean;
  selecting: boolean;
  selected: Set<number>;
  onToggleSelect: (id: number) => void;
  /** Open the assign dialog for one line (the per-line assign button). */
  onAssignLines: (ids: number[]) => void;
  /** Whether the Speakers management panel (unfolded from the audio bar's
   *  speaker chip) stays open above the lines. */
  speakersOpen: boolean;
  /** Transcript line opened from a search hit: scrolled to and ringed briefly. */
  focusSegmentId?: number;
}) {
  const { t } = useTranslation();
  const lineRefs = useRef(new Map<number, HTMLElement>());
  const listRef = useRef<HTMLDivElement>(null);
  const programmaticScrollAt = useRef(0);
  const [followPlayhead, setFollowPlayhead] = useState(true);
  const [flashSegmentId, setFlashSegmentId] = useState<number | null>(null);
  const [renameTarget, setRenameTarget] = useState<MeetingSpeaker | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Speaker currently being checked by ear: while set, only that cluster's
  // lines stay in focus and a stepper walks through them sentence by sentence.
  const [reviewSpeaker, setReviewSpeaker] = useState<MeetingSpeaker | null>(
    null,
  );
  const [reviewIndex, setReviewIndex] = useState(0);
  const [reviewOnly, setReviewOnly] = useState(false);

  const byCluster = useMemo(
    () => new Map(speakers.map((s) => [s.cluster_key, s])),
    [speakers],
  );

  // A line the clustering left unresolved carries no cluster to name; it can
  // still be pinned to a person. This is the backend's own test, so a line that
  // a name was once written onto without a cluster stays assignable.
  const isAssignable = useCallback(
    (seg: MeetingDetail["segments"][number]) => seg.cluster_key === null,
    [],
  );

  // The lines under review, in transcript order: what the stepper walks.
  const reviewSegments = useMemo(
    () =>
      reviewSpeaker === null
        ? []
        : detail.segments.filter(
            (seg) => seg.cluster_key === reviewSpeaker.cluster_key,
          ),
    [detail.segments, reviewSpeaker],
  );
  // The sentence the stepper sits on. Highlighted directly (not via the
  // playhead) so it stays lit while paused, which is when a name is checked.
  const reviewedSegId =
    reviewSpeaker === null ? null : (reviewSegments[reviewIndex]?.id ?? null);

  const visibleSegments = useMemo(() => {
    let list = highlightsOnly
      ? detail.segments.filter((seg) => seg.highlighted)
      : detail.segments;
    // "Only this speaker" narrows the list; otherwise the other lines stay
    // but are dimmed, so the review keeps the conversation around it.
    if (reviewSpeaker !== null && reviewOnly) {
      list = list.filter(
        (seg) => seg.cluster_key === reviewSpeaker.cluster_key,
      );
    }
    return list;
  }, [detail.segments, highlightsOnly, reviewSpeaker, reviewOnly]);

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

  // A search hit opens the transcript at one line: bring it into view and
  // ring it briefly so the eye lands on the matched sentence.
  useEffect(() => {
    if (focusSegmentId == null) {
      setFlashSegmentId(null);
      return;
    }
    scrollLineIntoView(focusSegmentId);
    setFlashSegmentId(focusSegmentId);
    const timer = window.setTimeout(() => setFlashSegmentId(null), 2500);
    return () => window.clearTimeout(timer);
  }, [focusSegmentId, scrollLineIntoView]);

  // Entering selection mode lands on the first line that can actually be
  // picked. The unresolved lines are few and scattered down the transcript, so
  // without this the mode looks empty while every line on screen is one the
  // clustering already named.
  useEffect(() => {
    if (!selecting) return;
    const first = visibleSegments.find((seg) => seg.cluster_key === null);
    if (first) scrollLineIntoView(first.id);
  }, [selecting, visibleSegments, scrollLineIntoView]);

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

  // --- Speaker review (check a name by ear) ----------------------------
  // Walk only the reviewed speaker's lines: first/prev/next/last seek to the
  // sentence and play it, so the voice can be matched against the name.
  const goToReviewIndex = (index: number) => {
    if (reviewSegments.length === 0) return;
    const clamped = Math.max(0, Math.min(index, reviewSegments.length - 1));
    setReviewIndex(clamped);
    setFollowPlayhead(true);
    seekTo(reviewSegments[clamped].start_ms);
    // Scroll here too, so the stepper still moves the list with no recording.
    scrollLineIntoView(reviewSegments[clamped].id);
  };

  const startReview = (speaker: MeetingSpeaker) => {
    const lines = detail.segments.filter(
      (seg) => seg.cluster_key === speaker.cluster_key,
    );
    setReviewSpeaker(speaker);
    setReviewOnly(false);
    setFollowPlayhead(true);
    if (lines.length > 0) {
      setReviewIndex(0);
      seekTo(lines[0].start_ms);
      scrollLineIntoView(lines[0].id);
    }
  };

  const exitReview = () => {
    setReviewSpeaker(null);
    setReviewOnly(false);
    playerRef.current?.pause();
  };

  // Arrow keys step through the reviewed lines and Esc leaves the mode. The
  // handler is kept in a ref so the listener binds once per review session yet
  // always sees the latest index/state; it stands down while a dialog is open
  // or the user is typing in a field.
  const handleReviewKey = (event: KeyboardEvent) => {
    if (reviewSpeaker === null) return;
    if (renameTarget !== null || assignModalOpen || deleteModalOpen) return;
    const target = event.target as HTMLElement | null;
    if (
      target &&
      (target.isContentEditable ||
        target.tagName === "INPUT" ||
        target.tagName === "TEXTAREA" ||
        target.tagName === "SELECT")
    ) {
      return;
    }
    switch (event.key) {
      case "ArrowLeft":
      case "ArrowUp":
        event.preventDefault();
        goToReviewIndex(reviewIndex - 1);
        break;
      case "ArrowRight":
      case "ArrowDown":
        event.preventDefault();
        goToReviewIndex(reviewIndex + 1);
        break;
      case "Home":
        event.preventDefault();
        goToReviewIndex(0);
        break;
      case "End":
        event.preventDefault();
        goToReviewIndex(reviewSegments.length - 1);
        break;
      case "Escape":
        event.preventDefault();
        exitReview();
        break;
      default:
        break;
    }
  };
  const reviewKeyRef = useRef(handleReviewKey);
  reviewKeyRef.current = handleReviewKey;

  useEffect(() => {
    if (reviewSpeaker === null) return;
    const onKeyDown = (event: KeyboardEvent) => reviewKeyRef.current(event);
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [reviewSpeaker]);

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

  // The highlights filter can empty the list while the transcript itself is
  // full, so the message (and its icon) names which of the two applies.
  const highlightsEmpty = highlightsOnly && detail.segments.length > 0;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Fixed above the transcript: the Speakers panel only while the audio
          bar's chip keeps it open, and the review stepper only while a speaker
          is under review. Only the lines below this block scroll. */}
      <div className="flex shrink-0 flex-col gap-3 pb-3">
        {speakersOpen && speakers.length > 0 && (
          <MeetingSpeakers
            meetingId={detail.id}
            speakers={speakers}
            onReview={startReview}
            reviewingKey={reviewSpeaker?.cluster_key ?? null}
          />
        )}
        {reviewSpeaker !== null && (
          <div className="flex flex-wrap items-center gap-2 rounded-kw-xl border border-kw-border bg-kw-bg-card px-3 py-2 shadow-kw-sm">
            <span className="min-w-0 flex-1 truncate text-xs text-kw-text-secondary">
              {t("listen.history.speakers.reviewing", {
                name:
                  byCluster.get(reviewSpeaker.cluster_key)?.display_name ??
                  reviewSpeaker.display_name,
              })}
            </span>
            <KiwordButton
              variant="ghost"
              size="icon"
              aria-label={t("listen.history.speakers.reviewFirst")}
              disabled={reviewIndex <= 0}
              onClick={() => goToReviewIndex(0)}
            >
              <ChevronFirst className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
            <KiwordButton
              variant="ghost"
              size="icon"
              aria-label={t("listen.history.speakers.reviewPrev")}
              disabled={reviewIndex <= 0}
              onClick={() => goToReviewIndex(reviewIndex - 1)}
            >
              <ChevronLeft className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
            <span className="shrink-0 tabular-nums text-xs text-kw-text-secondary">
              {t("listen.history.speakers.reviewPosition", {
                index: reviewSegments.length === 0 ? 0 : reviewIndex + 1,
                total: reviewSegments.length,
              })}
            </span>
            <KiwordButton
              variant="ghost"
              size="icon"
              aria-label={t("listen.history.speakers.reviewNext")}
              disabled={reviewIndex >= reviewSegments.length - 1}
              onClick={() => goToReviewIndex(reviewIndex + 1)}
            >
              <ChevronRight className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
            <KiwordButton
              variant="ghost"
              size="icon"
              aria-label={t("listen.history.speakers.reviewLast")}
              disabled={reviewIndex >= reviewSegments.length - 1}
              onClick={() => goToReviewIndex(reviewSegments.length - 1)}
            >
              <ChevronLast className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
            <KiwordButton
              variant={reviewOnly ? "default" : "outline"}
              size="sm"
              aria-pressed={reviewOnly}
              onClick={() => setReviewOnly((prev) => !prev)}
            >
              {reviewOnly ? (
                <EyeOff className="mr-1 h-4 w-4" aria-hidden="true" />
              ) : (
                <Eye className="mr-1 h-4 w-4" aria-hidden="true" />
              )}
              {t("listen.history.speakers.reviewOnly")}
            </KiwordButton>
            <KiwordButton
              variant="ghost"
              size="icon"
              aria-label={t("listen.history.speakers.rename")}
              onClick={() => setRenameTarget(reviewSpeaker)}
            >
              <Pencil className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
            <KiwordButton
              variant="ghost"
              size="icon"
              aria-label={t("listen.history.speakers.reviewExit")}
              onClick={exitReview}
            >
              <X className="h-4 w-4" aria-hidden="true" />
            </KiwordButton>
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
        <div ref={listRef} className="w-full">
          {visibleSegments.length === 0 ? (
            <div className="flex w-full flex-col items-center justify-center gap-3 py-16 text-center">
              <span className="flex h-12 w-12 items-center justify-center rounded-kw-full bg-kw-bg-card text-kw-text-secondary shadow-kw-sm">
                {highlightsEmpty ? (
                  <Bookmark className="h-5 w-5" aria-hidden="true" />
                ) : (
                  <Mic className="h-5 w-5" aria-hidden="true" />
                )}
              </span>
              <p className="max-w-xs text-sm text-kw-text-secondary">
                {t(
                  highlightsEmpty
                    ? "listen.history.highlight.none"
                    : "listen.history.noSegments",
                )}
              </p>
            </div>
          ) : (
            <KiwordCard className="p-1.5 [&>*+*]:border-t [&>*+*]:border-kw-border">
              {visibleSegments.map((seg) => {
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
                  <div
                    key={seg.id}
                    ref={(el) => {
                      if (el) lineRefs.current.set(seg.id, el);
                      else lineRefs.current.delete(seg.id);
                    }}
                    role={picking ? "checkbox" : undefined}
                    aria-checked={picking ? isSelected : undefined}
                    aria-label={
                      picking
                        ? t("listen.history.speakers.selectLine")
                        : undefined
                    }
                    tabIndex={picking ? 0 : undefined}
                    onClick={picking ? () => onToggleSelect(seg.id) : undefined}
                    onKeyDown={
                      picking
                        ? (e) => {
                            if (e.key === " " || e.key === "Enter") {
                              e.preventDefault();
                              onToggleSelect(seg.id);
                            }
                          }
                        : undefined
                    }
                    className={cn(
                      "rounded-kw-lg px-3 py-3 transition-colors hover:bg-kw-bg-hover",
                      seg.highlighted &&
                        "bg-kw-warning/10 ring-1 ring-inset ring-kw-warning/60",
                      picking && "cursor-pointer",
                      // Inset so two checked lines in a row keep a sliver of
                      // card between their rings instead of merging into one.
                      picking &&
                        isSelected &&
                        "ring-2 ring-inset ring-kw-primary-500",
                      !picking &&
                        (activeId === seg.id ||
                          reviewedSegId === seg.id ||
                          flashSegmentId === seg.id) &&
                        "ring-2 ring-inset ring-kw-primary-500",
                      selecting && !canAssign && "opacity-50",
                      // Outside the reviewed speaker: dim so the focus stays on
                      // the lines being checked (hidden entirely when "only").
                      reviewSpeaker !== null &&
                        seg.cluster_key !== reviewSpeaker.cluster_key &&
                        "opacity-40",
                    )}
                  >
                    <div className="flex flex-wrap items-center gap-2 text-xs text-kw-text-secondary">
                      {/* In selection mode the line toggles instead of opening a dialog. */}
                      {picking ? (
                        <span className="flex items-center gap-1 text-xs font-medium text-kw-text-primary">
                          {isSelected ? (
                            <CheckCircle2
                              className="h-4 w-4 text-kw-primary-600 dark:text-kw-primary-400"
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
                          onClick={() => onAssignLines([seg.id])}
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
                          audioSrc && "cursor-pointer",
                        )}
                      >
                        <span className="block whitespace-pre-wrap text-sm leading-relaxed text-kw-text-primary">
                          {seg.text}
                        </span>
                      </button>
                    )}
                  </div>
                );
              })}
            </KiwordCard>
          )}
        </div>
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
      {renameTarget && (
        <SpeakerRenameDialog
          meetingId={detail.id}
          speaker={renameTarget}
          onClose={() => setRenameTarget(null)}
        />
      )}
    </div>
  );
}

// Detail view over the shared record tabs. Playback is owned here (the player
// handle and playhead live in this component) and its bar is docked under the
// tab row, shown only while the Transcript tab is active — the other panels
// have no audio to sync. Panels receive the already-loaded `detail` fields as
// initial data, so opening a meeting still issues exactly one
// `getListenMeeting`; only the active tab's panel is mounted. Keyed by meeting
// id at the call site so switching meetings resets to Transcript.
function RecordDetailView({
  detail,
  onChanged,
  activeTab,
  onTabChange,
  focus,
}: {
  detail: MeetingDetail;
  onChanged: () => void;
  activeTab: RecordTabId;
  onTabChange: (tab: RecordTabId) => void;
  /** The place a search hit asked to land on, if any. */
  focus?: DetailFocus | null;
}) {
  const { t } = useTranslation();
  // Owned here so the speaker chip in the audio bar and the transcript lines
  // read the same list, and a rename from either refreshes both through one event.
  const speakers = useMeetingSpeakers(detail.id, onChanged);
  // Whether the Speakers management panel (toggled from the chip in the audio
  // bar) is open; it costs no height while closed.
  const [speakersOpen, setSpeakersOpen] = useState(false);
  // Unfold on arrival while a speaker still needs naming (unnamed, or an
  // automatic guess awaiting confirmation), so the naming/merge tools are
  // visible right when there is work to do. Once everything is named only the
  // compact chip remains. Closing keeps it closed until the list changes again.
  const needsNaming = speakers.some(
    (speaker) => speaker.name_source === "uia" || speaker.speaker_id === null,
  );
  useEffect(() => {
    if (needsNaming) setSpeakersOpen(true);
  }, [needsNaming]);
  // The player handle and playhead live here, above the panels, so the audio
  // bar docks under the tab row and only the Transcript tab mounts it.
  const playerRef = useRef<ListenAudioPlayerHandle>(null);
  const [playhead, setPlayhead] = useState<number | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  // The transcript filters dock in the tab row (next to the tabs) instead of
  // costing a row above the lines, so their state lives here and the transcript
  // panel reads it as props.
  const [highlightsOnly, setHighlightsOnly] = useState(false);
  const [selecting, setSelecting] = useState(false);
  const [selected, setSelected] = useState<Set<number>>(() => new Set());
  const [assignIds, setAssignIds] = useState<number[] | null>(null);

  // Leaving the Transcript tab unmounts the player, so playback stops; drop the
  // playhead too, or returning would light a line that is not playing.
  useEffect(() => {
    if (activeTab !== "transcript") setPlayhead(null);
  }, [activeTab]);

  // Lines the clustering left unresolved (no voice cluster to name): what batch
  // assignment works on.
  const assignableIds = useMemo(
    () =>
      detail.segments
        .filter((seg) => seg.cluster_key === null)
        .map((seg) => seg.id),
    [detail.segments],
  );
  const allSelected =
    assignableIds.length > 0 && selected.size === assignableIds.length;

  const toggleSelect = (id: number) =>
    setSelected((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });

  // The transcript filters live next to what they act on instead of on their own
  // row above the lines: "Bookmarks only" on the audio bar (it narrows the
  // timeline) and the line-selection controls beside it (they pin lines to a
  // person). Both then cost no vertical room of their own.
  const bookmarksButton =
    detail.segments.length > 0 ? (
      <KiwordButton
        variant={highlightsOnly ? "default" : "outline"}
        size="sm"
        aria-pressed={highlightsOnly}
        onClick={() => setHighlightsOnly((prev) => !prev)}
      >
        <Bookmark className="mr-1 h-4 w-4" aria-hidden="true" />
        {t("listen.history.highlight.only")}
      </KiwordButton>
    ) : null;

  const selectControls =
    assignableIds.length > 0 ? (
      selecting ? (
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
              setSelected(allSelected ? new Set() : new Set(assignableIds))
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
      )
    ) : null;

  const audioSrc = detail.audio
    ? convertFileSrc(detail.audio.path, "asset")
    : null;

  const deleteRecording = async () => {
    const res = await commands.deleteListenMeetingAudio(detail.id);
    setDeleteOpen(false);
    if (res.status === "error") {
      setDeleteError(res.error);
      return;
    }
    setDeleteError(null);
    playerRef.current?.pause();
    setPlayhead(null);
    onChanged();
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {deleteError && (
        <p
          role="alert"
          className="mb-3 shrink-0 rounded-kw-md bg-kw-error/10 p-3 text-sm text-kw-error"
        >
          {t("listen.history.loadError")} ({deleteError})
        </p>
      )}
      <RecordTabs
        active={activeTab}
        onChange={onTabChange}
        fillHeight
        toolbar={
          activeTab === "transcript" && (audioSrc || bookmarksButton) ? (
            <div className="flex items-center gap-2 rounded-kw-xl border border-kw-border bg-kw-bg-card px-3 py-2 shadow-kw-sm">
              {/* Left side: playback — the player and everything that acts on
                  the recording itself. */}
              <div className="flex min-w-0 flex-1 items-center gap-2">
                {audioSrc && (
                  <ListenAudioPlayer
                    ref={playerRef}
                    src={audioSrc}
                    onTimeUpdate={setPlayhead}
                    onPlayingChange={(playing) => {
                      if (!playing) setPlayhead(null);
                    }}
                    className="min-w-0 flex-1"
                  />
                )}
                {bookmarksButton}
                {audioSrc && (
                  <KiwordButton
                    variant="ghost"
                    size="icon"
                    onClick={() => setDeleteOpen(true)}
                    aria-label={t("listen.history.deleteRecording")}
                  >
                    <Trash2 className="h-4 w-4" aria-hidden="true" />
                  </KiwordButton>
                )}
              </div>
              {/* Right side: speakers — naming people and pinning lines to
                  them, kept apart from the playback controls. */}
              <div className="flex items-center gap-2">
                {/* Speaker chip: the names stand in for the row the Speakers
                    card used to cost; clicking unfolds the panel below. */}
                {speakers.length > 0 && (
                  <KiwordButton
                    variant={speakersOpen ? "default" : "outline"}
                    size="sm"
                    aria-pressed={speakersOpen}
                    onClick={() => setSpeakersOpen((prev) => !prev)}
                    className="min-w-0 max-w-52 shrink-0"
                  >
                    <Users
                      className="mr-1 h-4 w-4 shrink-0"
                      aria-hidden="true"
                    />
                    <span className="min-w-0 truncate">
                      {speakers
                        .map((speaker) => speaker.display_name)
                        .join(" · ")}
                    </span>
                    <ChevronDown
                      className={cn(
                        "ml-1 h-4 w-4 shrink-0 transition-transform",
                        !speakersOpen && "-rotate-90",
                      )}
                      aria-hidden="true"
                    />
                  </KiwordButton>
                )}
                {selectControls}
              </div>
            </div>
          ) : undefined
        }
        panels={{
          transcript: (
            <DetailSegments
              detail={detail}
              speakers={speakers}
              onChanged={onChanged}
              audioSrc={audioSrc}
              playhead={playhead}
              playerRef={playerRef}
              deleteModalOpen={deleteOpen}
              assignModalOpen={assignIds !== null}
              highlightsOnly={highlightsOnly}
              selecting={selecting}
              selected={selected}
              onToggleSelect={toggleSelect}
              onAssignLines={setAssignIds}
              speakersOpen={speakersOpen}
              focusSegmentId={focus?.segmentId}
            />
          ),
          myNote: (
            <RecordNote
              meetingId={detail.id}
              initialMarkdown={detail.user_scratchpad}
              focusQuery={focus?.query}
            />
          ),
          aiSummary: (
            <RecordSummary
              meetingId={detail.id}
              initialSections={detail.enhanced_summary}
              focusQuery={focus?.query}
            />
          ),
          todoList: (
            <RecordActionItems
              meetingId={detail.id}
              initialItems={detail.action_items}
              focusTaskId={focus?.taskId}
            />
          ),
        }}
      />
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
            <KiwordButton
              variant="danger"
              onClick={() => void deleteRecording()}
            >
              {t("listen.history.deleteRecordingConfirmAction")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </div>
  );
}

export function HistoryModule({
  openMeetingId = null,
  onMeetingOpened,
  onOpenSkills,
  onImmersiveChange,
  onNewDictation,
  onOpenLiveDictation,
  spaceFilter = null,
  spaces = [],
  sideHeader,
  sideContent,
  sideMaximized = false,
}: {
  /** A meeting the People page asked to open (D7); consumed once. */
  openMeetingId?: number | null;
  onMeetingOpened?: () => void;
  /** Opens the Skills plaza from the detail view's skill picker. */
  onOpenSkills?: () => void;
  /** Reports whether a meeting detail is open, so the shell can hide its
   *  navigation for a focused, full-width view. */
  onImmersiveChange?: (immersive: boolean) => void;
  /** Opens the dictation view (Home's second-level view) to start a new
   *  session; Home owns the view switch. */
  onNewDictation?: () => void;
  /** Opens the dictation view onto the session that is still recording. The
   *  meeting module rehydrates the live session from the backend, so no id is
   *  needed here. */
  onOpenLiveDictation?: () => void;
  /** The collection the list is narrowed to (`null` = all meetings). */
  spaceFilter?: SpaceFilter;
  /** Every Space, so rows can offer "move to Space". */
  spaces?: Space[];
  /** An optional side pane (the Home agent drawer) rendered in the shared
   *  title bar, right of the header. */
  sideHeader?: ReactNode;
  /** The side pane's body, rendered beside the History content. */
  sideContent?: ReactNode;
  /** Hides the History column so the side pane fills the module. */
  sideMaximized?: boolean;
}) {
  const { t, i18n } = useTranslation();
  const [meetings, setMeetings] = useState<MeetingSummary[] | null>(null);
  // The complete list behind the calendar and the live-session pin, kept even
  // while a query narrows what is on screen.
  const [allMeetings, setAllMeetings] = useState<MeetingSummary[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  // Search results while the query is non-empty (null otherwise): each meeting
  // with the matching transcript lines / summary sections / note / todos.
  const [searchResults, setSearchResults] = useState<
    MeetingSearchResult[] | null
  >(null);
  // Active date filter from the calendar popover (a `localDayKey`), or `null`
  // when the list is not filtered by day.
  const [selectedDay, setSelectedDay] = useState<string | null>(null);
  const [detail, setDetail] = useState<MeetingDetail | null>(null);
  // Where a search hit asked the detail view to land (line / action item /
  // editor text); null when the meeting was opened from a plain list row.
  const [detailFocus, setDetailFocus] = useState<DetailFocus | null>(null);
  // Inline rename draft of the detail header's title; `null` means read-only.
  const [titleDraft, setTitleDraft] = useState<string | null>(null);
  // Active tab inside the detail view. Lifted here so the single header export
  // button can target the section of whichever tab is open.
  const [detailTab, setDetailTab] = useState<RecordTabId>("transcript");
  const [deleteTarget, setDeleteTarget] = useState<MeetingSummary | null>(null);
  const [exportingId, setExportingId] = useState<number | null>(null);
  // The live session state. It is the source of truth for "a dictation is
  // running now": a row with no end time also covers an abandoned or
  // interrupted session, which must not be shown as in progress.
  const [sessionState, setSessionState] = useState<SessionState>("idle");
  // A transient success line (e.g. "Copied to clipboard"). It has no dismiss
  // control, so it clears on a timer; failures keep using `error`, which stays
  // until the next successful action.
  const [notice, setNotice] = useState<string | null>(null);
  const requestId = useRef(0);

  useEffect(() => {
    if (notice === null) return;
    const timer = window.setTimeout(() => setNotice(null), 3000);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const refresh = useCallback(async (search: string) => {
    const currentRequest = ++requestId.current;
    const trimmed = search.trim();
    if (trimmed) {
      const res = await commands.searchListenMeetings(trimmed);
      if (currentRequest !== requestId.current) return;
      if (res.status === "error") {
        setError(res.error);
        return;
      }
      setError(null);
      setSearchResults(res.data);
      return;
    }
    const res = await commands.listListenMeetings();
    if (currentRequest !== requestId.current) return;
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    setError(null);
    setMeetings(res.data);
    // An unfiltered list doubles as the calendar's meeting-day source, so it
    // stays the whole set even while a query narrows what is on screen.
    setAllMeetings(res.data);
    setSearchResults(null);
  }, []);

  // Track the live session so "in progress" reflects an actually running
  // dictation, not any row that happens to lack an end time.
  useEffect(() => {
    void commands
      .getListenSessionState()
      .then((state) => setSessionState(state.state));
    const unlisten = events.listenSessionStateEvent.listen((event) =>
      setSessionState(event.payload.state),
    );
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // Corrections committed while a detail page is open arrive as
  // listen-segment-updated events (design decision 2). Patch the matching
  // segment in place so the open page shows the corrected text without a
  // refetch. Other meetings and rows that no longer exist are ignored, so
  // a late result cannot overwrite newer content or resurrect deleted rows
  // (spec: 迟到结果).
  useEffect(() => {
    const unlisten = events.listenSegmentUpdated.listen((event) => {
      setDetail((prev) =>
        prev === null || prev.id !== event.payload.meeting_id
          ? prev
          : {
              ...prev,
              segments: prev.segments.map((seg) =>
                seg.id === event.payload.segment_id
                  ? { ...seg, text: event.payload.text }
                  : seg,
              ),
            },
      );
    });
    return () => {
      void unlisten.then((unlistenFn) => unlistenFn());
    };
  }, []);

  // Reload the list when the set of rows changes. Starting a session writes a
  // fresh row the moment it goes live, and a finished one is persisted before
  // the session broadcasts `done`; refreshing on just those two edges surfaces
  // the pinned live row and drops the finished meeting into its day group
  // without waiting for a manual refresh. Every other transition (pause,
  // resume, `finalizing`) leaves the list untouched, so no redundant fetch
  // fires.
  const previousSessionState = useRef(sessionState);
  useEffect(() => {
    const previous = previousSessionState.current;
    previousSessionState.current = sessionState;
    const wasLive = previous === "recording" || previous === "paused";
    const isLive = sessionState === "recording" || sessionState === "paused";
    if (
      (isLive && !wasLive) ||
      (sessionState === "done" && previous !== "done")
    )
      void refresh(query);
  }, [sessionState, refresh, query]);

  // Unfinished rows (no end time) are never part of the history: they are
  // either the live session pinned above or an abandoned leftover. The list,
  // its calendar marks and its empty state all work off finished sessions only.
  const finishedMeetings = useMemo(
    () => allMeetings.filter((m) => m.ended_at !== null),
    [allMeetings],
  );

  // Whether a session belongs to the selected collection. A meeting with no
  // Space IS "My Notes" (spec: A meeting belongs to at most one Space).
  const matchesSpace = useCallback(
    (m: MeetingSummary) =>
      spaceFilter === null
        ? true
        : spaceFilter === "my-notes"
          ? m.folder_id === null
          : m.folder_id === spaceFilter,
    [spaceFilter],
  );

  // Days that hold at least one session, marked by the calendar. Built from the
  // unfiltered list so a text query never blanks out the month, but narrowed to
  // the selected Space so a marked day always has something to show.
  const markedDays = useMemo(
    () =>
      new Set(
        finishedMeetings
          .filter(matchesSpace)
          .map((m) => localDayKey(m.started_at)),
      ),
    [finishedMeetings, matchesSpace],
  );

  // The full list narrowed to the selected Space and local day, minus any
  // session that never finished (the search results below are narrowed the
  // same way while a query is active).
  const visibleMeetings = useMemo(() => {
    if (meetings === null) return null;
    const base = finishedMeetings.filter((m) => matchesSpace(m));
    return selectedDay === null
      ? base
      : base.filter((m) => localDayKey(m.started_at) === selectedDay);
  }, [meetings, finishedMeetings, selectedDay, matchesSpace]);

  const searching = query.trim().length > 0;
  const queryTerms = useMemo(
    () => query.trim().split(/\s+/).filter(Boolean),
    [query],
  );
  const visibleSearchResults = useMemo(() => {
    if (searchResults === null) return null;
    return searchResults.filter(
      (result) =>
        result.meeting.ended_at !== null &&
        matchesSpace(result.meeting) &&
        (selectedDay === null ||
          localDayKey(result.meeting.started_at) === selectedDay),
    );
  }, [searchResults, selectedDay, matchesSpace]);
  const searchHitsByMeeting = useMemo(() => {
    if (!searching || visibleSearchResults === null) return undefined;
    return new Map(
      visibleSearchResults.map((result) => [result.meeting.id, result.hits]),
    );
  }, [searching, visibleSearchResults]);
  // While searching, the list renders the result meetings (with their hits);
  // otherwise it renders the full list.
  const shownMeetings = searching
    ? (visibleSearchResults?.map((result) => result.meeting) ?? null)
    : visibleMeetings;

  // The single session that is recording right now, pinned above every day
  // group and search filter so it can always be reopened. Only `recording` and
  // `paused` count as live: `idle`/`done` have no session, and a slot stuck in
  // `finalizing` (a failed persist) must not keep pinning a row that is no
  // longer capturing. A session always writes a new row when it starts, so the
  // newest unfinished row is the live one; every older unfinished row is an
  // abandoned leftover and stays hidden.
  const liveMeetings = useMemo(() => {
    if (sessionState !== "recording" && sessionState !== "paused") return [];
    const unfinished = allMeetings.filter((m) => m.ended_at === null);
    if (unfinished.length === 0) return [];
    return [unfinished.reduce((newest, m) => (m.id > newest.id ? m : newest))];
  }, [allMeetings, sessionState]);

  // The selected day rendered in the user's language, shown beside the search
  // input as the active date filter.
  const selectedDayLabel = useMemo(() => {
    if (selectedDay === null) return null;
    const [year, month, day] = selectedDay.split("-").map(Number);
    return new Intl.DateTimeFormat(i18n.language || undefined, {
      dateStyle: "medium",
    }).format(new Date(year, month - 1, day));
  }, [selectedDay, i18n.language]);

  // Opening another meeting leaves any half-typed title behind, so a stale
  // draft can never be saved onto the wrong row.
  useEffect(() => {
    setTitleDraft(null);
  }, [detail?.id]);

  // Re-run on every query change; local SQLite search is fast enough for
  // as-you-type search. Runs in an effect so re-renders triggered by the IPC
  // response (or unrelated state) never fire another refresh.
  useEffect(() => {
    void refresh(query);
  }, [refresh, query]);

  // Open one meeting detail, optionally landing on the content a search hit
  // matched: the matching tab plus the exact line / action item / editor text
  // to bring into view.
  const openDetail = async (meetingId: number, hit?: SearchHit) => {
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
    setDetailTab(
      hit?.kind === "summary"
        ? "aiSummary"
        : hit?.kind === "note"
          ? "myNote"
          : hit?.kind === "todo"
            ? "todoList"
            : "transcript",
    );
    setDetailFocus(
      hit
        ? {
            segmentId:
              hit.kind === "transcript"
                ? (hit.segment_id ?? undefined)
                : undefined,
            taskId:
              hit.kind === "todo" ? (hit.task_id ?? undefined) : undefined,
            query:
              hit.kind === "summary" || hit.kind === "note"
                ? query.trim()
                : undefined,
          }
        : null,
    );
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

  // A requested `openMeetingId` counts as an open detail before it finishes
  // loading, so the shell never flashes its navigation during the hand-off.
  useLayoutEffect(() => {
    onImmersiveChange?.(detail !== null || openMeetingId !== null);
  }, [detail, openMeetingId, onImmersiveChange]);

  const confirmDelete = async () => {
    if (!deleteTarget) return;
    const res = await commands.deleteListenMeeting(deleteTarget.id);
    setDeleteTarget(null);
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    if (detail?.id === deleteTarget.id) setDetail(null);
    setAllMeetings((prev) => prev.filter((m) => m.id !== deleteTarget.id));
    void refresh(query);
  };

  // Move a meeting into a Space (`Some`) or back to "My Notes" (`None`). The
  // list is refetched so the row lands in its new collection (spec: A meeting
  // can be moved between Spaces).
  const moveMeeting = async (
    meeting: MeetingSummary,
    spaceId: number | null,
  ) => {
    const res = await commands.setListenMeetingSpace(meeting.id, spaceId);
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    setError(null);
    void refresh(query);
  };

  // Inline rename from the detail header (FR-11). An empty title is refused
  // here as well as in the backend, and the new name is patched into the
  // detail and both lists before the search re-runs, so an active query
  // re-filters against the name the user just typed.
  const saveTitle = async () => {
    if (!detail || titleDraft === null) return;
    const title = titleDraft.trim();
    if (title.length === 0) {
      setError(t("listen.history.renameEmpty"));
      return;
    }
    if (title === detail.title) {
      setTitleDraft(null);
      return;
    }
    const res = await commands.renameListenMeeting(detail.id, title);
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    const meetingId = detail.id;
    setError(null);
    setDetail({ ...detail, title });
    setMeetings(
      (prev) =>
        prev?.map((m) => (m.id === meetingId ? { ...m, title } : m)) ?? prev,
    );
    setAllMeetings((prev) =>
      prev.map((m) => (m.id === meetingId ? { ...m, title } : m)),
    );
    setTitleDraft(null);
    void refresh(query);
  };

  // One document as a file: load the full detail, build the text for the
  // chosen format, then let the native save dialog pick where it lands.
  // `exportingId` locks all export actions to one meeting at a time.
  const exportToFile = async (
    meetingId: number,
    baseName: string,
    format: ExportFormat,
    build: (detail: MeetingDetail) => string | Promise<string>,
  ) => {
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
      const html = format === "html";
      const extension = html ? "html" : "md";
      const path = await save({
        defaultPath: `${baseName}.${extension}`,
        filters: [
          { name: html ? "HTML" : "Markdown", extensions: [extension] },
        ],
      });
      if (path === null) return;
      const contents = await build(res.data);
      const written = await commands.saveListenExportFile(path, contents);
      if (written.status === "error") {
        setError(`${t("listen.history.exportError")} (${written.error})`);
      }
    } catch (e) {
      setError(
        `${t("listen.history.exportError")} (${e instanceof Error ? e.message : String(e)})`,
      );
    } finally {
      setExportingId(null);
    }
  };

  // The whole meeting as a Markdown or HTML file (FR-11).
  const exportMeeting = (
    meetingId: number,
    title: string,
    format: ExportFormat,
  ) =>
    exportToFile(meetingId, safeFileName(title), format, (detail) =>
      format === "html"
        ? buildMeetingHtml(detail, t)
        : buildMeetingMarkdown(detail, t),
    );

  // One section (AI summary / note / transcript) as its own file.
  const exportSection = (
    meetingId: number,
    title: string,
    sectionId: ExportSectionId,
    format: ExportFormat,
  ) =>
    exportToFile(
      meetingId,
      `${safeFileName(title)} - ${safeFileName(t(sectionTitleKey(sectionId)))}`,
      format,
      (detail) =>
        format === "html"
          ? buildSectionFileHtml(detail, t, sectionId)
          : `# ${detail.title}\n\n${buildMetaLine(detail, t)}\n\n${buildSectionMarkdown(
              detail,
              t,
              sectionId,
            )}\n`,
    );

  // Copy a document to the clipboard as HTML, ready to paste into a mail
  // composer (Gmail/Outlook); a plain-text fallback rides along for clients
  // that only accept text.
  const copyEmail = async (
    meetingId: number,
    build: (detail: MeetingDetail) => Promise<{ html: string; text: string }>,
  ) => {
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
      const { html, text } = await build(res.data);
      await writeHtml(html, text);
      setError(null);
      setNotice(t("listen.history.copied"));
    } catch (e) {
      setError(
        `${t("listen.history.copyError")} (${e instanceof Error ? e.message : String(e)})`,
      );
    } finally {
      setExportingId(null);
    }
  };

  // The whole meeting's email: the AI summary plus the action items.
  const copyMeetingEmail = (meetingId: number) =>
    copyEmail(meetingId, (detail) => buildMeetingEmail(detail, t));

  // One section as an email.
  const copySectionEmail = (meetingId: number, sectionId: ExportSectionId) =>
    copyEmail(meetingId, (detail) => buildSectionEmail(detail, t, sectionId));

  // The list header names whatever collection is on screen, so picking a Space
  // in the sidebar is echoed here instead of a fixed "Home".
  const scopeTitle =
    spaceFilter === "my-notes"
      ? t("listen.spaces.myNotes")
      : typeof spaceFilter === "number"
        ? (spaces.find((space) => space.id === spaceFilter)?.name ??
          t("listen.app.nav.home"))
        : t("listen.app.nav.home");

  const previewLine = detail ? detailPreviewLine(detail) : null;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* One title bar spans History and the optional side pane (the Home
          agent drawer), so the pane adds no separate header row and its
          content starts right below the bar. The bar keeps a fixed height so
          it does not shrink when History is hidden behind a maximized pane. */}
      <div
        data-tauri-drag-region="deep"
        className="flex h-14 shrink-0 items-stretch border-b border-kw-border bg-kw-bg-card"
      >
        <header
          data-tauri-drag-region="deep"
          className={cn(
            "flex min-w-0 flex-1 items-center gap-3 px-6",
            sideMaximized && "hidden",
          )}
        >
          {detail ? (
            <>
              <KiwordButton
                variant="ghost"
                size="sm"
                onClick={() => {
                  setDetail(null);
                  setDetailFocus(null);
                }}
                aria-label={t("listen.history.back")}
              >
                <ArrowLeft className="h-4 w-4" aria-hidden="true" />
                {t("listen.history.back")}
              </KiwordButton>
              <div className="ml-auto flex items-center gap-2">
                {onOpenSkills && (
                  <SkillPicker recording={detail} onOpenSkills={onOpenSkills} />
                )}
                <ExportMenu
                  busy={exportingId === detail.id}
                  onExportMarkdown={() =>
                    void exportSection(
                      detail.id,
                      detail.title,
                      sectionForTab(detailTab),
                      "markdown",
                    )
                  }
                  onExportHtml={() =>
                    void exportSection(
                      detail.id,
                      detail.title,
                      sectionForTab(detailTab),
                      "html",
                    )
                  }
                  onCopyEmail={() =>
                    void copySectionEmail(detail.id, sectionForTab(detailTab))
                  }
                />
              </div>
            </>
          ) : (
            <>
              <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
                {scopeTitle}
              </h2>
              <div className="ml-auto flex items-center gap-2">
                <div className="relative w-72 max-w-full min-w-0">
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
                {selectedDayLabel !== null && (
                  <KiwordButton
                    variant="ghost"
                    onClick={() => setSelectedDay(null)}
                    aria-label={t("listen.history.calendar.clear")}
                    className="shrink-0 gap-1.5 text-xs text-kw-text-secondary hover:text-kw-text-primary"
                  >
                    <X className="h-3.5 w-3.5" aria-hidden="true" />
                    {selectedDayLabel}
                  </KiwordButton>
                )}
                <HistoryCalendar
                  markedDays={markedDays}
                  selectedDay={selectedDay}
                  onSelectDay={setSelectedDay}
                />
                {onNewDictation && (
                  <KiwordButton
                    size="icon"
                    onClick={onNewDictation}
                    aria-label={t("listen.history.newDictation")}
                    className="shrink-0"
                  >
                    <Plus className="h-4 w-4" aria-hidden="true" />
                  </KiwordButton>
                )}
              </div>
            </>
          )}
        </header>
        {sideHeader}
      </div>

      <div className="flex min-h-0 flex-1">
        {/* The detail view manages its own scroll (the transcript's line list
            is the only scroll area), so this wrapper only scrolls the list
            view. The floating Home command bar overlays this area; the
            content keeps the full height and the bar can be collapsed to read
            behind it. */}
        <div
          className={cn(
            "min-w-0 flex-1 p-6",
            detail ? "flex flex-col overflow-hidden" : "overflow-y-auto",
            sideMaximized && "hidden",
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
          {notice && (
            <p
              role="status"
              className="mx-auto mb-4 max-w-3xl rounded-kw-md border border-kw-primary-500/25 bg-kw-primary-500/10 p-3 text-sm text-kw-text-primary"
            >
              {notice}
            </p>
          )}
          {detail ? (
            <div className="flex w-full flex-1 min-h-0 flex-col">
              {/* Detail hero: meta line, large editable title, and a one-line
                preview, so the page has a clear typographic anchor before the
                tabbed content starts. */}
              <div className="shrink-0 pb-5">
                <p className="text-xs font-medium text-kw-text-secondary">
                  {buildMetaLine(detail, t)}
                </p>
                {titleDraft === null ? (
                  <div className="mt-2 flex min-w-0 items-center gap-1.5">
                    <h1 className="min-w-0 line-clamp-2 break-words font-kw-display text-[26px] font-semibold leading-tight tracking-tight text-kw-text-primary sm:text-[28px]">
                      {detail.title}
                    </h1>
                    <KiwordButton
                      variant="ghost"
                      size="icon"
                      className="h-7 w-7 shrink-0"
                      onClick={() => setTitleDraft(detail.title)}
                      aria-label={t("listen.history.renameTitle")}
                      title={t("listen.history.renameTitle")}
                    >
                      <Pencil className="h-4 w-4" aria-hidden="true" />
                    </KiwordButton>
                  </div>
                ) : (
                  <div className="mt-2 flex min-w-0 items-center gap-1.5">
                    <input
                      autoFocus
                      value={titleDraft}
                      onChange={(e) => setTitleDraft(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          void saveTitle();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          setTitleDraft(null);
                        }
                      }}
                      placeholder={t("listen.history.renamePlaceholder")}
                      aria-label={t("listen.history.renameTitle")}
                      className="h-10 min-w-0 flex-1 rounded-kw-md border border-kw-border bg-kw-bg-page px-3 font-kw-display text-xl font-semibold text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500"
                    />
                    <KiwordButton
                      variant="ghost"
                      size="icon"
                      className="h-7 w-7 shrink-0"
                      onClick={() => void saveTitle()}
                      aria-label={t("listen.history.renameSave")}
                      title={t("listen.history.renameSave")}
                    >
                      <Check className="h-4 w-4" aria-hidden="true" />
                    </KiwordButton>
                    <KiwordButton
                      variant="ghost"
                      size="icon"
                      className="h-7 w-7 shrink-0"
                      onClick={() => setTitleDraft(null)}
                      aria-label={t("listen.history.cancel")}
                      title={t("listen.history.cancel")}
                    >
                      <X className="h-4 w-4" aria-hidden="true" />
                    </KiwordButton>
                  </div>
                )}
                {previewLine && (
                  <p className="mt-2 line-clamp-1 text-sm leading-relaxed text-kw-text-secondary">
                    {previewLine}
                  </p>
                )}
              </div>
              <RecordDetailView
                key={detail.id}
                detail={detail}
                onChanged={() => void openDetail(detail.id)}
                activeTab={detailTab}
                onTabChange={setDetailTab}
                focus={detailFocus}
              />
            </div>
          ) : (
            <MeetingList
              liveMeetings={liveMeetings}
              meetings={shownMeetings}
              spaces={spaces}
              hasQuery={searching}
              hasSelectedDay={selectedDay !== null}
              exportingId={exportingId}
              onSelectDay={setSelectedDay}
              onOpen={(id) => void openDetail(id)}
              onOpenLive={() => onOpenLiveDictation?.()}
              onNewDictation={onNewDictation}
              onExport={(m, format) =>
                void exportMeeting(m.id, m.title, format)
              }
              onCopyEmail={(m) => void copyMeetingEmail(m.id)}
              onMove={(m, spaceId) => void moveMeeting(m, spaceId)}
              onDelete={setDeleteTarget}
              hitsByMeeting={searchHitsByMeeting}
              queryTerms={queryTerms}
              onOpenHit={(meetingId, hit) => void openDetail(meetingId, hit)}
            />
          )}
        </div>
        {sideContent}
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
