// Component tests for the Spaces sidebar and its Home filter (openspec:
// add-listen-company-and-spaces, tasks 4.1 and 4.2). They render the real shell
// against a mocked Tauri IPC, so the sidebar, its dialogs and the Home list
// interact exactly as they do at runtime.

import { expect, mock, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { Simulate } from "react-dom/test-utils";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import en from "../../../handy_core/src/i18n/locales/en/translation.json";
import type { MeetingSummary, Space } from "@/bindings";

// ListenApp reaches `@/components/Sidebar`, whose settings barrel pulls in
// `@/i18n`. That module uses Vite's `import.meta.glob`, which `bun test` can't
// evaluate. The settings sub-navigation is never rendered by these tests, so
// stub the module before ListenApp loads; the import below must stay dynamic so
// the mock is registered first.
mock.module("@/components/Sidebar", () => ({ SECTIONS_CONFIG: {} }));
// The agent chat brand icons resolve their assets through `import.meta.glob`,
// which `bun test` cannot evaluate; the icon itself is irrelevant here.
mock.module("@listen/features/agent-chat/AgentBrandIcon", () => ({
  AgentBrandIcon: () => null,
}));
const { ListenApp } = await import("./ListenApp");

// The backend the mocked IPC reads and mutates, plus a command log the tests
// assert against.
interface Backend {
  spaces: Space[];
  meetings: MeetingSummary[];
  calls: Array<{ cmd: string; args: unknown }>;
}

// Install a mock backend. Spaces and meeting-list commands are answered from
// `backend`; the settings and skill-catalog probes the shell makes on mount fall
// through to `undefined`, which their callers tolerate.
function installBackend(backend: Backend) {
  // The shell reads the current window/webview label, so the metadata has to
  // exist before it mounts.
  mockWindows("main");
  mockIPC(
    async (cmd, args) => {
      backend.calls.push({ cmd, args });
      switch (cmd) {
        case "list_listen_spaces":
          return backend.spaces.map((space) => ({ ...space }));
        case "create_listen_space": {
          const { name } = args as { name: string };
          const space = { id: 101 + backend.spaces.length, name };
          backend.spaces = [...backend.spaces, space];
          return space;
        }
        case "rename_listen_space": {
          const { spaceId, name } = args as { spaceId: number; name: string };
          backend.spaces = backend.spaces.map((space) =>
            space.id === spaceId ? { ...space, name } : space,
          );
          return null;
        }
        case "delete_listen_space": {
          const { spaceId } = args as { spaceId: number };
          backend.spaces = backend.spaces.filter(
            (space) => space.id !== spaceId,
          );
          return null;
        }
        case "set_listen_meeting_space": {
          const { meetingId, spaceId } = args as {
            meetingId: number;
            spaceId: number | null;
          };
          backend.meetings = backend.meetings.map((meeting) =>
            meeting.id === meetingId
              ? { ...meeting, folder_id: spaceId }
              : meeting,
          );
          return null;
        }
        case "list_listen_meetings":
          return backend.meetings.map((meeting) => ({ ...meeting }));
        case "search_listen_meetings":
          return backend.meetings.map((meeting) => ({
            meeting: { ...meeting },
            hits: [],
          }));
        case "get_listen_session_state":
          return {
            overlay_visible: false,
            mic_unavailable: false,
            capture_source: null,
            state: "idle" as const,
          };
        case "get_available_models":
          return [{ is_downloaded: true }];
        case "list_listen_capture_processes":
          return [];
        // The Home agent drawer mounts inside the shell and asks for its
        // catalog and conversations; none are available in these tests.
        case "listen_agent_list_catalog":
        case "listen_agent_refresh_catalog":
        case "listen_agent_list_sessions":
          return [];
        default:
          return undefined;
      }
    },
    { shouldMockEvents: true },
  );
}

async function mountShell(backend: Backend) {
  if (!globalThis.document) GlobalRegistrator.register();
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  await i18n
    .use(initReactI18next)
    .init({ lng: "en", resources: { en: { translation: en } } });
  installBackend(backend);
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  await act(async () => root.render(<ListenApp />));
  return { host, root };
}

async function teardown(
  host: HTMLElement,
  root: ReturnType<typeof createRoot>,
) {
  await act(async () => root.unmount());
  host.remove();
  clearMocks();
  await GlobalRegistrator.unregister();
}

function button(query: string, scope: ParentNode = document.body) {
  return [...scope.querySelectorAll("button")].find(
    (element) =>
      element.textContent?.trim() === query ||
      element.getAttribute("aria-label") === query,
  );
}

async function click(query: string, scope: ParentNode = document.body) {
  const target = button(query, scope);
  expect(target).toBeDefined();
  await act(async () => target!.click());
}

function lastCall(backend: Backend, cmd: string) {
  return [...backend.calls].reverse().find((call) => call.cmd === cmd);
}

// Toggle a capture-track checkbox (labelled "Microphone" / "App audio") in the
// dictation preflight. React fires onChange from the click on a checkbox.
async function setTrack(label: string, checked: boolean) {
  const input = [
    ...document.body.querySelectorAll<HTMLInputElement>(
      'input[type="checkbox"]',
    ),
  ].find((element) => element.closest("label")?.textContent?.trim() === label);
  expect(input).toBeDefined();
  if (input!.checked !== checked) {
    await act(async () => input!.click());
  }
}

// React tracks the last value it wrote, so a plain `input.value = x` would not
// fire onChange. Set through the prototype setter and let Simulate drive React.
async function fillName(value: string) {
  const input = document.body.querySelector<HTMLInputElement>(
    'input[aria-label="Space name"]',
  );
  expect(input).not.toBeNull();
  await act(async () => {
    Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )!.set!.call(input, value);
    Simulate.change(input!, { target: { value } } as never);
  });
}

