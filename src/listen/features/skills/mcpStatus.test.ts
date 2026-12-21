import { expect, test } from "bun:test";
import { mcpLabel } from "./mcpStatus";

for (const [status, expected] of [
  ["installed", "configured"],
  ["not-installed", "unconfigured"],
  ["diverged", "unconfigured"],
  ["unavailable", "unknown"],
  [undefined, "unknown"],
] as const) {
  test(`MCP registration ${status} is ${expected}`, () => {
    expect(mcpLabel(status)).toBe(expected);
  });
}
