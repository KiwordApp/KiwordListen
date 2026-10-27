# Requirements

## Functional Requirements

- [ ] **FR1 — Shared caption line component**: A single `TranscriptLine`
      component renders every caption line with three parts: leading
      timestamp, speaker pill, and transcript text. Both the meeting main
      view and the status overlay expanded panel MUST use it.
- [ ] **FR2 — Timestamp**: Each line shows the segment start time relative to
      session start, formatted `mm:ss` (or `H:mm:ss` when >= 1 hour), rendered
      with tabular numerals so digits do not jitter while streaming.
- [ ] **FR3 — Speaker switch feedback**:
  - When `speaker` differs from the previous line, the pill renders fully
    opaque and the line gets extra top spacing (visual grouping).
  - Consecutive same-speaker lines render the pill at reduced opacity (~60%).
- [ ] **FR4 — Unknown speaker fallback**: When `speaker` is absent, the pill
  shows the i18n label "Unknown speaker" in a muted style. Text is never
  dropped.
- [ ] **FR5 — Meeting main view**: replaces its hand-rolled line rendering
  with `TranscriptLine`; existing auto-scroll-to-bottom behavior is preserved.
- [ ] **FR6 — Status overlay expanded panel**: replaces its hand-rolled line
  rendering with `TranscriptLine` (last 50 lines); existing auto-scroll /
  manual-scroll unpin behavior is preserved.
- [ ] **FR7 — Compact capsule marquee**: the collapsed overlay capsule shows
  the newest line as a single truncated line (`speaker: text`), swapped with a
  short fade-in when a new line arrives; no layout shift of the existing
  status dot / timer.
- [ ] **FR8 — Accessibility & motion**: the newest line animates in (fade +
  4px slide, ~150ms) and lives in an `aria-live="polite"` region; reduced
  motion must disable the slide.
- [ ] **FR9 — Design-system compliance**: all colors/radii use `kw-*` tokens;
  regulation components (`KiwordCard`, etc.) where applicable; all
  user-visible strings go through i18next (both main app and overlay locales).

## User Scenarios

1. During a Teams meeting a participant speaks: the compact overlay capsule
   immediately shows "张三: 我们提前到周三吧" without expanding.
2. The user expands the overlay: the panel lists recent lines, each with its
   timestamp and speaker pill; speaker switches are clearly grouped.
3. In the meeting main view the user watches the full transcript grow line by
   line, auto-scrolling to the newest line.
4. UIA speaker events are unavailable (unsupported meeting app): every line
   shows the muted "Unknown speaker" pill instead of a name, with no loss of
   text.
