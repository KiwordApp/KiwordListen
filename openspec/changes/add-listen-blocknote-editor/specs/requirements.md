# Requirements

## Functional Requirements

### FR-1: Editor Foundation

- [ ] The frontend SHALL depend on `@blocknote/core`, `@blocknote/react`, and
  `@blocknote/mantine` pinned exactly to the same 0.55.x version, plus
  `@mantine/core` and `@mantine/hooks` 8.3.x; the lockfile SHALL NOT contain
  any `@blocknote/xl-*` or `@blocknote/shadcn` package.
- [ ] BlockNote SHALL be imported at runtime only by `KiwordEditor.tsx` and
  `kiwordMarkdown.ts` (and their tests); history code SHALL use type-only
  imports. `KiwordEditor` SHALL be code-split (`React.lazy`) and loaded only
  from the history detail view.
- [ ] Initial content SHALL be passed as `initialContent` at creation, never
  loaded with `replaceBlocks` after mount; opening a meeting SHALL NOT write
  to the database, and undo right after opening SHALL NOT clear the document.
- [ ] The schema SHALL be limited to paragraph, heading, bullet/numbered/check
  list items, quote, code block, and divider blocks with bold, italic, strike,
  and code styles; the formatting toolbar SHALL NOT offer color, alignment,
  or underline.
- [ ] Markdown parsing SHALL treat `<` as literal text, so tag-like text such
  as `<TBD>` survives a save and reload.
- [ ] Links SHALL accept only http/https/mailto and SHALL open through
  `openUrl`, never inside the webview.
- [ ] Both editors SHALL autosave 1.5 s after the last change and flush
  pending changes on unmount, with no save button; a failed write SHALL keep
  local edits and show an error status.

### FR-2: User Note Editor

- [ ] The note editor SHALL load `user_scratchpad` as markdown; plain text
  from older rows and the live Meeting textarea SHALL keep its line breaks.
- [ ] Saving SHALL persist `blocksToMarkdownLossy` of the document through
  the existing `update_listen_meeting_scratchpad`; an empty document SHALL
  store NULL.
- [ ] The schema, the scratchpad command, the live Meeting textarea, and the
  MCP server SHALL need no change for the note.

### FR-3: AI Summary Editor

- [ ] When the loaded `enhanced_summary` is non-empty, the detail view SHALL
  render it in the editor; when null or empty the card SHALL stay hidden.
- [ ] Loading SHALL build each title as an H2 heading block from plain text
  and parse each content as markdown, demoting top-level H1/H2 inside content
  to H3; a first section with an empty title SHALL render without a heading.
- [ ] Saving SHALL split top-level blocks at H2 headings into
  `[{title, content}]`; blocks before the first H2 SHALL form a leading
  section with an empty title.
- [ ] Sections whose title and content were not edited SHALL be persisted
  with their original `content` string, byte for byte.
- [ ] `update_listen_meeting_summary(meeting_id, base, sections)` SHALL live
  beside `update_listen_meeting_scratchpad`, be specta-exported, write only
  when the stored summary equals `base` (checked inside an immediate
  transaction), return `false` without writing otherwise, store NULL for
  empty `sections`, and error on unknown meeting ids.
- [ ] On a `false` result the view SHALL reload the latest summary into the
  editor and show a notice.
- [ ] When the app window regains focus and the summary has no pending
  changes, the view SHALL reload the summary if the stored value differs from
  `base`, including a summary that appeared after the view opened.
- [ ] Clearing the summary SHALL store NULL; the editor SHALL stay visible
  until the next load.
- [ ] Readers SHALL keep the existing corrupted-JSON degradation behavior.

### FR-4: MCP Co-Editing

- [ ] The `write_meeting_summary` description and the MCP server instructions
  SHALL state that the summary may contain user edits and that agents must
  read it via `get_meeting_overview` right before writing and preserve those
  edits; action items SHALL remain described as AI-owned.
- [ ] MCP tool behavior and the `enhanced_summary` JSON shape SHALL NOT
  change.

### FR-5: Design System & i18n

- [ ] BlockNote `--bn-*` variables SHALL map to `kw-*` tokens in both color
  schemes, `BlockNoteView` SHALL receive the app's resolved theme, no raw
  Tailwind palette values SHALL be used, and BlockNote's Inter font CSS SHALL
  NOT be imported.
- [ ] Cards and copy SHALL use `KiwordCard` and i18next keys (en and zh, like
  existing Listen keys); BlockNote's own UI SHALL use its dictionary for the
  current language (fallback `en`); each editor SHALL have an accessible
  name.
- [ ] `bun run lint` SHALL cover `src/listen`.

## User Scenarios

1. During a meeting the user types a few lines in the live textarea,
   including some `- ` items. Later the history note shows the same lines
   with those items as a bulleted list; the user adds a checklist under a
   heading and it saves without a button. Claude reads the note as markdown
   through MCP.
2. An agent drafts a summary through MCP. The user fixes a typo in one
   section; only that section's stored content changes.
3. The user asks Claude to refine the summary. Claude reads the latest,
   user-edited summary and writes it back; when the user returns to the app,
   the editor shows Claude's version.
4. The detail view is open while Claude rewrites the summary, and the user
   then edits the stale editor. The save is rejected, the latest summary
   loads, and a notice explains why.
5. A meeting has no AI summary: the detail view shows the note editor, the
   read-only action items, and the transcript, with no summary card.

## Acceptance Criteria

- [ ] Note and summary edits persist without a save button, including when
  the user presses Back or switches navigation within 1.5 s of the last
  keystroke.
- [ ] A multi-line plain-text note containing `<TBD>` and `- item` lines
  opens with its line breaks, `<TBD>` intact, and the `- ` lines as a list,
  and is unchanged after edit + reopen apart from the edits.
- [ ] Editing one summary section leaves the other sections' stored content
  byte-identical; a summary whose content contains `##` and fenced code keeps
  its section structure.
- [ ] Undo right after opening does not clear the note or the summary.
- [ ] Scenarios 3 and 4 behave as described.
- [ ] Colors follow the app's forced light/dark theme regardless of the OS
  setting; links open in the system browser.
- [ ] No `@blocknote/xl-*` or `@blocknote/shadcn` in the lockfile.
- [ ] `bunx tsc --noEmit` and `bun run lint` (covering `src/listen`) pass;
  `cargo test` for `listen::storage` passes; `cargo check` passes for the app
  and `server/`; `bindings.ts` is regenerated; codec round-trip and summary
  mapping tests pass under `bun test`.
