// Home agent command bar (openspec: add-listen-claude-command-bar, extending
// add-listen-agent-command-bar).
//
// Queues user-chosen text — a typed command or a Skill invocation — into one
// existing agent conversation, addressed by the session id the agent itself
// keeps on this PC. The same bar switches between the agents this PC installs
// skills for — Codex and Claude Code, plus WorkBuddy (design D1, D12) — and
// each keeps its own sessions, installed skills, invocation syntax, search
// prefix and remembered target (design D6, D7): a Skill button sends the
// agent's own invocation (`$<id>` for Codex, `/<id>` for Claude Code and
// WorkBuddy) rather than pasting the skill body, and the leading search prefix
// (`/` for Codex, `@` for the others) searches the skills that agent can
// resolve. It is send-only: it reports whether the CLI accepted the message and
// never fetches or shows a reply, launches a session, or repeats a submission
// (design D5). WorkBuddy installs skills but has no session or send backend, so
// it is copy-only: it shows its installed skills and every action copies the
// command (design D12). When the bar cannot deliver — an agent whose CLI is not
// installed, no target session, or a send the CLI rejected or left unknown —
// the send action copies the command instead and tells the user to paste it
// into the agent themselves (design D9, D11). The target list is grouped by the
// session's project, headed by the project name, so a long list stays scannable
// (design D10).

import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import { ChevronDown, ChevronUp, Copy, Send } from "lucide-react";
import { useTranslation } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";
import type {
  ClaudeSessionList,
  CodexSessionList,
  SendClaudeOutcome,
  SendCodexOutcome,
} from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { cn } from "@listen/ui/utils/cn";
import {
  useSkillCatalog,
  warmSkillCatalog,
} from "@listen/features/skills/skillCatalogStore";

/** The agents the bar offers. Codex is the default (design D1). Every entry is
 *  also a target the skill install supports, so the bar never offers an agent
 *  that has nowhere to install skills (design D12). */
type Agent = "codex" | "claudeCode" | "workbuddy";
const AGENTS: Agent[] = ["codex", "claudeCode", "workbuddy"];
/** Which agents the bar can address: they expose a session list and a send
 *  command. WorkBuddy installs skills but has no session or send backend, so it
 *  is copy-only (design D12). */
const ADDRESSABLE: Record<Agent, boolean> = {
  codex: true,
  claudeCode: true,
  workbuddy: false,
};

/** One candidate target: both agents expose the same shape (design D1, D2).
 *  `project` is the last segment of the session's working directory, used to
 *  group the list (design D10). */
type Session = {
  id: string;
  name: string;
  updatedAt: string;
  project: string;
};

/** The remembered target: the agent home and the full session id it belonged
 *  to. Restoring needs an exact match on both (design D7). */
type Target = { home: string | null; id: string };
const TARGET_KEY: Record<Agent, string> = {
  codex: "kiword.listen.agentBar.target.codex",
  claudeCode: "kiword.listen.agentBar.target.claudeCode",
  workbuddy: "kiword.listen.agentBar.target.workbuddy",
};

/** How long the send outcome stays visible before it clears itself. */
const OUTCOME_VISIBLE_MS = 6000;

/** The i18n key for each agent's display name. */
const AGENT_TEXT: Record<Agent, string> = {
  codex: "agentCodex",
  claudeCode: "agentClaudeCode",
  workbuddy: "agentWorkbuddy",
};

/** Each agent searches and invokes skills with its own syntax, so a picked
 *  skill always resolves (design D6). */
const AGENT_SYNTAX: Record<
  Agent,
  { search: string; invoke: (id: string) => string }
> = {
  codex: { search: "/", invoke: (id) => `$${id}` },
  claudeCode: { search: "@", invoke: (id) => `/${id}` },
  workbuddy: { search: "@", invoke: (id) => `/${id}` },
};

/** The unified "installed and verified" marker, per agent, for the skills the
 *  bar may offer (design D4, D6, D12). */
const AGENT_INTACT: Record<
  Agent,
  "codexIntact" | "claudeCodeIntact" | "workbuddyIntact"
> = {
  codex: "codexIntact",
  claudeCode: "claudeCodeIntact",
  workbuddy: "workbuddyIntact",
};

