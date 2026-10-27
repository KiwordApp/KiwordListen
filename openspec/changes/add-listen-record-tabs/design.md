# Technical Design

## Architecture

Record surfaces share one tabbed composition so the live session and the
history detail render identical panels:

```
src/listen/features/record/
  RecordTabs.tsx        # tab bar + active-panel switch (no editor imports)
  RecordNote.tsx        # My Note panel (moved from DetailScratchpad)
  RecordSummary.tsx     # AI Summary panel (moved from DetailSummary)
  RecordActionItems.tsx # Todo List panel (moved from DetailActionItems)
```

- `RecordTabs` is presentational: it receives the tab ids, the active id,
  an `onChange`, and renders the four panels as children keyed by id.
  Styling uses `kw-*` tokens only; labels come from
  `listen.record.tabs.*` i18next keys; roles are `tablist` / `tab` /
  `tabpanel` with `aria-selected`, and arrow-key navigation moves both
  focus and selection.
- `RecordNote`, `RecordSummary`, and `RecordActionItems` are the existing
  `HistoryModule` panels extracted verbatim, with two input changes:
  - they take `meetingId: number` plus optional preloaded data
    (`initialMarkdown`, `initialSections`, `initialItems`);
  - when the preloaded data is absent (live session), they fetch their
    own slice with `getListenMeeting` using the refresh policy below.
  The CAS write, baseline guard, focus refresh, status lines, and
  `summarySections` mapping move unchanged into `RecordSummary`;
  `summarySections.ts` moves next to it and keeps its tests.
- `HistoryModule` renders `RecordTabs` where the stacked cards were:
  Transcript panel = `DetailSegments`, the three other panels receive
  the already-loaded `detail` fields, so opening a meeting does exactly
  one `getListenMeeting` as today.
- `MeetingModule` renders `RecordTabs` inside the active-session card,
  replacing the transcript block and the scratchpad `KiwordCard`; the
  controls row and the failure strip placement stay. The live meeting id
  (currently hidden in `meetingIdRef`) becomes state so the panels
  re-render when the first transcript event reveals it.

## Data Flow (Live Session)

- Meeting id: `null` until the first `listen-transcript-event` (or
  rehydration) sets it; panels receive `meetingId` and stay in their
  "waiting" state until it exists — the note editor still mounts (empty,
  local-only) so typing before any transcript works exactly like the old
  textarea.
- Note: typed text lives in the editor; the existing baseline + 1.5 s
  autosave + unmount flush writes through
  `updateListenMeetingScratchpad`, which no-ops while the id is unknown
  and persists the buffered markdown on the first trigger after it
  arrives.
- Summary / action items: fetched with `getListenMeeting` when (a) the
  id becomes known, (b) the tab is activated, or (c) the window regains
  focus while the tab is active and no local edits are pending. No
  polling; MCP has no change events, and the serial agent workflow makes
  activation/focus refresh sufficient.
- Transcript: `transcripts` / `captions` arrays stay in `MeetingModule`
  state, so they keep accumulating while Transcript is hidden.

## Tab Switching Semantics

A tab switch unmounts the previous panel. This is deliberate and reuses
the existing unmount flush: pending note/summary edits persist, and the
next activation reloads the persisted value (for the summary, the
activation fetch doubles as the freshness check). Transcript state is
not reset by tab switches because it lives in `MeetingModule`.

The BlockNote lazy chunk (`LazyKiwordEditor` → `KiwordEditor` +
`kiwordMarkdown`) loads the first time a note or summary panel mounts,
in either view; `MeetingModule` imports `LazyKiwordEditor` plus
type-only codec imports, keeping BlockNote out of the main chunks
(amends the "history only" load surface of
`add-listen-blocknote-editor` FR-1).

## Data Model

No changes. `user_scratchpad` (markdown or NULL), `enhanced_summary`
(`[{title, content}]` JSON or NULL), and `action_items`
(`[{task, assignee, status}]` JSON) keep their formats; all writes use
the existing commands.

## API Changes

None. No new Tauri commands, no MCP changes, `bindings.ts` untouched.

## i18n

New keys under `listen.record.*` in
`handy_core/src/i18n/locales/{en,zh}/translation.json`:

- `listen.record.tabs.transcript` / `myNote` / `aiSummary` / `todoList`
- `listen.record.summaryEmpty` and `listen.record.todoEmpty`
  empty-state hints (zh translations mirror existing tone)
- The live session reuses the existing `listen.meeting.scratchpad*`
  status keys by moving them (or aliasing) under `listen.record.note*`
  so both views share one set; history keys redirect accordingly.

## Error Handling

- A failed note/summary write keeps local edits and shows the existing
  error status; the next change or flush retries.
- A `getListenMeeting` failure during a live fetch leaves the panel in
  its previous state and shows the error status; the next activation or
  focus retries (best-effort, same as today's focus refresh).
- An unknown/deleted meeting id in the live view is a transient state
  (row appears with the first transcript); fetches before that are
  skipped, not errored.

## Performance

- Only the active tab mounts; the history detail no longer creates two
  BlockNote editors at once.
- The BlockNote chunk is shared and loads at most once per app run.
- Live summary fetches are bounded by user actions (tab activation,
  focus) — no timers.

## Verification Mapping

- FR-1 / FR-2: manual tab walkthrough (live + history), keyboard-only
  tab navigation.
- FR-3: `<TBD>` + `- item` live-note round trip; Stop/Back within 1.5 s.
- FR-4: MCP agent writes summary mid-session → visible on tab
  activation/focus; stale-edit save → reload + notice; untouched
  sections byte-identical (`bun test summarySections`).
- FR-5: read-only rendering with empty state.
- FR-6: `bunx tsc --noEmit`, `bun run lint`, `bun test`; grep confirms
  no new bindings diff (`git status` clean after build).

## Known Limitations

- Agent writes land only on tab activation or window focus; a user who
  never leaves the AI Summary tab while Claude rewrites it sees the new
  version on the next focus event or after switching tabs — acceptable
  for the serial workflow.
- Quitting the app within 1.5 s of the last live-note keystroke can lose
  that keystroke, same as the textarea today.
