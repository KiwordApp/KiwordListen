// AgentCommandBar component tests (openspec: add-listen-claude-command-bar,
// extending add-listen-agent-command-bar).
//
// Covers tasks 4.1–4.5: the rendered parts, sending a Skill invocation in one
// click, the skill search, offering only installed skills, the Skills-plaza
// shortcut, the disabled and empty states, restoring only an exact home/id
// target, and the queued / not-queued / unknown outcomes with a single
// submission and no automatic retry. Also covers the agent dropdown (design
// D1): each agent's own sessions, installed skills, search prefix, invocation
// syntax and remembered target (design D1, D6, D7), the block on an agent
// whose CLI is not installed (design D9), and the project grouping of the
// target list (design D10). Finally covers the copy fallback (design D11):
// Enter submits, and whenever the bar cannot deliver — a missing CLI, no
// target, or a send the CLI rejected or left unknown — the same action copies
// the command and tells the user to paste it in. WorkBuddy, which installs
// skills but has no send backend, is covered as copy-only (design D12).
// Follows the repo's happy-dom + mockIPC component-test pattern (see
// SkillLibrary.test.tsx).

import { expect, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { Simulate } from "react-dom/test-utils";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import en from "../../../../handy_core/src/i18n/locales/en/translation.json";
import { readSkillSnapshot } from "@listen/features/skills/skillCatalogStore";
import { AgentCommandBar } from "./AgentCommandBar";

const bar = en.listen.agentBar;
const HOME = "/home/user/.codex";
const CLAUDE_HOME = "/home/user/.claude";
const TARGET_KEY = "kiword.listen.agentBar.target.codex";
const CLAUDE_TARGET_KEY = "kiword.listen.agentBar.target.claudeCode";

type Session = {
  id: string;
  name: string;
  updatedAt: string;
  project: string;
};

const SESSIONS: Session[] = [
  {
    id: "aaaa1111-1111-1111-1111-111111111111",
    name: "Weekly sync",
    updatedAt: "2026-12-22T07:04:00Z",
    project: "Myproject",
  },
  {
    id: "bbbb2222-2222-2222-2222-222222222222",
    name: "Weekly sync",
    updatedAt: "2026-12-21T02:15:00Z",
    project: "Myproject",
  },
  {
    id: "cccc3333-3333-3333-3333-333333333333",
    name: "",
    updatedAt: "not-a-timestamp",
    project: "Myproject",
  },
];

/** Claude Code session ids are transcript file names, not UUIDs (design D2). */
const CLAUDE_SESSIONS: Session[] = [
  {
    id: "8f3a1c2d-9e4b-4a7c-8d1e-2f3a4b5c6d7e",
    name: "Claude notes",
    updatedAt: "2026-12-22T07:04:00Z",
    project: "Myproject",
  },
];

/** Mirrors the component's local "MM-DD HH:mm" formatter (design D6). */
function formatUpdated(value: string): string | null {
  const time = new Date(value);
  if (Number.isNaN(time.getTime())) return null;
  const pad = (part: number) => String(part).padStart(2, "0");
  return `${pad(time.getMonth() + 1)}-${pad(time.getDate())} ${pad(time.getHours())}:${pad(time.getMinutes())}`;
}

/** Mirrors the component's status-message target: title and time joined by a
 *  middot, each falling back to the short id (design D6). */
function describe(session: Session): string {
  const title = session.name || session.id.slice(0, 8);
  const time = formatUpdated(session.updatedAt) ?? session.id.slice(0, 8);
  return `${title} · ${time}`;
}

/** Mirrors i18next `{{target}}` interpolation for a single placeholder. */
function withTarget(template: string, target: string): string {
  return template.replace("{{target}}", target);
}

/** Mirrors i18next `{{agent}}` interpolation for a single placeholder. */
function withAgentText(template: string, agent: string): string {
  return template.replace("{{agent}}", agent);
}

function makeSnapshot(
  options: {
    skills?: { id: string; name: string }[];
    registered?: string[];
    claudeRegistered?: string[];
    workbuddyRegistered?: string[];
    custom?: { id: string; body: string }[];
  } = {},
) {
  return {
    cache: {
      checked: Math.floor(Date.now() / 1000),
      release: 1,
      etag: null,
      catalog: {
        schemaVersion: 1,
        categories: ["meeting"],
        skills: (options.skills ?? []).map((skill) => ({
          ...skill,
          description: "",
          version: "1.0.0",
          category: "meeting",
          group: "after",
          agents: ["codex"],
          mcp: [] as string[],
          url: "",
          sha256: skill.id,
        })),
      },
    },
    records: { codex: {}, claude_exports: {} },
    clients: {
      codex_cli: true,
      codex_desktop: false,
      claude_desktop: false,
      claude_code: false,
      workbuddy: false,
    },
    registrations: Object.fromEntries(
      Array.from(
        new Set([
          ...(options.registered ?? []),
          ...(options.claudeRegistered ?? []),
          ...(options.workbuddyRegistered ?? []),
        ]),
      ).map((id) => [
        id,
        {
          codexIntact: (options.registered ?? []).includes(id),
          claudeCodeIntact: (options.claudeRegistered ?? []).includes(id),
          workbuddyIntact: (options.workbuddyRegistered ?? []).includes(id),
        },
      ]),
    ),
    customSkills: (options.custom ?? []).map((skill) => ({
      id: skill.id,
      description: "",
      body: skill.body,
    })),
    customDir: "/home/user/kiword/listen/skills",
    mcp: {},
    intact: [] as string[],
    updates: [],
    newZips: [],
  };
}

type Snapshot = ReturnType<typeof makeSnapshot>;
type Ipc = (cmd: string, args: unknown) => unknown;

/** Mounts the bar against a mocked backend, runs `verify`, then tears down. */
async function withBar(
  setup: {
    snapshot: Snapshot;
    sessions: Session[];
    claudeSessions?: Session[];
    claudeHome?: string | null;
    codexCliInstalled?: boolean;
    claudeCliInstalled?: boolean;
    seedTarget?: { home: string | null; id: string };
    seedClaudeTarget?: { home: string | null; id: string };
    onOpenSkills?: () => void;
  },
  verify: (host: HTMLElement) => Promise<void>,
  handle: Ipc = (cmd) => {
    throw new Error(cmd);
  },
) {
  // Test files share one process, so register happy-dom only when it is absent.
  if (!globalThis.document) GlobalRegistrator.register();
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  await i18n
    .use(initReactI18next)
    .init({ lng: "en", resources: { en: { translation: en } } });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    if (setup.seedTarget)
      localStorage.setItem(TARGET_KEY, JSON.stringify(setup.seedTarget));
    else localStorage.removeItem(TARGET_KEY);
    if (setup.seedClaudeTarget)
      localStorage.setItem(
        CLAUDE_TARGET_KEY,
        JSON.stringify(setup.seedClaudeTarget),
      );
    else localStorage.removeItem(CLAUDE_TARGET_KEY);
    mockIPC(async (cmd, args) => {
      if (cmd === "listen_skill_snapshot") return setup.snapshot;
      if (cmd === "list_codex_sessions")
        return {
          home: HOME,
          sessions: setup.sessions,
          cliInstalled: setup.codexCliInstalled ?? true,
        };
      if (cmd === "list_claude_sessions")
        return {
          home: setup.claudeHome ?? CLAUDE_HOME,
          sessions: setup.claudeSessions ?? [],
          cliInstalled: setup.claudeCliInstalled ?? true,
        };
      return handle(cmd, args);
    });
    await act(async () => {
      await readSkillSnapshot();
    });
    await act(async () => {
      root.render(<AgentCommandBar onOpenSkills={setup.onOpenSkills} />);
    });
    await verify(host);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
}

function buttons(host: Element) {
  return Array.from(host.querySelectorAll<HTMLButtonElement>("button"));
}

function findButton(host: Element, text: string) {
  return (
    buttons(host).find((button) => button.textContent === text) ??
    buttons(host).find((button) => button.textContent?.includes(text))
  );
}

async function clickButton(host: Element, text: string) {
  const button = findButton(host, text);
  expect(button).toBeDefined();
  await act(async () => button!.click());
}

/** The agent dropdown and the target picker each open a listbox, so each is
 *  addressed by its own label (design D1, D5). */
function agentTrigger(host: Element) {
  return host.querySelector<HTMLButtonElement>(
    `button[aria-haspopup="listbox"][aria-label="${bar.agentLabel}"]`,
  )!;
}

function targetTrigger(host: Element) {
  return host.querySelector<HTMLButtonElement>(
    `button[aria-haspopup="listbox"][aria-label="${bar.targetLabel}"]`,
  )!;
}

/** Opens the agent dropdown and clicks the option with this display name. */
async function switchTo(host: Element, name: string) {
  await act(async () => agentTrigger(host).click());
  const option = Array.from(
    host.querySelectorAll<HTMLButtonElement>('[role="option"]'),
  ).find((button) => button.textContent === name)!;
  await act(async () => option.click());
}

/** Opens the target listbox and clicks the option at `index` (design D5). */
async function selectSession(host: Element, index: number) {
  await act(async () => targetTrigger(host).click());
  const option = host.querySelectorAll<HTMLButtonElement>('[role="option"]')[
    index
  ]!;
  await act(async () => option.click());
}

/** The trigger shows the selected title, or the placeholder when none is set. */
function triggerLabel(host: Element) {
  return targetTrigger(host).textContent;
}

async function typeInput(host: Element, value: string) {
  const input = host.querySelector<HTMLInputElement>("input")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(
      input,
      value,
    );
    Simulate.change(input, { target: { value } } as never);
  });
}

