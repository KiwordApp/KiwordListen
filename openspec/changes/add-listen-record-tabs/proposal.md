# Proposal: Record Tabs (Transcript / My Note / AI Summary / Todo List)

## Context

The live session view (`MeetingModule`) only shows the transcript and a
plain-text scratchpad textarea while dictating; the note / AI summary /
todo contents introduced by `add-listen-blocknote-editor` are reachable
only in the history detail view. The history detail view stacks all four
content cards vertically, so reaching the note or summary means scrolling
past the transcript.

## Goals

- Give every record surface — the live session card during
  recording/paused, and each history detail view — the same four-tab
  navigation: **Transcript, My Note, AI Summary, Todo List**, with
  Transcript first and selected by default.
- Upgrade the live session scratchpad from the plain textarea to the same
  lazy BlockNote editor (`KiwordEditor`) used in history, so notes are
  formatted consistently everywhere.
- Make the AI summary viewable and editable in the live session too,
  with the same compare-and-swap save and conflict recovery as history,
  so agents can co-edit a summary while the meeting is still running.
- Keep Todo List read-only (AI-owned) in both views.

## Non-Goals

- No backend, schema, binding, or MCP changes (no new commands; action
  items stay AI-owned and app-read-only).
- No periodic polling for agent writes: summary/todo refresh happens on
  tab activation and window focus only.
- No multi-panel co-visibility; one tab at a time.

## Relation to `add-listen-blocknote-editor`

This change modifies two of its requirements:

- FR-1: `KiwordEditor` remains code-split (`React.lazy`), but is now
  loaded from the live session view as well as the history detail view.
- FR-2: the live Meeting textarea is replaced by the editor; markdown
  loading and line-break behavior carry over unchanged.

Everything else in that change (schema, codec, CAS command, MCP
descriptions, theme mapping, i18n) is reused as-is.
