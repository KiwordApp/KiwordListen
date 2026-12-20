# Design

## Context

See proposal.md - Why. The relevant current state:

- A note is markdown in `meetings.user_scratchpad` (TEXT). `RecordNote` autosaves it
  through `updateListenMeetingScratchpad`; the app is its only writer.
- The editor is BlockNote 0.55 (`KiwordEditor`), created through a **restricted
  schema** in `kiwordMarkdown.ts`: the comment there says the subset exists precisely
  to keep media, tables and colors out of the editor and the codec. `markdownToBlocks`
  / `blocksToMarkdown` run on a headless editor with the same schema, so anything the
  schema omits is dropped on load.
- BlockNote 0.55 already supports `uploadFile` (used on paste / file insert) and
  `resolveFileUrl` (the image block's render already calls it before setting `src`).
- `portable::app_data_dir` is the portable-aware data root; `listen.db` sits directly
  in it, and the MCP server is launched with `--db <that path>` and keeps it as
  `db_path`.
- The Tauri asset protocol is enabled with an `allow: ["**"]` scope, and
  `convertFileSrc` is already used elsewhere in the app.
- `get_meeting_overview` in `server/src/main.rs` returns `user_scratchpad` verbatim.
- Authorization is the existing opt-in: the user wires Claude Desktop / Claude Code in
  the Listen MCP settings module, and the agent's own tool permission governs file
  reads. No per-meeting gate exists or is added.

## Goals / Non-Goals

**Goals:**
- Insert a local image into a note and have it survive the markdown round trip.
- Keep the note in the database text-only; the image is a file on disk.
- Hand a connected agent a usable local path, never bytes.

**Non-Goals:**
- Images in the AI summary, action items, or elsewhere - My Note only.
- Drop-onto-editor upload (see Decision: insert sources).
- Any image processing: no annotation, cropping, resizing, transcoding, or OCR.
- An attachment table, deduplication, or garbage collection of files orphaned when a
  user deletes an image from a note.

## Decisions

### Decision: Add only `image` to the restricted schema
Add `image: defaultBlockSpecs.image` to the schema in `kiwordMarkdown.ts` and nothing
else; media other than images, tables and colors stay out. BlockNote's markdown
exporter already writes `![alt](url)` and its parser reads it back into an image block,
so the codec needs no special case. The comment on the schema is updated to say images
are now allowed.

*Alternatives:* a custom "attachment" block - rejected (a custom block needs custom
markdown serialization for no user-visible gain); keep attachments out of the markdown
and store them in a new table - rejected (the agent would lose the in-place context,
and the note would need a second read path).

### Decision: Store files in `<app_data_dir>/attachments/<meeting_id>/<uuid>.<ext>`
One directory per meeting, a UUID file name plus the original extension, under the same
portable-aware root as `listen.db`. Grouping lets a meeting delete take its images with
it, and the MCP server can derive the root from `db_path.parent()` without a new
argument.

The UUID name is required, not incidental: the original name must never reach the disk
or the note. An original name can contain spaces, parentheses and CJK characters, all of
which break or need encoding in a markdown link destination, and reusing it would also
leak the source description into a file the agent can list.

*Alternatives:* image bytes in a SQLite BLOB column - rejected (breaks "paths only",
bloats the database and its backups); one flat global directory - rejected (no cheap
per-meeting cleanup, collisions need extra handling); keep the original file name -
rejected (markdown-unsafe characters, collisions, and needless disclosure).

### Decision: The note stores a relative reference
The stored markdown references `attachments/<meeting_id>/<file>` with forward slashes
and a UUID name. This keeps the database portable and, crucially, round-trips: an
absolute Windows path inside a markdown link destination is fragile (backslashes are
escape characters, and a user name with a space breaks the destination), while
`attachments/12/9f3c.png` is inert to the parser.

*Alternative:* store the absolute path - rejected for the round-trip breakage and for
pinning the database to one machine, which portable mode explicitly supports moving.

### Decision: The backend writes the file; the frontend never writes
A Tauri command takes the meeting id, the original file name and the bytes, validates
the type and size, and writes the copy under the attachment root, returning the stored
relative reference. The backend owns the path, so the trust boundary stays in Rust.

*Alternative:* `plugin-fs` `writeFile` from the frontend - rejected: the capability
currently grants only `fs:read-files`, and an `$APPDATA` scope would not cover a
portable-mode `Data/` directory, since the app redirects that path itself rather than
through Tauri's path API.

### Decision: Render through `resolveFileUrl` + the asset protocol
`KiwordEditor` passes `resolveFileUrl` that calls a resolve command returning the
absolute path for an `attachments/` reference and then `convertFileSrc` on it; any
other reference (for example an `http(s)` image the user pasted as a link) passes
through untouched. The resolve command rejects a reference that escapes the attachment
root; a reference whose file is simply gone still resolves to a path, so the block shows
a broken image instead of going unresolved (BlockNote sets `src` only when
`resolveFileUrl` resolves).

*Alternative:* store an already-converted `asset://` URL - rejected: it is a machine-
and-version-specific value written into the note.

### Decision: Insertion sources are paste and the image block's file chooser
Both funnel through BlockNote's `uploadFile`, so one command path serves them. Dragging
an OS file onto the editor is explicitly excluded: Tauri intercepts OS drops for the
app-level import overlay, so a drop over the editor imports a meeting rather than
attaching an image.

### Decision: Insertion needs a known meeting id
`uploadFile` refuses while no meeting id is known (the live view's opening window, and
the reason `RecordNote` already models `meetingId: number | null`), with a message
rather than writing a file no meeting owns. `meetingId` is threaded into the editor.

### Decision: The MCP server resolves references and lists files
`get_meeting_overview` rewrites each `attachments/...` reference in the returned
`userScratchpad` to `db_path.parent()/attachments/...` and adds an `attachments` array
(file name + absolute path) built by listing the meeting's directory. The database
value is untouched, so the server stays read-only for attachments and no image bytes
enter the protocol.

*Alternative:* an MCP resource or tool returning file contents - rejected: the design
calls for paths, and it would push image bytes through the agent protocol.

### Decision: A meeting delete removes its attachment directory
The meeting delete path also removes `<root>/attachments/<meeting_id>`, best-effort: a
failure to remove files must not fail the delete itself.

## Risks / Trade-offs

- [Image bytes over IPC] → Tauri serializes a `Vec<u8>` argument as a JSON number
  array, so a multi-megabyte photo costs several times its size in transit. Mitigation:
  cap the accepted size with a clear message and keep the write off the render path. If
  it proves slow in practice, move the write to `plugin-fs` with a scope added for the
  app data directory; the stored reference and the resolve root do not change.
- [Exposure to agents] → whiteboard photos become readable by any agent the user has
  connected. This is the user's opt-in: connecting the MCP client is the authorization,
  and the agent's own file-access permission is the second gate. Deliberate, and
  revisitable as a setting.
- [Missing file] → a reference that resolves to nothing must not break the note; the
  resolve command returns a path regardless, so the block shows a broken image and the
  rest of the note still opens.
- [Portable mode] → the write root and the MCP root are both derived (from the app data
  dir and from the db path), never stored, so both follow a portable relocation.
- [Pre-existing image markdown] → a note that already contained `![]()` had it
  silently dropped by the old codec. After this change it survives. No migration, and
  no note can contain a reference the app cannot resolve.
- [Orphaned files] → deleting an image from a note leaves the file behind. Accepted:
  the meeting delete is the cleanup boundary, and files are small.

## Migration Plan

Additive; no schema or data migration. `user_scratchpad` stays TEXT and the attachment
directory is created on first use. Rollback is removing the schema/codec addition, the
commands and the MCP resolution; leftover files are inert and a note that references
them degrades to the missing-image case.