function inputValue(host: Element) {
  return host.querySelector<HTMLInputElement>("input")!.value;
}

/** Installs a clipboard spy and returns the texts it was asked to write, so a
 *  copy fallback can be asserted (design D11). */
function stubClipboard() {
  const writes: string[] = [];
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: {
      writeText: (text: string) => {
        writes.push(text);
        return Promise.resolve();
      },
    },
  });
  return writes;
}

// Let async invoke handlers and their continuations settle.
async function flush() {
  for (let tick = 0; tick < 4; tick++)
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
}

test("renders the target selector, skills, command input and send action", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    registered: ["recap", "notes"],
    custom: [{ id: "notes", body: "Custom body" }],
  });
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    const region = host.querySelector("[role=region]");
    expect(region?.getAttribute("aria-label")).toBe(bar.title);
    const trigger = targetTrigger(host);
    expect(trigger).toBeDefined();
    expect(triggerLabel(host)).toBe(bar.selectSession);
    // Opening the listbox reveals one option per candidate session.
    await act(async () => trigger.click());
    expect(host.querySelectorAll('[role="option"]').length).toBe(
      SESSIONS.length,
    );
    expect(findButton(host, "Meeting recap")).toBeDefined();
    expect(findButton(host, "$notes")).toBeDefined();
    expect(
      host.querySelector(`input[aria-label="${bar.inputLabel}"]`),
    ).toBeDefined();
    expect(findButton(host, bar.send)).toBeDefined();
  });
});

