// Home agent command bar (openspec: add-listen-agent-command-bar).
//
// Queues user-chosen text — a typed command or a Skill invocation — into one
// existing Codex conversation, addressed by its full thread UUID. A Skill
// button sends its `$<id>` invocation, which Codex resolves against the skills
// it already has installed, rather than pasting the skill body (design D4). The
// same installed skills are searchable from the input with a leading "/", so a
// skill can be found and sent without leaving the keyboard (design D9). It
// is send-only: it reports whether the CLI accepted the message and never
// fetches or shows a reply, launches a session, or repeats a submission
// (design D5, D6, D8).

import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import { ChevronDown, Send } from "lucide-react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import type {
  CodexSession,
  CodexSessionList,
  SendCodexOutcome,
} from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { cn } from "@listen/ui/utils/cn";
import {
  useSkillCatalog,
  warmSkillCatalog,
} from "@listen/features/skills/skillCatalogStore";

/** The remembered target: the Codex home and the full thread UUID it belonged
 *  to. Restoring needs an exact match on both (design D6). */
type Target = { home: string | null; id: string };
const TARGET_KEY = "kiword.listen.agentBar.target";

/** How long the send outcome stays visible before it clears itself. */
const OUTCOME_VISIBLE_MS = 6000;

function readTarget(): Target | null {
  try {
    const raw = localStorage.getItem(TARGET_KEY);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<Target> | null;
    const homeOk = parsed?.home === null || typeof parsed?.home === "string";
    return typeof parsed?.id === "string" && homeOk
      ? { home: parsed.home ?? null, id: parsed.id }
      : null;
  } catch {
    return null;
  }
}

/** Local "MM-DD HH:mm" for an RFC 3339 timestamp, or `null` when the value is
 *  missing or unparsable. Time, not the title, is what tells same-titled
 *  sessions apart in the selector (design D6). */
function formatUpdated(value: string): string | null {
  const time = new Date(value);
  if (Number.isNaN(time.getTime())) return null;
  const pad = (part: number) => String(part).padStart(2, "0");
  return (
    `${pad(time.getMonth() + 1)}-${pad(time.getDate())} ` +
    `${pad(time.getHours())}:${pad(time.getMinutes())}`
  );
}

/** One Skill button. `key` is the skill id, which is also what the invocation
 *  is built from; `label` is what the button shows. */
type SkillButton = { key: string; label: string };

/** The outcome of the most recent submission, attributed to the target it was
 *  sent to — not to whatever row is selected now. */
type LastResult = { outcome: SendCodexOutcome; targetId: string };

