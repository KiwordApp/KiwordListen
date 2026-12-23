import { expect, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { Simulate } from "react-dom/test-utils";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import en from "../../../../handy_core/src/i18n/locales/en/translation.json";
import type { ContactEntry } from "@/bindings";

const kevinWork: ContactEntry = {
  id: 1,
  name: "Kevin",
  kind: "person",
  is_self: false,
  emails: ["kevin@acme.com"],
};
const kevinHome: ContactEntry = {
  id: 2,
  name: "Kevin",
  kind: "person",
  is_self: false,
  emails: ["kevin.personal@gmail.com"],
};

async function setField(el: Element, value: string) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, value);
  await act(async () => {
    Simulate.change(el, { target: { value } } as never);
  });
}

async function clickButton(scope: Element, text: string) {
  const button = Array.from(scope.querySelectorAll("button")).find(
    (candidate) => candidate.textContent?.includes(text),
  );
  expect(button).toBeDefined();
  await act(async () => button!.click());
  return button!;
}

async function withAssignDialog(
  verify: (host: HTMLElement) => Promise<void>,
  onCommand: (cmd: string, args: unknown) => unknown = (cmd) => {
    throw new Error(cmd);
  },
) {
  if (!globalThis.document) GlobalRegistrator.register();
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  try {
    await i18n
      .use(initReactI18next)
      .init({ lng: "en", resources: { en: { translation: en } } });
    mockWindows("main");
    mockIPC(
      async (cmd, args) => {
        if (cmd === "list_listen_speakers") return [kevinWork, kevinHome];
        return onCommand(cmd, args);
      },
      { shouldMockEvents: true },
    );
    const { SpeakerAssignDialog } = await import("./MeetingSpeakers");
    await act(async () =>
      root.render(
        createElement(SpeakerAssignDialog, {
          meetingId: 42,
          segmentIds: [100],
          onClose: () => {},
        }),
      ),
    );
    // The directory loads in an effect; give the resolved promise and its state
    // update a tick to flush.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
    await verify(host);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
}

test("assigning a cluster picks the selected Kevin by id even when two share the name", async () => {
  const assignments: Array<{ name: string; personId: number | null }> = [];
  await withAssignDialog(
    async () => {
      const scope = document.body;
      // The dialog portals to the body; both Kevins are listed with their email
      // disambiguator so the user can tell them apart before clicking.
      expect(scope.textContent).toContain("kevin@acme.com");
      expect(scope.textContent).toContain("kevin.personal@gmail.com");
      // Pick the personal Kevin by its email context.
      await clickButton(scope, "kevin.personal@gmail.com");
      expect(assignments).toEqual([{ name: "Kevin", personId: 2 }]);
    },
    (cmd, args) => {
      if (cmd === "listen_assign_meeting_segments") {
        const a = args as { name: string; personId: number | null };
        assignments.push({ name: a.name, personId: a.personId });
        return null;
      }
      throw new Error(cmd);
    },
  );
});
