import { expect, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import en from "../../../../handy_core/src/i18n/locales/en/translation.json";
import type { McpStatusSnapshot } from "@/bindings";
import { McpSettingsModule } from "./McpSettingsModule";

test("batch setup retries only missing agents and never replaces a changed entry", async () => {
  // Test files share one process, so register happy-dom only when it is absent.
  if (!globalThis.document) GlobalRegistrator.register();
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  await i18n
    .use(initReactI18next)
    .init({ lng: "en", resources: { en: { translation: en } } });
  const snapshot: McpStatusSnapshot = {
    codex: "not-installed",
    claudeCode: "not-installed",
    claudeDesktop: "diverged",
    workbuddy: "unavailable",
  };
  const writes: string[] = [];
  mockIPC(async (cmd, args) => {
    if (cmd === "get_mcp_status") return { ...snapshot };
    expect(args).toEqual({ replace: false });
    writes.push(cmd);
    if (cmd === "connect_listen_codex") snapshot.codex = "installed";
    else if (cmd === "connect_listen_claude_code") {
      if (writes.length === 2)
        throw { kind: "unexpected", detail: { message: "busy" } };
      snapshot.claudeCode = "installed";
    } else throw new Error(cmd);
  });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const click = async (label: string) => {
    // Modals portal to document.body, outside `host`, so search the whole body.
    const button = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent === label || b.getAttribute("aria-label") === label,
    );
    expect(button).toBeDefined();
    await act(async () => button!.click());
  };
  try {
    await act(async () =>
      root.render(<McpSettingsModule invocation="$recap" />),
    );
    await click("Choose agent");
    await click("Configure all available agents (2)");
    expect(host.textContent).toContain("Claude Code: busy");
    await click("Choose agent");
    await click("Configure all available agents (1)");
    expect(writes).toEqual([
      "connect_listen_codex",
      "connect_listen_claude_code",
      "connect_listen_claude_code",
    ]);
    await click("Copy skill command");
    expect(await navigator.clipboard.readText()).toBe("$recap");
    await click("Choose agent");
    await click("Claude Desktop · Needs repair");
    await click("Repair Claude Desktop");
    await click("Cancel");
    expect(writes.length).toBe(3);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
});
