# Design

## Context

See `proposal.md` — Why. The constraints that shape the approach:

- The meeting-detection pipeline already extracts a subject from the conference
  app's Win32 window title (`EnumWindows`/`GetWindowTextW` via `enumerate_windows`)
  into `DetectedMeeting.meeting_title` and carries it on `MeetingDetectedEvent`.
  (UIA is used separately for speaker rosters in `win_uia_observer.rs`, not for
  meeting title extraction.) Today `session.rs` creates every meeting with an
  inline timestamp title (`Local::now().format("%Y-%m-%d %H:%M")`), discarding
  the captured name.
- Confirmed subjects live per `(provider, pid)` in the Windows-only monitor
  (`win_monitor.rs`, `MONITOR` global). Each `DebounceEntry` tracks `last_title`
  and marks a live instance with `meeting_started_at = Some(_)`. However, when
  `auto_detect_meetings` is disabled, `tick()` currently returns early without
  clearing `MONITOR`, leaving stale entries behind for long-lived processes
  (like Teams) whose PID spans multiple meetings.
- `meetings.title` already exists and is used across list, detail header, and
  exports; `started_at` is stored as a Unix millisecond timestamp
  (`Utc::now().timestamp_millis()`), matching `new Date(ms)` on the frontend.
  `meetings.calendar_event_id` stays unused (non-goal).
- `storage.rs::search_meetings` currently queries only `segments_fts`, so
  meeting titles are not searchable.
- `listen/session.rs` is cross-platform; `meeting_detection::win_monitor` is
  `#[cfg(windows)]`. Any title lookup from the session path must go through a
  cross-platform seam in `meeting_detection/mod.rs`.

## Goals / Non-Goals

**Goals:**

- Name a Meeting session from the subject its target process exposes at session
  start across every start path (overlay prompt and application picker),
  including when automatic detection is disabled or still inside its 6 s
  debounce window.
- Prevent stale titles from lingering in `MONITOR` when automatic detection is
  disabled.
- Keep the timestamp title as the fallback when no non-empty subject is
  available or for non-Meeting modes.
- Let the user rename a meeting in History, persist the sanitized title, and
  make titles searchable alongside transcript text.
- Add a month-grid calendar popover to History that filters the list by local
  day and composes with text search without adding dependencies or backend
  calendar endpoints.

**Non-Goals:**

- No persistence of detection changes that happen while a meeting runs (the
  title is written once, at creation).
- No backend calendar service, no per-day counts endpoint, no schema migration.
- No new runtime dependency; the calendar is built from what History already
  loads and browser-native `Intl.DateTimeFormat`.

## Decisions

### 1. Expose the detected subject with a one-shot fallback and clean monitor reset

Add `pub fn current_title(process_id: u32) -> Option<String>` to
`meeting_detection/mod.rs`, delegating to `win_monitor::current_title` under
`#[cfg(windows)]` and returning `None` elsewhere.

Inside `win_monitor.rs`:

- Implement a pure `MonitorState::current_title(&self, process_id: u32) -> Option<String>`
  that returns the trimmed, non-empty `DebounceEntry.last_title` for a matching
  PID whose `meeting_started_at.is_some()`. Keeping the lookup as a pure method
  on `MonitorState` allows unit tests to construct local state without touching
  the global `MONITOR`.
- When `MONITOR` has no live entry for `process_id` (user disabled
  `auto_detect_meetings`, or started from the picker before the 2-poll / ~6 s
  debounce completed), `win_monitor::current_title(process_id)` performs a
  one-shot classification for that PID: reuse `enumerate_windows()` filtered to
  `process_id`, `resolve_executable_names`, and `ProviderRegistry::inspect_all`.
  Because the user explicitly chose this conference process for a Meeting
  session, the one-shot fallback skips the audio-probe gate and accepts
  `Outcome::Ambiguous { meeting_title, .. }` after trimming and rejecting
  whitespace-only strings.
- Clear stale state whenever automatic detection turns off: add
  `win_monitor::clear(app)` that clears `state.debounce` and hides any active
  `state.prompt.active`, invoked both when `tick()` sees
  `!auto_detect_enabled(app)` and from `change_auto_detect_meetings_setting`
  when `enabled == false`. This ensures a previous meeting on the same PID can
  never bleed into a later manual start.

