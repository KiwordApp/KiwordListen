---
name: release-notes
description: Write Kiword Listen release notes for a version range. Use when the user asks for release notes (发布说明) or names two versions to compare. Do not use for product docs or changelog files.
---

# Release Notes

Write and publish the release notes of Kiword Listen (repository `KiwordApp/KiwordListen`) for a version range.

## Inputs

The user must provide both ends of the range. If either is missing, ask once before doing anything else:

- **from**: the previous *published* release. Default suggestion from `gh release list` (the entry marked `Latest`).
- **to**: the version being released. Default suggestion: the newest draft.

Accept `0.1.6`, `v0.1.6` or the bare tag name; normalize to the tag.

## Source of truth

PRs, not commits. Every published release so far was generated from merged PR titles, and the PR body is the best evidence of what a change actually does.

Read the version range with `gh release list` first: intermediate tags are often **drafts that were never published**. Say so in the notes, and write the range as `<from>...<to>` even when it spans unpublished versions.

## Steps

1. Look at the releases and tags:

```powershell
gh release list --limit 30
git fetch --tags --force origin
git tag --list "v0.*"
```

2. Inspect the target release (title, draft state, current body, assets), then confirm which tags exist in the range:

```powershell
gh release view <to> --json name,isDraft,body,assets,createdAt
git log --oneline --first-parent <from>..<to>
```

3. Collect the PRs of the range. `gh release list` reports the merge time, so use it to keep only the PRs merged inside the range:

```powershell
gh pr list --state merged --limit 100 --json number,title,mergedAt,author | ConvertFrom-Json | Sort-Object mergedAt | Format-Table number,mergedAt,title -AutoSize
```

4. Read the titles with a matched time window, then open the ambiguous ones:

```powershell
gh pr view <number> --json number,title,body
```

5. Check what actually shipped, especially data or schema changes:

```powershell
git diff --shortstat <from> <to>
git diff <from> <to> -- handy_core/src-tauri/src/listen/storage.rs
```

6. Group the changes into the structure below. Drop a bullet only when it is invisible to users (docs, refactors, test-only).

7. Write the body to a temp file **outside the repository**, then apply it. Keep the draft state: never pass `--draft=false`, publishing is the maintainer's call.

```powershell
gh release edit <to> --title "Listen-<to>" --notes-file "$env:TEMP\<to>-notes.md"
```

Report the version range, the draft URL, what was grouped, and what was left out. Never edit a published release without asking first.

## Output structure

```markdown
First public release since <from>. One sentence on the theme of this version.

## Highlights

**<theme>**
- <user-visible change> (#12)

## Fixes

- <user-visible fix> (#16)

## Build and release

- <signing, installer, CI or release-process change> (#21)

## Upgrade notes

- <local data, schema or compatibility impact>
- <which intermediate versions were never published>

**Full changelog**: https://github.com/KiwordApp/KiwordListen/compare/<from>...<to>
```

## Style

- English only, even when the request is in Chinese.
- Write what the user gets, not how it is implemented. Say "rename or merge people from the transcript", not "the `people` table gained a `kind` column".
- One bullet per user-visible change, `(#<pr>)` at the end, grouped by theme, most impactful first.
- No time estimates, no "TODO", no placeholder sections. Omit a section that has no items.
- Never invent a change the PRs and diff do not show.

## Facts to verify on every run

- **Published vs draft**: only a published release marked `Latest` reaches users through the updater; check which tags were actually published before choosing `<from>`.
- **Version in the build**: `handy_core/src-tauri/tauri.conf.json` keeps a placeholder version (`0.1.0`); the release workflow overrides it from the tag.
- **Local data**: Listen has no migrations. `handy_core/src-tauri/src/listen/storage.rs` builds every database from `BASELINE_SCHEMA_SQL` with `IF NOT EXISTS`, so an existing `listen.db` is not upgraded. When the schema changed inside the range, state in **Upgrade notes** that the local database must be deleted and rebuilt.
- **Platform**: the release ships a Windows NSIS installer plus updater assets; mention other platforms only if they were actually built.
