// My Note panel (record tabs): the user's private scratchpad for a meeting,
// stored as markdown in `meetings.user_scratchpad` and autosaved 1.5 s after
// the last change (plus an unmount flush inside the editor). Extracted from
// the history detail view so the live session renders the same editor. The
// app is the only writer; MCP agents only read.

import { memo, useCallback, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { commands } from "@/bindings";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { LazyKiwordEditor } from "@listen/ui/components/LazyKiwordEditor";
// Type-only: keeps the codec (and BlockNote) inside the lazy editor chunk.
import type {
  KiwordCodec,
  KwBlock,
} from "@listen/ui/utils/kiwordMarkdown";

interface RecordNoteProps {
  /** Active meeting id; null in the live view before the first transcript
   *  event reveals it. Edits made before that stay local and are persisted
   *  by the first autosave trigger after the id arrives. */
  meetingId: number | null;
  /** Preloaded markdown (history view). When absent (undefined), the panel
   *  fetches the stored draft itself once the meeting id is known. */
  initialMarkdown?: string | null;
  /** Optional export menu rendered in the header (history detail view). */
  exportMenu?: ReactNode;
}

// memo: the live session re-renders on every streaming caption event; the
// panel props (meetingId / initialMarkdown) are primitives, so memo keeps
// those updates from reaching the mounted BlockNote editor.
export const RecordNote = memo(function RecordNote({
  meetingId,
  initialMarkdown,
  exportMenu,
}: RecordNoteProps) {
  const { t } = useTranslation();
  const [saveState, setSaveState] = useState<"idle" | "saved" | "error">("idle");
  // Resolved seed for the editor: string | null once known, undefined while
  // a live fetch is still in flight (the editor mounts only after it lands).
  const [seed, setSeed] = useState<string | null | undefined>(() =>
    initialMarkdown !== undefined
      ? initialMarkdown
      : meetingId === null
        ? // Id not revealed yet: mount an empty local-only editor, exactly
          // like the old live textarea.
          ""
        : undefined,
  );
  // Markdown as of the last persist. Seeded from the initial blocks right
  // after creation, so merely opening the editor never writes.
  const baselineRef = useRef<string | null>(null);
  // Guards against an older write finishing after a newer one.
  const writeSeqRef = useRef(0);

  // Live view with the id already known (tab switch back, or remount
  // mid-session): load the stored draft before mounting the editor so the
  // in-progress note survives panel remounts. Best-effort: on failure an
  // empty editor is shown and the next activation retries.
  useEffect(() => {
    if (seed !== undefined || meetingId === null) return;
    let cancelled = false;
    void (async () => {
      try {
        const res = await commands.getListenMeeting(meetingId);
        if (cancelled) return;
        setSeed(res.status === "ok" && res.data !== null ? res.data.user_scratchpad : "");
      } catch {
        if (!cancelled) setSeed("");
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [seed, meetingId]);

  const initialBlocks = useCallback(
    (codec: KiwordCodec): KwBlock[] => {
      const stored = seed;
      if (!stored) {
        baselineRef.current = null;
        return [];
      }
      const blocks = codec.markdownToBlocks(stored);
      baselineRef.current = blocks.length > 0 ? codec.blocksToMarkdown(blocks) : null;
      return blocks;
    },
    [seed],
  );

  const onSettled = useCallback(
    (document: KwBlock[], codec: KiwordCodec) => {
      // No id yet: keep the draft in the editor; the next autosave trigger
      // (keystroke or unmount) after the id arrives persists it.
      if (meetingId === null) return;
      const markdown = document.length > 0 ? codec.blocksToMarkdown(document) : null;
      if (markdown === baselineRef.current) return;
      const seq = ++writeSeqRef.current;
      void commands
        .updateListenMeetingScratchpad(meetingId, markdown)
        .then((res) => {
          if (seq !== writeSeqRef.current) return; // superseded
          if (res.status === "ok") {
            baselineRef.current = markdown;
            setSaveState("saved");
          } else {
            // Keep local edits; the next change retries the write.
            setSaveState("error");
          }
        })
        .catch(() => {
          if (seq === writeSeqRef.current) setSaveState("error");
        });
    },
    [meetingId],
  );

  return (
    <KiwordCard className="p-4">
      <div className="flex items-center justify-between">
        <p className="text-xs font-medium text-kw-text-secondary">
          {t("listen.record.tabs.myNote")}
        </p>
        <div className="flex items-center gap-2">
          {saveState === "saved" && (
            <span className="text-xs text-kw-text-secondary">
              {t("listen.record.noteSaved")}
            </span>
          )}
          {saveState === "error" && (
            <span role="alert" className="text-xs text-kw-error">
              {t("listen.record.noteSaveError")}
            </span>
          )}
          {exportMenu}
        </div>
      </div>
      <div className="mt-2">
        {seed === undefined ? (
          // Brief live-fetch window before the editor mounts.
          <p className="text-xs text-kw-text-secondary">&nbsp;</p>
        ) : (
          <LazyKiwordEditor
            initialBlocks={initialBlocks}
            ariaLabel={t("listen.record.tabs.myNote")}
            meetingId={meetingId}
            placeholder={t("listen.record.notePlaceholder")}
            onSettled={onSettled}
          />
        )}
      </div>
    </KiwordCard>
  );
});
