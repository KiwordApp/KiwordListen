import { expect, test, mock } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { createElement, act } from "react";
import { createRoot } from "react-dom/client";
import { Simulate } from "react-dom/test-utils";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { mockIPC, clearMocks } from "@tauri-apps/api/mocks";
import en from "../../../../handy_core/src/i18n/locales/en/translation.json";
import type { SkillSnapshot } from "@/bindings";
import {
  checkSkillCatalog,
  readSkillSnapshot,
  refreshSkills,
} from "./skillCatalogStore";
import { SkillsNavBadge } from "./SkillsNavBadge";

test("a catalog user can browse, filter, read a prompt, configure MCP and create a skill", async () => {
  // Test files share one process, so register happy-dom only when it is absent.
  if (!globalThis.document) GlobalRegistrator.register();
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  await i18n
    .use(initReactI18next)
    .init({ lng: "en", resources: { en: { translation: en } } });
  const base = {
    id: "recap",
    name: "Meeting recap",
    description: "Decisions",
    version: "1.1.0",
    category: "meeting",
    group: "after",
    agents: ["codex", "claude-code"],
    mcp: ["get_meeting_overview"],
  };
  const skills = [
    base,
    {
      ...base,
      id: "live",
      name: "Live only",
      mcp: ["get_active_participants"],
    },
  ];
  const snapshot = {
    cache: {
      checked: 1,
      catalog: { categories: ["meeting", "extension"], skills },
    },
    records: {
      codex: {
        retired: {
          skill: { ...base, id: "retired", name: "Retired skill" },
          location: "old",
        },
      },
      claude_exports: {},
    },
    clients: {
      codex_cli: true,
      codex_desktop: false,
      claude_desktop: false,
      claude_code: true,
    },
    registrations: {},
    customSkills: [] as Array<{
      id: string;
      description: string;
      body: string;
      category?: string;
    }>,
    mcp: { codex: "configured" },
    intact: [] as string[],
    updates: [],
    newZips: [],
  };
  let unpublished = false;
  let checks = 0;
  let finishCheck!: () => void;
  const waiting = new Promise<void>((resolve) => {
    finishCheck = resolve;
  });
  mockIPC(async (cmd, args) => {
    if (cmd === "get_mcp_status")
      return {
        codex: "installed",
        claudeCode: "not-installed",
        claudeDesktop: "unavailable",
      };
    if (cmd === "read_listen_skill_prompt")
      return "---\nname: recap\n---\nSummarize decisions.";
    if (cmd === "listen_skill_snapshot")
      return unpublished ? { ...snapshot, cache: null } : snapshot;
    if (cmd === "refresh_listen_skills") {
      checks++;
      await waiting;
      throw unpublished ? "GitHub HTTP 404" : new Error("offline");
    }
    if (cmd === "manage_listen_skill") {
      snapshot.intact.push("recap");
      return;
    }
    if (cmd === "save_listen_custom_skill") {
      snapshot.customSkills.push(
        (args as { skill: { id: string; description: string; body: string } })
          .skill,
      );
      return;
    }
    throw new Error(cmd);
  });
  const { SkillLibrary } = await import("./SkillLibrary");
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const click = async (label: string, scope: Element = host) => {
    const buttons = Array.from(scope.querySelectorAll("button"));
    if (label === "Back") buttons.reverse();
    const button =
      buttons.find((b) => b.textContent === label) ??
      buttons.find((b) => b.textContent?.includes(label));
    expect(button).toBeDefined();
    await act(async () => button!.click());
  };
  try {
    // Another screen may already have warmed the session-wide catalog store.
    await readSkillSnapshot();
    void checkSkillCatalog();
    await act(async () => root.render(createElement(SkillLibrary)));
    expect(host.textContent).toContain("Meeting recap");
    expect(host.textContent).not.toContain("Working…");
    expect(checks).toBe(1);
    // The plaza lists every catalog skill, whether or not it is installed.
    expect(host.textContent).toContain("Live only");
    await act(async () => finishCheck());
    expect(host.textContent).toContain("Your saved catalog is available");
    await click("My Skills");
    expect(host.textContent).toContain("Removed from catalog");
    await click("Browse");
    const select = host.querySelector("select")!;
    await act(async () => {
      select.value = "meeting";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(host.querySelector("h3")?.textContent).toBe("After the meeting");
    await act(async () => {
      select.value = "extension";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(host.textContent).toContain("No matching skills");
    // Clear the filter so the row is clickable again.
    await act(async () => {
      select.value = "";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await click("Meeting recap");
    // The preview card is portalled to the body, so look it up there.
    await click("Details", document.body);
    await click("View prompt");
    expect(host.querySelector("pre")?.textContent).toBe("Summarize decisions.");
    await click("Copy prompt");
    expect(await navigator.clipboard.readText()).toBe("Summarize decisions.");
    await click("MCP settings");
    await click("Back");
    expect(host.textContent).toContain("Configured. Verify in the agent.");
    unpublished = true;
    await act(async () =>
      root.render(createElement(SkillLibrary, { key: "empty" })),
    );
    expect(checks).toBe(1);
    await act(async () => readSkillSnapshot());
    await click("Refresh");
    expect(checks).toBe(2);
    expect(host.textContent).toContain(
      "No published skill catalog is available yet.",
    );
    expect(host.textContent).not.toContain("GitHub HTTP 404");
    expect(host.textContent).not.toContain("Catalog unavailable");
    expect(host.textContent).not.toContain("Working…");
    unpublished = false;
    await act(async () => readSkillSnapshot());
    await click("Create Skill");
    const fields = host.querySelectorAll("input, textarea");
    const categoryField = host.querySelector<HTMLSelectElement>("select")!;
    await act(async () => {
      categoryField.value = "meeting";
      categoryField.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await act(async () => {
      for (const [field, value] of [
        [fields[0], "personal-example"],
        [fields[1], "Personal description"],
        [fields[2], "Personal instructions"],
      ] as const) {
        const prototype =
          field instanceof HTMLTextAreaElement
            ? HTMLTextAreaElement.prototype
            : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(
          field,
          value,
        );
        Simulate.change(field, { target: { value } } as never);
      }
    });
    await click("Save Skill");
    expect(snapshot.customSkills[0]?.id).toBe("personal-example");
    expect(snapshot.customSkills[0]?.category).toBe("meeting");
    expect(host.textContent).toContain("Your local Skill");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
});

function skillFixture() {
  const skill = {
    id: "a",
    name: "Skill A",
    description: "Example",
    version: "2.0",
    category: "meeting",
    group: "after",
    agents: ["codex", "claude-code"],
    mcp: [] as string[],
    url: "",
    sha256: "a",
  };
  const registration = {
    codex: false,
    codexIntact: false,
    codexLinked: false,
    codexUpdate: false,
    codexResettable: false,
    claudeCode: false,
    claudeCodeIntact: false,
    claudeCodeLinked: false,
    claudeCodeUpdate: false,
    claudeCodeResettable: false,
    claudeExport: false,
  };
  const snapshot = {
    cache: {
      checked: Math.floor(Date.now() / 1000),
      release: 1,
      etag: null,
      catalog: { schemaVersion: 1, categories: ["meeting"], skills: [skill] },
    },
    clients: {
      codex_cli: false,
      codex_desktop: false,
      claude_code: false,
      claude_desktop: false,
    },
    records: { codex: {}, claude_exports: {} } as SkillSnapshot["records"],
    registrations: { a: registration },
    mcp: {},
    updates: [] as string[],
    intact: [] as string[],
    newZips: [],
    customSkills: [] as SkillSnapshot["customSkills"],
    customDir: "/home/user/kiword/listen/skills",
  };
  return { snapshot, skill, registration };
}

async function withSkillsPage(
  snapshot: ReturnType<typeof skillFixture>["snapshot"],
  verify: (host: HTMLElement) => Promise<void>,
  onCommand: (cmd: string, args: unknown) => unknown = (cmd) => {
    throw new Error(cmd);
  },
  badgeOnly = false,
) {
  // Test files share one process, so register happy-dom only when it is absent.
  if (!globalThis.document) GlobalRegistrator.register();
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await i18n
      .use(initReactI18next)
      .init({ lng: "en", resources: { en: { translation: en } } });
    // Seed the shared store with a successful refresh, including its sync status.
    mockIPC(async (cmd) =>
      cmd === "listen_skill_snapshot" ? snapshot : undefined,
    );
    await refreshSkills();
    mockIPC(async (cmd, args) =>
      cmd === "listen_skill_snapshot" ? snapshot : onCommand(cmd, args),
    );
    const { SkillLibrary } = await import("./SkillLibrary");
    await act(async () =>
      root.render(
        badgeOnly ? createElement(SkillsNavBadge) : createElement(SkillLibrary),
      ),
    );
    await verify(host);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
}

function buttonIn(host: Element, text: string) {
  return Array.from(host.querySelectorAll("button")).find(
    (button) => button.textContent === text,
  );
}

async function clickButton(host: Element, text: string) {
  const button = buttonIn(host, text);
  expect(button).toBeDefined();
  expect(button!.disabled).toBe(false);
  await act(async () => button!.click());
}

async function openSkill(host: Element, name = "Skill A") {
  const row = Array.from(
    host.querySelectorAll<HTMLButtonElement>(".skill-row"),
  ).find((button) =>
    button.querySelector("strong")?.textContent?.startsWith(name),
  );
  expect(row).toBeDefined();
  await act(async () => row!.click());
  // The row opens a preview card; the full detail view is one step further.
  // Modal content is portalled to the body, outside the rendered host.
  await clickButton(document.body, "Details");
}

test("preview actions apply only to the chosen agent", async () => {
  const { snapshot, skill, registration } = skillFixture();
  skill.agents.push("claude");
  snapshot.clients.codex_cli = snapshot.clients.claude_desktop = true;
  registration.codexIntact = registration.claudeCodeIntact = true;
  registration.claudeCodeUpdate = true;
  snapshot.updates.push("a");
  const manage = mock((_cmd: string, _args: unknown) => undefined);
  await withSkillsPage(
    snapshot,
    async (host) => {
      await act(async () =>
        host.querySelector<HTMLButtonElement>(".skill-row")!.click(),
      );
      expect(buttonIn(document.body, "Installed for Codex")?.disabled).toBe(
        true,
      );
      const picker = document.body.querySelector<HTMLSelectElement>(
        "[role=dialog] select",
      )!;
      for (const [agent, text, action] of [
        ["claude-code", "Update for Claude Code", "install-claude-code"],
        ["claude", "Export ZIP for Claude Desktop", "export"],
      ]) {
        await act(async () => {
          picker.value = agent;
          picker.dispatchEvent(new Event("change", { bubbles: true }));
        });
        await clickButton(document.body, text);
        expect(manage).toHaveBeenCalledWith("manage_listen_skill", {
          id: "a",
          action,
        });
      }
    },
    manage,
  );
});

test("Claude Code installation is available when no clients are detected", async () => {
  const { snapshot } = skillFixture();
  const manage = mock((_cmd: string, _args: unknown) => undefined);
  await withSkillsPage(
    snapshot,
    async (host) => {
      await openSkill(host);
      const [codex, code] =
        host.querySelectorAll<HTMLInputElement>("input[type=radio]");
      expect(codex.disabled).toBe(true);
      expect(code.disabled).toBe(false);
      expect(code.checked).toBe(true);
      expect(host.textContent).toContain(
        en.listen.skills.claudeCodeNotDetected,
      );
      await clickButton(host, "Install");
      expect(manage).toHaveBeenCalledWith("manage_listen_skill", {
        id: "a",
        action: "install-claude-code",
      });
    },
    manage,
  );
});

test("updates use the selected target registration", async () => {
  const { snapshot, registration } = skillFixture();
  Object.assign(registration, {
    claudeCode: true,
    claudeCodeIntact: true,
    claudeCodeLinked: true,
    claudeCodeUpdate: true,
  });
  snapshot.updates.push("a");
  const manage = mock((_cmd: string, _args: unknown) => undefined);
  await withSkillsPage(
    snapshot,
    async (host) => {
      await openSkill(host);
      await clickButton(host, "Update available");
      expect(manage).toHaveBeenCalledWith("manage_listen_skill", {
        id: "a",
        action: "install-claude-code",
      });
      registration.claudeCodeUpdate = false;
      await act(async () => readSkillSnapshot());
      expect(buttonIn(host, "Update available")).toBeUndefined();
      snapshot.clients.codex_cli = true;
      snapshot.intact.push("a");
      Object.assign(registration, {
        codex: true,
        codexIntact: true,
        codexLinked: true,
      });
      await act(async () => readSkillSnapshot());
      expect(buttonIn(host, "Update available")).toBeUndefined();
      registration.codexUpdate = true;
      await act(async () => readSkillSnapshot());
      await clickButton(host, "Update available");
      expect(manage).toHaveBeenCalledWith("manage_listen_skill", {
        id: "a",
        action: "install",
      });
    },
    manage,
  );
});

test("bulk update reports successes and failures and clears the report on selection", async () => {
  const { snapshot } = skillFixture();
  snapshot.updates.push("a", "b");
  const update = mock((cmd: string) => {
    expect(cmd).toBe("update_listen_skills");
    snapshot.updates = [];
    return { updated: ["a"], failed: [{ id: "b", message: "offline" }] };
  });
  await withSkillsPage(
    snapshot,
    async (host) => {
      await clickButton(host, "Update all");
      expect(update).toHaveBeenCalledTimes(1);
      expect(host.querySelector('[role="status"]')?.textContent).toBe(
        "Updated 1 skill(s).",
      );
      expect(host.querySelector('[role="alert"]')?.textContent).toBe(
        "Could not update b: offline",
      );
      expect(buttonIn(host, "Update all")).toBeUndefined();
      await openSkill(host);
      await clickButton(host, "Back");
      expect(host.textContent).not.toContain("Could not update b: offline");
    },
    update,
  );
});

test("modified official skills offer confirmed reset and only linked copies allow uninstall", async () => {
  const { snapshot, skill, registration } = skillFixture();
  snapshot.clients.codex_cli = true;
  snapshot.records.codex.a = { skill, location: "old", files: {} };
  Object.assign(registration, {
    codex: true,
    codexLinked: true,
    codexResettable: true,
  });
  const path = String.raw`C:\Backups\Skill A`;
  const reset = mock((_cmd: string, _args: unknown) => ({ backups: [path] }));
  await withSkillsPage(
    snapshot,
    async (host) => {
      await openSkill(host);
      expect(buttonIn(host, "Uninstall")?.disabled).toBe(false);
      expect(buttonIn(host, "Install")).toBeUndefined();
      expect(buttonIn(host, "Update available")).toBeUndefined();
      const title = "Reset to official version";
      await clickButton(host, title);
      const dialog = () => document.body.querySelector('[role="dialog"]')!;
      expect(dialog().textContent).toContain(en.listen.skills.resetWarning);
      await clickButton(dialog(), "Cancel");
      expect(dialog()).toBeNull();
      expect(reset).not.toHaveBeenCalled();
      await clickButton(host, title);
      await clickButton(dialog(), title);
      expect(reset).toHaveBeenCalledWith("reset_listen_skill", {
        id: "a",
        agent: "codex",
      });
      expect(host.querySelector('[role="status"]')?.textContent).toContain(
        path,
      );
      registration.codexLinked = false;
      await act(async () => readSkillSnapshot());
      expect(buttonIn(host, "Uninstall")?.disabled).toBe(true);
      await clickButton(host, "Back");
      await clickButton(host, "My Skills");
      snapshot.cache.catalog.skills = [];
      await act(async () => readSkillSnapshot());
      await openSkill(host);
      expect(buttonIn(host, title)).toBeUndefined();
      await clickButton(host, "Back");
      snapshot.customSkills.push({
        id: "a",
        description: "Local",
        body: "Instructions",
      });
      await act(async () => readSkillSnapshot());
      await openSkill(host, "/a");
      expect(buttonIn(host, title)).toBeUndefined();
    },
    reset,
  );
});

test("Claude Code can reset a changed linked copy and repair a missing copy", async () => {
  const { snapshot, registration } = skillFixture();
  Object.assign(registration, {
    claudeCode: true,
    claudeCodeLinked: true,
    claudeCodeResettable: true,
  });
  const reset = mock((_cmd: string, _args: unknown) => ({ backups: [] }));
  await withSkillsPage(
    snapshot,
    async (host) => {
      await openSkill(host);
      expect(buttonIn(host, "Uninstall")?.disabled).toBe(false);
      expect(buttonIn(host, "Update available")).toBeUndefined();
      expect(buttonIn(host, "Install")).toBeUndefined();
      const title = "Reset to official version";
      await clickButton(host, title);
      await clickButton(document.body.querySelector('[role="dialog"]')!, title);
      expect(reset).toHaveBeenCalledWith("reset_listen_skill", {
        id: "a",
        agent: "claude-code",
      });
      expect(host.textContent).toContain(en.listen.skills.resetDoneNoBackup);
      registration.claudeCodeResettable = false;
      registration.claudeCodeLinked = false;
      await act(async () => readSkillSnapshot());
      expect(buttonIn(host, title)).toBeUndefined();
      expect(buttonIn(host, "Update available")?.disabled).toBe(false);
    },
    reset,
  );
});

test("Claude Code MCP status is reused across skills and rechecked on demand and after settings", async () => {
  const { snapshot, skill } = skillFixture();
  skill.mcp.push("get_meeting_overview");
  snapshot.cache.catalog.skills.push({ ...skill, id: "b", name: "Skill B" });
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const probe = mock(async (cmd: string) => {
    expect(cmd).toBe("get_mcp_status");
    await pending;
    return {
      codex: "installed",
      claudeCode: "not-installed",
      claudeDesktop: "unavailable",
    };
  });
  await withSkillsPage(
    snapshot,
    async (host) => {
      await openSkill(host);
      expect(host.textContent).toContain(en.listen.skills.unknown);
      expect(buttonIn(host, "Install")?.disabled).toBe(false);
      await act(async () => finish());
      expect(host.textContent).toContain("MCP is not configured.");
      await clickButton(host, "Back");
      await openSkill(host, "Skill B");
      expect(probe).toHaveBeenCalledTimes(1);
      await clickButton(host, "Check clients again");
      expect(probe).toHaveBeenCalledTimes(2);
      await clickButton(host, "MCP settings");
      expect(host.textContent).not.toContain("Open Codex MCP settings");
      await clickButton(host, "Back");
      expect(probe).toHaveBeenCalledTimes(4);
      expect(host.textContent).toContain("MCP is not configured.");
    },
    probe,
  );
});

test("catalog checks skip all IPC for fresh snapshots and refresh a stale catalog once", async () => {
  if (!globalThis.document) GlobalRegistrator.register();
  try {
    const { snapshot } = skillFixture();
    const commands: string[] = [];
    mockIPC(async (cmd) => {
      commands.push(cmd);
      if (cmd === "listen_skill_snapshot") return snapshot;
      if (cmd === "refresh_listen_skills")
        snapshot.cache.checked = Math.floor(Date.now() / 1000);
      else throw new Error(cmd);
    });
    await readSkillSnapshot();
    await checkSkillCatalog();
    expect(commands).toEqual(["listen_skill_snapshot"]);
    snapshot.cache.checked = 1;
    await readSkillSnapshot();
    commands.length = 0;
    await checkSkillCatalog();
    await checkSkillCatalog();
    expect(commands).toEqual([
      "refresh_listen_skills",
      "listen_skill_snapshot",
    ]);
  } finally {
    clearMocks();
    await GlobalRegistrator.unregister();
  }
});

test("a user-owned copy shadows the official entry and can be restored", async () => {
  const { snapshot } = skillFixture();
  snapshot.clients.codex_cli = true;
  snapshot.customSkills.push({ id: "a", description: "Local", body: "Mine" });
  const restore = mock((_cmd: string, _args: unknown) => undefined);
  await withSkillsPage(
    snapshot,
    async (host) => {
      // The catalog row marks the shadowed official entry instead of hiding it.
      expect(host.textContent).toContain(en.listen.skills.customized);
      await openSkill(host);
      expect(host.textContent).toContain(en.listen.skills.customizedNotice);
      // Installing the official copy again would duplicate the local one.
      expect(buttonIn(host, "Install")).toBeUndefined();
      const title = en.listen.skills.restoreOfficial;
      await clickButton(host, title);
      const dialog = () => document.body.querySelector('[role="dialog"]')!;
      expect(dialog().textContent).toContain(en.listen.skills.restoreWarning);
      await clickButton(dialog(), "Cancel");
      expect(dialog()).toBeNull();
      expect(restore).not.toHaveBeenCalled();
      await clickButton(host, title);
      await clickButton(dialog(), title);
      expect(restore).toHaveBeenCalledWith("restore_listen_skill", { id: "a" });
    },
    restore,
  );
});

test("My Skills groups by category and filters custom copies by status", async () => {
  const { snapshot, registration } = skillFixture();
  registration.claudeCode = true;
  snapshot.customSkills.push({
    id: "custom-one",
    description: "Mine",
    body: "Instructions",
  });
  await withSkillsPage(snapshot, async (host) => {
    await clickButton(host, "My Skills");
    // The user's own Skills are plain files, so My Skills points at the folder
    // they can hand to an agent.
    expect(host.querySelector(".skill-custom-dir")?.textContent).toContain(
      snapshot.customDir,
    );
    // Same category grouping as the catalog, so "My Skills" stays consistent
    // with "Browse" instead of splitting into custom and installed groups.
    const headings = Array.from(host.querySelectorAll("h3")).map(
      (heading) => heading.textContent,
    );
    expect(headings).toContain(
      `${en.listen.skills.other} · ${en.listen.skills.after}`,
    );
    expect(headings).toContain(
      `${en.listen.skills.meeting} · ${en.listen.skills.after}`,
    );
    // The status filter narrows the list to the user's own copies.
    const select = host.querySelectorAll<HTMLSelectElement>("select")[1];
    await act(async () => {
      select.value = "custom";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(host.textContent).toContain("/custom-one");
    expect(host.textContent).not.toContain("Skill A");
  });
});

test("skills navigation badge follows the number of updates", async () => {
  const { snapshot } = skillFixture();
  snapshot.updates.push("a", "b", "c");
  await withSkillsPage(
    snapshot,
    async (host) => {
      expect(
        host.querySelector('[aria-label="3 skill update(s) available"]')
          ?.textContent,
      ).toBe("3");
      snapshot.updates = [];
      await act(async () => readSkillSnapshot());
      expect(host.childNodes.length).toBe(0);
    },
    undefined,
    true,
  );
});