test("groups the target list by project, newest project first", async () => {
  const snapshot = makeSnapshot({});
  const mixed: Session[] = [
    {
      id: "p1-a",
      name: "Alpha one",
      updatedAt: "2026-12-22T07:00:00Z",
      project: "Alpha",
    },
    {
      id: "p2-a",
      name: "Beta one",
      updatedAt: "2026-12-22T06:00:00Z",
      project: "Beta",
    },
    {
      id: "p1-b",
      name: "Alpha two",
      updatedAt: "2026-12-22T05:00:00Z",
      project: "Alpha",
    },
  ];
  await withBar({ snapshot, sessions: mixed }, async (host) => {
    await act(async () => targetTrigger(host).click());
    // Each project heads its own section, in first-appearance (recency) order.
    const groups = Array.from(host.querySelectorAll('[role="group"]'));
    expect(groups.map((group) => group.getAttribute("aria-label"))).toEqual([
      "Alpha",
      "Beta",
    ]);
    // Sessions keep their recency order inside a section.
    const options = Array.from(
      host.querySelectorAll<HTMLButtonElement>('[role="option"]'),
    );
    expect(options.map((option) => option.children[0].textContent)).toEqual([
      "Alpha one",
      "Alpha two",
      "Beta one",
    ]);
  });
});

test("offers only the skills installed for Codex", async () => {
  const snapshot = makeSnapshot({
    skills: [
      { id: "recap", name: "Meeting recap" },
      { id: "draft", name: "Draft follow-up" },
    ],
    registered: ["recap"],
  });
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    expect(findButton(host, "Meeting recap")).toBeDefined();
    // Not installed for Codex, so nothing would resolve `$draft`.
    expect(findButton(host, "Draft follow-up")).toBeUndefined();
  });
});

test("the Skills plaza button opens the plaza when the shell provides one", async () => {
  const snapshot = makeSnapshot({});
  let opened = 0;
  await withBar(
    { snapshot, sessions: SESSIONS, onOpenSkills: () => (opened += 1) },
    async (host) => {
      await clickButton(host, bar.allSkills);
      expect(opened).toBe(1);
    },
  );
});

test("hides the Skills plaza button when the shell provides no handler", async () => {
  const snapshot = makeSnapshot({});
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    expect(findButton(host, bar.allSkills)).toBeUndefined();
  });
});

