# Requirements

## Functional Requirements

- [ ] **FR1 — Meeting process detection**: A background Windows monitor polls
      visible top-level windows (~every 3 s) and asks a provider registry
      whether any window belongs to a supported meeting app **in a live
      meeting**. Detection works with no user interaction and no main window
      open.
- [ ] **FR2 — Layered Teams signal (v1 provider)**: Classification runs in
      three layers, ordered so false positives are structurally suppressed:
      1. **Hard anchors (locale-independent)**: executable is `ms-teams.exe`
         (or legacy `teams.exe`), title ends with `| Microsoft Teams`, title
         has ≥ 3 `|`-separated segments, exactly one segment contains `@`.
      2. **Known-view rejection**: the context segment (first) is compared
         against a localized static-view table (en, zh-CN, zh-TW, ja, ko,
         de, fr, es, pt, ru, it) — a match means NOT a meeting. The table is
         plain data, extendable without code changes.
      3. **Audio corroboration gate**: if the context is not in the table
         (meeting subject OR an uncovered localized view name), require an
         active audio render session owned by the meeting process tree
         (read-only `IAudioSessionManager2` / `IAudioSessionControl2` probe,
         no capture attachment) before classifying as in-meeting.
      The pure classification function is unit-testable; the audio probe is
      isolated behind an injectable `fn(pid) -> bool` for tests.
- [ ] **FR3 — Debounce**: A meeting counts as started only after **2
      consecutive** positive polls, and as ended only after **2 consecutive**
      negative polls — pre-join screens and title transitions never flash the
      prompt.
- [ ] **FR4 — Start prompt on the status overlay**: When a meeting is
      detected while no Listen session is active, the `listen_status_overlay`
      window switches to a prompt form (bottom-center, always-on-top) showing
      the detected app, meeting subject and — when available — the account
      identity, with two actions: **Start transcription** and **Dismiss**.
- [ ] **FR5 — One-click start**: Clicking Start transcription invokes the
      existing `startListenSession("meeting", pid)` flow with the detected
      PID; the overlay returns to its normal session Pill behavior.
- [ ] **FR6 — Dismiss & suppression (meeting anchor)**: Each detected
      meeting is identified by an anchor `(provider_id, process_id,
      meeting_title)`. Dismiss hides the prompt and puts that anchor into
      the suppressed state: while the anchor remains the currently detected
      meeting it is **never prompted again**. Suppression is lifted when the
      meeting ends or its subject changes (new anchor). If the meeting ends
      while the prompt is showing, the prompt auto-hides. Prompt is never
      shown while a session is active, and any active session state
      (show Pill / hide) always wins over the prompt form.
- [ ] **FR7 — Meeting end while recording**: When the monitor detects the
      recorded meeting ended (title left the meeting pattern / process
      exited, debounced per FR3) while a Listen session is active **and**
      the session's capture source PID equals the ended meeting's PID, the
      overlay shows an end hint: "Meeting ended — stop transcription?" with
      [Stop & finalize] (invokes the existing stop flow) and [Continue]
      (session keeps running, hint hides, no re-hint for that anchor).
      Recording is never stopped automatically. Meetings unrelated to the
      active session's source stay silent.
- [ ] **FR8 — Picker filtering**: The Meetings view "Application to capture"
      picker lists **only** processes matching a registered meeting provider
      (today: Teams). Lecture and Dictation keep listing all eligible
      processes. The command layer exposes the filter via an explicit
      parameter rather than a hidden behavior change.
- [ ] **FR9 — Extensible provider architecture**: Adding a meeting app =
      adding one provider module (executable names + pure
      title/window classifier + optional identity extractor) and registering
      it in one list. The monitor, overlay prompt, picker filter and event
      wiring are provider-agnostic.
- [ ] **FR10 — User identity & metadata hooks**: The provider may supply a
      user identity for display ("kevin.cheng@robzo.ai"). Teams v1 parses it
      from the title; the trait defines default-noop async extension points
      — `query_user_identity(pid)` (future UIA-based providers) and
      `enrich_metadata(meeting)` (future calendar/attendee enrichment, e.g.
      "与 Kevin 的产品对齐会 · 3 位参会人") — so context can be added later
      without touching monitor/overlay code.
- [ ] **FR11 — Compliance**: All user-visible strings via i18next (main app
      + overlay locales, en + zh-CN); prompt UI uses `KiwordButton` and
      `kw-*` tokens; detection events are typed tauri-specta events and
      `bindings.ts` is regenerated.
- [ ] **FR12 — Detection toggle**: A "Detect meetings automatically"
      setting (default **on**) lives in the Listen settings page. When
      off, the monitor skips polling entirely — no prompts, no end hints —
      and takes effect immediately without restart. The Meeting picker
      filter (FR8) is independent and always applies. Users always retain
      the manual start path regardless of the toggle.

## User Scenarios

1. User is in Chat view of Teams, then joins meeting "test": within ~6 s the
   overlay pops up bottom-center: "Meeting detected — test · Microsoft
   Teams". Clicking Start transcription begins a Meeting session with the
   Teams process as capture source.
2. User browses Teams Calendar / Chat / Calls: no prompt ever appears (static
   view names are filtered by the provider).
3. User clicks Dismiss: prompt hides and does not reappear for that meeting
   anchor no matter how long the meeting runs; after the meeting ends and a
   different meeting starts, the prompt appears again.
4. A Listen session is already recording: detection continues silently but no
   prompt interrupts; the session display on the overlay is unaffected.
5. User hangs up Teams mid-recording: within a few seconds the overlay shows
   "Meeting ended — stop transcription?"; clicking Stop & finalize ends the
   session through the normal stop flow, clicking Continue keeps recording
   without further hints.
6. The Meetings picker now shows only `ms-teams.exe — test | Fluxink … |
   Microsoft Teams`, not Chrome / Explorer / random apps.
7. A user with a French Teams UI is in Chat view ("Discussions | org |
   email | Microsoft Teams"): the context is not in the view table, but no
   audio session is active on the process → no prompt. Joining a real
   meeting starts the audio session → prompt appears.
8. The user turns off "Detect meetings automatically" in settings: polling
   stops immediately; nothing pops up during meetings until re-enabled.
