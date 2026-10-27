# Technical Design

## Architecture

- `src/listen/ui/components/KiwordEditor.tsx` — the Mantine `BlockNoteView`
  with BlockNote CSS, theme, dictionary, link policy, accessible name, and
  autosave timing, loaded through `React.lazy` from the history detail view:
  - `initialBlocks(codec)` runs once, before the editor is created. The result
    becomes `initialContent`, omitted when empty (BlockNote rejects an empty
    array). Content is never loaded with `replaceBlocks` after mount, so
    loading is not an undo step and fires no change.
  - `onSettled(document, codec)` fires 1.5 s after the last change, and once
    on unmount when changes are pending (layout-effect cleanup, before the
    view is torn down).
- `src/listen/ui/utils/kiwordMarkdown.ts` — the restricted schema and the
  markdown codec (parse/serialize through a headless editor with the same
  schema), including the `<` protection below. Only `KiwordEditor` and tests
  import it, so BlockNote stays in the lazy chunk; history code uses
  type-only imports.
- `src/listen/features/history/summarySections.ts` — pure summary mapping
  (sections → initial blocks, blocks → sections, untouched-section
  preservation) with the codec injected, so it is unit-testable without a DOM.
- `HistoryModule`: `DetailScratchpad` and `DetailSummary` switch to the lazy
  editor with autosave and a status line; their save buttons go away.
  `DetailActionItems` and `DetailSegments` are untouched.

Prerequisite: `HistoryModule` calls `void refresh(query)` in its render body,
which re-renders on every IPC response in an endless loop. Move it into an
effect before mounting the editor under it.

## Dependencies

Installed in `handy_core/` (hoisted to the root `node_modules` used by
`src/listen`), all exact pins:

- `@blocknote/core`, `@blocknote/react`, `@blocknote/mantine` at the same
  0.55.x version. `BlockNoteView` lives in `@blocknote/mantine`;
  `@blocknote/react` only ships the unstyled `BlockNoteViewRaw`.
- `@mantine/core`, `@mantine/hooks` 8.3.x (peers of `@blocknote/mantine`).
  Mantine 9 requires React 19.2; the app is on React 18.3.
- `@happy-dom/global-registrator` (dev) so the codec round-trip tests run
  under `bun test`.
- No `@blocknote/xl-*`. No `@blocknote/shadcn`: it styles itself through
  Tailwind classes and shadcn CSS variables that Listen does not define,
  while the Mantine build themes through the `--bn-*` variables mapped below.

## Data Model

No schema changes.

- `user_scratchpad` becomes markdown. The live Meeting textarea keeps writing
  plain text, which loads as markdown: line breaks are kept, while lines such
  as `- item` or `**key**` render as formatting.
- `enhanced_summary` — format unchanged (`[{title, content}]`, content is
  markdown); the app becomes a second writer.

## Markdown Loading

BlockNote's markdown export does not escape text, and its parser turns
tag-like text (`<TBD>`, `List<String>`) into HTML that is then dropped. The
restricted schema never exports HTML, so the codec swaps every `<` for a
placeholder character (U+E000) before `tryParseMarkdownToBlocks` and swaps it
back in all parsed text (inline text, link hrefs, code). Stored markdown is
untouched and MCP keeps reading `<TBD>`; raw HTML in agent-written content
shows as literal text instead of being dropped.

## Note Mapping

- Load: `user_scratchpad` parsed by the codec; NULL → empty editor.
- Save: `blocksToMarkdownLossy(document)` through the existing
  `update_listen_meeting_scratchpad`; an empty document stores NULL.
- Write only when the markdown differs from the last persisted value. The
  baseline is serialized right after creation, so opening never writes.

## Summary Mapping

- Load: each section becomes an H2 heading block built from the title as
  plain text (no markdown parsing), followed by its content parsed by the
  codec, with top-level H1/H2 demoted to H3 so only titles are H2. A first
  section with an empty title renders without a heading.
