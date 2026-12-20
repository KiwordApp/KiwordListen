# Tasks

## 1. Attachment storage (backend)

- [ ] 1.1 Add an attachment module with the portable-aware attachment root (`<app_data_dir>/attachments`) and a "save attachment" command that validates the type and size, uses the original file name only to derive the extension, writes `<root>/<meeting_id>/<uuid>.<ext>` and returns the stored reference `attachments/<meeting_id>/<uuid>.<ext>`; verify with unit tests that a valid image lands in the meeting's directory, the file name is a UUID (never the original name), a non-image is rejected, and an oversized file is rejected without writing.
- [ ] 1.2 Add a "resolve attachment" command that turns a stored reference into an absolute path and rejects anything resolving outside the attachment root (traversal, absolute input, another meeting's path); verify with unit tests for one accepted reference and the rejected cases.
- [ ] 1.3 Remove a meeting's attachment directory in the meeting delete path, best-effort, without failing the delete; verify with unit tests that the directory is gone, another meeting's directory is untouched, and a delete still succeeds when removal fails (`cargo test --lib listen::` for the touched modules).
- [ ] 1.4 Regenerate bindings from `handy_core/` (`bun run bindings:generate`) and verify the new commands and types appear in `handy_core/src/bindings.ts`.

## 2. Note editor support (frontend)

- [ ] 2.1 Add `image` to the restricted schema in `kiwordMarkdown.ts` (and update the schema comment that currently promises media is excluded); verify a codec unit test round-trips an image block through `markdownToBlocks` / `blocksToMarkdown` and keeps the reference unchanged.
- [ ] 2.2 Give `KiwordEditor` a nullable `meetingId` prop and implement `uploadFile` (save command; refuses with a translated message when no meeting id is known) and `resolveFileUrl` (an `attachments/` reference resolves then goes through `convertFileSrc`; any other reference passes through); verify `bunx tsc --noEmit` and `bun run lint`.
- [ ] 2.3 Thread `meetingId` from `RecordNote` into the editor and add the new i18n keys to both `en` and `zh` translation files (only the keys actually used); verify `bunx tsc --noEmit`, `bun run lint`, and that no key is referenced without existing in both files.

## 3. MCP server read path

- [ ] 3.1 Resolve `attachments/...` references in the returned `userScratchpad` to absolute paths derived from `db_path.parent()`, leaving the database value untouched; verify with a unit test over a temp database and temp attachments directory that the returned note contains absolute paths.
- [ ] 3.2 Add an `attachments` array (file name and absolute path) to `get_meeting_overview` and mention attachments in the tool description and server instructions; verify with a unit test that a meeting with attachments lists them and a meeting without reports an empty list.

## 4. Integration verification

- [ ] 4.1 End-to-end: in My Note, paste a screenshot and add an image from a file in both the live session and a history detail, confirm both render inline and survive closing and reopening the note. Manual (needs the running desktop app).
- [ ] 4.2 Confirm an agent can reach the images: with an MCP client connected, `get_meeting_overview` returns the note with absolute local paths, the `attachments` list matches the files on disk, and the response carries no image bytes. Manual (needs the running desktop app plus a connected MCP client).
- [ ] 4.3 Confirm deletion: deleting a meeting removes its attachment directory while other meetings' attachments stay; also confirm the note's image renders from the local copy after the source file is moved or deleted. Manual (needs the running desktop app).
- [ ] 4.4 Confirm the refusal paths: adding a non-image file and inserting an image before a meeting id is known each show a translated message and write no attachment file. Manual (needs the running desktop app).

## Workflow follow-up

- Archive the change after the project's review requirements are satisfied.
- Verify the archived result (new main spec created under `openspec/specs/listen-note-attachments/`).
