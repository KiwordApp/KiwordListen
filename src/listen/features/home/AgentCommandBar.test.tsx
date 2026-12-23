// AgentCommandBar component tests (openspec: add-listen-agent-command-bar).
//
// Covers tasks 4.1–4.5: the rendered parts, sending a Skill invocation in one
// click, the slash skill search, offering only installed skills, the
// Skills-plaza shortcut, the disabled and empty states, restoring only an exact
// home/id target, and the queued / not-queued / unknown outcomes with a single
// submission and no automatic retry. Follows the repo's happy-dom + mockIPC
// component-test pattern (see SkillLibrary.test.tsx).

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
const TARGET_KEY = "kiword.listen.agentBar.target";

type Session = { id: string; name: string; updatedAt: string };

const SESSIONS: Session[] = [
  {
    id: "aaaa1111-1111-1111-1111-111111111111",
    name: "Weekly sync",
    updatedAt: "2026-12-22T07:04:00Z",
  },
  {
    id: "bbbb2222-2222-2222-2222-222222222222",
    name: "Weekly sync",
    updatedAt: "2026-12-21T02:15:00Z",
  },
  {
    id: "cccc3333-3333-3333-3333-333333333333",
    name: "",
    updatedAt: "not-a-timestamp",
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

function makeSnapshot(
  options: {
    skills?: { id: string; name: string }[];
    registered?: string[];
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
    },
    registrations: Object.fromEntries(
      (options.registered ?? []).map((id) => [id, { codexIntact: true }]),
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
    seedTarget?: { home: string | null; id: string };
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
    mockIPC(async (cmd, args) => {
      if (cmd === "listen_skill_snapshot") return setup.snapshot;
      if (cmd === "list_codex_sessions")
        return { home: HOME, sessions: setup.sessions };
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

/** Opens the target listbox and clicks the option at `index` (design D5). */
async function selectSession(host: Element, index: number) {
  const trigger = host.querySelector<HTMLButtonElement>(
    'button[aria-haspopup="listbox"]',
  )!;
  await act(async () => trigger.click());
  const option = host.querySelectorAll<HTMLButtonElement>('[role="option"]')[
    index
  ]!;
  await act(async () => option.click());
}

/** The trigger shows the selected title, or the placeholder when none is set. */
function triggerLabel(host: Element) {
  return host.querySelector<HTMLButtonElement>(
    'button[aria-haspopup="listbox"]',
  )!.textContent;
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
    const trigger = host.querySelector('button[aria-haspopup="listbox"]');
    expect(trigger).toBeDefined();
    expect(triggerLabel(host)).toBe(bar.selectSession);
    // Opening the listbox reveals one option per candidate session.
    await act(async () => (trigger as HTMLButtonElement).click());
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

test("send waits for a target session and non-blank text", async () => {
  const snapshot = makeSnapshot({});
  await withBar({ snapshot, sessions: SESSIONS }, async (host) => {
    const send = findButton(host, bar.send)!;
    expect(send.disabled).toBe(true); // nothing selected, empty input
    await typeInput(host, "do the thing");
    expect(send.disabled).toBe(true); // text but no target
    expect(host.textContent).toContain(bar.needTarget);
    await selectSession(host, 0);
    expect(send.disabled).toBe(false); // target and text
    await typeInput(host, "   ");
    expect(send.disabled).toBe(true); // blank text
  });
});

test("an empty session list shows the empty state and blocks sending", async () => {
  const snapshot = makeSnapshot({
    skills: [{ id: "recap", name: "Meeting recap" }],
    registered: ["recap"],
  });
  await withBar({ snapshot, sessions: [] }, async (host) => {
    expect(host.textContent).toContain(bar.noSessions);
    const trigger = host.querySelector<HTMLButtonElement>(
      'button[aria-haspopup="listbox"]',
    )!;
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
      const trigger = host.querySelector<HTMLButtonElement>(
        'button[aria-haspopup="listbox"]',
      )!;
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
      expect(
        host.querySelector<HTMLButtonElement>('button[aria-haspopup="listbox"]')!
          .disabled,
      ).toBe(true);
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
