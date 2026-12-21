import { describe, expect, test } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";

// The codec's markdown parser needs a DOM. Bun test runs without one, so
// register happy-dom globals before the codec is first used.
if (!globalThis.document) {
  await GlobalRegistrator.register();
}

import {
  blocksToHTML,
  blocksToMarkdown,
  markdownToBlocks,
  type KwBlock,
} from "../../ui/utils/kiwordMarkdown";
import {
  blocksToSections,
  sectionBaselines,
  sectionsToBlocks,
} from "./summarySections";

const codec = { markdownToBlocks, blocksToMarkdown, blocksToHTML };

// Overwrites the text of a block's first inline text node (test helper).
function setText(block: KwBlock, text: string): void {
  const node = Array.isArray(block.content) ? block.content[0] : undefined;
  if (node?.type !== "text") throw new Error("block has no text node");
  node.text = text;
}

describe("sectionsToBlocks", () => {
  test("section titles become plain-text H2 headings", () => {
    const blocks = sectionsToBlocks(
      [{ title: "Goals & **targets**", content: "Body text" }],
      codec,
    );
    expect(blocks).toHaveLength(2);
    const titleBlock = blocks[0];
    if (titleBlock.type !== "heading") throw new Error("expected heading block");
    expect(titleBlock.props.level).toBe(2);
    // The title is a single literal text node, never markdown-parsed.
    expect(blocks[0].content).toEqual([
      { type: "text", text: "Goals & **targets**", styles: {} },
    ]);
  });

  test("a first section with an empty title has no leading heading", () => {
    const blocks = sectionsToBlocks([{ title: "", content: "Intro" }], codec);
    expect(blocks).toHaveLength(1);
    expect(blocks[0].type).toBe("paragraph");
  });

  test("content headings are demoted so only titles are H2", () => {
    const blocks = sectionsToBlocks(
      [{ title: "T", content: "# One\n\n## Two\n\n### Three" }],
      codec,
    );
    const levels = blocks
      .filter((block) => block.type === "heading")
      .map((block) => block.props.level);
    expect(levels).toEqual([2, 3, 3, 3]);
  });
});

describe("blocksToSections", () => {
  test("splits at top-level H2 with a leading untitled section", () => {
    const blocks = [
      ...markdownToBlocks("Lead-in"),
      ...markdownToBlocks("## First\n\nAlpha"),
      ...markdownToBlocks("## Second\n\nBeta"),
    ];
    expect(blocksToSections(blocks, codec, [])).toEqual([
      { title: "", content: "Lead-in" },
      { title: "First", content: "Alpha" },
      { title: "Second", content: "Beta" },
    ]);
  });

  test("H2 children join the following section content", () => {
    const heading = markdownToBlocks("## Title")[0];
    heading.children = markdownToBlocks("child note");
    const blocks = [heading, ...markdownToBlocks("Body")];
    expect(blocksToSections(blocks, codec, [])).toEqual([
      { title: "Title", content: "child note\n\nBody" },
    ]);
  });

  test("an empty document produces no sections", () => {
    expect(blocksToSections([], codec, [])).toEqual([]);
  });
});

describe("untouched section preservation", () => {
  const sections = [
    { title: "", content: "Intro line" },
    { title: "Goals", content: "Alpha\n\n- x\n- y" },
    { title: "Decisions", content: "Beta" },
  ];

  test("a full round trip reuses the stored sections verbatim", () => {
    const baselines = sectionBaselines(sections, codec);
    const blocks = sectionsToBlocks(sections, codec);
    const result = blocksToSections(blocks, codec, baselines);
    // Reference equality proves the stored objects (and their stored bytes)
    // were reused, not re-serialized.
    expect(result[0]).toBe(sections[0]);
    expect(result[1]).toBe(sections[1]);
    expect(result[2]).toBe(sections[2]);
  });

  test("an edited section is re-serialized while neighbors stay preserved", () => {
    const baselines = sectionBaselines(sections, codec);
    const blocks = sectionsToBlocks(sections, codec);
    const alpha = blocks.find(
      (block) =>
        block.type === "paragraph" &&
        Array.isArray(block.content) &&
        block.content[0]?.type === "text" &&
        block.content[0].text === "Alpha",
    );
    if (!alpha) throw new Error("paragraph not found");
    setText(alpha, "Alpha edited");
    const result = blocksToSections(blocks, codec, baselines);
    expect(result[0]).toBe(sections[0]);
    // Re-serialization normalizes bullet markers to BlockNote's exporter
    // style ("* "), which is what section baselines store too.
    expect(result[1]).toEqual({ title: "Goals", content: "Alpha edited\n\n* x\n* y" });
    expect(result[2]).toBe(sections[2]);
  });

  test("a section with empty content is preserved", () => {
    const sparse = [
      { title: "Empty", content: "" },
      { title: "Full", content: "Body" },
    ];
    const baselines = sectionBaselines(sparse, codec);
    const blocks = sectionsToBlocks(sparse, codec);
    const result = blocksToSections(blocks, codec, baselines);
    expect(result[0]).toBe(sparse[0]);
    expect(result[1]).toBe(sparse[1]);
  });
});
