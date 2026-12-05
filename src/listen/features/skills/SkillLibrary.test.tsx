import { expect, test, mock } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { createElement, act } from "react";
import { createRoot } from "react-dom/client";
import { Simulate } from "react-dom/test-utils";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { mockIPC, clearMocks } from "@tauri-apps/api/mocks";
import en from "../../../../handy_core/src/i18n/locales/en/translation.json";

test("a history user can recover from offline refresh, install and copy a scoped prompt", async () => {
  GlobalRegistrator.register();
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
    clients: { codex_cli: true, codex_desktop: false, claude_desktop: false, claude_code: true },
    registrations: {},
    customSkills: [] as Array<{id: string; description: string; body: string}>,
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
      snapshot.customSkills.push((args as {skill: {id: string; description: string; body: string}}).skill);
      return;
    }
    throw new Error(cmd);
  });
  mock.module("../mcp-settings/McpSettingsModule", () => ({
    McpSettingsModule: () => null,
  }));
  const { SkillLibrary } = await import("./SkillLibrary");
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const click = async (label: string) => {
    const buttons = Array.from(host.querySelectorAll("button"));
    if(label==="Back") buttons.reverse();
    const button =
      buttons.find((b) => b.textContent === label) ??
      buttons.find((b) => b.textContent?.includes(label));
    expect(button).toBeDefined();
    await act(async () => button!.click());
  };
  try {
    await act(async () =>
      root.render(
        createElement(SkillLibrary, {
          recording: { id: 42, title: "Private title", mode: "meeting" },
        }),
      ),
    );
    expect(host.textContent).toContain("Meeting recap");
    expect(host.textContent).not.toContain("Working…");
    expect(checks).toBe(1);
    expect(host.textContent).not.toContain("Live only");
    await click("Browse");
    expect(checks).toBe(1);
    expect(host.textContent).toContain("Meeting recap");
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
    await click("Back");
    await click("Meeting recap");
    await click("View prompt");
    expect(host.querySelector("pre")?.textContent).toBe("Summarize decisions.");
    await click("Copy prompt");
    expect(await navigator.clipboard.readText()).toBe("Summarize decisions.");
    await click("MCP settings");
    await click("Back");
    expect(host.textContent).toContain("Configured. Verify in the agent.");
    await click("Install and continue");
    const claudeCode = Array.from(host.querySelectorAll("label")).find((e) =>
      e.textContent?.includes("claude-code"),
    )?.querySelector("input");
    expect(claudeCode).toBeDefined();
    await act(async () => claudeCode!.click());
    expect(host.textContent).toContain("separate from any Claude plugin");
    expect(Array.from(host.querySelectorAll("button")).some((b) => b.textContent === "Uninstall")).toBe(false);
    const codex = Array.from(host.querySelectorAll("label")).find((e) =>
      e.textContent?.trim() === "codex",
    )?.querySelector("input");
    await act(async () => codex!.click());
    const prompt = host.querySelector("textarea")!.value;
    expect(prompt).toContain("42");
    expect(prompt).toContain("recap");
    expect(prompt).not.toContain("Private title");
    const original = navigator.clipboard.writeText.bind(navigator.clipboard);
    navigator.clipboard.writeText = async () => {
      throw new Error("clipboard unavailable");
    };
    await click("Copy prompt");
    expect(host.textContent).toContain("clipboard unavailable");
    expect(host.querySelector("textarea")?.value).toBe(prompt);
    navigator.clipboard.writeText = original;
    snapshot.clients.codex_desktop = true;
    await click("Check clients again");
    await click("Copy prompt and open agent");
    expect(host.textContent).toContain("open_listen_skill_agent");
    expect(host.textContent).toContain("Prompt copied");
    expect(await navigator.clipboard.readText()).toBe(prompt);
    unpublished = true;
    await act(async () =>
      root.render(createElement(SkillLibrary, { key: "empty" })),
    );
    expect(checks).toBe(1);
    const { readSkillSnapshot } = await import("./skillCatalogStore");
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
    await act(async () => {
      for (const [field, value] of [[fields[0], "personal-example"], [fields[1], "Personal description"], [fields[2], "Personal instructions"]] as const) {
        const prototype = field instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
        Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(field, value);
        Simulate.change(field, { target: { value } } as never);
      }
    });
    await click("Save Skill");
    expect(snapshot.customSkills[0]?.id).toBe("personal-example");
    expect(host.textContent).toContain("Your local Skill");
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
});
