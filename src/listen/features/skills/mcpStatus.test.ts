import { expect, test } from "bun:test";
import { claudeCodeMcpLabel } from "./mcpStatus";

for (const [code, desktop, expected] of [
  ["installed", "unavailable", "configured"],
  ["not-installed", "installed", "unconfigured"],
  ["diverged", "installed", "unconfigured"],
  ["unavailable", "installed", "configured"],
  ["unavailable", "not-installed", "unknown"],
  ["unavailable", "diverged", "unknown"],
  ["unavailable", "unavailable", "unknown"],
] as const) {
  test(`Claude Code ${code} with Desktop ${desktop} is ${expected}`, () => {
    expect(claudeCodeMcpLabel(code, desktop)).toBe(expected);
  });
}