test("typing a slash searches installed skills and Enter fills the input", async () => {
  const snapshot = makeSnapshot({
    skills: [
      { id: "recap", name: "Meeting recap" },
      { id: "minutes", name: "Minutes" },
    ],
    registered: ["recap", "minutes"],
  });
  const sent: { threadId: string; message: string }[] = [];
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 0);
      await typeInput(host, "/rec");
      const options = Array.from(
        host.querySelectorAll<HTMLButtonElement>('[role="option"]'),
      );
      // "Minutes" does not contain "rec", so only the recap skill is offered.
      expect(options).toHaveLength(1);
      expect(options[0].textContent).toBe("Meeting recap");
      // Enter fills the invocation instead of sending it, so the user can add
      // their own words before pressing Send.
      await act(async () => {
        Simulate.keyDown(host.querySelector("input")!, { key: "Enter" });
      });
      await flush();
      expect(inputValue(host)).toBe("$recap ");
      expect(sent).toEqual([]);
      await clickButton(host, bar.send);
      expect(sent).toEqual([{ threadId: SESSIONS[0].id, message: "$recap" }]);
      expect(inputValue(host)).toBe("");
    },
    (cmd, args) => {
      if (cmd === "send_codex_command") {
        sent.push(args as { threadId: string; message: string });
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

test("a slash query with no match shows the empty state and blocks sending", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    registered: ["recap"],
  });
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    await selectSession(host, 0);
    await typeInput(host, "/zzz");
    expect(host.textContent).toContain(bar.noMatch);
    expect(findButton(host, bar.send)!.disabled).toBe(true);
  });
});

test("a skill click queues its invocation into the selected session", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    registered: ["recap", "notes"],
    custom: [{ id: "notes", body: "Custom body" }],
  });
  const sent: { threadId: string; message: string }[] = [];
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 0);
      await clickButton(host, "Meeting recap");
      await flush();
      await clickButton(host, "$notes");
      await flush();
      expect(sent).toEqual([
        { threadId: SESSIONS[0].id, message: "$recap" },
        { threadId: SESSIONS[0].id, message: "$notes" },
      ]);
    },
    (cmd, args) => {
      if (cmd === "send_codex_command") {
        sent.push(args as { threadId: string; message: string });
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

test("the send action sends with a target and copies without one", async () => {
  const snapshot = makeSnapshot({});
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    // Nothing selected, empty input: nothing to send or copy.
    expect(findButton(host, bar.send)!.disabled).toBe(true);
    // Text but no target: the same action copies instead of sending.
    await typeInput(host, "do the thing");
    expect(findButton(host, bar.send)).toBeUndefined();
    expect(findButton(host, bar.copy)!.disabled).toBe(false);
    expect(host.textContent).toContain(bar.needTarget);
    // Target and text: it becomes the send action again.
    await selectSession(host, 0);
    expect(findButton(host, bar.send)!.disabled).toBe(false);
    // Blank text: nothing to send or copy.
    await typeInput(host, "   ");
    expect(findButton(host, bar.send)!.disabled).toBe(true);
  });
});

test("an empty session list shows the empty state and blocks sending", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    registered: ["recap"],
  });
  await withBar({ snapshot, sessions: [] }, async (host) => {
    expect(host.textContent).toContain(
      withAgentText(bar.noSessions, bar.agentCodex),
    );
    const trigger = targetTrigger(host);
    expect(trigger.disabled).toBe(true); // no candidates to pick from
    expect(triggerLabel(host)).toBe(bar.selectSession);
    expect(findButton(host, bar.send)!.disabled).toBe(true);
    expect(findButton(host, "Meeting recap")!.disabled).toBe(true);
    expect(host.textContent).toContain(bar.needTarget);
  });
});