function readTarget(agent: Agent): Target | null {
  try {
    const raw = localStorage.getItem(TARGET_KEY[agent]);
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

/** Replaces one agent's entry in a per-agent record, keeping the others. */
function withAgent<T>(
  current: Record<Agent, T>,
  agent: Agent,
  value: T,
): Record<Agent, T> {
  return { ...current, [agent]: value };
}

/** Writes `text` to the system clipboard and resolves to whether it landed. The
 *  WebView clipboard is the app's existing copy path (see CopyContextMenu), so
 *  the bar reuses it rather than adding a backend command. */
async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}

/** One Skill button. `key` is the skill id, which is also what the invocation
 *  is built from; `label` is what the button shows. */
type SkillButton = { key: string; label: string };

/** What the bar most recently reported. An outcome is attributed to the target
 *  it was sent to — not to whatever row is selected now — and records whether
 *  the command was copied as a fallback; the other two are the copy fallback
 *  itself, used when the bar has nothing to deliver to (design D11). */
type LastResult =
  | {
      kind: "outcome";
      outcome: SendCodexOutcome | SendClaudeOutcome;
      targetId: string;
      copy: "none" | "copied" | "failed";
    }
  | { kind: "copied" }
  | { kind: "copyFailed" };

export function AgentCommandBar({
  collapsed = false,
  onToggleCollapsed,
  onOpenSkills,
}: {
  /** Whether the bar is collapsed to a pill. The shell owns this so it can
   *  also reclaim the bar's room in the content below. */
  collapsed?: boolean;
  /** Toggles the collapsed state. Without it the bar stays expanded and shows
   *  no collapse control. */
  onToggleCollapsed?: () => void;
  /** Opens the Skills plaza, where the user installs and manages skills. */
  onOpenSkills?: () => void;
}) {
  const { t } = useTranslation();
  const label = (key: string) => t("listen.agentBar." + key);
  const { snapshot } = useSkillCatalog();
  const [agent, setAgent] = useState<Agent>("codex");
  const [homes, setHomes] = useState<Record<Agent, string | null>>({
    codex: null,
    claudeCode: null,
    workbuddy: null,
  });
  // Whether each agent's CLI is installed. Assumed installed until the load
  // says otherwise, so the bar is never wrongly blocked while loading (design
  // D9). WorkBuddy is a plain skill directory, so it is always "installed"
  // (design D12).
  const [installed, setInstalled] = useState<Record<Agent, boolean>>({
    codex: true,
    claudeCode: true,
    workbuddy: true,
  });
  const [sessions, setSessions] = useState<Record<Agent, Session[]>>({
    codex: [],
    claudeCode: [],
    workbuddy: [],
  });
  const [selected, setSelected] = useState<Record<Agent, string | null>>({
    codex: null,
    claudeCode: null,
    workbuddy: null,
  });
  const [input, setInput] = useState("");
  const [pending, setPending] = useState(false);
  const [result, setResult] = useState<LastResult | null>(null);
  const [pickerOpen, setPickerOpen] = useState(false);
  // The agent picker is a dropdown, not a row of buttons: another agent is a
  // new entry, not a new control (design D1).
  const [agentPickerOpen, setAgentPickerOpen] = useState(false);
  // The skill search's highlight and whether Escape has dismissed it for the
  // current query (design D9).
  const [searchIndex, setSearchIndex] = useState(0);
  const [searchDismissed, setSearchDismissed] = useState(false);
  const searchListId = useId();
  // Guards against a second submission while one is in flight (design D8).
  const busy = useRef(false);
  // Wraps the trigger and its popup so an outside pointer closes the popup.
  const picker = useRef<HTMLDivElement | null>(null);
  // Same, for the agent dropdown.
  const agentPicker = useRef<HTMLDivElement | null>(null);

  const agentName = label(AGENT_TEXT[agent]);
  // WorkBuddy has no session store, so it has no candidates and no target: the
  // bar can never address it and every send action copies instead (design D12).
  const candidates = sessions[agent];
  const selectedId = selected[agent];
  // An agent whose CLI is not installed cannot deliver: the bar says so and the
  // send action copies instead (design D9).
  const agentInstalled = installed[agent];
  // Each agent searches and invokes with its own syntax, so a picked skill
  // resolves for it (design D6).
  const syntax = AGENT_SYNTAX[agent];
  const searchPrefix = syntax.search;
  const invokeSkill = syntax.invoke;

  useEffect(() => {
    void warmSkillCatalog();
  }, []);

  // Close either popup on an outside pointer or Escape. Both the agent
  // dropdown and the target picker stay inline and share this listener; the
  // shared dropdown component is a menu, not a selected-value selector (design
  // D1, D5).
  useEffect(() => {
    if (!pickerOpen && !agentPickerOpen) return;
    const onPointerDown = (event: MouseEvent) => {
      const target = event.target as Node;
      if (!picker.current?.contains(target)) setPickerOpen(false);
      if (!agentPicker.current?.contains(target)) setAgentPickerOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setPickerOpen(false);
        setAgentPickerOpen(false);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [pickerOpen, agentPickerOpen]);

  // The outcome is a transient confirmation, not a status panel: clear it after
  // a few seconds so it never becomes permanent clutter (design D5).
  useEffect(() => {
    if (!result) return;
    const timer = setTimeout(() => setResult(null), OUTCOME_VISIBLE_MS);
    return () => clearTimeout(timer);
  }, [result]);

  // Load the addressable agents' candidates once on mount (WorkBuddy has no
  // session backend), then restore each agent's remembered target only on an
  // exact home + id match. Nothing is sent here: mounting or changing the
  // target never queues a command (spec: send-only).
  useEffect(() => {
    let active = true;
    void Promise.all([
      invoke<CodexSessionList>("list_codex_sessions"),
      invoke<ClaudeSessionList>("list_claude_sessions"),
    ])
      .then(([codex, claude]) => {
        if (!active) return;
        setHomes({ codex: codex.home, claudeCode: claude.home, workbuddy: null });
        setSessions({
          codex: codex.sessions,
          claudeCode: claude.sessions,
          workbuddy: [],
        });
        setInstalled({
          codex: codex.cliInstalled,
          claudeCode: claude.cliInstalled,
          workbuddy: true,
        });
        const loaded: Record<Agent, { home: string | null; sessions: Session[] }> =
          {
            codex: { home: codex.home, sessions: codex.sessions },
            claudeCode: { home: claude.home, sessions: claude.sessions },
            workbuddy: { home: null, sessions: [] },
          };
        const restored: Record<Agent, string | null> = {
          codex: null,
          claudeCode: null,
          workbuddy: null,
        };
        for (const option of AGENTS) {
          const remembered = readTarget(option);
          const list = loaded[option];
          if (
            remembered &&
            remembered.home === list.home &&
            list.sessions.some((session) => session.id === remembered.id)
          ) {
            restored[option] = remembered.id;
          }
        }
        if (restored.codex !== null || restored.claudeCode !== null)
          setSelected((current) => ({
            codex: restored.codex ?? current.codex,
            claudeCode: restored.claudeCode ?? current.claudeCode,
            workbuddy: current.workbuddy,
          }));
      })
      .catch(() => {
        // An unreadable list is the empty state, not a failure to report.
        if (active) setSessions({ codex: [], claudeCode: [], workbuddy: [] });
      });
    return () => {
      active = false;
    };
  }, []);

  const sessionsById = useMemo(() => {
    const map = new Map<string, Session>();
    for (const session of candidates) map.set(session.id, session);
    return map;
  }, [candidates]);

  // The target list reads as one section per project, headed by the project
  // name, so a long list stays scannable (design D10). Candidates arrive
  // newest-first, so a project's first appearance is its most recent session:
  // sections keep that order and sessions keep theirs inside a section. A
  // session whose project is unknown forms a headless section of its own.
  const projectGroups = useMemo(() => {
    const groups: { project: string; sessions: Session[] }[] = [];
    const at = new Map<string, number>();
    for (const session of candidates) {
      let index = at.get(session.project);
      if (index === undefined) {
        index = groups.length;
        at.set(session.project, index);
        groups.push({ project: session.project, sessions: [] });
      }
      groups[index].sessions.push(session);
    }
    return groups;
  }, [candidates]);

  // A title can repeat or be truncated, so each candidate shows the title on
  // the first line and the updated time on a muted second line, keeping
  // same-titled sessions apart (design D6). A session without a title, or
  // without a parsable time, falls back to its short id, which always
  // distinguishes an option.
  const sessionTitle = useCallback((session: Session) => {
    return session.name || session.id.slice(0, 8);
  }, []);
  const sessionTime = useCallback((session: Session) => {
    return formatUpdated(session.updatedAt) ?? session.id.slice(0, 8);
  }, []);

  // Only skills this agent actually has installed are offered, so every
  // invocation resolves (design D4, D6, D12). The intact flag is the unified
  // "installed and verified" marker for the selected agent.
  const skills = useMemo<SkillButton[]>(() => {
    const intact = AGENT_INTACT[agent];
    const invoke = AGENT_SYNTAX[agent].invoke;
    const catalog: SkillButton[] = (snapshot?.cache?.catalog.skills ?? []).map(
      (skill) => ({ key: skill.id, label: skill.name }),
    );
    const custom: SkillButton[] = (snapshot?.customSkills ?? []).map(
      (skill) => ({ key: skill.id, label: invoke(skill.id) }),
    );
    return [...catalog, ...custom].filter(
      (entry) => !!snapshot?.registrations?.[entry.key]?.[intact],
    );
  }, [snapshot, agent]);

  // A leading search prefix turns the input into a search over the same
  // installed skills the buttons offer, so a picked skill always resolves
  // (design D6, D9). The query matches either the id or the displayed name.
  const searchQuery = input.startsWith(searchPrefix)
    ? input.slice(searchPrefix.length).trim()
    : null;
  const searchMatches = useMemo<SkillButton[]>(() => {
    if (searchQuery === null) return [];
    const needle = searchQuery.toLowerCase();
    return skills.filter(
      (entry) =>
        entry.key.toLowerCase().includes(needle) ||
        entry.label.toLowerCase().includes(needle),
    );
  }, [skills, searchQuery]);
  const searchOpen = searchQuery !== null && !searchDismissed;
  // Keep the highlight inside the list as the query narrows it.
  const activeIndex = Math.min(
    searchIndex,
    Math.max(searchMatches.length - 1, 0),
  );
  const highlight = searchOpen ? searchMatches[activeIndex] : undefined;

  function chooseTarget(id: string) {
    const next = id === "" ? null : id;
    setSelected((current) => withAgent(current, agent, next));
    if (next === null) localStorage.removeItem(TARGET_KEY[agent]);
    else
      localStorage.setItem(
        TARGET_KEY[agent],
        JSON.stringify({ home: homes[agent], id: next }),
      );
  }

  // Switching agents clears the draft, highlight and outcome, because each agent
  // has its own targets and syntax: showing one agent's state against another's
  // sessions would be misleading (design D7).
  function switchAgent(next: Agent) {
    if (next === agent || busy.current) return;
    setAgent(next);
    setInput("");
    setResult(null);
    setPickerOpen(false);
    setAgentPickerOpen(false);
    setSearchIndex(0);
    setSearchDismissed(false);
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

  /** Asks the target agent to queue one message. A thrown call is an ambiguous
   *  post-spawn result, so it is reported as unknown and never claimed as
   *  delivered (design D5, D8). */
  async function queue(
    targetId: string,
    message: string,
  ): Promise<SendCodexOutcome | SendClaudeOutcome> {
    try {
      return agent === "codex"
        ? await invoke<SendCodexOutcome>("send_codex_command", {
            threadId: targetId,
            message,
          })
        : await invoke<SendClaudeOutcome>("send_claude_command", {
            sessionId: targetId,
            message,
          });
    } catch {
      return { kind: "unknown" };
    }
  }

  /** Delivers one message and records the outcome. When the CLI does not take
   *  it, the command is copied so the user can paste it in by hand — the same
   *  fallback the bar uses when it has no target at all (design D11). */
  async function deliver(
    targetId: string,
    message: string,
    clearDraft: boolean,
  ) {
    const outcome = await queue(targetId, message);
    if (outcome.kind === "queued") {
      // Only clear the draft the user actually sent; edits made while waiting
      // are preserved (design D8).
      if (clearDraft)
        setInput((current) => (current.trim() === message ? "" : current));
      setResult({ kind: "outcome", outcome, targetId, copy: "none" });
      return;
    }
    setResult({
      kind: "outcome",
      outcome,
      targetId,
      copy: (await copyText(message)) ? "copied" : "failed",
    });
  }

  function sendTyped() {
    if (busy.current || selectedId === null || !canDeliver) return;
    const message = input.trim();
    if (message === "") return;
    const targetId = selectedId;
    begin();
    void (async () => {
      await deliver(targetId, message, true);
      end();
    })();
  }

  // A Skill button sends its invocation, not its body: the agent resolves it
  // against the skills it already has installed (design D4). WorkBuddy has no
  // send backend, so its button copies the invocation instead (design D12).
  function sendSkill(entry: SkillButton) {
    const message = invokeSkill(entry.key);
    if (busy.current) return;
    if (!ADDRESSABLE[agent]) {
      void copyCommand(message);
      return;
    }
    if (selectedId === null || !canDeliver) return;
    const targetId = selectedId;
    begin();
    void (async () => {
      await deliver(targetId, message, false);
      end();
    })();
  }

  /** The send action's one entry point, shared by the button and Enter: deliver
   *  when the bar can, otherwise copy the command for a manual paste (design
   *  D11). */
  function submit() {
    if (canSend) {
      sendTyped();
      return;
    }
    if (canCopy) void copyCommand(input.trim());
  }

  /** Copies one command to the clipboard and reports the copy, used whenever
   *  the bar has nothing to deliver to (design D11, D12). */
  async function copyCommand(message: string) {
    if (message === "" || busy.current) return;
    setResult(
      (await copyText(message)) ? { kind: "copied" } : { kind: "copyFailed" },
    );
  }

  // Picking a search match drops the skill's invocation into the input instead
  // of sending at once, so the user can add their own words and press Send
  // (design D9). Writing a value that no longer starts with the prefix closes
  // the list.
  function chooseSkill(entry: SkillButton) {
    setInput(`${invokeSkill(entry.key)} `);
  }

  // Arrow keys move the search highlight; Enter fills the highlighted skill;
  // Escape dismisses the list so the prefix can be typed literally. With no
  // search open, Enter submits: it sends, or copies when the bar cannot send
  // (design D11).
  function onInputKeyDown(event: ReactKeyboardEvent<HTMLInputElement>) {
    if (!searchOpen) {
      if (event.key === "Enter") {
        event.preventDefault();
        submit();
      }
      return;
    }
    if (event.key === "Escape") {
      setSearchDismissed(true);
      return;
    }
    if (searchMatches.length === 0) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setSearchIndex((current) =>
        Math.min(current + 1, searchMatches.length - 1),
      );
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setSearchIndex((current) => Math.max(current - 1, 0));
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (highlight) chooseSkill(highlight);
    }
  }

  // The bar can deliver only with an installed agent and a target; a missing
  // CLI and an empty target both fall back to copy (design D9, D11). WorkBuddy
  // is never addressable, so it always copies (design D12). Sending is
  // disallowed while the input is a skill search: the prefix is a search, never
  // a message, so the user picks a skill first (design D9).
  const hasText = input.trim() !== "";
  const canDeliver = agentInstalled && selectedId !== null;
  const canSend = !pending && canDeliver && !searchOpen && hasText;
  const canCopy = !pending && !canSend && !searchOpen && hasText;
  // When the bar cannot send, the same action copies instead.
  const copyMode = !canSend && canCopy;
  // A missing CLI blocks the skill buttons; an addressable agent also needs a
  // target to send to, but a copy-only agent (WorkBuddy) needs none (design
  // D12).
  const skillsBlocked =
    pending || !agentInstalled || (ADDRESSABLE[agent] && selectedId === null);
  const selectedSession = selectedId ? sessionsById.get(selectedId) : undefined;

  /** The one line the bar reports for its last action: a delivery outcome, the
   *  copy fallback, or an outcome followed by the copy that went with it. */
  function resultText(result: LastResult): string {
    if (result.kind === "copied")
      return t("listen.agentBar.copied", { agent: agentName });
    if (result.kind === "copyFailed")
      return t("listen.agentBar.copyFailed", { agent: agentName });
    const { outcome, targetId } = result;
    const session = sessionsById.get(targetId);
    const target = session
      ? `${sessionTitle(session)} · ${sessionTime(session)}`
      : targetId.slice(0, 8);
    let text: string;
    if (outcome.kind === "queued")
      text = t("listen.agentBar.queued", { target, agent: agentName });
    else if (outcome.kind === "unknown")
      text = t("listen.agentBar.unknown", { target, agent: agentName });
    else
      text = t(`listen.agentBar.notQueued.${outcome.reason}`, {
        target,
        agent: agentName,
      });
    if (result.copy === "copied")
      return `${text} ${t("listen.agentBar.copied", { agent: agentName })}`;
    if (result.copy === "failed")
      return `${text} ${t("listen.agentBar.copyFailed", { agent: agentName })}`;
    return text;
  }

  // Collapsed, the bar shrinks to a pill at the corner so the content below
  // gets its full height back; the pill reopens it (the shell owns the state).
  if (collapsed) {
    return (
      <KiwordButton
        variant="default"
        className="gap-2 shadow-kw-lg"
        aria-label={label("expand")}
        title={label("expand")}
        onClick={onToggleCollapsed}
      >
        {label("title")}
        <ChevronUp size={15} aria-hidden="true" />
      </KiwordButton>
    );
  }

  return (
    <KiwordCard
      className="relative p-4"
      role="region"
      aria-label={label("title")}
    >
      {/* Top row: the agent switch, then the installed-skill shortcuts, kept
          clear of the command line so a click never competes with typing
          (design D5). The plaza shortcut stays pinned to the row's end rather
          than wrapping along with the skill buttons. */}
      <div className="flex items-start gap-2">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          {/* Agent picker: a dropdown, so adding an agent adds an entry here
              rather than another button on the row (design D1). Opens upward
              because the bar sits at the bottom. */}
          <div ref={agentPicker} className="relative shrink-0">
            <KiwordButton
              variant="outline"
              size="sm"
              className="gap-2"
              aria-haspopup="listbox"
              aria-expanded={agentPickerOpen}
              aria-label={label("agentLabel")}
              disabled={pending}
              onClick={() => setAgentPickerOpen((open) => !open)}
            >
              <span>{agentName}</span>
              <ChevronDown size={15} aria-hidden="true" className="shrink-0" />
            </KiwordButton>
            {agentPickerOpen && (
              <div
                role="listbox"
                aria-label={label("agentLabel")}
                className="absolute bottom-full left-0 z-20 mb-1 w-44 overflow-y-auto rounded-kw-xl border border-kw-border bg-kw-bg-card p-1.5 shadow-kw-lg"
              >
                {AGENTS.map((option) => (
                  <button
                    key={option}
                    type="button"
                    role="option"
                    aria-selected={option === agent}
                    onClick={() => {
                      switchAgent(option);
                      setAgentPickerOpen(false);
                    }}
                    className={cn(
                      "w-full truncate rounded-kw-lg px-3 py-2 text-left text-sm text-kw-text-primary transition-colors",
                      option === agent
                        ? "bg-kw-bg-hover"
                        : "hover:bg-kw-bg-hover",
                    )}
                  >
                    {label(AGENT_TEXT[option])}
                  </button>
                ))}
              </div>
            )}
          </div>
          {/* Every agent installs skills, so the shortcuts row is shown for all
              of them — including the copy-only WorkBuddy (design D12). */}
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
          {skills.length === 0 && agentInstalled && (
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
        {/* Collapses the bar to the corner pill, giving the list its full
            height back. Only shown when the shell can toggle the state. */}
        {onToggleCollapsed && (
          <KiwordButton
            variant="ghost"
            size="icon"
            className="shrink-0"
            aria-label={label("collapse")}
            title={label("collapse")}
            onClick={onToggleCollapsed}
          >
            <ChevronDown size={16} aria-hidden="true" />
          </KiwordButton>
        )}
      </div>

      {/* Bottom row: the target session, the free-text command, and its send
          action share one line, so choosing where to send and writing what to
          send stay together. */}
      <div className="mt-3 flex items-center gap-2">
        {/* WorkBuddy has no session store, so the target row is only for the
            agents the bar can address (design D12). */}
        {ADDRESSABLE[agent] && (
          <>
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
            disabled={pending || candidates.length === 0 || !agentInstalled}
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
              {projectGroups.map((group) => (
                <div
                  key={group.project}
                  role="group"
                  aria-label={group.project || undefined}
                >
                  {group.project !== "" && (
                    <p
                      aria-hidden="true"
                      className="px-3 pt-2 pb-1 text-xs font-medium text-kw-text-muted"
                    >
                      {group.project}
                    </p>
                  )}
                  {group.sessions.map((session) => (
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
              ))}
            </div>
          )}
        </div>
        {candidates.length === 0 && agentInstalled && (
          <p className="shrink-0 text-sm text-kw-text-muted" role="status">
            {t("listen.agentBar.noSessions", { agent: agentName })}
          </p>
        )}
          </>
        )}
        <div className="relative flex min-w-0 flex-1 items-center">
          <label className="flex min-w-0 flex-1 items-center">
            <span className="sr-only">{label("inputLabel")}</span>
            <input
              className="w-full rounded-kw-md border border-kw-border bg-kw-bg-input px-3 py-2 text-sm text-kw-text-primary"
              aria-label={label("inputLabel")}
              placeholder={label("inputPlaceholder")}
              role="combobox"
              aria-expanded={searchOpen}
              aria-controls={searchOpen ? searchListId : undefined}
              aria-autocomplete="list"
              aria-activedescendant={
                highlight ? `${searchListId}-${activeIndex}` : undefined
              }
              value={input}
              onChange={(event) => {
                setInput(event.target.value);
                setSearchDismissed(false);
                setSearchIndex(0);
              }}
              onKeyDown={onInputKeyDown}
            />
          </label>
          {/* The skill search opens upward, over the rows above, and lists the
              same installed skills the buttons offer (design D9). */}
          {searchOpen && (
            <div
              id={searchListId}
              role="listbox"
              aria-label={label("skillsLabel")}
              className="absolute bottom-full left-0 z-30 mb-1 max-h-72 w-full overflow-y-auto rounded-kw-xl border border-kw-border bg-kw-bg-card p-1.5 shadow-kw-lg"
            >
              {searchMatches.length === 0 && (
                <p className="px-3 py-2 text-sm text-kw-text-muted">
                  {label("noMatch")}
                </p>
              )}
              {searchMatches.map((entry, index) => (
                <button
                  key={entry.key}
                  id={`${searchListId}-${index}`}
                  type="button"
                  role="option"
                  aria-selected={index === activeIndex}
                  onMouseEnter={() => setSearchIndex(index)}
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
        {/* One action: send when it can deliver, otherwise copy the command so
            it can be pasted in by hand (design D11). */}
        <KiwordButton
          className="shrink-0 gap-2"
          disabled={!canSend && !canCopy}
          onClick={submit}
        >
          {copyMode ? (
            <Copy size={15} aria-hidden="true" />
          ) : (
            <Send size={15} aria-hidden="true" />
          )}
          {label(pending ? "sending" : copyMode ? "copy" : "send")}
        </KiwordButton>
      </div>

      {/* WorkBuddy installs skills but has no send backend, so the bar says
          every action copies (design D12). */}
      {!ADDRESSABLE[agent] && (
        <p className="mt-3 text-sm text-kw-text-muted" role="status">
          {t("listen.agentBar.copyOnlyHint", { agent: agentName })}
        </p>
      )}
      {!agentInstalled && (
        <p className="mt-3 text-sm text-kw-text-muted" role="status">
          {t("listen.agentBar.notInstalled", { agent: agentName })}
        </p>
      )}
      {ADDRESSABLE[agent] && agentInstalled && !selectedId && (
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
          {resultText(result)}
        </p>
      )}
    </KiwordCard>
  );
}