Alternatives considered: reading `pending_prompt()` (misses the picker path and
races session start) and relying solely on `MONITOR` without a one-shot
fallback (fails whenever auto-detection is off or within the first 6 s of
joining).

### 2. Decide the title at meeting creation via an injectable seam

Extract two helpers in `listen/session.rs`:

- `timestamp_title(started_at_ms: i64) -> String` formatting `started_at_ms` in
  local time as `%Y-%m-%d %H:%M` (matching the row's `started_at` so title and
  stored timestamp cannot drift across a minute boundary).
- `resolve_session_title(mode, process_id, started_at_ms, lookup: impl FnOnce(u32) -> Option<String>) -> String`:
  for `(SessionMode::Meeting, Some(pid))`, returns `lookup(pid)` trimmed and
  non-empty, falling back to `timestamp_title(started_at_ms)`; all other modes
  return `timestamp_title(started_at_ms)`.

`start_session_with` calls `resolve_session_title` with
`meeting_detection::current_title` (or an injected lookup in tests). Because
`session_tests` runs parallel `#[tokio::test]` cases that share `FAKE_PID = 4242`,
injecting the lookup keeps unit tests free of global `MONITOR` contention and
portable to non-Windows CI. Writing `meetings.title` only at
`create_active_meeting` satisfies "never overwritten by later detection" for
free (pause/resume reuse the same row).

### 3. Rename command, registration, sanitization, and title-aware search

- **Storage setter**: add `set_meeting_title(meeting_id: i64, title: &str) -> Result<()>`
  to `listen/storage.rs` (`UPDATE meetings SET title = ?2 WHERE id = ?1`,
  `ensure!(updated == 1)` matching `complete_meeting`).
- **Command & naming**: add synchronous `#[specta::specta]` command
  `rename_listen_meeting(storage, meeting_id, title)` in `listen/commands.rs`
  (naming matches `list/get/search/delete_listen_meeting(s)` and generates
  `commands.renameListenMeeting` in `bindings.ts`). Register it in **both**
  `collect_commands![]` lists in `handy_core/src-tauri/src/lib.rs`, then run
  `bun run bindings:generate` in `handy_core/`.
- **Input normalization (trust boundary)**: collapse control characters and line
  breaks (`c.is_control()`) into spaces, collapse/trim leading and trailing
  whitespace, and reject an empty result with an error. Collapsing line breaks
  prevents pasted multi-line titles from breaking Markdown export headers
  (`# ${detail.title}`).