test("restores a remembered target on an exact home and id match", async () => {
  const snapshot = makeSnapshot({});
  // Rows arrive reordered: the target must still restore by its full id.
  await withBar(
    {
      snapshot,
      sessions: [...SESSIONS].reverse(),
      seedTarget: { home: HOME, id: SESSIONS[0].id },
    },
    async (host) => {
      // The remembered id still restores even though its row moved; the trigger
      // shows that session's title.
      expect(triggerLabel(host)).toBe(SESSIONS[0].name);
      const trigger = targetTrigger(host);
      await act(async () => trigger.click());
      const options = Array.from(
        host.querySelectorAll<HTMLButtonElement>('[role="option"]'),
      );
      const time = (session: Session) =>
        formatUpdated(session.updatedAt) ?? session.id.slice(0, 8);
      // Each option carries two lines: the title, then the updated time that
      // keeps same-titled sessions apart. A session with no parsable time falls
      // back to its short id (design D6).
      expect(options[2].getAttribute("aria-selected")).toBe("true");
      expect(options[0].getAttribute("aria-selected")).toBe("false");
      expect(options[2].children[0].textContent).toBe(SESSIONS[0].name);
      expect(options[1].children[0].textContent).toBe(SESSIONS[1].name);
      expect(options[2].children[1].textContent).toBe(time(SESSIONS[0]));
      expect(options[1].children[1].textContent).toBe(time(SESSIONS[1]));
      expect(time(SESSIONS[0])).not.toBe(time(SESSIONS[1]));
      expect(options[0].children[0].textContent).toBe("cccc3333");
      expect(options[0].children[1].textContent).toBe("cccc3333");
    },
  );
});

test("ignores a remembered target from a different Codex home", async () => {
  const snapshot = makeSnapshot({});
  const sent: unknown[] = [];
  await withBar(
    {
      snapshot,
      sessions: SESSIONS,
      seedTarget: { home: "/other/.codex", id: SESSIONS[0].id },
    },
    async (host) => {
      expect(triggerLabel(host)).toBe(bar.selectSession);
      expect(sent).toHaveLength(0);
    },
    (cmd, args) => {
      if (cmd === "send_codex_command") {
        sent.push(args);
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

test("ignores a remembered target whose id is no longer a candidate", async () => {
  const snapshot = makeSnapshot({});
  const sent: unknown[] = [];
  await withBar(
    {
      snapshot,
      sessions: SESSIONS,
      seedTarget: { home: HOME, id: "deadbeef-dead-dead-dead-deaddeadbeef" },
    },
    async (host) => {
      expect(triggerLabel(host)).toBe(bar.selectSession);
      expect(sent).toHaveLength(0);
    },
    (cmd, args) => {
      if (cmd === "send_codex_command") {
        sent.push(args);
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

test("reports a queued send for the original target and clears the sent draft", async () => {
  const snapshot = makeSnapshot({});
  const target = describe(SESSIONS[0]);
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 0);
      await typeInput(host, "recap this");
      await clickButton(host, bar.send);
      await flush();
      expect(inputValue(host)).toBe("");
      expect(host.textContent).toContain(withTarget(bar.queued, target));
    },
    (cmd) => {
      if (cmd === "send_codex_command") return { kind: "queued" };
      throw new Error(cmd);
    },
  );
});

test("reports a rejection for the original target and keeps the unsent draft", async () => {
  const snapshot = makeSnapshot({});
  const target = describe(SESSIONS[1]);
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 1);
      await typeInput(host, "keep me");
      await clickButton(host, bar.send);
      await flush();
      expect(inputValue(host)).toBe("keep me");
      expect(host.textContent).toContain(
        withTarget(bar.notQueued.rejected, target),
      );
    },
    (cmd) => {
      if (cmd === "send_codex_command")
        return { kind: "notQueued", reason: "rejected" };
      throw new Error(cmd);
    },
  );
});

test("reports an unknown status when the send throws and keeps the draft", async () => {
  const snapshot = makeSnapshot({});
  const target = describe(SESSIONS[2]);
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 2);
      await typeInput(host, "maybe");
      await clickButton(host, bar.send);
      await flush();
      expect(host.textContent).toContain(withTarget(bar.unknown, target));
      expect(inputValue(host)).toBe("maybe");
    },
    (cmd) => {
      if (cmd === "send_codex_command") throw new Error("ambiguous exit");
      throw new Error(cmd);
    },
  );
});

test("reports an unknown status the CLI itself reports as a timeout", async () => {
  const snapshot = makeSnapshot({});
  const target = describe(SESSIONS[0]);
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 0);
      await typeInput(host, "slow one");
      await clickButton(host, bar.send);
      await flush();
      expect(host.textContent).toContain(withTarget(bar.unknown, target));
      expect(inputValue(host)).toBe("slow one");
    },
    (cmd) => {
      if (cmd === "send_codex_command") return { kind: "unknown" };
      throw new Error(cmd);
    },
  );
});

