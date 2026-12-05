import { describe, expect, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";

// BlockNote's markdown parser needs a DOM. Bun test runs without one, so
// register happy-dom globals before the codec is first used.
if (!globalThis.document) {
  await GlobalRegistrator.register();
}

import { blocksToMarkdown, markdownToBlocks } from "./kiwordMarkdown";

function roundTrip(markdown: string): string {
  return blocksToMarkdown(markdownToBlocks(markdown));
}

describe("kiwordMarkdown codec", () => {
  test("literal angle brackets survive a round trip", () => {
    const markdown = "Decision is <TBD> and the API returns List<String>";
    expect(roundTrip(markdown)).toBe(markdown);
  });

  test("multi-paragraph plain text survives a round trip", () => {
    const markdown = "first paragraph\n\nsecond paragraph";
    expect(roundTrip(markdown)).toBe(markdown);
  });

  test("soft line breaks are stable after a second round trip", () => {
    const first = roundTrip("line one\nline two");
    const second = roundTrip(first);
    expect(second).toBe(first);
  });

  test("bullet lists are stable after a second round trip", () => {
    const first = roundTrip("- item one\n- item two");
    const second = roundTrip(first);
    expect(second).toBe(first);
  });

  test("fenced code keeps <div> and heading markers verbatim", () => {
    const markdown = "```text\n<div>\n## x\n</div>\n```";
    const first = roundTrip(markdown);
    const second = roundTrip(first);
    expect(first).toBe(markdown);
    expect(second).toBe(first);
  });
});
