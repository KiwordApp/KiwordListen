# Proposal: Auto Meeting Detection with Start Prompt

## Context

Today a user must **manually** open the Meetings view, pick the meeting app
from "Application to capture", and press start. The app already has every
building block for automation but nothing watches for meetings:

- `list_listen_capture_processes` enumerates **all** visible windows, so the
  picker is noisy (browsers, editors, IM windows …) — most of them are not
  meeting sources at all.
- The `listen_status_overlay` window only appears *after* a session started;
  it is never used to *invite* the user to start one.
- `adapters/win_uia_observer.rs` already proves the pattern of per-app
  (Teams-first) accessibility integration, but there is no "is a meeting
  running right now?" signal.

Observed real-world new-Teams window titles (user-supplied):

- In a meeting: `test | Fluxink Technology Inc. | kevin.cheng@robzo.ai | Microsoft Teams`
- Calendar view: `Calendar | Fluxink Technology Inc. | kevin.cherng@robzo.ai | Microsoft Teams`

I.e. the title is `<context> | <org> | <account> | Microsoft Teams`, where
`<context>` is the **meeting subject** while in a meeting, or a **static view
name** (Calendar / Chat / …) otherwise. The `| Microsoft Teams` brand suffix
and the `@`-containing account segment are locale-independent anchors, which
makes this a stable detection signal without touching the UIA tree.

## Goals

- A background detector that watches supported meeting apps (Teams first) and
  reliably raises a "meeting started" signal (title-anchor heuristics +
  debounce; architecture open to UIA/audio confirmation later).
- When a meeting is detected and no Listen session is active, reuse the
  `listen_status_overlay` window to show a **start prompt**: "meeting
  detected — start transcription?" with [Start] / [Dismiss] actions.
- Filter the Meetings view "Application to capture" picker down to **supported
  meeting apps only**.
- A pluggable `MeetingProvider` registry so Zoom etc. can be added by
  writing one pure parser + declaring executable names — no monitor/overlay
  changes.
- Close the lifecycle loop (Granola-style): meeting **end** is detected with
  the same monitor — when the recorded meeting hangs up mid-session, the
  overlay offers "meeting ended — stop transcription?" (never auto-stops),
  and a default-noop `enrich_metadata` provider hook leaves room for future
  calendar context (meeting attendees, agenda) without any v1 integration.
- Localization-safe precision: the static-view exclusion table ships in the
  mainstream UI languages, and any *unknown* context segment must be
  corroborated by an active audio render session on the meeting process
  (read-only `IAudioSessionControl2` probe) before a prompt fires — false
  positives are structurally suppressed for uncovered languages.
- User control: a "Detect meetings automatically" setting (default on) can
  switch detection off entirely; recording always requires an explicit
  click.

## Non-Goals

- **No auto-start**: transcription never begins without an explicit user
  click on the prompt.
- No support for Zoom / Webex / Meet in this change (architecture only).
- No settings toggle for detection (always on, prompt-only behavior).
- No UIA-based identity extraction in v1: Teams account email is already in
  the window title; UIA identity becomes a provider extension point for apps
  that lack title information (Zoom).
- No calendar integration in v1 (Outlook / Google): the `enrich_metadata`
  hook defines the seam only.
- No settings **surface** beyond a single on/off toggle for detection
  (no per-provider config, no per-meeting rules).
- No changes to Lecture / Dictation capture-source behavior (they keep the
  full process list).