- Save: top-level H2 blocks start sections; the title is the heading's plain
  text and the content is `blocksToMarkdownLossy` of the following blocks
  (plus the heading's children). Blocks before the first H2 form a leading
  section with an empty title.
- Untouched sections keep their stored `content` verbatim: after load, each
  section's content blocks are serialized as a baseline; on save, a section
  whose title and serialized content equal an unused baseline reuses the
  original string. Only edited sections are re-serialized.
- Empty document → `[]`, stored as NULL. The card shows when the loaded value
  (at open or after a refresh) is non-empty; clearing it while editing keeps
  the editor visible until the next load.

## Concurrency

MCP agents and the app write `enhanced_summary` serially; the MCP server is a
separate process with no change notifications.

- App writes are compare-and-swap: the command receives `base`, the sections
  the editor was loaded from or last saved, and writes only if the stored
  value still equals `base`, checked inside an immediate transaction. Stored
  NULL/empty compares as `[]`; corrupted JSON never matches.
- On conflict the view refetches the meeting, recreates the summary editor
  from the latest value (dropping unsaved local edits), and shows a notice.
- When the app window regains focus and the summary has no pending changes,
  the view refetches and reloads the summary if the stored value differs from
  `base`, so AI edits appear without reopening the meeting.
- A conflict during the unmount flush drops those edits (logged); accepted.
- Agent writes stay whole-replace: if the user edits while an agent turn is in
  flight, the agent's write wins, which the serial workflow accepts. The tool
  description tells agents to read the latest summary right before writing
  and preserve user edits.

## Autosave

Both editors persist 1.5 s after the last change (the same delay as the live
Meeting textarea) and flush pending changes when the editor unmounts (Back,
navigation switch). No save buttons; a status line shows saved / failed, and
for the summary, reloaded after an AI update. A failed write keeps local edits
and retries on the next change. Quitting the app within 1.5 s of the last
change can lose that change, as with the live Meeting textarea.

## API Changes

`update_listen_meeting_scratchpad` is unchanged. New command in
`handy_core/src-tauri/src/listen/commands.rs`:

```rust
/// Compare-and-swap summary write. Returns false (nothing written) when the
/// stored summary no longer equals `base`. Empty `sections` stores NULL;
/// unknown meeting ids are an error.
#[tauri::command]
#[specta::specta]
pub fn update_listen_meeting_summary(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
    base: Vec<SummarySection>,
    sections: Vec<SummarySection>,
) -> Result<bool, String>
```

Backed by a new `StorageManager::set_meeting_summary` that serializes like the
MCP server (compact `serde_json::to_string`). Register the command in
`lib.rs` and run `bun run bindings:generate` (updates
`handy_core/src/bindings.ts`).

MCP server (`server/src/main.rs`), strings only: the `write_meeting_summary`
description and the server instructions say the summary may contain user
edits, that agents must read it via `get_meeting_overview` right before
writing and preserve those edits, and that action items stay AI-owned.

## Editor Configuration

- Schema: blocks `paragraph`, `heading`, `bulletListItem`, `numberedListItem`,
  `checkListItem`, `quote`, `codeBlock`, `divider`; styles `bold`, `italic`,
  `strike`, `code`. Excluded: `image`, `video`, `audio`, `file`, `table`,
  `toggleListItem`, `underline`, `textColor`, `backgroundColor` — they do not
  survive markdown, and media blocks would load remote URLs from
  agent-written markdown (the app's `csp` is null).
- Formatting toolbar without color, alignment, and underline buttons.
- Links: `links.isValidLink` allows http/https/mailto only; `links.onClick`
  opens through `@tauri-apps/plugin-opener` `openUrl`, the same policy as
  `MarkdownContent.tsx`.
- `dictionary`: the BlockNote locale matching the i18next language at
  creation (fallback `en`); the note's empty-state placeholder comes from
  i18next. A language change applies the next time the editor mounts.
- Accessible name via `domAttributes.editor` (`aria-label` from the card
  title key).

## Theme Mapping

In 0.55 BlockNote defines `--bn-*` variables unlayered on `.bn-root` and
`.bn-root[data-color-scheme=dark]`, while `kw-*` tokens live in
`@layer base`. The mapping therefore:

- lives in an unlayered CSS file imported by `KiwordEditor` after
  `@blocknote/mantine/style.css`;
- uses a selector at least as specific as `.bn-root[data-color-scheme]`
  (e.g. `.kw-editor .bn-root[data-color-scheme]`) so it wins in both schemes;
- maps editor, menu, tooltip, hovered, selected, disabled, shadow, border,
  and side-menu colors plus `--bn-font-family` and `--bn-border-radius` to
  `kw-*` tokens, with names checked against the installed version.

`BlockNoteView` receives an explicit `theme` resolved like
`handy_core/src/lib/utils/theme.ts` (root `data-theme`, else
`prefers-color-scheme`), because its default follows the OS only. Do not
import `@blocknote/core/fonts/inter.css`; Listen already ships Inter.

## Performance

`KiwordEditor`, the codec, and BlockNote's CSS form a lazy chunk with a
skeleton fallback shared by both detail editors; the history list, Meeting
view, and settings never load it.

## Licensing

Add BlockNote (MPL-2.0) with its source URL to the app's third-party notices.
None exist yet; a notices file shipped in the bundle is the minimal option.

## Known Limitations

- Because BlockNote does not escape text on export, plain text that looks
  like markdown (`- `, `# `, `**x**`, `2*3*4`) renders as formatting after a
  reload; `<` is protected (see Markdown Loading).
- Agent writes are last-writer-wins (see Concurrency).
