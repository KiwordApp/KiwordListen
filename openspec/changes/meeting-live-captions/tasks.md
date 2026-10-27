# Implementation Tasks

- [ ] 1. Shared primitives (design tokens, pure utilities, pure component)
  - [ ] 1.1 Add `src/listen/ui/utils/formatTimestamp.ts` implementing
          `mm:ss` / `H:mm:ss` formatting rules with leading zero padding.
  - [ ] 1.2 Build `src/listen/ui/components/TranscriptLine.tsx` matching the
          TranscriptLineProps contract in design.md:
          timestamp + speaker pill + text, grouping via `isSpeakerChange`,
          reduced-motion aware enter animation via `animateIn`,
          `aria-hidden` decorations + hidden screen-reader fragment.
  - [ ] 1.3 Register i18n key `listen.meeting.unknown_speaker` (zh-CN + en)
          in the main app locale files; also add any overlay-specific keys
          (`listen.status_overlay.latest_line`) to the overlay locale.
  - [ ] 1.4 Smoke-check: `bunx tsc --noEmit` in `handy_core/`.

- [ ] 2. Meeting main view integration
  - [ ] 2.1 In `src/listen/features/meeting/MeetingModule.tsx`, replace the
          existing per-line `<div> {speaker}: {text} </div>` renderer with a
          `<TranscriptLine />` map over `segments`.
  - [ ] 2.2 Derive `isSpeakerChange` by comparing the current `speaker` with
          `segments[i - 1]?.speaker`; treat empty/unknown speakers as equal
          so they do not create spurious groups.
  - [ ] 2.3 Set `animateIn={i === segments.length - 1}` so only the newest
          line performs the enter animation.
  - [ ] 2.4 Preserve auto-scroll-to-bottom; verify `aria-live="polite"` lives
          on the list container, not on individual lines.
  - [ ] 2.5 Validation: `bunx tsc --noEmit` + `bun run lint` on modified files.

- [ ] 3. Status overlay integration (independent bundle)
  - [ ] 3.1 Expanded panel: replace the per-line renderer in
          `handy_core/src/listen/status-overlay/main.tsx` with
          `<TranscriptLine />` over the last 50 lines; derive
          `isSpeakerChange` identically to task 2.2. Preserve the existing
          auto-scroll / manual-scroll unpin logic.
  - [ ] 3.2 Collapsed capsule: add a latest-line region (flex child,
          `min-width: 0`, `flex: 1 1 auto`) right of the status dot + timer.
          Show latest `speaker: text`, single-line ellipsis. Crossfade on
          id change (120 ms) and respect reduced-motion.
  - [ ] 3.3 Keep existing recording state display (timer, level, status dot)
          untouched; the marquee must never cause capsule wrap or grow.
  - [ ] 3.4 Validation: `bunx tsc --noEmit` in `handy_core/` (overlay bundle
          types are included in the TS project via root includes).

- [ ] 4. Final validation & acceptance
  - [ ] 4.1 Static checks: `bunx tsc --noEmit` + `bun run lint` (UI-only
          changes; no Rust / bindings work required).
  - [ ] 4.2 Manual scenarios (covered in requirements):
        (a) compact capsule shows newest line with speaker,
        (b) expanded panel lines show timestamps + speaker-switch grouping,
        (c) meeting main view shows identical rendering,
        (d) unknown-speaker fallback pill renders correctly,
        (e) reduced-motion disables slide animations.
  - [ ] 4.3 Archive spec via `verify-archive` skill on approval.