test("the sidebar creates, renames and deletes Spaces but never touches My Notes", async () => {
  const backend: Backend = {
    spaces: [{ id: 1, name: "Work" }],
    meetings: [],
    calls: [],
  };
  const { host, root } = await mountShell(backend);
  try {
    // The built-in collection and the stored Space are both listed.
    expect(host.textContent).toContain("My Notes");
    expect(host.textContent).toContain("Work");

    // "My Notes" is the NULL folder, so it offers no options menu at all.
    expect(button("Space options for My Notes")).toBeUndefined();
    expect(button("Space options for Work")).toBeDefined();

    // Create: the typed name reaches the backend and the row appears.
    await click("New Space");
    await fillName("Reading");
    await click("Create");
    expect(lastCall(backend, "create_listen_space")?.args).toEqual({
      name: "Reading",
    });
    expect(host.textContent).toContain("Reading");

    // Rename: the prefilled dialog saves against the Space's id.
    await click("Space options for Work");
    await click("Rename");
    expect(
      document.body.querySelector<HTMLInputElement>(
        'input[aria-label="Space name"]',
      )?.value,
    ).toBe("Work");
    await fillName("Projects");
    await click("Save");
    expect(lastCall(backend, "rename_listen_space")?.args).toEqual({
      spaceId: 1,
      name: "Projects",
    });
    expect(host.textContent).toContain("Projects");
    expect(host.textContent).not.toContain("Work");

    // Delete: confirming drops the Space from the backend and the sidebar.
    await click("Space options for Projects");
    await click("Delete");
    await click("Delete");
    expect(lastCall(backend, "delete_listen_space")?.args).toEqual({
      spaceId: 1,
    });
    expect(host.textContent).not.toContain("Projects");
  } finally {
    await teardown(host, root);
  }
});

test("picking a Space narrows the Home list and Home restores every meeting", async () => {
  const now = Date.now();
  const backend: Backend = {
    spaces: [{ id: 1, name: "Work" }],
    meetings: [
      {
        id: 11,
        mode: "meeting",
        title: "Work sync",
        started_at: now - 3_600_000,
        ended_at: now - 3_000_000,
        segment_count: 2,
        folder_id: 1,
      },
      {
        id: 12,
        mode: "dictation",
        title: "Loose note",
        started_at: now - 7_200_000,
        ended_at: now - 6_900_000,
        segment_count: 1,
        folder_id: null,
      },
    ],
    calls: [],
  };
  const { host, root } = await mountShell(backend);
  try {
    // Home shows every meeting by default.
    expect(host.textContent).toContain("Work sync");
    expect(host.textContent).toContain("Loose note");

    // Selecting a Space narrows the list to that Space alone.
    await click("Work");
    expect(host.textContent).toContain("Work sync");
    expect(host.textContent).not.toContain("Loose note");

    // "My Notes" holds only the unfiled meeting.
    await click("My Notes");
    expect(host.textContent).toContain("Loose note");
    expect(host.textContent).not.toContain("Work sync");

    // Home clears the filter and the full list returns.
    await click("Home");
    expect(host.textContent).toContain("Work sync");
    expect(host.textContent).toContain("Loose note");
  } finally {
    await teardown(host, root);
  }
});

test("a dictation started inside a Space is filed there", async () => {
  const backend: Backend = {
    spaces: [{ id: 1, name: "Work" }],
    meetings: [],
    calls: [],
  };
  const { host, root } = await mountShell(backend);
  try {
    // Open the Space, then start a new dictation from within it.
    await click("Work");
    await click("New dictation");

    // A dictation only needs one track, so drop the app track to make the
    // session startable without picking a process.
    await setTrack("App audio", false);
    await click("Start transcription");

    // The Space opened before the start is filed on the new session (task 4.3).
    expect(lastCall(backend, "start_listen_session")?.args).toEqual({
      mode: "dictation",
      processId: null,
      folderId: 1,
    });
  } finally {
    await teardown(host, root);
  }
});

test("a meeting moves between Spaces from the list", async () => {
  const now = Date.now();
  const backend: Backend = {
    spaces: [
      { id: 1, name: "Work" },
      { id: 2, name: "Reading" },
    ],
    meetings: [
      {
        id: 21,
        mode: "meeting",
        title: "Standup",
        started_at: now - 1_000,
        ended_at: now,
        segment_count: 3,
        folder_id: 1,
      },
    ],
    calls: [],
  };
  const { host, root } = await mountShell(backend);
  try {
    await click("Work");
    expect(host.textContent).toContain("Standup");

    // The row's move menu offers every other Space; picking one refiles the
    // meeting, so it drops out of the Space we are viewing (task 4.3).
    const trigger = button("Move to Space");
    expect(trigger).toBeDefined();
    await act(async () => trigger!.click());
    await click("Reading", trigger!.parentElement!);

    expect(lastCall(backend, "set_listen_meeting_space")?.args).toEqual({
      meetingId: 21,
      spaceId: 2,
    });
    expect(host.textContent).not.toContain("Standup");
  } finally {
    await teardown(host, root);
  }
});
