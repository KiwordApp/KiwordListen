// Todo List panel (record tabs): the AI-owned action items (FR-9) with an
// open/done marker, inline text editing and assignee assignment. Extracted
// from the history detail view; the live session mounts the same panel and
// fetches its own slice when the meeting id becomes known. Re-reads the stored
// items on mount (tab activation) and window focus so AI-generated items
// appear without reopening the meeting; the user's own edits go through the
// task commands and are reconciled back on failure.

import { memo, useCallback, useEffect, useRef, useState } from "react";
import type { KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { CheckCircle2, Circle, ListChecks, Pencil, UserPlus } from "lucide-react";
import { commands, events } from "@/bindings";
import type { ActionItem, ContactEntry, MeetingDetail } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";
import { cn } from "@listen/ui/utils/cn";
import { matchesQuery } from "@listen/features/history/MeetingSpeakers";

const FIELD_CLASS =
  "mt-1 h-9 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500";

interface RecordActionItemsProps {
  /** Active meeting id; null in the live view before the first transcript
   *  event reveals it. */
  meetingId: number | null;
  /** Preloaded items (history view). When absent (undefined), the panel
   *  renders its waiting state until the fetch below fills it. Either way the
   *  panel re-reads the stored items on mount (tab activation) and on window
   *  focus, so external MCP-generated items appear without reopening. */
  initialItems?: MeetingDetail["action_items"];
  /** Action item to scroll to and flash when opened from a search hit. */
  focusTaskId?: number | null;
}

// memo: the live session re-renders on every streaming caption event; the
// panel props are primitives / stable arrays, so memo keeps those updates
// from re-rendering this list while the user is not editing it.
export const RecordActionItems = memo(function RecordActionItems({
  meetingId,
  initialItems,
  focusTaskId,
}: RecordActionItemsProps) {
  const { t } = useTranslation();
  // The loaded items: null = not loaded yet (live view, still waiting),
  // [] = loaded but empty, non-empty = the editable list.
  const [items, setItems] = useState<MeetingDetail["action_items"]>(() =>
    initialItems !== undefined ? initialItems : null,
  );
  // Inline edit state: which row is open for text editing and its draft.
  const [editingId, setEditingId] = useState<number | null>(null);
  const [draft, setDraft] = useState("");
  // Which row's assignee picker is open.
  const [assigningId, setAssigningId] = useState<number | null>(null);
  // A failed edit shows a hint and resyncs from storage.
  const [error, setError] = useState(false);
  // A row opened from a search hit stays ringed briefly so the eye lands on it.
  const [flashTaskId, setFlashTaskId] = useState<number | null>(null);
  const rowRefs = useRef(new Map<number, HTMLLIElement>());
  const handledFocusRef = useRef<number | null>(null);

  useEffect(() => {
    if (focusTaskId == null) {
      handledFocusRef.current = null;
      setFlashTaskId(null);
      return;
    }
    if (handledFocusRef.current === focusTaskId) return;
    const row = rowRefs.current.get(focusTaskId);
    if (!row) return;
    handledFocusRef.current = focusTaskId;
    row.scrollIntoView({ block: "center", behavior: "smooth" });
    setFlashTaskId(focusTaskId);
    const timer = window.setTimeout(() => setFlashTaskId(null), 2500);
    return () => window.clearTimeout(timer);
  }, [focusTaskId, items]);

  // Activation refresh: fetch the stored items when the panel mounts with a
  // known id. The live view starts empty and lets this effect fill it once the
  // id is known; the history view is preloaded, so the same fetch reconciles
  // its already-loaded list and picks up an external MCP write without
  // reopening the meeting. Best-effort (the next activation or focus retries).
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
  // stored tasks).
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

  // Patch one row in place so the change shows at once; the command below
  // persists it and a failure resyncs from storage.
  const patch = useCallback((id: number, changes: Partial<ActionItem>) => {
    setItems((current) =>
      current
        ? current.map((item) => (item.id === id ? { ...item, ...changes } : item))
        : current,
    );
  }, []);

  const toggleDone = async (item: ActionItem) => {
    const done = item.status !== "done";
    setError(false);
    patch(item.id, { status: done ? "done" : "open" });
    const res = await commands.updateListenTaskStatus(item.id, done);
    if (res.status === "error") {
      setError(true);
      void reload();
    }
  };

  const startEdit = (item: ActionItem) => {
    setEditingId(item.id);
    setDraft(item.task);
  };

  const commitEdit = async (item: ActionItem) => {
    setEditingId(null);
    const text = draft.trim();
    if (text === "" || text === item.task) return;
    setError(false);
    patch(item.id, { task: text });
    const res = await commands.updateListenTaskText(item.id, text);
    if (res.status === "error") {
      setError(true);
      void reload();
    }
  };

  const assign = async (item: ActionItem, person: ContactEntry | null) => {
    setAssigningId(null);
    setError(false);
    patch(item.id, { assignee: person ? person.name : null });
    const res = await commands.updateListenTaskAssignee(
      item.id,
      person ? person.id : null,
    );
    if (res.status === "error") {
      setError(true);
      void reload();
    }
  };

  // Waiting for the live load, or loaded but empty: show the hint.
  if (items === null || items.length === 0) {
    return (
      <div className="flex flex-col items-center justify-center gap-3 py-16 text-center">
        <span className="flex h-12 w-12 items-center justify-center rounded-kw-full bg-kw-bg-card text-kw-text-secondary shadow-kw-sm">
          <ListChecks className="h-5 w-5" aria-hidden="true" />
        </span>
        <p className="max-w-xs text-sm text-kw-text-secondary">
          {t("listen.record.todoEmpty")}
        </p>
      </div>
    );
  }
  const assigningItem = items.find((item) => item.id === assigningId) ?? null;
  return (
    <KiwordCard className="p-4">
      <p className="text-xs font-medium text-kw-text-secondary">
        {t("listen.record.tabs.todoList")}
      </p>
      {error && (
        <p role="alert" className="mt-1 text-xs text-kw-error">
          {t("listen.record.todoSaveError")}
        </p>
      )}
      <ul className="mt-2 space-y-3">
        {items.map((item) => {
          const done = item.status === "done";
          return (
            <li
              key={item.id}
              ref={(el) => {
                if (el) rowRefs.current.set(item.id, el);
                else rowRefs.current.delete(item.id);
              }}
              className={cn(
                "group flex items-start gap-2 rounded-kw-md",
                flashTaskId === item.id &&
                  "-m-1.5 p-1.5 ring-2 ring-inset ring-kw-primary-500",
              )}
            >
              <button
                type="button"
                onClick={() => void toggleDone(item)}
                aria-pressed={done}
                aria-label={t("listen.record.todoToggleDone")}
                className="mt-0.5 shrink-0 rounded-kw-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-kw-primary-500"
              >
                {done ? (
                  <CheckCircle2 className="h-4 w-4 text-kw-success" />
                ) : (
                  <Circle className="h-4 w-4 text-kw-text-secondary" />
                )}
              </button>
              <div className="min-w-0 flex-1">
                {editingId === item.id ? (
                  <input
                    type="text"
                    value={draft}
                    autoFocus
                    aria-label={t("listen.record.todoEdit")}
                    onChange={(e) => setDraft(e.target.value)}
                    onBlur={() => void commitEdit(item)}
                    onKeyDown={(e: KeyboardEvent<HTMLInputElement>) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        void commitEdit(item);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        setEditingId(null);
                      }
                    }}
                    className={FIELD_CLASS}
                  />
                ) : (
                  <div className="flex items-start gap-2">
                    <span
                      className={
                        done
                          ? "min-w-0 flex-1 break-words text-sm text-kw-text-secondary line-through"
                          : "min-w-0 flex-1 break-words text-sm text-kw-text-primary"
                      }
                    >
                      {item.task}
                    </span>
                    <button
                      type="button"
                      onClick={() => startEdit(item)}
                      aria-label={t("listen.record.todoEdit")}
                      className="shrink-0 rounded-kw-sm p-0.5 text-kw-text-secondary opacity-0 transition-opacity hover:text-kw-primary-600 dark:hover:text-kw-primary-400 focus-visible:opacity-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-kw-primary-500 group-hover:opacity-100"
                    >
                      <Pencil className="h-3.5 w-3.5" />
                    </button>
                  </div>
                )}
                <button
                  type="button"
                  onClick={() => setAssigningId(item.id)}
                  className="mt-1 inline-flex items-center gap-1 rounded-kw-sm text-xs text-kw-text-secondary hover:text-kw-primary-600 dark:hover:text-kw-primary-400 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-kw-primary-500"
                >
                  <UserPlus className="h-3 w-3" />
                  {item.assignee ?? t("listen.record.todoAssign")}
                </button>
              </div>
            </li>
          );
        })}
      </ul>
      {assigningItem && (
        <TaskAssigneeDialog
          item={assigningItem}
          onPick={(person) => void assign(assigningItem, person)}
          onClose={() => setAssigningId(null)}
        />
      )}
    </KiwordCard>
  );
});

