// AI Summary panel (record tabs): editable `enhanced_summary` with
// compare-and-swap writes. MCP agents and the app both write the field; a
// conflict (or an activation/focus refresh that finds a newer stored value)
// recreates the editor from the stored value and shows a "reloaded" notice.
// Extracted from the history detail view; the live session mounts the same
// panel and fetches its own slice when the meeting id becomes known.

import { memo, useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Sparkles } from "lucide-react";
import { commands } from "@/bindings";
import type { SummarySection } from "@/bindings";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { LazyKiwordEditor } from "@listen/ui/components/LazyKiwordEditor";
// Type-only: keeps the codec (and BlockNote) inside the lazy editor chunk.
import type {
  KiwordCodec,
  KwBlock,
} from "@listen/ui/utils/kiwordMarkdown";
import {
  blocksToSections,
  sectionBaselines,
  sectionsToBlocks,
} from "./summarySections";

interface RecordSummaryProps {
  /** Active meeting id; null in the live view before the first transcript
   *  event reveals it. */
  meetingId: number | null;
  /** Preloaded sections (history view). When absent (undefined), the panel
   *  renders its waiting state until the fetch below fills it. Either way the
   *  panel re-reads the stored summary on mount (tab activation) and on window
   *  focus, so an external MCP write shows up without reopening the meeting. */
  initialSections?: SummarySection[] | null;
  /** Search terms to scroll to when opened from a search hit. */
  focusQuery?: string;
}

