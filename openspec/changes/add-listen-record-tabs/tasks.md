# Implementation Tasks

- [x] 1. Shared record panels
    - [x] 1.1 Create `src/listen/features/record/`; move `DetailScratchpad`
      from `HistoryModule.tsx` to `RecordNote.tsx`, changing its inputs to
      `meetingId: number | null` + `initialMarkdown: string | null` (fetch
      via `getListenMeeting` when `initialMarkdown` is absent and the id
      exists); keep baseline guard, 1.5 s autosave, unmount flush, and
      status line unchanged
    - [x] 1.2 Move `DetailSummary` to `RecordSummary.tsx` with the same
      input shape (`meetingId` + `initialSections`); keep CAS write,
      conflict reload + notice, and window-focus refresh; add the
      activation fetch (refetch when the tab becomes active with no
      pending edits) and an empty-state hint for empty/NULL summaries
    - [x] 1.3 Move `summarySections.ts` (and its test) into
      `src/listen/features/record/`; update imports
    - [x] 1.4 Move `DetailActionItems` to `RecordActionItems.tsx`
      (`meetingId` + `initialItems`), keep read-only rendering, add the
      empty-state hint and the same activation/focus fetch as the summary
    - [x] 1.5 Delete the live scratchpad textarea state/logic from
      `MeetingModule.tsx` that 1.1 supersedes (no leftover dead code)
- [x] 2. Tab bar
    - [x] 2.1 Create `RecordTabs.tsx`: four ordered tabs
      (transcript / myNote / aiSummary / todoList), Transcript first and
      default, one active panel mounted, `kw-*` tokens, i18next labels,
      `tablist`/`tab`/`tabpanel` roles with `aria-selected`, arrow-key
      activation; no BlockNote or codec imports
- [x] 3. History detail integration
    - [x] 3.1 Replace the stacked `DetailScratchpad` / `DetailSummary` /
      `DetailActionItems` / `DetailSegments` with `RecordTabs`:
      Transcript panel = `DetailSegments`, other panels get the loaded
      `detail` fields as initial data; verify opening a meeting still
      issues exactly one `getListenMeeting`
- [x] 4. Live session integration
    - [x] 4.1 In `MeetingModule.tsx`, promote the meeting id to state
      (set by the first transcript event and by rehydration) and render
      `RecordTabs` inside the active-session card in place of the
      transcript block + scratchpad card; keep the failure strip and the
      controls row outside the tabs
    - [x] 4.2 Wire the live My Note panel to `LazyKiwordEditor` behavior
      (type-only codec imports; pre-id edits stay local and persist on
      the first autosave trigger after the id arrives; session start
      resets the tab to empty)
    - [x] 4.3 Wire the live AI Summary / Todo List panels to fetch on
      id-known / tab activation / window focus; verify a summary written
      via MCP mid-session appears without reopening the meeting
- [x] 5. i18n
    - [x] 5.1 Add `listen.record.tabs.*` and the two empty-state keys to
      `handy_core/src/i18n/locales/en/translation.json` and
      `zh/translation.json`; share one note status key set between both
      views (move or alias `listen.meeting.scratchpad*` /
      `listen.history.scratchpad*` under `listen.record.note*` and
      update references)
- [x] 6. Verification
    - [x] 6.1 `bunx tsc --noEmit` and `bun run lint` (covering
      `src/listen`) pass
    - [x] 6.2 `bun test` passes for the codec round-trip and
      `summarySections` tests in their new location
    - [x] 6.3 Confirm no backend diff: `git status` shows no changes
      under `handy_core/src-tauri/` and `bindings.ts` is untouched
    - [ ] 6.4 Manual walkthrough of the five user scenarios (live note
      round trip with `<TBD>`, mid-session MCP summary edit, stale-edit
      rejection + notice, Stop within 1.5 s, empty summary/todo tabs),
      plus keyboard-only tab navigation in both views
