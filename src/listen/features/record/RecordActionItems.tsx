// Todo List panel (record tabs): read-only `action_items` (AI-owned, FR-9)
// with an open/done status marker. Extracted from the history detail view;
// the live session mounts the same panel and fetches its own slice when the
// meeting id becomes known. Refreshes on mount (tab activation) and window
// focus so AI-generated items appear without reopening the meeting.

import { memo, useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Circle, CheckCircle2 } from "lucide-react";
import { commands, events } from "@/bindings";
import type { MeetingDetail } from "@/bindings";
import { KiwordCard } from "@listen/ui/components/KiwordCard";

interface RecordActionItemsProps {
  /** Active meeting id; null in the live view before the first transcript
   *  event reveals it. */
  meetingId: number | null;
  /** Preloaded items (history view). When absent (undefined), the panel
   *  renders its waiting state until the fetch below fills it. Either way the
   *  panel re-reads the stored items on mount (tab activation) and on window
   *  focus, so external MCP-generated items appear without reopening. */
  initialItems?: MeetingDetail["action_items"];
}

// memo: the live session re-renders on every streaming caption event; the
// panel props are primitives / stable arrays, so memo keeps those updates
// from re-rendering the (cheap) read-only list.
export const RecordActionItems = memo(function RecordActionItems({
  meetingId,
  initialItems,
}: RecordActionItemsProps) {
  const { t } = useTranslation();
  // The loaded items: null = not loaded yet (live view, still waiting),
  // [] = loaded but empty, non-empty = read-only list.
  const [items, setItems] = useState<MeetingDetail["action_items"]>(() =>
    initialItems !== undefined ? initialItems : null,
  );

  // Activation refresh: fetch the stored items when the panel mounts with a
  // known id. The live view starts empty and lets this effect fill it once the
  // id is known; the history view is preloaded, so the same fetch reconciles
  // its already-loaded list and picks up an external MCP write without
  // reopening the meeting. The panel is read-only, so there is nothing local
  // to protect. Best-effort (the next activation or focus retries).
  useEffect(() => {
    if (meetingId === null) return;
    let cancelled = false;
    void (async () => {
      try {
        const res = await commands.getListenMeeting(meetingId);
        if (cancelled || res.status !== "ok" || res.data === null) return;
        const stored = res.data.action_items ?? [];
        setItems((current) =>
          JSON.stringify(current) === JSON.stringify(stored) ? current : stored,
        );
      } catch {
        // Live fetch is best-effort.
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [meetingId]);

  // Re-read the stored items and swap them in only when they changed. Used on
  // window focus (AI-generated items appear without reopening the meeting) and
  // on a speaker change (a rename / merge re-resolves the assignee names in the
  // stored tasks). The panel is read-only, so there is nothing local to protect.
  const reload = useCallback(async () => {
    if (meetingId === null) return;
    try {
      const res = await commands.getListenMeeting(meetingId);
      if (res.status !== "ok" || res.data === null) return;
      const stored = res.data.action_items ?? [];
      setItems((current) =>
        JSON.stringify(current) === JSON.stringify(stored) ? current : stored,
      );
    } catch {
      // Reload is best-effort.
    }
  }, [meetingId]);

  useEffect(() => {
    const onFocus = () => {
      void reload();
    };
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, [reload]);

  // The backend emits this per affected meeting when a person is renamed,
  // merged, marked or given an email (D7); reload this meeting's items.
  useEffect(() => {
    if (meetingId === null) return;
    const unlisten = events.listenSpeakersChangedEvent.listen((event) => {
      if (event.payload.meeting_id !== meetingId) return;
      void reload();
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [meetingId, reload]);

  // Waiting for the live load, or loaded but empty: show the hint.
  if (items === null || items.length === 0) {
    return (
      <p className="py-16 text-center text-sm text-kw-text-secondary">
        {t("listen.record.todoEmpty")}
      </p>
    );
  }
  return (
    <KiwordCard className="p-4">
      <p className="text-xs font-medium text-kw-text-secondary">
        {t("listen.record.tabs.todoList")}
      </p>
      <ul className="mt-2 space-y-2">
        {items.map((item, i) => (
          <li key={`${item.task}-${i}`} className="flex items-start gap-2">
            {item.status === "done" ? (
              <CheckCircle2
                className="mt-0.5 h-4 w-4 shrink-0 text-kw-success"
                aria-label={item.status}
              />
            ) : (
              <Circle
                className="mt-0.5 h-4 w-4 shrink-0 text-kw-text-secondary"
                aria-label={item.status}
              />
            )}
            <span
              className={
                item.status === "done"
                  ? "text-sm text-kw-text-secondary line-through"
                  : "text-sm text-kw-text-primary"
              }
            >
              {item.task}
              {item.assignee && (
                <span className="ml-2 text-xs text-kw-text-secondary">
                  {item.assignee}
                </span>
              )}
            </span>
          </li>
        ))}
      </ul>
    </KiwordCard>
  );
});