// memo: the live session re-renders on every streaming caption event; the
// panel props are primitives / stable arrays, so memo keeps those updates
// from reaching the mounted BlockNote editor.
export const RecordSummary = memo(function RecordSummary({
  meetingId,
  initialSections,
  focusQuery,
}: RecordSummaryProps) {
  const { t } = useTranslation();
  const [status, setStatus] = useState<"idle" | "saved" | "reloaded" | "error">("idle");
  // The loaded sections: null = not loaded yet (live view, still waiting),
  // [] = loaded but empty (empty-state hint), non-empty = editor.
  const [sections, setSections] = useState<SummarySection[] | null>(() =>
    initialSections !== undefined ? (initialSections ?? []) : null,
  );
  // Bumped to remount the editor from the latest stored sections.
  const [editorKey, setEditorKey] = useState(0);
  // The sections the editor was loaded from or last saved (the CAS base).
  const baseRef = useRef<SummarySection[]>(
    initialSections !== undefined ? (initialSections ?? []) : [],
  );
  // True while the editor holds changes not yet handed to onSettled.
  const pendingRef = useRef(false);
  // True while a CAS write is in flight.
  const writingRef = useRef(false);
  // Guards against an older write finishing after a newer one.
  const writeSeqRef = useRef(0);
  const mountedRef = useRef(true);
  useEffect(() => {
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const onPendingChange = useCallback((pending: boolean) => {
    pendingRef.current = pending;
  }, []);

  const initialBlocks = useCallback((codec: KiwordCodec): KwBlock[] => {
    const base = baseRef.current;
    return base.length > 0 ? sectionsToBlocks(base, codec) : [];
  }, []);

  // Focus refresh, conflict recovery, and the first live load converge
  // here: recreate the editor from the stored sections and show a notice
  // when something was reloaded (not on the initial load).
  const adoptStored = useCallback((stored: SummarySection[], notice: boolean) => {
    baseRef.current = stored;
    setSections(stored);
    setEditorKey((key) => key + 1);
    setStatus(stored.length > 0 && notice ? "reloaded" : "idle");
  }, []);

  // Activation refresh: fetch the stored summary when the panel mounts with
  // a known id. The live view starts from the waiting state and lets this
  // effect fill it once the id is known; the history view is preloaded, so
  // the same fetch reconciles its already-loaded sections and picks up an
  // external MCP write without reopening the meeting. Never clobbers pending
  // local edits or an in-flight write; best-effort (the next activation or
  // focus retries).
  useEffect(() => {
    if (meetingId === null) return;
    let cancelled = false;
    void (async () => {
      try {
        const res = await commands.getListenMeeting(meetingId);
        if (cancelled || res.status !== "ok" || res.data === null) return;
        if (pendingRef.current || writingRef.current) return;
        const stored = res.data.enhanced_summary ?? [];
        if (JSON.stringify(stored) !== JSON.stringify(baseRef.current)) {
          adoptStored(stored, false);
        } else if (sections === null) {
          // Known-empty summary: leave the waiting state for the hint.
          setSections([]);
        }
      } catch {
        // Live fetch is best-effort.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [meetingId, adoptStored]);

  // Window-focus refresh: AI edits appear without reopening the meeting, but
  // never while local edits are pending or a write is in flight.
  const refreshOnFocus = useCallback(async () => {
    if (meetingId === null) return;
    try {
      const res = await commands.getListenMeeting(meetingId);
      if (res.status !== "ok" || res.data === null) return;
      const stored = res.data.enhanced_summary ?? [];
      if (JSON.stringify(stored) === JSON.stringify(baseRef.current)) return;
      adoptStored(stored, true);
    } catch {
      // Focus refresh is best-effort.
    }
  }, [meetingId, adoptStored]);

  useEffect(() => {
    const onFocus = () => {
      if (pendingRef.current || writingRef.current) return;
      void refreshOnFocus();
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [refreshOnFocus]);

  const onSettled = useCallback(
    (document: KwBlock[], codec: KiwordCodec) => {
      // No id yet (live view): nothing to compare or write against.
      if (meetingId === null) return;
      const base = baseRef.current;
      const newSections = blocksToSections(
        document,
        codec,
        sectionBaselines(base, codec),
      );
      if (JSON.stringify(newSections) === JSON.stringify(base)) return;
      const seq = ++writeSeqRef.current;
      writingRef.current = true;
      void commands
        .updateListenMeetingSummary(meetingId, base, newSections)
        .then((res) => {
          if (seq !== writeSeqRef.current) return; // superseded
          writingRef.current = false;
          if (res.status === "error") {
            // Keep local edits; the next change retries the write.
            setStatus("error");
            return;
          }
          if (res.data) {
            baseRef.current = newSections;
            setStatus("saved");
            return;
          }
          // CAS conflict: the stored summary changed underneath us.
          console.warn("Summary changed externally; dropping local edits");
          if (!mountedRef.current) return; // unmount flush: edits dropped
          void (async () => {
            try {
              const fresh = await commands.getListenMeeting(meetingId);
              if (mountedRef.current) {
                if (fresh.status === "ok" && fresh.data !== null) {
                  adoptStored(fresh.data.enhanced_summary ?? [], true);
                } else {
                  setStatus("error");
                }
              }
            } catch {
              if (mountedRef.current) setStatus("error");
            }
          })();
        })
        .catch(() => {
          if (seq === writeSeqRef.current) {
            writingRef.current = false;
            setStatus("error");
          }
        });
    },
    [meetingId, adoptStored],
  );

  // Waiting for the live load, or loaded but empty: show the hint.
  if (sections === null || sections.length === 0) {
    return (
      <div className="flex flex-col items-center justify-center gap-3 py-16 text-center">
        <span className="flex h-12 w-12 items-center justify-center rounded-kw-full bg-kw-bg-card text-kw-text-secondary shadow-kw-sm">
          <Sparkles className="h-5 w-5" aria-hidden="true" />
        </span>
        <p className="max-w-xs text-sm text-kw-text-secondary">
          {t("listen.record.summaryEmpty")}
        </p>
      </div>
    );
  }
  return (
    <KiwordCard className="p-4">
      <div className="flex items-center justify-between">
        <p className="text-xs font-medium text-kw-text-secondary">
          {t("listen.record.tabs.aiSummary")}
        </p>
        {status === "saved" && (
          <span className="text-xs text-kw-text-secondary">
            {t("listen.record.summarySaved")}
          </span>
        )}
        {status === "reloaded" && (
          <span className="text-xs text-kw-text-secondary">
            {t("listen.record.summaryReloaded")}
          </span>
        )}
        {status === "error" && (
          <span role="alert" className="text-xs text-kw-error">
            {t("listen.record.summarySaveError")}
          </span>
        )}
      </div>
      <div className="mt-2">
        <LazyKiwordEditor
          key={editorKey}
          initialBlocks={initialBlocks}
          ariaLabel={t("listen.record.tabs.aiSummary")}
          // Attachments belong to My Note only, so the summary never accepts
          // a new image; existing references still render.
          meetingId={null}
          onSettled={onSettled}
          onPendingChange={onPendingChange}
          focusQuery={focusQuery}
        />
      </div>
    </KiwordCard>
  );
});
