import { expect, test } from "bun:test";
import type { SkillRegistration, SkillSnapshot } from "@/bindings";
import {
  findSkillMention,
  insertSkillInvocation,
  installedSkillsForAgent,
  invokeSkill,
  matchSkills,
  type AgentSkill,
} from "./agentSkills";

function registration(intact: {
  codexIntact?: boolean;
  claudeCodeIntact?: boolean;
}): SkillRegistration {
  return {
    codex: false,
    codexIntact: intact.codexIntact ?? false,
    claudeExport: false,
    claudeCode: false,
    claudeCodeIntact: intact.claudeCodeIntact ?? false,
    workbuddy: false,
    workbuddyIntact: false,
    codexLinked: false,
    claudeCodeLinked: false,
    workbuddyLinked: false,
    codexUpdate: false,
    claudeCodeUpdate: false,
    workbuddyUpdate: false,
    codexResettable: false,
    claudeCodeResettable: false,
    workbuddyResettable: false,
  };
}

function snapshot(): SkillSnapshot {
  return {
    cache: {
      release: 1,
      etag: null,
      checked: 1,
      catalog: {
        schemaVersion: 1,
        categories: ["meeting", "learning"],
        skills: [
          {
            id: "meeting-recap",
            version: "1.0.0",
            name: "Meeting recap",
            description: "Summarize a meeting",
            category: "meeting",
            group: "after",
            agents: ["codex", "claude-code"],
            mcp: [],
            url: "",
            sha256: "a",
          },
          {
            id: "lecture-notes",
            version: "1.0.0",
            name: "Lecture notes",
            description: "Take notes",
            category: "learning",
            group: "after",
            agents: ["codex"],
            mcp: [],
            url: "",
            sha256: "b",
          },
        ],
      },
    },
    records: { codex: {}, claude_exports: {} },
    intact: [],
    updates: [],
    newZips: [],
    registrations: {
      "meeting-recap": registration({
        codexIntact: true,
        claudeCodeIntact: true,
      }),
      "lecture-notes": registration({ claudeCodeIntact: true }),
      "my-skill": registration({ codexIntact: true }),
    },
    clients: {
      codex_cli: true,
      codex_desktop: false,
      claude_desktop: false,
      claude_code: true,
      workbuddy: false,
    },
    mcp: {},
    customSkills: [{ id: "my-skill", description: "Mine", body: "# mine" }],
    customDir: "/tmp/skills",
  };
}

test("installed skills follow per-agent registration and invocation syntax", () => {
  const data = snapshot();
  expect(invokeSkill("codex", "meeting-recap")).toBe("$meeting-recap");
  expect(invokeSkill("claude", "meeting-recap")).toBe("/meeting-recap");
  expect(invokeSkill("gemini", "meeting-recap")).toBe("meeting-recap");

  expect(installedSkillsForAgent(data, "codex")).toEqual([
    {
      id: "meeting-recap",
      name: "Meeting recap",
      description: "Summarize a meeting",
    },
    { id: "my-skill", name: "$my-skill", description: "Mine" },
  ]);
  expect(installedSkillsForAgent(data, "claude")).toEqual([
    {
      id: "meeting-recap",
      name: "Meeting recap",
      description: "Summarize a meeting",
    },
    { id: "lecture-notes", name: "Lecture notes", description: "Take notes" },
  ]);
  expect(installedSkillsForAgent(data, "gemini")).toEqual([]);
  expect(installedSkillsForAgent(undefined, "codex")).toEqual([]);
});

test("skills match by id or name, case-insensitively", () => {
  const skills: AgentSkill[] = [
    { id: "meeting-recap", name: "Meeting recap", description: "" },
    { id: "lecture-notes", name: "Lecture notes", description: "" },
  ];
  expect(matchSkills(skills, "")).toEqual(skills);
  expect(matchSkills(skills, "MEET").map((skill) => skill.id)).toEqual([
    "meeting-recap",
  ]);
  expect(matchSkills(skills, "notes").map((skill) => skill.id)).toEqual([
    "lecture-notes",
  ]);
});

test("finds the active @ mention token around the caret", () => {
  expect(findSkillMention("@", 1)).toEqual({ start: 0, query: "" });
  expect(findSkillMention("please @meet", 12)).toEqual({
    start: 7,
    query: "meet",
  });
  expect(findSkillMention("用@meeting", 9)).toEqual({
    start: 1,
    query: "meeting",
  });
  expect(findSkillMention("email a@b.com", 13)).toBeNull();
  expect(findSkillMention("@meet later", 11)).toBeNull();
  expect(findSkillMention("no mention", 10)).toBeNull();
});

test("inserts an invocation in place of a mention or at the caret", () => {
  expect(
    insertSkillInvocation("run @meet", 9, "codex", "meeting-recap", {
      start: 4,
      query: "meet",
    }),
  ).toEqual({ value: "run $meeting-recap ", caret: 19 });

  expect(
    insertSkillInvocation(
      "hello world",
      5,
      "claude",
      "meeting-recap",
      null,
    ),
  ).toEqual({ value: "hello /meeting-recap  world", caret: 21 });

  expect(
    insertSkillInvocation("", 0, "codex", "meeting-recap", null),
  ).toEqual({ value: "$meeting-recap ", caret: 15 });
});
