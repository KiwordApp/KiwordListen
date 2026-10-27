# Implementation Tasks

- [x] 0. Prerequisite
    - [x] 0.1 Move `HistoryModule`'s render-time `void refresh(query)` into an
      effect (skip if already fixed separately)
- [x] 1. Backend
    - [x] 1.1 `StorageManager::set_meeting_summary` (compare-and-swap in an
      immediate transaction) and the `update_listen_meeting_summary` command,
      registered in `lib.rs`
    - [x] 1.2 `cargo test` for `listen::storage`: summary CAS (match, stale
      base, empty → NULL, corrupted stored JSON, unknown id)
    - [x] 1.3 `bun run bindings:generate`
    - [x] 1.4 MCP server strings: `write_meeting_summary` description and
      server instructions (co-edited summary, read the latest first, preserve
      user edits); `cargo check` in `server/`
- [ ] 2. Editor foundation
    - [x] 2.1 Add exact pins: `@blocknote/core`/`react`/`mantine` 0.55.x,
      `@mantine/core`/`hooks` 8.3.x, `@happy-dom/global-registrator` (dev);
      verify no `xl-*` or `shadcn` in the lockfile
    - [x] 2.2 `kiwordMarkdown.ts`: restricted schema, headless codec, `<`
      placeholder swap; `bun test` round trips for `<TBD>` / `List<String>`,
      multi-line plain text, `- ` lines (stable after a second round trip),
      and fenced code containing `<div>` and `## x`
    - [x] 2.3 `KiwordEditor.tsx`: `initialContent` from the codec, Mantine
      `BlockNoteView` with the resolved `theme`, trimmed formatting toolbar,
      `links` policy via `openUrl`, dictionary, `aria-label`, 1.5 s settle +
      unmount flush
    - [x] 2.4 Unlayered `--bn-*` → `kw-*` mapping CSS on `.bn-root` selectors
      for both schemes; no Inter font import
    - [x] 2.5 Lazy loading with a skeleton fallback
- [ ] 3. Note editor
    - [x] 3.1 `DetailScratchpad`: load `user_scratchpad` through the codec;
      autosave markdown via the existing command; empty → NULL; drop the save
      button; saved/error status
- [ ] 4. Summary editor
    - [x] 4.1 `summarySections.ts`: load blocks (plain-text H2 titles, content
      through the codec with demoted headings, untitled first section), split
      at H2, untouched-section preservation; `bun test` for these rules
    - [x] 4.2 `DetailSummary`: lazy editor with CAS autosave; conflict →
      reload + notice; focus refresh when clean (also shows a newly written
      summary); clearing keeps the editor until the next load
- [ ] 5. i18n & licensing
    - [x] 5.1 en/zh keys for summary saved / save failed / reloaded after an
      AI update; remove the orphaned `listen.history.scratchpadSave`
    - [x] 5.2 BlockNote MPL-2.0 third-party notice with its source URL
- [ ] 6. Verification
    - [x] 6.1 Extend `bun run lint` to cover `src/listen`; run it and
      `bunx tsc --noEmit`
    - [ ] 6.2 Manual checks: live-meeting multi-line note with `<TBD>` and
      `- ` lines → history → edit → reopen; summary whose content has `##`
      and fenced code, edit one section and inspect the stored JSON; undo
      right after opening; Back / navigation switch within 1.5 s; MCP write
      while the view is open followed by an edit (conflict) and while the
      window is unfocused (focus refresh); forced light/dark vs OS setting;
      zh/en editor UI; link opens in the system browser
