# Technical Design

## Architecture

### Data Flow (unchanged backend; UI-only wiring)

```
ExternalAudioSession endpointer → SessionEvent::Transcript
                                   ↓
          spawn_collector (session.rs L1017)
            ├─ accumulate finalised segments
            ├─ SpeakerTimeline.resolve(track, start_ms) → speaker string
            └─ emit("listen-transcript-event", ListenTranscriptEvent)
                    │
                    ├─ (frontend main app) useListenAppEvents → lines[] → MeetingModule
                    └─ (overlay bundle)    useListenAppEvents → lines[] → status overlay
```

No backend Rust changes are required. `SpeakerTimeline` already turns UIA
active-speaker events (Teams participant names) into per-segment `speaker`
strings; the `TrackId::Mic` / `TrackId::Loopback` source provides the
per-capture-side disambiguation.

### UI Tiering

```
┌─ Listen (business UI package) ─ src/listen/ui/ ──────────────────┐
│                                                                  │
│   utils/formatTimestamp.ts  ← mm:ss / H:mm:ss formatter          │
│   components/TranscriptLine.tsx                                   │
│     ├─ leading timestamp (tabular nums, kw-text-secondary)        │
│     ├─ speaker pill  (opaque on switch / dim on repeat)           │
│     └─ transcript body (kw-text-primary)                          │
│                                                                  │
├─ (consumer 1) src/listen/features/meeting/MeetingModule.tsx       │
│    └─ replace existing <div> renderer with <TranscriptLine />     │
│                                                                  │
└─ (consumer 2) handy_core/src/listen/status-overlay/main.tsx       │
     ├─ expanded panel → <TranscriptLine /> (last 50 lines)         │
     └─ collapsed capsule → single-line latest marquee + fade-swap  │
```

`status-overlay` is an independent React + TS bundle (Vite + CSS imports).
It already resolves `@listen/ui/components/*` from `handy_core/src/alias.ts`
and its own i18n scope (`listen.status_overlay.*`). Sharing a pure
presentation component + a pure pure function across both packages therefore
requires no new build config.

## Data Model

### Event payload (backend, unchanged)

```ts
interface ListenTranscriptEvent {
  meeting_id: string;
  id: string;          // per-segment stable id
  start_ms: number;    // ← timestamp source
  end_ms: number;
  text: string;
  speaker: string;     // may be empty / undefined when UIA is unavailable
}
```

### TranscriptLine Props (NEW)

```ts
interface TranscriptLineProps {
  /** Relative millisecond offset of the segment (from session start). */
  startMs: number;
  /** Speaker name; empty => Unknown speaker pill. */
  speaker: string;
  /** Finalised transcript text for this line. */
  text: string;
  /**
   * True when this line starts a new speaker group vs the previous line.
   * Consumer derives this by comparing with the previous speaker.
   * When true: full-opacity pill + extra top margin.
   * When false: dimmed pill, no extra group spacing.
   */
  isSpeakerChange: boolean;
  /** Optional css class for the enter animation on the newest line. */
  animateIn?: boolean;
}
```

### Compact capsule marquee state (overlay only)

Keep the current `lines[]` ring-buffer. Add a derived `latest = lines[lines.length - 1]`
and swap on new id.

## API / Binding Changes

- **None.** All data arrives via the existing `listen-transcript-event`
  emission path (`useListenAppEvents<ListenTranscriptEvent>`).
- No `#[specta::specta]` Rust type is touched → `bun run bindings:generate`
  is intentionally skipped.

## UI Details

### Timestamp formatting (`utils/formatTimestamp.ts`)

- `0..59_999 ms` → `"00:00" .. "00:59"`
- `>= 60_000 ms` → `"mm:ss"` (two-digit mm, two-digit ss; leading zeros)
- `>= 3_600_000 ms` → `"H:mm:ss"` (H as single digit, mm/ss two digits)
- Uses `String.prototype.padStart` + tabular CSS class
  (`font-variant-numeric: tabular-nums`) to prevent horizontal jitter.

### Speaker pill styles

- Base: `kw-bg-surface-variant` / `kw-text-on-surface-variant`, `kw-rounded-full`,
  12 px vertical padding, tight horizontal padding.
- Unknown speaker: append an i18n label `"listen.meeting.unknown_speaker"` and
  force `isSpeakerChange = false`-style dim (we cannot group what we cannot
  identify).
- Same-speaker repeat: `opacity 0.6`.

### Motion

- New line: `opacity 0→1`, `translateY(4px→0)`, duration `150ms`, easing `ease-out`.
- Capsule marquee: crossfade in/out `120ms`; text truncate via
  `text-overflow: ellipsis` + `white-space: nowrap`, **max-width** tuned so
  the status dot + timer never wrap.
- Respect `prefers-reduced-motion: reduce` → disable `translateY`, only fade
  if even fade is allowed; otherwise no animation at all.

### Accessibility

- The growing list container owns `aria-live="polite"` (not each line, to
  avoid duplicate announcements).
- `TranscriptLine` renders timestamp and speaker as aria-hidden decorative
  visuals when preceded by a hidden `ScreenReaderOnly` text segment, e.g.
  `12:34, 张三: 这周的评审…`, which is what screen readers read.
- Speaker pill uses `span role="group"` with no extra aria-label (it is a
  decorative visual grouping, not an interactive control).

## i18n Keys

Added to both the main app locale and the overlay locale (overlay uses the
same `zh-CN` / `en` pattern, loaded from its own `locales/` folder):

| Key | Purpose |
|---|---|
| `listen.meeting.unknown_speaker` | "Unknown speaker" pill fallback |
| `listen.status_overlay.latest_line` | (optional) sr-only label for marquee region |

## Risks / Mitigations

1. **Overlay bundles the shared component twice.** Acceptable — it is a tiny
   pure presentation component (~40 lines) and avoiding it would require
   setting up a real shared package. Size cost ≈ 0.
2. **Marquee width causes layout shift.** Fix with a fixed-width region
   (`flex: 1 1 auto` with `min-width: 0`) inside the existing flex capsule.
3. **Tabular numerals not available in fallback fonts.** The chosen font in
   `src/listen/ui/theme/fonts` ships with tabular digits; add a CSS fallback
   of `font-feature-settings: "tnum"` for robustness.
