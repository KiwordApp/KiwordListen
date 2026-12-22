# Proposal

## Why

Every Listen meeting is titled with a timestamp (`YYYY-MM-DD HH:MM`), so the name the
conferencing app already exposes in its window ("weekly sync", "1:1", "design review")
is thrown away and History becomes a wall of identical timestamps that is hard to scan
or recognize later. Even after meetings have names, History text search only indexes
transcript segments and cannot find a meeting by its title. There is also no way to
browse meetings by date, so finding "the call from last Tuesday" means scrolling an
undifferentiated list.

## What Changes

- Capture the meeting's name from the conference app's Win32 window title
  (`EnumWindows`/`GetWindowTextW`) — already parsed by the meeting-detection pipeline —
  and persist it as the meeting title when a Meeting session starts, instead of the
  timestamp. When the background monitor does not yet hold a confirmed subject for that
  process (for example, automatic detection is off or the user starts from the picker
  before the debounce window completes), perform a one-shot window classification for the
  target PID as a fallback.
- Fall back to the current timestamp title when no app name is available (Dictation,
  Lecture, and file Import have no meeting window; a Meeting whose target process exposes
  no subject also falls back).
- Let the user rename a meeting from the History detail view; the new name is persisted
  and presented everywhere the title is shown (list, detail header, exports).
- Extend History text search (`search_meetings`) to match `meetings.title` in addition to
  transcript segments so captured and renamed titles are searchable.
- Add a month-grid calendar popover to the History list's search area; selecting a day
  narrows the list to that day's meetings and composes with text search so a meeting can
  be located by date.

Non-goals: no connection to a real external calendar service (the existing
`meetings.calendar_event_id` column stays unused); no meeting editing beyond the title;
no new database schema (the `title` column already exists).

## Capabilities

### New Capabilities

- `listen-meeting-title`: Capture a meeting's name from the conference app when a Meeting
  session starts, let the user rename it, persist the name on the meeting record, and
  include the title in History text search.
- `listen-meeting-calendar`: A month-grid calendar in the History module that locates
  meetings by date.

### Modified Capabilities

None.

## Impact

- Rust: `handy_core/src-tauri/src/adapters/meeting_detection/win_monitor.rs` and
  `mod.rs` (expose the detected title for a process with a one-shot fallback, and clear
  stale monitor state when auto-detection is disabled), `listen/session.rs` (create the
  meeting with the detected name), `listen/storage.rs` (`set_meeting_title` and
  title-aware `search_meetings`), `listen/commands.rs` (`rename_listen_meeting` command
  and clearing monitor state when auto-detection turns off), `handy_core/src-tauri/src/lib.rs`
  (register `rename_listen_meeting` in both `collect_commands![]` lists), regenerated
  `handy_core/src/bindings.ts`.
- Frontend: `src/listen/features/history/HistoryModule.tsx` (inline rename affordance,
  export filename hardening, calendar popover trigger and date filter), a new calendar
  component under `src/listen/features/history/`, and i18n keys across all 29 locales in
  `handy_core/src/i18n/locales/{code}/translation.json`.
- No schema migration; the `meetings.title` column is reused. No new dependencies.
