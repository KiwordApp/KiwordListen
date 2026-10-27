# Requirements

## Functional Requirements

### FR-1: Shared Tab Structure

- [ ] Both record surfaces — the live session card while the session is
  recording or paused, and the history detail view — SHALL render their
  content as four tabs in this order: **Transcript, My Note, AI Summary,
  Todo List**; Transcript SHALL be the first tab and the default
  selection, and only the active tab's panel SHALL be mounted.
- [ ] Switching tabs SHALL unmount the previous panel, so pending editor
  changes flush through the existing unmount flush; returning to a tab
  SHALL show the persisted value.
- [ ] The tab bar SHALL use `kw-*` design tokens and i18next keys
  (en and zh), expose `tablist` / `tab` / `tabpanel` roles with accessible
  names, and support keyboard activation (arrow keys move focus and
  selection together).
- [ ] The tab bar SHALL NOT import BlockNote or the codec; the editor
  stays behind the lazy boundary.

### FR-2: Transcript Tab

- [ ] The Transcript tab SHALL render the existing transcript surfaces
  unchanged: the live caption/segment list (with its rehydration,
  speaker-change, and failure-strip behavior) in the live session, and
  the read-only `DetailSegments` list in the history detail view.
- [ ] In the live session, transcript events SHALL keep accumulating
  while another tab is active; returning to the Transcript tab SHALL
  show the full list including what arrived in the meantime.

### FR-3: My Note Tab

- [ ] The live session's plain-text scratchpad textarea SHALL be removed
  and replaced by the same lazy `KiwordEditor` used in the history note,
  rendered in the My Note tab of the live session card.
- [ ] The live note SHALL load and save through the same markdown codec
  and `updateListenMeetingScratchpad` path as the history note, with the
  same 1.5 s autosave, unmount flush, baseline guard (opening never
  writes), and saved/error status line; an empty document stores NULL.
- [ ] Note edits made before the meeting id is known (no transcript yet)
  SHALL stay local; the first autosave trigger after the id arrives
  (next change, tab switch, stop, or unmount) SHALL persist the buffered
  text.
- [ ] Starting a new session SHALL reset the note tab to empty, as the
  textarea does today.
- [ ] Tag-like text such as `<TBD>` typed in the live note SHALL survive
  a save and reload (codec `<` protection).

### FR-4: AI Summary Tab

- [ ] Both views SHALL render the summary with the same editor, section
  mapping (H2 titles, byte-identical untouched sections), compare-and-swap
  save, conflict recovery (reload latest + notice), and focus refresh as
  the existing history summary editor; `updateListenMeetingSummary`
  remains the only write path.
- [ ] The history summary tab SHALL be visible for every meeting; when
  the stored summary is empty or NULL it SHALL show an empty-state hint
  instead of hiding (the tab bar itself never changes with content).
- [ ] In the live session, the summary SHALL be fetched when the meeting
  id becomes known, when the AI Summary tab is activated, and when the
  app window regains focus while the tab is active and no local edits
  are pending; a summary an agent writes via MCP during the session SHALL
  appear through one of these refreshes.
- [ ] Editing a stale summary in the live session SHALL be rejected by
  the CAS check: the latest summary SHALL load into the editor and a
  notice SHALL explain the reload.
- [ ] Clearing the summary SHALL store NULL; the editor SHALL stay
  visible until the next load, as in history.

### FR-5: Todo List Tab

- [ ] The Todo List tab SHALL render action items read-only with the
  existing open/done markers and assignee labels, in both views; the app
  SHALL NOT offer any way to add, edit, or toggle them.
- [ ] When the meeting has no action items, the tab SHALL show an
  empty-state hint; in the live session the list SHALL refresh with the
  same fetch policy as the AI Summary tab.

### FR-6: No Regressions

- [ ] No backend command, schema, binding, or MCP tool description SHALL
  change; `bindings.ts` SHALL NOT need regeneration.
- [ ] Session controls (pause/resume/stop/discard), the preflight
  surface, transcript streaming, history list/search/delete, and the
  corrupted-summary degradation SHALL behave as before.
- [ ] `bun run lint` SHALL continue to cover `src/listen`; BlockNote
  SHALL stay in the lazy chunk shared by the live view and history.

## User Scenarios

1. While dictating, the user opens the My Note tab and writes a heading
   with a checklist; 1.5 s after the last keystroke it saves without a
   button. After stopping, the history detail view shows the same
   formatted note under My Note.
2. During a live meeting the user asks Claude to draft a summary through
   MCP. The user switches to the AI Summary tab, sees Claude's draft
   (tab-activation fetch), fixes a typo, and only that section's stored
   content changes.
3. The detail view is open on the Transcript tab while Claude rewrites
   the summary. The user switches to AI Summary, edits the stale text,
   the save is rejected, the latest summary loads, and a notice explains
   why.
4. The user edits the live note and presses Stop within 1.5 s; the
   unmount/stop flush persists the tail and nothing is lost.
5. A meeting has no summary and no action items: the AI Summary and Todo
   List tabs show their empty-state hints, and the note and transcript
   work normally.

## Acceptance Criteria

- [ ] Both the live session card and every history detail view show the
  four tabs, Transcript first and selected by default, one panel mounted
  at a time.
- [ ] Live note edits persist without a save button, including Stop,
  Back, or a tab switch within 1.5 s of the last keystroke; a
  multi-line note containing `<TBD>` and `- item` lines keeps its line
  breaks and `<TBD>` after save and reopen.
- [ ] Editing one summary section (live or history) leaves the other
  sections' stored content byte-identical; scenario 3 behaves as
  described.
- [ ] Todo List is read-only in both views and shows an empty state when
  there are no items.
- [ ] Transcript keeps accumulating during live sessions while other
  tabs are active.
- [ ] `bunx tsc --noEmit` and `bun run lint` (covering `src/listen`)
  pass; `bun test` codec and summary-mapping tests pass; no
  `@blocknote/xl-*` package appears in the lockfile.
