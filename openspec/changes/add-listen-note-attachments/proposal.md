# Proposal

## Why

A Listen note is plain markdown, so the evidence a meeting actually produces on
paper - a whiteboard photo, a slide screenshot - has nowhere to go. Notes are also
what a connected agent reads through the `kiword-listen` MCP server, so an image that
cannot live in the note cannot reach the agent either.

Listen already keeps everything on the user's machine and already hands meeting data
to agents by local path. Images fit that model: the files stay in a local directory
and the agent receives paths, nothing else.

## What Changes

- Let the user insert images into a meeting's My Note by pasting from the clipboard
  or choosing a file; the file is copied into the app's local data directory under
  `attachments/<meeting_id>/`.
- Store a stable, relative reference to the image in the note markdown, so the note
  stays portable within the data directory; the app resolves the reference to the
  local file for display.
- Stop excluding image blocks from the note editor's restricted schema (the codec
  currently drops any media).
- Resolve those references to absolute local paths when the MCP server returns a
  meeting's user scratchpad, and list the meeting's attachment files, so a connected
  agent can read the images as ordinary local files under the user's own
  authorization. No image bytes are sent over MCP.
- Delete a meeting's attachment directory when the meeting is deleted.

## Capabilities

### New Capabilities

- `listen-note-attachments`: Insert local image files into a meeting note, keep them
  in a local attachment directory, and expose them to connected agents as local file
  paths.

### Modified Capabilities

None.

## Impact

- Rust: `handy_core/src-tauri/src/listen/` - new attachment commands (save / resolve
  / root), attachment-directory cleanup on meeting delete, `src/bindings.ts`
  regenerated.
- Frontend: `src/listen/ui/utils/kiwordMarkdown.ts` (schema + codec),
  `src/listen/ui/components/KiwordEditor.tsx` (`uploadFile`, `resolveFileUrl`),
  `src/listen/features/record/RecordNote.tsx`, i18n keys.
- MCP server: `server/src/main.rs` (`get_meeting_overview` scratchpad resolution plus
  an attachment listing) - no database schema change.
- No new dependencies. `user_scratchpad` stays a TEXT column; image files live
  outside the database.