- **Title-aware `search_meetings`**: extend `storage.rs::search_meetings` so
  whitespace-separated query terms match either `segments_fts` (existing FTS5
  query) **or** `meetings.title` (case-insensitive `AND` across terms using
  parameterized `LOWER(m.title) LIKE ? ESCAPE '\'` with `%`, `_`, and `\`
  escaped), combined via `UNION` / `WHERE m.id IN (...)` and ordered by
  `m.started_at DESC`. Meetings with zero segments remain searchable by title,
  with zero schema migration.

### 4. Calendar popover is frontend-only, state-synchronized, and timezone-safe

- **Layout & interaction**: History's list header is a single `h-9` row
  (`px-6 py-4`), so embedding a 7×6 month grid inline would crush the list.
  Place a calendar trigger `KiwordButton` beside the search input that toggles a
  right-aligned floating `KiwordCard` popover
  (`absolute right-0 top-full mt-2 z-20`), following the existing `ExportMenu`
  pattern (outside-click and `Escape` dismiss). When a day is selected, display
  the active date next to the search input with a clear `KiwordButton`. The
  popover header also carries a **Today** `KiwordButton` that snaps a browsed
  view back to the current month — a view-only move (`monthOf(null)`) that
  deliberately leaves `selectedDay` untouched, so returning to today never
  changes what the list shows.
- **Data source & synchronization**: keep `allMeetings` in `HistoryModule`,
  populated whenever `refresh` runs with an empty query. To prevent drift when
  editing while a text query is active:
  - `confirmDelete` removes the deleted id from `allMeetings` in addition to
    calling `refresh(query)`.
  - Rename updates `detail.title`, patches the matching row in both `meetings`
    and `allMeetings`, and calls `refresh(query)` so title-based search results
    stay accurate.
- **Filtering & empty states**: day marks come from the distinct local dates of
  `allMeetings.started_at`. The rendered list takes
  `(trimmedQuery ? meetings : allMeetings)` and intersects with `selectedDate`
  when set. `MeetingList` distinguishes three empty states:
  1. No sessions in History at all (`listen.history.empty`)
  2. A date is selected with no text query and zero meetings on that day
     (dedicated empty-day message)
  3. A text query (alone or combined with a date) yields no matches
     (`listen.history.noResults`)
- **Grouped list presentation**: the list renders one section per local day
  (newest day first) instead of a column of one-card-per-row. A section heading
  is labelled with `Intl.DateTimeFormat` and, when activated, sets the date
  filter to that day, so the heading and the calendar share one notion of "day"
  (`localDayKey`). Rows drop the per-row card outline: a decorative mode icon
  tile (`Users` / `GraduationCap` / `Mic` by `mode`), the title, a
  `mode · duration · segments` meta line, and the start time right-aligned;
  export and delete are `KiwordButton`s revealed on hover **and on focus**, so
  they stay keyboard-reachable. Each day group is still a `KiwordCard`.
- **Timezone & `Intl` safety**: `started_at` is Unix milliseconds, passed
  directly to `new Date(ms)`. Local day keys are built from
  `getFullYear()/getMonth()/getDate()` (never `toISOString().slice(0, 10)`,
  which shifts days outside UTC). Month cells are constructed via
  `new Date(year, month, day)` to avoid DST drift. Month labels and weekday
  headers use `Intl.DateTimeFormat(i18n.language || undefined, ...)` with fixed
  reference dates (do not use `Intl.Locale.getWeekInfo`, which is absent from
  `tsconfig.json`'s `ES2021.Intl` lib).
- **UI component & i18n rules**: all interactive buttons (calendar trigger,
  clear date, prev/next month, day cells, inline rename trigger/save/cancel)
  use `KiwordButton`; popover uses `KiwordCard`; class composition uses `cn()`;
  colors and radii strictly use `kw-*` tokens (including `rounded-kw-full`);
  imports inside `src/listen/` use `@listen/*`. Every new UI string and
  `aria-label` is added to `en` and `zh` — the two locales this fork maintains
  Listen strings in; the remaining locales fall back to English, matching the
  existing `listen.history.exportError`, `speakers.*`, and `skills.*` keys
  (reusing existing `listen.history.cancel` where applicable). See the scope
  notes in `tasks.md` for why `bun run check:translations` cannot pass here.

### 5. Detail header inline rename and export filename hardening

- In `HistoryModule`'s detail header, give the title container `flex-1 min-w-0`
  so the inline `<input>` has room to expand. Reset `editingTitle` and
  `draftTitle` whenever `detail?.id` changes (e.g. when `PeopleModule` opens a
  different meeting via `openMeetingId`). Support `Enter` to confirm and
  `Escape` to cancel.
- Harden `safeFileName` in `HistoryModule.tsx` for arbitrary conference window
  titles: strip control characters and trailing dots/spaces, cap length (e.g.
  120 chars), and guard Windows reserved device names (`CON`, `PRN`, `AUX`,
  `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`) by falling back or prefixing.

## Risks / Trade-offs

- [One-shot fallback skips the audio gate] → If a user picks a conference app
  that is showing a non-meeting view not yet in a provider's localized
  static-view table, that view name could be captured as the title. Acceptable
  because the user explicitly initiated a Meeting on that app, and inline rename
  is one click away.
- [Detection subject is generic ("Meeting", "Chat") or noisy] → Captured as-is;
  no ad-hoc heuristics. The user can rename at any time.
- [`allMeetings` can miss a newly finished meeting if History stays open on a
  non-empty text query] → Refreshed on next mount or when the search query is
  cleared, and kept consistent across in-view deletes and renames.
- [Reading `MONITOR` / one-shot `enumerate_windows` on Meeting start] → Runs
  once per user-initiated start, never on the audio hot path.
- [Non-Windows platforms return `None` from `current_title`] → Falls back to the
  documented timestamp title; no broken behavior.

## Migration Plan

No data migration and no schema change: `meetings.title` already exists and
holds the timestamp for existing rows, which remains a valid title. Existing
meetings keep their timestamp names; only meetings created after this change can
carry a captured subject, and any meeting can be renamed and searched by title
retroactively.

Rollout is the normal app build. Rollback is a plain revert of the frontend and
Rust changes: captured names are ordinary title strings, so rows written by the
new code read fine after a revert.