test("a pending send submits once, locks the target and preserves later edits", async () => {
  const snapshot = makeSnapshot({});
  const sent: { threadId: string; message: string }[] = [];
  let finishSend!: (outcome: unknown) => void;
  const pending = new Promise((resolve) => {
    finishSend = resolve;
  });
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 0);
      await typeInput(host, "first");
      const send = findButton(host, bar.send)!;
      // Two activations before React can disable the button: only one submits.
      await act(async () => {
        send.click();
        send.click();
      });
      // The target is locked while one submission is in flight.
      expect(targetTrigger(host).disabled).toBe(true);
      await typeInput(host, "edited while waiting");
      await act(async () => {
        finishSend({ kind: "queued" });
      });
      await flush();
      expect(sent).toHaveLength(1);
      expect(sent[0]).toEqual({ threadId: SESSIONS[0].id, message: "first" });
      // The later edit is preserved; only the submitted text was queued.
      expect(inputValue(host)).toBe("edited while waiting");
    },
    (cmd, args) => {
      if (cmd === "send_codex_command") {
        sent.push(args as { threadId: string; message: string });
        return pending;
      }
      throw new Error(cmd);
    },
  );
});

test("the agent picker is a dropdown listing every agent, the current one selected", async () => {
  const snapshot = makeSnapshot({});
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    // Collapsed, the dropdown shows the current agent.
    expect(agentTrigger(host).textContent).toBe(bar.agentCodex);
    await act(async () => agentTrigger(host).click());
    const options = Array.from(
      host.querySelectorAll<HTMLButtonElement>('[role="option"]'),
    );
    // One entry per agent the skill install also supports (design D1, D12), so
    // another agent is another entry, including the copy-only WorkBuddy.
    expect(options.map((option) => option.textContent)).toEqual([
      bar.agentCodex,
      bar.agentClaudeCode,
      bar.agentWorkbuddy,
    ]);
    expect(options[0].getAttribute("aria-selected")).toBe("true");
    expect(options[1].getAttribute("aria-selected")).toBe("false");
  });
});