export function AgentCommandBar({
  onOpenSkills,
}: {
  /** Opens the Skills plaza, where the user installs and manages skills. */
  onOpenSkills?: () => void;
}) {
  const { t } = useTranslation();
  const label = (key: string) => t("listen.agentBar." + key);
  const { snapshot } = useSkillCatalog();
  const [home, setHome] = useState<string | null>(null);
  const [sessions, setSessions] = useState<CodexSession[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [input, setInput] = useState("");
  const [pending, setPending] = useState(false);
  const [result, setResult] = useState<LastResult | null>(null);
  const [pickerOpen, setPickerOpen] = useState(false);
  // The slash search's highlight and whether Escape has dismissed it for the
  // current query (design D9).
  const [slashIndex, setSlashIndex] = useState(0);
  const [slashDismissed, setSlashDismissed] = useState(false);
  const slashListId = useId();
  // Guards against a second submission while one is in flight (design D8).
  const busy = useRef(false);
  // Wraps the trigger and its popup so an outside pointer closes the popup.
  const picker = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    void warmSkillCatalog();
  }, []);

  // Close the picker on an outside pointer or Escape. The bar keeps this small
  // listbox inline because the shared dropdown has no scrollable, two-line
  // variant (design D5).
  useEffect(() => {
    if (!pickerOpen) return;
    const onPointerDown = (event: MouseEvent) => {
      if (!picker.current?.contains(event.target as Node)) setPickerOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setPickerOpen(false);
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [pickerOpen]);

  // The outcome is a transient confirmation, not a status panel: clear it after
  // a few seconds so it never becomes permanent clutter (design D5).
  useEffect(() => {
    if (!result) return;
    const timer = setTimeout(() => setResult(null), OUTCOME_VISIBLE_MS);
    return () => clearTimeout(timer);
  }, [result]);

  // Load candidates once on mount and restore the remembered target only on an
  // exact home + id match. Nothing is sent here: mounting or changing the
  // target never queues a command (spec: send-only).
  useEffect(() => {
    let active = true;
    void invoke<CodexSessionList>("list_codex_sessions")
      .then((list) => {
        if (!active) return;
        setHome(list.home);
        setSessions(list.sessions);
        const remembered = readTarget();
        if (
          remembered &&
          remembered.home === list.home &&
          list.sessions.some((session) => session.id === remembered.id)
        ) {
          setSelectedId(remembered.id);
        }
      })
      .catch(() => {
        // An unreadable list is the empty state, not a failure to report.
        if (active) setSessions([]);
      });
    return () => {
      active = false;
    };
  }, []);

  const sessionsById = useMemo(() => {
    const map = new Map<string, CodexSession>();
    for (const session of sessions) map.set(session.id, session);
    return map;
  }, [sessions]);

  // A title can repeat or be truncated, so each candidate shows the title on
  // the first line and the updated time on a muted second line, keeping
  // same-titled sessions apart (design D6). A session without a title, or
  // without a parsable time, falls back to its short id, which always
  // distinguishes an option.
  const sessionTitle = useCallback((session: CodexSession) => {
    return session.name || session.id.slice(0, 8);
  }, []);
  const sessionTime = useCallback((session: CodexSession) => {
    return formatUpdated(session.updatedAt) ?? session.id.slice(0, 8);
  }, []);

  // Only skills Codex actually has installed are offered, so every invocation
  // resolves (design D4). `codexIntact` is the unified "installed and verified"
  // flag: for catalog skills it marks the installed record, and for the user's
  // own skills it marks the live link into Codex's skills folder.
  const skills = useMemo<SkillButton[]>(() => {
    const catalog: SkillButton[] = (snapshot?.cache?.catalog.skills ?? []).map(
      (skill) => ({ key: skill.id, label: skill.name }),
    );
    const custom: SkillButton[] = (snapshot?.customSkills ?? []).map(
      (skill) => ({ key: skill.id, label: `$${skill.id}` }),
    );
    return [...catalog, ...custom].filter(
      (entry) => !!snapshot?.registrations?.[entry.key]?.codexIntact,
    );
  }, [snapshot]);

  // A leading "/" turns the input into a search over the same installed skills
  // the buttons offer, so a picked skill always resolves (design D9). The
  // query matches either the id or the displayed name.
  const slashQuery = input.startsWith("/") ? input.slice(1).trim() : null;
  const slashMatches = useMemo<SkillButton[]>(() => {
    if (slashQuery === null) return [];
    const needle = slashQuery.toLowerCase();
    return skills.filter(
      (entry) =>
        entry.key.toLowerCase().includes(needle) ||
        entry.label.toLowerCase().includes(needle),
    );
  }, [skills, slashQuery]);
  const slashOpen = slashQuery !== null && !slashDismissed;
  // Keep the highlight inside the list as the query narrows it.
  const activeIndex = Math.min(slashIndex, Math.max(slashMatches.length - 1, 0));
  const highlight = slashOpen ? slashMatches[activeIndex] : undefined;

  function chooseTarget(id: string) {
    const next = id === "" ? null : id;
    setSelectedId(next);
    if (next === null) localStorage.removeItem(TARGET_KEY);
    else localStorage.setItem(TARGET_KEY, JSON.stringify({ home, id: next }));
  }

  function begin(): boolean {
    if (busy.current) return false;
    busy.current = true;
    setPending(true);
    setResult(null);
    return true;
  }

  function end() {
    busy.current = false;
    setPending(false);
  }

  async function queue(targetId: string, message: string) {
    try {
      const outcome = await invoke<SendCodexOutcome>("send_codex_command", {
        threadId: targetId,
        message,
      });
      setResult({ outcome, targetId });
      return outcome;
    } catch {
      // A thrown call is an ambiguous post-spawn result: never claim delivery.
      setResult({ outcome: { kind: "unknown" }, targetId });
      return null;
    }
  }

  function sendTyped() {
    if (busy.current || selectedId === null) return;
    const message = input.trim();
    if (message === "") return;
    const targetId = selectedId;
    begin();
    void (async () => {
      const outcome = await queue(targetId, message);
      // Only clear the draft the user actually sent; edits made while waiting
      // are preserved (design D8).
      if (outcome?.kind === "queued")
        setInput((current) => (current.trim() === message ? "" : current));
      end();
    })();
  }

  // A Skill button sends its invocation, not its body: Codex resolves `$<id>`
  // against the skills it already has installed (design D4).
  function sendSkill(entry: SkillButton) {
    if (busy.current || selectedId === null) return;
    const targetId = selectedId;
    begin();
    void (async () => {
      await queue(targetId, `$${entry.key}`);
      end();
    })();
  }

  // Picking a slash match drops the skill's invocation into the input instead
  // of sending at once, so the user can add their own words and press Send
  // (design D9). Writing a value that no longer starts with "/" closes the list.
  function chooseSkill(entry: SkillButton) {
    setInput(`$${entry.key} `);
  }

  // Arrow keys move the slash highlight; Enter fills the highlighted skill;
  // Escape dismisses the list so a "/" can be typed literally.
  function onInputKeyDown(event: ReactKeyboardEvent<HTMLInputElement>) {
    if (!slashOpen) return;
    if (event.key === "Escape") {
      setSlashDismissed(true);
      return;
    }
    if (slashMatches.length === 0) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setSlashIndex((current) => Math.min(current + 1, slashMatches.length - 1));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setSlashIndex((current) => Math.max(current - 1, 0));
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (highlight) chooseSkill(highlight);
    }
  }

  // Sending is disallowed while the input is a slash query: a "/" is a search
  // prefix, never a message, so the user picks a skill first (design D9).
  const canSend =
    !pending && selectedId !== null && !slashOpen && input.trim() !== "";
  const skillsBlocked = pending || selectedId === null;
  const selectedSession = selectedId ? sessionsById.get(selectedId) : undefined;

  function outcomeText({ outcome, targetId }: LastResult): string {
    const session = sessionsById.get(targetId);
    const target = session
      ? `${sessionTitle(session)} · ${sessionTime(session)}`
      : targetId.slice(0, 8);
    if (outcome.kind === "queued") return t("listen.agentBar.queued", { target });
    if (outcome.kind === "unknown")
      return t("listen.agentBar.unknown", { target });
    return t(`listen.agentBar.notQueued.${outcome.reason}`, { target });
  }

  return (
    <KiwordCard
      className="relative p-4"
      role="region"
      aria-label={label("title")}
    >
      {/* Top row: the installed-skill shortcuts, kept clear of the command
          line so a click never competes with typing (design D5). The plaza
          shortcut stays pinned to the row's end rather than wrapping along
          with the skill buttons. */}
      <div className="flex items-start gap-2">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <span className="text-sm text-kw-text-secondary">
            {label("skillsLabel")}
          </span>
          {skills.map((entry) => (
            <KiwordButton
              key={entry.key}
              variant="outline"
              size="sm"
              disabled={skillsBlocked}
              onClick={() => sendSkill(entry)}
            >
              {entry.label}
            </KiwordButton>
          ))}
          {skills.length === 0 && (
            <span className="text-sm text-kw-text-muted">
              {label("noSkills")}
            </span>
          )}
        </div>
        {/* A way out to the Skills plaza, so a user with nothing installed
            still knows where to install one. */}
        {onOpenSkills && (
          <KiwordButton
            variant="ghost"
            size="sm"
            className="shrink-0"
            onClick={onOpenSkills}
          >
            {label("allSkills")}
          </KiwordButton>
        )}
      </div>

      {/* Bottom row: the target session, the free-text command, and its send
          action share one line, so choosing where to send and writing what to
          send stay together. */}
      <div className="mt-3 flex items-center gap-2">
        <span className="shrink-0 text-sm text-kw-text-secondary">
          {label("targetLabel")}
        </span>
        {/* Inline listbox, not a native select: only a custom popup can show a
            title with a muted time line, truncate long titles, and scroll
            (design D5). It opens upward because the bar sits at the bottom. */}
        <div ref={picker} className="relative shrink-0">
          <KiwordButton
            variant="outline"
            size="sm"
            className="max-w-[16rem] gap-2"
            aria-haspopup="listbox"
            aria-expanded={pickerOpen}
            aria-label={label("targetLabel")}
            disabled={pending || sessions.length === 0}
            onClick={() => setPickerOpen((open) => !open)}
          >
            <span className="truncate">
              {selectedSession
                ? sessionTitle(selectedSession)
                : label("selectSession")}
            </span>
            <ChevronDown size={15} aria-hidden="true" className="shrink-0" />
          </KiwordButton>
          {pickerOpen && (
            <div
              role="listbox"
              aria-label={label("targetLabel")}
              className="absolute bottom-full left-0 z-20 mb-1 max-h-72 w-72 overflow-y-auto rounded-kw-xl border border-kw-border bg-kw-bg-card p-1.5 shadow-kw-lg"
            >
              {sessions.map((session) => (
                <button
                  key={session.id}
                  type="button"
                  role="option"
                  aria-selected={session.id === selectedId}
                  onClick={() => {
                    chooseTarget(session.id);
                    setPickerOpen(false);
                  }}
                  className={cn(
                    "flex w-full flex-col items-start rounded-kw-lg px-3 py-2 text-left transition-colors",
                    session.id === selectedId
                      ? "bg-kw-bg-hover"
                      : "hover:bg-kw-bg-hover",
                  )}
                >
                  <span className="w-full truncate text-sm text-kw-text-primary">
                    {sessionTitle(session)}
                  </span>
                  <span className="text-xs text-kw-text-muted">
                    {sessionTime(session)}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
        {sessions.length === 0 && (
          <p className="shrink-0 text-sm text-kw-text-muted" role="status">
            {label("noSessions")}
          </p>
        )}
        <div className="relative flex min-w-0 flex-1 items-center">
          <label className="flex min-w-0 flex-1 items-center">
            <span className="sr-only">{label("inputLabel")}</span>
            <input
              className="w-full rounded-kw-md border border-kw-border bg-kw-bg-input px-3 py-2 text-sm text-kw-text-primary"
              aria-label={label("inputLabel")}
              placeholder={label("inputPlaceholder")}
              role="combobox"
              aria-expanded={slashOpen}
              aria-controls={slashOpen ? slashListId : undefined}
              aria-autocomplete="list"
              aria-activedescendant={
                highlight ? `${slashListId}-${activeIndex}` : undefined
              }
              value={input}
              onChange={(event) => {
                setInput(event.target.value);
                setSlashDismissed(false);
                setSlashIndex(0);
              }}
              onKeyDown={onInputKeyDown}
            />
          </label>
          {/* The slash search opens upward, over the rows above, and lists the
              same installed skills the buttons offer (design D9). */}
          {slashOpen && (
            <div
              id={slashListId}
              role="listbox"
              aria-label={label("skillsLabel")}
              className="absolute bottom-full left-0 z-30 mb-1 max-h-72 w-full overflow-y-auto rounded-kw-xl border border-kw-border bg-kw-bg-card p-1.5 shadow-kw-lg"
            >
              {slashMatches.length === 0 && (
                <p className="px-3 py-2 text-sm text-kw-text-muted">
                  {label("noMatch")}
                </p>
              )}
              {slashMatches.map((entry, index) => (
                <button
                  key={entry.key}
                  id={`${slashListId}-${index}`}
                  type="button"
                  role="option"
                  aria-selected={index === activeIndex}
                  onMouseEnter={() => setSlashIndex(index)}
                  onClick={() => chooseSkill(entry)}
                  className={cn(
                    "w-full truncate rounded-kw-lg px-3 py-2 text-left text-sm text-kw-text-primary transition-colors",
                    index === activeIndex
                      ? "bg-kw-bg-hover"
                      : "hover:bg-kw-bg-hover",
                  )}
                >
                  {entry.label}
                </button>
              ))}
            </div>
          )}
        </div>
        <KiwordButton
          className="shrink-0"
          disabled={!canSend}
          onClick={sendTyped}
        >
          <Send size={15} aria-hidden="true" />
          {label(pending ? "sending" : "send")}
        </KiwordButton>
      </div>

      {!selectedId && (
        <p className="mt-3 text-sm text-kw-text-muted" role="status">
          {label("needTarget")}
        </p>
      )}
      {/* The outcome floats above the bar instead of taking a row inside it, so
          the bar keeps one height and the list keeps its reserved room. */}
      {result && (
        <p
          className="absolute inset-x-0 bottom-full mb-2 rounded-kw-lg border border-kw-border bg-kw-bg-card px-3 py-2 text-sm text-kw-text-secondary shadow-kw-lg"
          role="status"
        >
          {outcomeText(result)}
        </p>
      )}
    </KiwordCard>
  );
}
