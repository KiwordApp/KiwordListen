# Proposal: Persist Listen Session Source Metadata

## Context

Listen sessions can pause capture and later resume it. A resumed Meeting or
Lecture session must reconnect to the same process-loopback target chosen at
start time. The process ID is an ephemeral capture input, so it must remain
owned by the active backend session instead of being inferred from frontend
state or a new process-discovery result.

This is a retrospective specification for completed task 2.1 from the
archived parent change
`archive/2026-09-20-add-listen-meeting-session-controls`. It records the
independently auditable contract for source metadata; it does not reopen the
already accepted implementation for delivery.

## Goals

- Store the selected process ID with every active Listen session that uses
  process-loopback capture.
- Preserve the existing session mode so the capture track layout remains
  deterministic.
- Make the stored source metadata available to backend resume logic without
  exposing it as a new frontend API.
- Keep Dictation sessions valid without a process ID.

## Non-Goals

- Do not implement pausing, resuming, or capture restart behavior.
- Do not persist process metadata to the meeting-history database.
- Do not add process discovery, Tauri commands, bindings, or frontend UI.
- Do not retain stale process IDs after an active session is cancelled.
