# Proposal: Meeting Live Captions (Unified Transcript Display)

## Context

Listen's meeting pipeline already broadcasts a per-segment transcript event
(`listen-transcript-event`, payload: `meeting_id / start_ms / end_ms / text / speaker`)
with **real-time speaker attribution** driven by UIA speaker events from the
meeting app (e.g. Teams participant names). Both consumer UIs already subscribe
to this event, but each renders it differently and incompletely:

- **Meeting main view** (`src/listen/features/meeting/MeetingModule.tsx`):
  shows `speaker: text` per line — **no timestamps**, no visual speaker-switch
  grouping.
- **Status overlay** (`handy_core/src/listen/status-overlay/main.tsx`, an
  independent bundle): expanded panel lists the last 50 lines with a speaker
  pill — **no timestamps**, rendering logic duplicated from the main view; the
  compact (collapsed) capsule shows recording state only, with **no caption
  awareness**.

The result: users cannot tell when each sentence was said, cannot visually
track speaker changes, and the compact overlay gives zero transcript feedback.

## Goals

- One shared transcript line component (`TranscriptLine`) used by BOTH the
  meeting main view and the status overlay, so the two surfaces always stay
  visually consistent.
- Every caption line carries a **relative timestamp** (`mm:ss`, rolling to
  `H:mm:ss` past one hour).
- **Speaker switching** is visually explicit: a bright pill + group spacing on
  speaker change; consecutive same-speaker lines de-emphasize the pill.
- The compact overlay capsule gains a **latest-line marquee** (single-line,
  truncated, fade-swap) so users sense "who is saying what" without expanding.

## Non-Goals

- No backend changes: speaker attribution, dual-track capture, and the event
  stream already exist; `bindings:generate` is not needed.
- No voice-print diarization: UIA-based attribution covers Teams/Zoom-style
  meetings; unknown speaker falls back to an i18n label.
- No transcript search, translation, or export features.
- No changes to recording state display (timer, level meter) on the capsule.
