import { expect, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { createElement, act } from "react";
import { createRoot } from "react-dom/client";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { mockIPC, clearMocks } from "@tauri-apps/api/mocks";
import en from "../../../../handy_core/src/i18n/locales/en/translation.json";
import type { SkillSnapshot } from "@/bindings";
import { readSkillSnapshot } from "./skillCatalogStore";

test("the picker copies the installed command and links to the plaza", async () => {
  // Test files share one process, so register happy-dom only when it is absent.
  if (!globalThis.document) GlobalRegistrator.register();
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  await i18n
    .use(initReactI18next)
    .init({ lng: "en", resources: { en: { translation: en } } });
  const skill = {
    id: "recap",
    name: "Meeting recap",
    description: "Decisions",
    version: "1.1.0",
    category: "meeting",
    group: "after",
    agents: ["codex"],
    mcp: [] as string[],
    url: "",
    sha256: "recap-v1",
  };
  const snapshot: SkillSnapshot = {
    cache: {
      checked: Math.floor(Date.now() / 1000),
      release: 1,
      etag: null,
      catalog: { schemaVersion: 1, categories: ["meeting"], skills: [skill] },
    },
    records: { codex: {}, claude_exports: {} },
    clients: {
      codex_cli: true,
      codex_desktop: false,
      claude_desktop: false,
      claude_code: false,
      workbuddy: false,
    },
    registrations: {},
    customSkills: [],
    customDir: "/home/user/kiword/listen/skills",
    mcp: {},
    intact: ["recap"],
    updates: [],
    newZips: [],
  };
  let configured = false;
  mockIPC(async (cmd) => {
    if (cmd === "get_mcp_status")
      return {
        codex: configured ? "installed" : "not-installed",
        claudeCode: "unavailable",
        claudeDesktop: "unavailable",
        workbuddy: "unavailable",
      };
    if (cmd === "connect_listen_codex") {
      configured = true;
      return;
    }
    if (cmd === "listen_skill_snapshot") return snapshot;
    if (cmd === "refresh_listen_skills") throw new Error("offline");
    throw new Error(cmd);
  });
  const { SkillPicker } = await import("./SkillPicker");
  // The catalog store is module-wide, so publish this file's snapshot directly
  // instead of relying on the memoized first warm.
  await act(async () => {
    await readSkillSnapshot();
  });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const find = (text: string) =>
    Array.from(host.querySelectorAll("button")).find((b) =>
      b.textContent?.includes(text),
    );
  let jumps = 0;
  try {
    await act(async () =>
      root.render(
        createElement(SkillPicker, {
          recording: { id: 42, mode: "meeting", title: "Weekly sync" },
          onOpenSkills: () => {
            jumps++;
          },
        }),
      ),
    );
    await act(async () => find("Use a skill")!.click());
    expect(host.textContent).toContain("Weekly sync");
    const row = find("Meeting recap")!;
    expect(row).toBeDefined();
    await act(async () => row.click());
    // Codex reads $name, so the copied command carries the "$" prefix.
    const copied = await navigator.clipboard.readText();
    expect(copied).toContain("$recap");
    expect(copied).toContain("42");
    expect(host.textContent).toContain(en.listen.skills.promptCopied);
    await act(async () => find(en.listen.skills.others)!.click());
    expect(jumps).toBe(1);
    await act(async () => find("Use a skill")!.click());
    await navigator.clipboard.writeText("");
    skill.mcp.push("get_live_transcript");
    await act(async () => readSkillSnapshot());
    await act(async () => find("Use a skill")!.click());
    await act(async () => find("Meeting recap")!.click());
    // McpSetup is lazy-loaded: the dynamic import settles on a macrotask, so pump
    // the event loop until its chunk resolves before asserting its copy.
    for (let i = 0; i < 5 && !host.textContent?.includes("Configure Codex"); i++)
      await act(async () => new Promise((resolve) => setTimeout(resolve, 0)));
    expect(host.textContent).toContain("Configure Codex");
    await act(async () => find("Configure Codex")!.click());
    await act(async () => find("Copy skill command")!.click());
    expect(await navigator.clipboard.readText()).toBe(copied);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
});
