// Streaming markdown renderer for agent chat.
//
// Splits streamed markdown into top-level blocks so settled blocks are
// memoized and never re-parsed while the tail keeps growing. The growing tail
// is patched with `remend` so half-finished markers render sanely, and a caret
// rides on the last block while the message is streaming. Cross-block syntax
// (link definitions, raw HTML) falls back to whole-document rendering.
//
// Pipeline adapted from Orca (MIT, (c) 2026 Lovecast Inc.), stripped to block
// splitting + remend repair + block-level memo.

import type { Nodes } from "mdast";
import { memo, useState } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remend from "remend";
import remarkGfm from "remark-gfm";
import remarkParse from "remark-parse";
import { unified } from "unified";

/** GFM extensions (tables, strikethrough, task lists) used by agent output. */
const remarkPlugins = [remarkGfm];

const markdownComponents: Components = {
  p: ({ children }) => <p className="whitespace-pre-wrap">{children}</p>,
  a: ({ href, children }) => (
    <a
      href={href}
      target="_blank"
      rel="noreferrer"
      className="text-kw-primary-600 underline"
    >
      {children}
    </a>
  ),
  ul: ({ children }) => <ul className="list-disc space-y-1 pl-5">{children}</ul>,
  ol: ({ children }) => (
    <ol className="list-decimal space-y-1 pl-5">{children}</ol>
  ),
  li: ({ children }) => <li className="leading-relaxed">{children}</li>,
  h1: ({ children }) => (
    <h1 className="text-base font-semibold">{children}</h1>
  ),
  h2: ({ children }) => (
    <h2 className="text-base font-semibold">{children}</h2>
  ),
  h3: ({ children }) => (
    <h3 className="text-sm font-semibold">{children}</h3>
  ),
  blockquote: ({ children }) => (
    <blockquote className="border-l-2 border-kw-border pl-3 text-kw-text-secondary">
      {children}
    </blockquote>
  ),
  pre: ({ children }) => (
    <pre className="overflow-x-auto rounded-kw-md border border-kw-border bg-kw-bg-page p-3 font-mono text-xs">
      {children}
    </pre>
  ),
  code: ({ className, children }) =>
    className?.includes("language-") ? (
      <code className="font-mono text-xs">{children}</code>
    ) : (
      <code className="rounded-kw-sm bg-kw-bg-page px-1 py-0.5 font-mono text-[0.85em]">
        {children}
      </code>
    ),
  table: ({ children }) => (
    <div className="overflow-x-auto">
      <table className="w-full border-collapse text-sm">{children}</table>
    </div>
  ),
  th: ({ children }) => (
    <th className="border border-kw-border bg-kw-bg-page px-2 py-1.5 text-start font-semibold">
      {children}
    </th>
  ),
  td: ({ children }) => (
    <td className="border border-kw-border px-2 py-1.5 align-top">{children}</td>
  ),
  del: ({ children }) => <del className="text-kw-text-muted">{children}</del>,
};

const CARET = "▍";

/** The last block is still growing, and the one before it may still absorb it
 *  (e.g. a setext underline arriving under a paragraph), so both re-render. */
const UNSETTLED_BLOCKS = 2;

const parser = unified().use(remarkParse).use(remarkGfm);

interface MarkdownBlock {
  /** Offset of the block start in the full source. */
  start: number;
  text: string;
}

interface BlockSplit {
  source: string;
  blocks: MarkdownBlock[];
  /** Cross-block definitions or HTML force whole-document rendering. */
  whole: boolean;
}

/** One render of the pipeline; memoized so an unchanged block is not parsed
 *  again by react-markdown. */
const MarkdownBlockView = memo(
  function MarkdownBlockView({ text }: { text: string }) {
    return (
      <ReactMarkdown remarkPlugins={remarkPlugins} components={markdownComponents}>
        {text}
      </ReactMarkdown>
    );
  },
  (previous, next) => previous.text === next.text,
);

/** Render agent markdown, splitting into stable blocks while it streams. */
export function StreamedMarkdown({
  text,
  streaming,
}: {
  text: string;
  streaming: boolean;
}) {
  const blocks = useMarkdownBlocks(text, streaming);
  if (blocks.length === 0) {
    return streaming ? <p className="whitespace-pre-wrap">{CARET}</p> : null;
  }
  return (
    <>
      {blocks.map((block, index) => {
        const grown = streaming && index === blocks.length - 1;
        // Patch the growing tail so unclosed markers cannot bleed markup; the
        // authored text stays in the split cache for the next pass.
        const shown = grown
          ? `${remend(block.text, { linkMode: "text-only" })}${CARET}`
          : block.text;
        return <MarkdownBlockView key={block.start} text={shown} />;
      })}
    </>
  );
}

/** Split cache keyed by source: an unchanged source reuses the cached blocks,
 *  an appended source only reparses the unsettled tail. */
function useMarkdownBlocks(content: string, growing: boolean): MarkdownBlock[] {
  const [split, setSplit] = useState<BlockSplit | null>(null);
  if (split !== null && split.source === content) {
    return split.blocks;
  }
  if (split === null && !growing) {
    // Persisted messages render whole; splitting only pays off while streaming.
    return [{ start: 0, text: content }];
  }
  const next = splitMarkdownBlocks(content, split);
  // Render-phase update so the first committed render already uses the cache.
  setSplit(next);
  return next.blocks;
}

function splitMarkdownBlocks(
  source: string,
  previous: BlockSplit | null,
): BlockSplit {
  const whole: BlockSplit = {
    source,
    blocks: [{ start: 0, text: source }],
    whole: true,
  };
  if (previous === null || !source.startsWith(previous.source)) {
    const parsed = parseTopLevel(source, 0);
    return parsed.crossBlock
      ? whole
      : { source, blocks: parsed.blocks, whole: false };
  }
  if (previous.whole) {
    return whole;
  }
  // Keep settled blocks; reparse only the unsettled tail.
  const keep = Math.max(0, previous.blocks.length - UNSETTLED_BLOCKS);
  const base = keep > 0 ? (previous.blocks[keep]?.start ?? 0) : 0;
  const tail = parseTopLevel(source.slice(base), base);
  if (tail.crossBlock) {
    return whole;
  }
  return {
    source,
    blocks: [...previous.blocks.slice(0, keep), ...tail.blocks],
    whole: false,
  };
}

function parseTopLevel(
  tail: string,
  base: number,
): { blocks: MarkdownBlock[]; crossBlock: boolean } {
  const tree = parser.parse(tail);
  if (tree.children.some(reachesAcrossBlocks)) {
    return { blocks: [], crossBlock: true };
  }
  // Cut at line starts so each block parses standalone exactly as it does here.
  const starts = tree.children.map((child) => {
    const point = child.position?.start;
    return (point?.offset ?? 0) - ((point?.column ?? 1) - 1);
  });
  starts[0] = 0;
  return {
    crossBlock: false,
    blocks: starts.map((start, index) => ({
      start: base + start,
      text: tail.slice(start, starts[index + 1]),
    })),
  };
}

/** References and HTML can affect other blocks and require whole-document
 *  parsing. */
function reachesAcrossBlocks(node: Nodes): boolean {
  if (node.type === "definition" || node.type === "html") {
    return true;
  }
  return "children" in node && node.children.some(reachesAcrossBlocks);
}