/**
 * Pick the person an action item is assigned to. Lists the whole directory and
 * filters as the user types; an assigned item also offers clearing it. The
 * chosen person's id is sent to the backend, which stores one assignee per row.
 */
function TaskAssigneeDialog({
  item,
  onPick,
  onClose,
}: {
  item: ActionItem;
  onPick: (person: ContactEntry | null) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const [people, setPeople] = useState<ContactEntry[]>([]);
  const [query, setQuery] = useState("");

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      const directory = await commands.listListenSpeakers();
      if (cancelled) return;
      setPeople(directory.status === "ok" ? directory.data : []);
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const typed = query.trim();
  const matches = people.filter((p) => matchesQuery(typed, p.name));

  return (
    <Modal
      isOpen
      label={t("listen.record.todoAssignTo")}
      onClose={onClose}
      className="w-full max-w-md"
    >
      <div className="p-6">
        <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
          {t("listen.record.todoAssignTo")}
        </h3>
        <p className="mt-2 text-sm text-kw-text-secondary">{item.task}</p>
        <input
          type="text"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder={t("listen.record.todoSearchPlaceholder")}
          autoFocus
          className={FIELD_CLASS}
        />
        {matches.length === 0 ? (
          <p className="mt-3 text-xs text-kw-text-secondary">
            {t("listen.record.todoNoPerson")}
          </p>
        ) : (
          <ul className="mt-2 flex max-h-64 flex-col gap-1 overflow-y-auto">
            {matches.map((person) => (
              <li key={person.id}>
                <KiwordButton
                  variant="ghost"
                  onClick={() => onPick(person)}
                  className="h-auto w-full justify-start rounded-kw-md px-3 py-2 text-sm font-normal text-kw-text-primary"
                >
                  {person.name}
                </KiwordButton>
              </li>
            ))}
          </ul>
        )}
        {item.assignee && (
          <KiwordButton
            variant="outline"
            onClick={() => onPick(null)}
            className="mt-2 h-auto w-full justify-start rounded-kw-md px-3 py-2 text-sm font-normal text-kw-text-primary"
          >
            {t("listen.record.todoUnassign")}
          </KiwordButton>
        )}
        <div className="mt-6 flex justify-end">
          <KiwordButton variant="outline" onClick={onClose}>
            {t("listen.speakers.cancel")}
          </KiwordButton>
        </div>
      </div>
    </Modal>
  );
}
