import { expect, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { Simulate } from "react-dom/test-utils";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import en from "../../../../handy_core/src/i18n/locales/en/translation.json";
import type { CompanyDetail, PersonOverview } from "@/bindings";

const person: PersonOverview = {
  id: 1,
  name: "Ada",
  kind: "person",
  is_self: false,
  emails: ["ada@acme.com"],
  companies: ["acme.com"],
  meeting_count: 1,
  open_task_count: 1,
};

function companyFixture(): CompanyDetail {
  return {
    id: 1,
    domain: "acme.com",
    name: "Acme",
    notes: "",
    people: [{ id: 1, name: "Ada" }],
    meetings: [
      {
        id: 11,
        mode: "meeting",
        title: "Acme sync",
        started_at: Date.UTC(2026, 0, 2, 9),
        ended_at: null,
        segment_count: 3,
        folder_id: null,
      },
    ],
    tasks: [
      {
        id: 5,
        meeting_id: 11,
        text: "Send the deck",
        assignee: "Ada",
        requester: null,
        due_at: null,
      },
    ],
  };
}

// Drive a controlled field the way a real keystroke would: set the value
// through the prototype setter, then let React observe the change.
async function setField(el: Element, value: string) {
  const prototype =
    el instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(el, value);
  await act(async () => {
    Simulate.change(el, { target: { value } } as never);
  });
}

async function clickButton(scope: Element, text: string) {
  const button = Array.from(scope.querySelectorAll("button")).find(
    (candidate) => candidate.textContent === text,
  );
  expect(button).toBeDefined();
  await act(async () => button!.click());
  return button!;
}

async function withPeoplePage(
  company: CompanyDetail,
  verify: (host: HTMLElement) => Promise<void>,
  onCommand: (cmd: string, args: unknown) => unknown = (cmd) => {
    throw new Error(cmd);
  },
  people: PersonOverview[] = [person],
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
    // mockWindows keeps tauri's window lookups alive; mock events so the
    // speakers-changed subscription resolves without a real backend.
    mockWindows("main");
    mockIPC(
      async (cmd, args) => {
        if (cmd === "list_listen_people") return people;
        if (cmd === "get_listen_company") return company;
        return onCommand(cmd, args);
      },
      { shouldMockEvents: true },
    );
    const { PeopleModule } = await import("./PeopleModule");
    await act(async () => root.render(createElement(PeopleModule)));
    await act(async () => {});
    await verify(host);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    clearMocks();
    await GlobalRegistrator.unregister();
  }
}

test("a company chip opens a view listing its people, meetings and open items", async () => {
  const company = companyFixture();
  await withPeoplePage(company, async (host) => {
    expect(host.textContent).toContain("Ada");
    await clickButton(host, "acme.com");
    expect(host.textContent).toContain("Acme");
    // People, meetings and open action items each render from the fixture.
    expect(host.textContent).toContain(en.listen.company.peopleLabel);
    expect(host.textContent).toContain("Send the deck");
    expect(host.textContent).toContain("Acme sync");
  });
});

test("the company filter can open the selected company", async () => {
  const company = companyFixture();
  await withPeoplePage(company, async (host) => {
    const select = host.querySelector<HTMLSelectElement>(
      'select[aria-label="' + en.listen.people.companyFilter + '"]',
    )!;
    await act(async () => {
      select.value = "acme.com";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await clickButton(host, en.listen.company.view);
    expect(host.textContent).toContain("Ada");
    expect(host.textContent).toContain("Acme sync");
  });
});

test("editing a company persists the name and notes and refreshes the header", async () => {
  const company = companyFixture();
  const updates: Array<Record<string, unknown>> = [];
  await withPeoplePage(
    company,
    async (host) => {
      await clickButton(host, "acme.com");
      await clickButton(host, en.listen.company.edit);
      // The edit form is portalled to the body.
      await setField(
        document.body.querySelector("#listen-company-name")!,
        "Acme Corp",
      );
      await setField(
        document.body.querySelector("#listen-company-notes")!,
        "Key client",
      );
      await clickButton(document.body, en.listen.company.save);
      expect(updates).toHaveLength(1);
      expect(updates[0]).toEqual({
        domain: "acme.com",
        name: "Acme Corp",
        notes: "Key client",
      });
      // The view refetches, so the header shows the saved name.
      expect(host.textContent).toContain("Acme Corp");
      expect(host.textContent).toContain("Key client");
    },
    (cmd, args) => {
      if (cmd === "update_listen_company") {
        updates.push(args as Record<string, unknown>);
        company.name = "Acme Corp";
        company.notes = "Key client";
        return null;
      }
      throw new Error(cmd);
    },
  );
});

test("creating a person whose name already exists asks before adding a separate one", async () => {
  const kevin: PersonOverview = {
    id: 7,
    name: "Kevin",
    kind: "person",
    is_self: false,
    emails: ["kevin@acme.com"],
    companies: ["acme.com"],
    meeting_count: 0,
    open_task_count: 0,
  };
  const company = companyFixture();
  const creates: string[] = [];
  await withPeoplePage(
    company,
    async (host) => {
      // The existing Kevin is listed with its company disambiguator ready.
      expect(host.textContent).toContain("Kevin");
      await clickButton(host, en.listen.people.add);
      await setField(
        document.body.querySelector("#listen-person-name")!,
        "Kevin",
      );
      // Submitting a duplicate name must not create yet: it opens the confirm
      // modal instead.
      await clickButton(document.body, en.listen.speakers.createAction);
      expect(creates).toHaveLength(0);
      expect(document.body.textContent).toContain(
        en.listen.people.duplicateNameTitle,
      );
      // The existing Kevin's context is shown so the user can decide.
      expect(document.body.textContent).toContain("acme.com");
      // Confirming creates a separate person with the same display name.
      await clickButton(document.body, en.listen.people.createSeparate);
      expect(creates).toEqual(["Kevin"]);
    },
    (cmd, args) => {
      if (cmd === "create_listen_speaker") {
        creates.push((args as { name: string }).name);
        return 8;
      }
      throw new Error(cmd);
    },
    [kevin],
  );
});
