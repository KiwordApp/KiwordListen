import {
  Block,
  BlockNoteEditor,
  BlockNoteSchema,
  defaultBlockSpecs,
  defaultStyleSpecs,
} from "@blocknote/core";

// Restricted schema: only the block and style types used by Listen notes and
// summaries. Picking a subset of the default specs keeps unsupported content
// (video and audio, tables, colors) from ever entering the editor or this
// codec. Images are the exception: a note may reference a local attachment,
// and BlockNote's markdown exporter/parser already round-trip `![alt](url)`.
export const schema = BlockNoteSchema.create({
  blockSpecs: {
    paragraph: defaultBlockSpecs.paragraph,
    heading: defaultBlockSpecs.heading,
    bulletListItem: defaultBlockSpecs.bulletListItem,
    numberedListItem: defaultBlockSpecs.numberedListItem,
    checkListItem: defaultBlockSpecs.checkListItem,
    quote: defaultBlockSpecs.quote,
    codeBlock: defaultBlockSpecs.codeBlock,
    divider: defaultBlockSpecs.divider,
    image: defaultBlockSpecs.image,
  },
  styleSpecs: {
    bold: defaultStyleSpecs.bold,
    italic: defaultStyleSpecs.italic,
    strike: defaultStyleSpecs.strike,
    code: defaultStyleSpecs.code,
  },
});

type KwEditor = BlockNoteEditor<
  typeof schema.blockSchema,
  typeof schema.inlineContentSchema,
  typeof schema.styleSchema
>;
export type KwBlock = Block<
  typeof schema.blockSchema,
  typeof schema.inlineContentSchema,
  typeof schema.styleSchema
>;
type KwInlineNode = NonNullable<KwBlock["content"]>[number];

// Literal `<` must never reach BlockNote's markdown parser: it treats
// `<...>` as inline or block HTML and swallows it (e.g. `<TBD>` would
// disappear). A private-use character cannot collide with any markdown
// syntax, so we swap every `<` for it before parsing and restore it in the
// parsed text afterwards. Stored markdown itself is never modified.
const LT_PLACEHOLDER = "\uE000";
const LT_RE = /</g;
const LT_PLACEHOLDER_RE = /\uE000/g;

let codecEditor: KwEditor | undefined;

// Created lazily and kept headless (never mounted), so importing this module
// never touches the DOM and BlockNote stays inside the lazy editor chunk.
function getCodecEditor(): KwEditor {
  codecEditor ??= BlockNoteEditor.create({ schema });
  return codecEditor;
}

function restoreLessThan(text: string): string {
  return text.replace(LT_PLACEHOLDER_RE, "<");
}

function restoreLessThanInInline(nodes: KwInlineNode[]): void {
  for (const node of nodes) {
    if (node.type === "text") {
      node.text = restoreLessThan(node.text);
    } else if (node.type === "link") {
      node.href = restoreLessThan(node.href);
      restoreLessThanInInline(node.content);
    }
  }
}

function restoreLessThanInBlocks(blocks: KwBlock[]): void {
  for (const block of blocks) {
    // Runtime content is a bare array of inline nodes (or styled text for
    // code blocks); only dividers have no content.
    if (Array.isArray(block.content)) {
      restoreLessThanInInline(block.content);
    }
    restoreLessThanInBlocks(block.children);
  }
}

// Parses markdown into restricted-schema blocks, keeping literal `<`
// characters intact (`<TBD>` stays text instead of becoming HTML).
export function markdownToBlocks(markdown: string): KwBlock[] {
  const blocks = getCodecEditor().tryParseMarkdownToBlocks(
    markdown.replace(LT_RE, LT_PLACEHOLDER),
  );
  restoreLessThanInBlocks(blocks);
  return blocks;
}

// Serializes blocks into markdown. The exporter always appends a trailing
// newline, which is trimmed so stored markdown stays byte-stable across
// round trips (empty content serializes to an empty string).
export function blocksToMarkdown(blocks: KwBlock[]): string {
  return getCodecEditor().blocksToMarkdownLossy(blocks).trimEnd();
}

// Serializes blocks into an HTML fragment (no <html>/<body> wrapper). Used
// where markdown would show as literal text: a saved .html file or an email
// body. The output keeps native tags (p, ul, strong, h1-h3), so it renders in
// mail clients that drop CSS classes.
export function blocksToHTML(blocks: KwBlock[]): string {
  return getCodecEditor().blocksToHTMLLossy(blocks);
}

// The parse/serialize pair handed to KiwordEditor consumers, so feature code
// can convert documents without importing BlockNote into the main bundle.
export const kiwordCodec = {
  markdownToBlocks,
  blocksToMarkdown,
  blocksToHTML,
} as const;
export type KiwordCodec = typeof kiwordCodec;
