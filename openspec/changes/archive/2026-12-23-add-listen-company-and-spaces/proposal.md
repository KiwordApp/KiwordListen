# Proposal

## Why

Listen captures meetings and their notes, but the accumulated structure that makes a
growing record set valuable is missing. A company exists only as an uneditable
email-domain string attached to a person, so there is no way to see "everything about
this company" — its people, meetings and open items — and no way to correct a company's
name. Nothing groups meetings by project, subject or matter either, so History grows
into one flat list where a client's calls, a course's lectures and one-off notes are
indistinguishable.

## What Changes

- Promote a company to a **first-class, editable entity** keyed by its email domain.
  Companies are auto-derived from the **non-public email domains** of the people who
  appear in meetings, with no manual entry; users can view a company's people, meetings
  and open action items and edit its display name and notes.
- **Auto-link people to companies by email**: when an email is added to a person (by hand
  or by import), that person is linked to the matching company, creating the company if
  it does not exist yet.
- Add a **`get_company`** tool to the MCP server so agents can read a company's people,
  meetings and open action items, mirroring the existing `get_person`.
- Add **Spaces**: named collections in the left sidebar that group meetings by
  project/subject/matter. The already-present `entities` folder support and
  `meetings.folder_id` column are surfaced with create, rename, delete and
  move-a-meeting-to-a-space; no new folder storage is invented.
- Meetings that belong to no Space appear under a built-in **"My Notes"** item. The Home
  list shows **all** meetings by default; selecting a Space filters the list to that
  Space's meetings.
- Add **"New meeting"** from within a Space, so a recording started there is filed into
  that Space.

Non-goals: no data migration of existing meetings (they stay unfiled and surface under
"My Notes" through a null folder); no change to note content, transcripts or attachments;
no cross-device sync or sharing.

## Capabilities

### New Capabilities

- `listen-company`: A company as a first-class, email-domain-keyed entity, auto-linked
  from people's non-public email domains, viewable and editable (display name, notes),
  and exposed to agents through `get_company` and `get_person`.
- `listen-spaces`: Sidebar collections that group meetings by project/subject/matter,
  with a built-in "My Notes" for unfiled meetings, list filtering by the selected Space,
  and creating a meeting inside a Space.

### Modified Capabilities

None.

## Impact

- Rust backend (`handy_core/src-tauri/src/listen/`): a new `companies` table plus
  auto-upsert when a person's email is added; company read/update commands; space
  commands (create/rename/delete/list, assign a meeting to a space); `MeetingSummary`
  gains `folder_id`; all new commands registered in `lib.rs`; regenerated
  `handy_core/src/bindings.ts`.
- MCP server (`server/src/main.rs`): a new `get_company` tool; `get_person`'s company
  output becomes company records (name + domain) instead of bare domain strings while
  keeping the domain available.
- Frontend (`src/listen/`): a Space section in `ListenApp.tsx`'s sidebar;
  `HomeModule`/`HistoryModule` filter by the selected Space and expose "New meeting"
  within a Space; a company detail/edit view reachable from the People page.
- i18n: new `listen.*` keys added to every locale under
  `handy_core/src/i18n/locales/*/translation.json`.