test("switches to Claude Code: its own sessions and its own skill invocation", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    claudeRegistered: ["recap"],
  });
  const sent: { sessionId: string; message: string }[] = [];
  await withBar(
    {
      snapshot,
      sessions: SESSIONS,
      claudeSessions: CLAUDE_SESSIONS,
      claudeHome: CLAUDE_HOME,
    },
    async (host) => {
      // Codex is the default agent, so nothing is selected before the switch.
      expect(triggerLabel(host)).toBe(bar.selectSession);
      await switchTo(host, bar.agentClaudeCode);
      // Claude lists its own sessions, not Codex's.
      await selectSession(host, 0);
      expect(triggerLabel(host)).toBe(CLAUDE_SESSIONS[0].name);
      // The Skill button sends Claude's own invocation `/<id>`.
      await clickButton(host, "Meeting recap");
      await flush();
      // Typed text goes to the same Claude session through the Claude command.
      await typeInput(host, "hello claude");
      await clickButton(host, bar.send);
      await flush();
      expect(sent).toEqual([
        { sessionId: CLAUDE_SESSIONS[0].id, message: "/recap" },
        { sessionId: CLAUDE_SESSIONS[0].id, message: "hello claude" },
      ]);
    },
    (cmd, args) => {
      if (cmd === "send_claude_command") {
        sent.push(args as { sessionId: string; message: string });
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

test("offers each agent only the skills installed for it", async () => {
  const snapshot = makeSnapshot({
    skills: [
      { id: "recap", name: "Meeting recap" },
      { id: "draft", name: "Draft follow-up" },
    ],
    registered: ["recap"],
    claudeRegistered: ["draft"],
  });
  await withBar(
    { snapshot, sessions: SESSIONS, claudeSessions: CLAUDE_SESSIONS },
    async (host) => {
      // Codex offers only the skill installed for Codex.
      expect(findButton(host, "Meeting recap")).toBeDefined();
      expect(findButton(host, "Draft follow-up")).toBeUndefined();
      // Claude Code offers only the skill installed for Claude Code.
      await switchTo(host, bar.agentClaudeCode);
      expect(findButton(host, "Draft follow-up")).toBeDefined();
      expect(findButton(host, "Meeting recap")).toBeUndefined();
    },
  );
});

test("Claude Code searches with @ and fills a /invocation, while / stays a message", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    claudeRegistered: ["recap"],
  });
  const sent: { sessionId: string; message: string }[] = [];
  await withBar(
    { snapshot, sessions: SESSIONS, claudeSessions: CLAUDE_SESSIONS },
    async (host) => {
      await switchTo(host, bar.agentClaudeCode);
      await selectSession(host, 0);
      // "/recap" is a plain message for Claude, not a search: no list, sendable.
      await typeInput(host, "/recap");
      expect(host.querySelectorAll('[role="option"]')).toHaveLength(0);
      expect(findButton(host, bar.send)!.disabled).toBe(false);
      // "@rec" opens the skill search; Enter fills the "/recap" invocation.
      await typeInput(host, "@rec");
      const options = Array.from(
        host.querySelectorAll<HTMLButtonElement>('[role="option"]'),
      );
      expect(options).toHaveLength(1);
      expect(options[0].textContent).toBe("Meeting recap");
      await act(async () => {
        Simulate.keyDown(host.querySelector("input")!, { key: "Enter" });
      });
      await flush();
      expect(inputValue(host)).toBe("/recap ");
      await clickButton(host, bar.send);
      await flush();
      expect(sent).toEqual([
        { sessionId: CLAUDE_SESSIONS[0].id, message: "/recap" },
      ]);
    },
    (cmd, args) => {
      if (cmd === "send_claude_command") {
        sent.push(args as { sessionId: string; message: string });
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

test("switching agents clears the draft and any outcome", async () => {
  const snapshot = makeSnapshot({});
  const queuedText = withTarget(bar.queued, describe(SESSIONS[0]));
  await withBar(
    { snapshot, sessions: SESSIONS, claudeSessions: CLAUDE_SESSIONS },
    async (host) => {
      await selectSession(host, 0);
      await typeInput(host, "draft text");
      await clickButton(host, bar.send);
      await flush();
      expect(host.textContent).toContain(queuedText);
      await switchTo(host, bar.agentClaudeCode);
      // The draft and the outcome belonged to Codex; Claude has no target yet.
      expect(host.textContent).not.toContain(queuedText);
      expect(inputValue(host)).toBe("");
      expect(triggerLabel(host)).toBe(bar.selectSession);
    },
    (cmd) => {
      if (cmd === "send_codex_command") return { kind: "queued" };
      throw new Error(cmd);
    },
  );
});

test("an empty Claude session list shows the Claude empty state", async () => {
  const snapshot = makeSnapshot({});
  await withBar(
    { snapshot, sessions: SESSIONS, claudeSessions: [] },
    async (host) => {
      await switchTo(host, bar.agentClaudeCode);
      expect(host.textContent).toContain(
        withAgentText(bar.noSessions, bar.agentClaudeCode),
      );
      expect(host.textContent).not.toContain(
        withAgentText(bar.noSessions, bar.agentCodex),
      );
    },
  );
});

test("remembers a separate target for each agent", async () => {
  const snapshot = makeSnapshot({});
  await withBar(
    {
      snapshot,
      sessions: SESSIONS,
      claudeSessions: CLAUDE_SESSIONS,
      seedTarget: { home: HOME, id: SESSIONS[0].id },
      seedClaudeTarget: { home: CLAUDE_HOME, id: CLAUDE_SESSIONS[0].id },
    },
    async (host) => {
      // Codex restores its own remembered target.
      expect(triggerLabel(host)).toBe(SESSIONS[0].name);
      expect(localStorage.getItem(TARGET_KEY)).toContain(SESSIONS[0].id);
      // Claude Code restores its own, from an independent key (design D7).
      await switchTo(host, bar.agentClaudeCode);
      expect(triggerLabel(host)).toBe(CLAUDE_SESSIONS[0].name);
      expect(localStorage.getItem(CLAUDE_TARGET_KEY)).toContain(
        CLAUDE_SESSIONS[0].id,
      );
    },
  );
});

test("says the CLI is not installed and copies instead of sending", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    registered: ["recap"],
  });
  await withBar(
    { snapshot, sessions: SESSIONS, codexCliInstalled: false },
    async (host) => {
      // The uninstalled agent is named, and the "choose a target" prompt that
      // would otherwise invite a send is gone (design D9).
      expect(host.textContent).toContain(
        withAgentText(bar.notInstalled, bar.agentCodex),
      );
      expect(host.textContent).not.toContain(bar.needTarget);
      // The draft stays editable so it can be copied, but sending and the skill
      // buttons are blocked.
      expect(host.querySelector<HTMLInputElement>("input")!.disabled).toBe(
        false,
      );
      expect(findButton(host, bar.send)!.disabled).toBe(true);
      expect(findButton(host, "Meeting recap")!.disabled).toBe(true);
      // Typing turns the send action into a copy fallback.
      await typeInput(host, "copy me");
      expect(findButton(host, bar.copy)!.disabled).toBe(false);
    },
  );
});

test("switching to an agent whose CLI is installed clears the block", async () => {
  const snapshot = makeSnapshot({});
  await withBar(
    {
      snapshot,
      sessions: SESSIONS,
      claudeSessions: CLAUDE_SESSIONS,
      claudeCliInstalled: false,
    },
    async (host) => {
      // Codex is installed, so it is usable and shows no such notice.
      expect(host.textContent).not.toContain(
        withAgentText(bar.notInstalled, bar.agentCodex),
      );
      // Claude Code is blocked, but the switch stays available.
      await switchTo(host, bar.agentClaudeCode);
      expect(host.textContent).toContain(
        withAgentText(bar.notInstalled, bar.agentClaudeCode),
      );
      // Switching back restores the usable Codex bar.
      await switchTo(host, bar.agentCodex);
      expect(host.textContent).not.toContain(
        withAgentText(bar.notInstalled, bar.agentClaudeCode),
      );
    },
  );
});

test("Enter sends the command when a target is selected", async () => {
  const snapshot = makeSnapshot({});
  const sent: { threadId: string; message: string }[] = [];
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      await selectSession(host, 0);
      await typeInput(host, "run it");
      await act(async () => {
        Simulate.keyDown(host.querySelector("input")!, { key: "Enter" });
      });
      await flush();
      expect(sent).toEqual([{ threadId: SESSIONS[0].id, message: "run it" }]);
      expect(inputValue(host)).toBe("");
    },
    (cmd, args) => {
      if (cmd === "send_codex_command") {
        sent.push(args as { threadId: string; message: string });
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

test("Enter copies the command when there is no target to send to", async () => {
  const snapshot = makeSnapshot({});
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    const writes = stubClipboard();
    await typeInput(host, "no target yet");
    await act(async () => {
      Simulate.keyDown(host.querySelector("input")!, { key: "Enter" });
    });
    await flush();
    expect(writes).toEqual(["no target yet"]);
    expect(host.textContent).toContain(
      withAgentText(bar.copied, bar.agentCodex),
    );
  });
});

test("a rejected send copies the command for a manual paste", async () => {
  const snapshot = makeSnapshot({});
  const target = describe(SESSIONS[0]);
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      const writes = stubClipboard();
      await selectSession(host, 0);
      await typeInput(host, "nope");
      await clickButton(host, bar.send);
      await flush();
      // The outcome is reported and the command is copied alongside it.
      expect(writes).toEqual(["nope"]);
      expect(host.textContent).toContain(
        withTarget(bar.notQueued.rejected, target),
      );
      expect(host.textContent).toContain(
        withAgentText(bar.copied, bar.agentCodex),
      );
    },
    (cmd) => {
      if (cmd === "send_codex_command")
        return { kind: "notQueued", reason: "rejected" };
      throw new Error(cmd);
    },
  );
});

test("WorkBuddy shows its installed skills and only copies the command", async () => {
  const snapshot = makeSnapshot({
    skills: [
      { id: "recap", name: "Meeting recap" },
      { id: "draft", name: "Draft follow-up" },
    ],
    workbuddyRegistered: ["recap"],
  });
  const sent: unknown[] = [];
  await withBar(
    { snapshot, sessions: SESSIONS },
    async (host) => {
      const writes = stubClipboard();
      await switchTo(host, bar.agentWorkbuddy);
      // WorkBuddy has no session store, so the target row is gone and no
      // "choose a target" prompt is shown (design D12).
      expect(targetTrigger(host)).toBeNull();
      expect(host.textContent).toContain(
        withAgentText(bar.copyOnlyHint, bar.agentWorkbuddy),
      );
      expect(host.textContent).not.toContain(bar.needTarget);
      // It offers only the skills installed for WorkBuddy.
      expect(findButton(host, "Meeting recap")).toBeDefined();
      expect(findButton(host, "Draft follow-up")).toBeUndefined();
      // A skill button copies its invocation instead of sending.
      await clickButton(host, "Meeting recap");
      await flush();
      expect(writes).toEqual(["/recap"]);
      expect(host.textContent).toContain(
        withAgentText(bar.copied, bar.agentWorkbuddy),
      );
      // Free text copies the whole command; nothing is ever sent.
      await typeInput(host, "#123 do it");
      expect(findButton(host, bar.send)).toBeUndefined();
      await clickButton(host, bar.copy);
      await flush();
      expect(writes).toEqual(["/recap", "#123 do it"]);
      expect(sent).toEqual([]);
    },
    (cmd) => {
      if (cmd === "send_codex_command" || cmd === "send_claude_command") {
        sent.push(cmd);
        return { kind: "queued" };
      }
      throw new Error(cmd);
    },
  );
});

