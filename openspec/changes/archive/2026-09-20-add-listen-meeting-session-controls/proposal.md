# Proposal: Start and Control Listen Meeting Sessions

## Context

Kiword Listen already has a backend session state machine, Windows process-loopback capture, microphone capture, a status overlay, and persistent meeting history. The main Listen window still renders Meeting, Lecture, and Dictation as placeholders, and no Tauri commands expose the session manager to the frontend. Users therefore cannot start or control a meeting transcription.

## Goals

- Let a user choose a running meeting application and start a Meeting session from the main Listen window.
- Expose start, pause, resume, stop, cancel, and current-state session operations through typed Tauri commands.
- Keep the main window and the status overlay synchronized with the authoritative backend session state.
- Make pause stop incoming capture rather than only changing the displayed state.
- Surface actionable, localized errors for unavailable capture, invalid process selection, and failed session operations.

## Non-Goals

- Do not change the existing transcription, VAD, speaker attribution, storage, or MCP pipelines.
- Do not add real-time transcript rendering to the Meeting screen.
- Do not add Lecture or Dictation screens in this change, beyond keeping the backend command API reusable for those modes.
- Do not add support for non-Windows process-loopback capture.
