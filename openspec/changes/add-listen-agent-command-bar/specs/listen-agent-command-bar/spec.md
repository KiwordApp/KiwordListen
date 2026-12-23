# Spec Delta

## Purpose

Lets a Windows user queue an installed Skill's invocation or typed text for a chosen local Codex Desktop conversation. Listen reports queue acceptance, not execution.

## ADDED Requirements

### Requirement: Home exposes an agent command bar

The Home list view SHALL show a command bar docked to the bottom and floating over the list, containing a target-session selector, one-click buttons for the user's installed skills alongside a shortcut to the Skills plaza, a free-text input, and a send action. The bar SHALL NOT take a block out of the content area, the session selector SHALL open upward, and the list SHALL stay scrollable clear of the bar.

#### Scenario: Opening Home
- **WHEN** the user opens Home
- **THEN** the command bar is visible at the bottom of the list view with its session selector, skill buttons, input, and send action, and the list can still scroll so no row stays hidden behind it

#### Scenario: Opening the Skills plaza from the bar
- **WHEN** the user activates the bar's Skills-plaza shortcut
- **THEN** the Skills plaza opens, so the user can install or manage skills

### Requirement: Target sessions are discovered from the Codex home

The command bar SHALL list the user's locally resumable Codex sessions — each with its id, name, and last-updated time — newest first, honoring a `CODEX_HOME` override of the Codex home; when the thread catalogue holds no sessions or cannot be read, the bar SHALL show an empty state instead of failing.

#### Scenario: Sessions are listed newest first
- **WHEN** the Codex home contains several locally resumable sessions
- **THEN** the selector lists them ordered by last-updated time, most recent first

#### Scenario: No sessions or an unreadable catalogue
- **WHEN** no Codex sessions exist or the thread catalogue cannot be read
- **THEN** the selector shows an empty state and the rest of the bar stays usable

### Requirement: Only skills installed for Codex are offered, and a skill button sends its invocation

The bar SHALL show a one-click button only for a skill that is installed for Codex, so every offered button resolves. Clicking that button SHALL send the skill's `$<id>` invocation as the command to the selected session, with no additional confirmation step.

#### Scenario: Installed skills only
- **WHEN** the user has a skill that is not installed for Codex
- **THEN** that skill has no button in the bar

#### Scenario: One-click skill send
- **WHEN** the user clicks an installed skill's button while a target session is selected
- **THEN** Listen submits the `$<id>` invocation as one message, without pasting the skill body and without modifying an unrelated typed draft

#### Scenario: A Skill depends on external resources
- **WHEN** the invoked skill has not produced its expected result with the required tools or files on the supported desktop setup
- **THEN** the Skill is not described as verified; queue acceptance alone does not qualify it

### Requirement: The input can search installed skills

The bar SHALL let the user search installed skills from the input with a leading "/" and place the matching skill's invocation in the input, so the user can add their own words before sending. The search SHALL offer only skills installed for Codex, and a slash query SHALL never be sent to the agent as literal text.

#### Scenario: Searching for a skill from the input
- **WHEN** the user types a leading "/" followed by part of a skill's name or id and picks a match
- **THEN** the bar puts that skill's `$<id>` invocation into the input for the user to extend and send

#### Scenario: A query with no match
- **WHEN** no installed skill matches the query
- **THEN** the bar shows an empty state for the search and sending stays disabled while the input is a query

### Requirement: A typed command can be sent

The user SHALL be able to type a command into the bar's input and send it to the selected session; the send action SHALL be disabled while the input is empty.

#### Scenario: Sending typed text
- **WHEN** the user types a command and triggers send
- **THEN** the typed command is sent to the selected session

#### Scenario: Empty input
- **WHEN** the input contains no text
- **THEN** the send action is disabled

### Requirement: Sending requires a selected target session

The bar SHALL block sending until a target session is selected and SHALL guide the user to pick one.

#### Scenario: Duplicate titles and reordered candidates
- **WHEN** two threads share a title and the list order changes after selection
- **THEN** the user can distinguish their identities, the current target remains visible, and sending addresses only the full ID selected at click time, never a title or row number

#### Scenario: No target selected
- **WHEN** no target session is selected
- **THEN** sending is disabled and the bar prompts the user to choose a session

### Requirement: Delivery is send-only

The bar SHALL distinguish accepted, definitely not queued, and unknown outcomes. It MUST NOT display, fetch, or stream replies, claim execution, start or resume sessions, or automatically repeat a submission.

#### Scenario: After a send
- **WHEN** the supported CLI confirms queue acceptance
- **THEN** Listen reports "Queued" for the submitted target, not that the agent has received, started or completed the task

#### Scenario: Double activation or lost confirmation
- **WHEN** a user double-clicks while a submission is pending, or confirmation is lost after launch
- **THEN** no second submission is made; on loss of confirmation Listen reports "Status unknown", preserves the draft and advises checking the target before manually retrying

### Requirement: Only user-initiated content is relayed

The bar SHALL send only content the user explicitly clicked or typed; transcript or meeting text MUST NOT be sent as a command without an explicit user action.

#### Scenario: Mounting or changing the target session
- **WHEN** the bar mounts or the user changes the target session
- **THEN** no command is sent

### Requirement: The last target session is remembered

The bar SHALL restore the last target only when the same Codex home and full thread ID still match a valid candidate. A listed thread MUST NOT be represented as necessarily running.

#### Scenario: Reopening Home
- **WHEN** the user returns to Home and the previously used target still matches
- **THEN** that session is preselected in the selector

#### Scenario: Previous target no longer matches
- **WHEN** the Codex home changes or the remembered ID disappears, even if another thread has the same title
- **THEN** the selection is cleared and sending is blocked until the user selects a target; no automatic fallback occurs

### Requirement: Send failures are reported and the command is preserved

For an unsupported installation or a confirmed rejection the bar SHALL report non-delivery, explain the next action, and preserve the user's draft. It MUST NOT silently truncate or alter text to fit a transport limit.

#### Scenario: CLI unavailable
- **WHEN** a send fails because the Codex CLI cannot be run
- **THEN** the bar reports the failure and the command text remains available to retry

### Requirement: Delivery protects user content and the desktop draft

Listen SHALL send only the selected instruction or explicitly submitted text; it MUST NOT attach meeting context, record message bodies in logs or telemetry, or replace the user's Codex Desktop composer contents.

#### Scenario: User is composing in Codex
- **WHEN** Listen queues a command while the user has an unsent draft in the target conversation
- **THEN** the draft stays unchanged and the queued message contains no automatically attached transcript, selection or metadata

#### Scenario: Diagnostic output includes message text
- **WHEN** the CLI echoes input in an error
- **THEN** Listen reports an actionable error category without copying that output into diagnostics, telemetry or the UI
