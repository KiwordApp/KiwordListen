// Pure mapping between stored summary sections and editor blocks (design:
// Summary Mapping). The codec is injected so this module is unit-testable
// without a DOM; only the lazy editor chunk imports BlockNote through it.

import type { SummarySection } from "@/bindings";
import type { KiwordCodec, KwBlock } from "@listen/ui/utils/kiwordMarkdown";

/** Per-section snapshot taken at load time. When a saved section matches an
 *  unused baseline by title and serialized content, the stored content string
 *  is reused verbatim so untouched sections keep their stored bytes. */
export interface SectionBaseline {
  title: string;
  /** The section's content blocks serialized at load time. */
  content: string;
  original: SummarySection;
  used: boolean;
}

// Plain text of a heading's inline content (links contribute their text).
function inlinePlainText(content: KwBlock["content"]): string {
  if (!Array.isArray(content)) return "";
  let text = "";
  for (const node of content) {
    if (node.type === "text") {
      text += node.text;
    } else if (node.type === "link") {
      text += inlinePlainText(node.content);
    }
  }
  return text;
}

// Converts stored sections into editor blocks: the title becomes a plain-text
// H2 (no markdown parsing), the content is parsed through the codec with
// top-level H1/H2 demoted to H3 so only titles are H2. A first section with
// an empty title renders without a heading.
export function sectionsToBlocks(
  sections: SummarySection[],
  codec: KiwordCodec,
): KwBlock[] {
  const blocks: KwBlock[] = [];
  for (const section of sections) {
    if (section.title) {
      blocks.push({
        id: crypto.randomUUID(),
        type: "heading",
        // BlockNote's defaultProps plus the heading level.
        props: {
          backgroundColor: "default",
          textColor: "default",
          textAlignment: "left",
          level: 2,
        },
        content: [{ type: "text", text: section.title, styles: {} }],
        children: [],
      });
    }
    const content = section.content ? codec.markdownToBlocks(section.content) : [];
    for (const block of content) {
      if (block.type === "heading" && block.props.level <= 2) {
        // Props are readonly in the type; swap in a demoted copy instead.
        block.props = { ...block.props, level: 3 };
      }
    }
    blocks.push(...content);
  }
  return blocks;
}

// Serializes each section's content at load time as its baseline.
export function sectionBaselines(
  sections: SummarySection[],
  codec: KiwordCodec,
): SectionBaseline[] {
  return sections.map((section) => {
    const blocks = section.content ? codec.markdownToBlocks(section.content) : [];
    return {
      title: section.title,
      content: blocks.length > 0 ? codec.blocksToMarkdown(blocks) : "",
      original: section,
      used: false,
    };
  });
}

// Splits the document at top-level H2 blocks: the heading's plain text is the
// title and its children join the following content. Blocks before the first
// H2 form a leading section with an empty title.
function splitAtHeadings(blocks: KwBlock[]): { title: string; blocks: KwBlock[] }[] {
  const groups: { title: string; blocks: KwBlock[] }[] = [];
  let current: { title: string; blocks: KwBlock[] } = { title: "", blocks: [] };
  let sawHeading = false;
  for (const block of blocks) {
    if (block.type === "heading" && block.props.level === 2) {
      // An empty leading group (document starts with an H2) is dropped.
      if (sawHeading || current.blocks.length > 0) groups.push(current);
      current = { title: inlinePlainText(block.content), blocks: [...block.children] };
      sawHeading = true;
    } else {
      current.blocks.push(block);
    }
  }
  if (sawHeading || current.blocks.length > 0) groups.push(current);
  return groups;
}

// Converts editor blocks back into sections. A group matching an unused
// baseline (title and serialized content) reuses the stored section verbatim;
// only edited groups are re-serialized.
export function blocksToSections(
  blocks: KwBlock[],
  codec: KiwordCodec,
  baselines: SectionBaseline[],
): SummarySection[] {
  return splitAtHeadings(blocks).map((group) => {
    const serialized =
      group.blocks.length > 0 ? codec.blocksToMarkdown(group.blocks) : "";
    const hit = baselines.find(
      (b) => !b.used && b.title === group.title && b.content === serialized,
    );
    if (hit) {
      hit.used = true;
      return hit.original;
    }
    return { title: group.title, content: serialized };
  });
}
