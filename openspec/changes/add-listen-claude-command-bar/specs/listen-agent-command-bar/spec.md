# Spec Delta

## Purpose

Extends the Home agent command bar so it can target Claude Code as well as
Codex, and offers WorkBuddy as a copy-only skill target. The Claude Code path is
send-only: it addresses a session by its full id, delivers one message in the
background, and reports acceptance — never execution, and never a reply.

## ADDED Requirements

### Requirement: The command bar can target more than one agent

The bar SHALL offer a control that switches its target between Codex, Claude
Code and WorkBuddy, defaulting to Codex. Switching the agent SHALL reload the
target list for that agent, clear the current selection, and switch the skill
set, the skill invocation, the input search prefix and the send path to that
agent's forms. The control SHALL be disabled while a send is pending.

#### Scenario: Switching the agent

- **WHEN** the user switches the bar from Codex to Claude Code
- **THEN** the selector lists Claude Code sessions, the skill buttons reflect the
  skills installed for Claude Code, and sending addresses a Claude Code session

#### Scenario: Codex remains the default

- **WHEN** the user opens Home without having chosen an agent before
- **THEN** the bar targets Codex

### Requirement: Claude Code sessions are discovered from the Claude home

The bar SHALL list the user's Claude Code sessions — each with its id, title and
last-updated time — newest first, honoring a `CLAUDE_CONFIG_DIR` override of the
Claude home; when the session store holds no sessions or cannot be read, the bar
SHALL show an empty state instead of failing.

#### Scenario: Sessions are listed newest first

- **WHEN** the Claude home contains several sessions
- **THEN** the selector lists them ordered by last-updated time, most recent
  first

#### Scenario: No sessions or an unreadable store

- **WHEN** no Claude Code sessions exist or the session store cannot be read
- **THEN** the selector shows an empty state and the rest of the bar stays usable

### Requirement: A command is delivered to a Claude Code session in the background

The bar SHALL deliver one message to the selected Claude Code session by its
full session id using the supported CLI's background resume mode, and SHALL
report the same three outcomes as the Codex path — queued, not queued with a
reason, unknown. It MUST NOT fetch or display a reply, launch a session, or
automatically repeat a submission.

#### Scenario: Sending to a Claude Code session

- **WHEN** the user sends a command to the selected Claude Code session
- **THEN** the CLI is asked to deliver the message to that session's id in the
  background, and the bar reports the outcome for that target

#### Scenario: Missing or stale Claude Code CLI

- **WHEN** the `claude` CLI cannot be started, or the session id is no longer a
  candidate
- **THEN** nothing is delivered, the bar reports why, and the draft is preserved

### Requirement: An agent whose CLI is not installed is reported and cannot deliver

The bar SHALL determine, for each agent, whether its CLI can be run, and carry
that state with the agent's target list. When the selected agent's CLI is not
installed, the bar SHALL show a notice naming that agent and SHALL block delivery
to it — its send action, skill buttons and target selector — while the agent
switch stays available to reach an installed agent. The command input SHALL stay
editable so the command can be copied.

#### Scenario: The selected agent's CLI is missing

- **WHEN** the selected agent's CLI is not installed
- **THEN** the bar shows a notice naming that agent and blocks sending to it,
  while an installed agent remains usable

#### Scenario: Switching to an installed agent

- **WHEN** one agent's CLI is not installed and the user switches to the agent
  whose CLI is installed
- **THEN** the notice is gone and that agent's bar is usable

### Requirement: The send action delivers the command, or copies it when it cannot

The bar SHALL expose one send action, shared by its button and the Enter key,
that delivers the command when the bar can — a deliverable agent, its CLI
installed, and a target selected — and otherwise copies the command to the
clipboard and tells the user to paste it in. The action SHALL read Copy, not
Send, whenever it can only copy. Every reason delivery is impossible SHALL fall
back to copying, and copying SHALL NOT deliver anything.

#### Scenario: Enter submits the command

- **WHEN** the user has a target selected and non-blank text and presses Enter
- **THEN** the bar delivers the command to that target, the same as the send
  action

#### Scenario: No target yet

- **WHEN** the user has typed a command but has not selected a target session
- **THEN** the send action reads Copy and copies the command for a manual paste

#### Scenario: A send the CLI rejected or left unknown

- **WHEN** a delivery attempt comes back rejected or unknown
- **THEN** the bar reports that outcome and also copies the command for a manual
  paste

#### Scenario: An agent the bar cannot address

- **WHEN** the user selects a copy-only agent in the agent control
- **THEN** the bar offers no sessions for it and the send action copies the
  command for a manual paste

### Requirement: The agent control offers the skill-install agents, with WorkBuddy copy-only

The bar's agent control SHALL offer Codex, Claude Code and WorkBuddy — the agents
the skill install supports as targets — and SHALL NOT offer an agent with no
skill install behind it. Codex and Claude Code SHALL be deliverable. WorkBuddy
SHALL be copy-only: the bar SHALL show the skills installed for WorkBuddy and
SHALL hide the target selector, and every WorkBuddy action — a skill button and
the send action — SHALL copy the command instead of delivering it.

#### Scenario: Selecting WorkBuddy

- **WHEN** the user selects WorkBuddy
- **THEN** the bar shows the skills installed for WorkBuddy, shows no target
  selector, and every action copies the command and delivers nothing

#### Scenario: Only skill-install agents are offered

- **WHEN** the user opens the agent control
- **THEN** the offered agents are exactly those the skill install supports as
  targets

### Requirement: The target list is grouped by project

The bar SHALL group the sessions it lists by the project each session belongs
to — the last segment of the session's working directory — and SHALL show that
project name as a heading for the group. Groups SHALL be ordered by their most
recent session, and sessions SHALL keep their last-updated order within a
group. A session whose working directory is unknown SHALL still be listed.

#### Scenario: Sessions from several projects are grouped

- **WHEN** the listed sessions belong to more than one project
- **THEN** the selector shows one heading per project with that project's
  sessions under it

#### Scenario: A session without a known project

- **WHEN** a listed session has no known working directory
- **THEN** the session is still listed, without a project heading

## MODIFIED Requirements

### Requirement: Only skills installed for the selected agent are offered, and a skill button sends its invocation

The bar SHALL show a one-click button only for a skill that is installed for the
selected agent, so every offered button resolves. Clicking that button SHALL send
the skill's invocation as the command to the selected session, with no additional
confirmation step: the `$<id>` invocation for Codex, and the `/<skill-name>`
invocation for Claude Code and WorkBuddy — copied instead of sent for a copy-only
agent.

#### Scenario: Installed skills only

- **WHEN** the user has a skill that is not installed for the selected agent
- **THEN** that skill has no button in the bar

#### Scenario: One-click skill send for Codex

- **WHEN** the user clicks an installed skill's button while a Codex session is
  selected
- **THEN** Listen submits the `$<id>` invocation as one message

#### Scenario: One-click skill send for Claude Code

- **WHEN** the user clicks an installed skill's button while a Claude Code
  session is selected
- **THEN** Listen submits the `/<skill-name>` invocation as one message, without
  pasting the skill body and without modifying an unrelated typed draft

### Requirement: The input can search installed skills

The bar SHALL let the user search the installed skills of the selected agent
from the input using that agent's prefix — `/` for Codex, `@` for Claude Code and
WorkBuddy — and place the matching skill's invocation in the input, so the user
can add their own words before sending. The search SHALL offer only skills
installed for the selected agent, and a search query SHALL never be sent to the
agent as literal text.

#### Scenario: Searching for a skill from the input

- **WHEN** the user types the agent's search prefix followed by part of a
  skill's name or id and picks a match
- **THEN** the bar puts that skill's invocation into the input for the user to
  extend and send

#### Scenario: A query with no match

- **WHEN** no installed skill of the selected agent matches the query
- **THEN** the bar shows an empty state for the search and sending stays
  disabled while the input is a query

## RENAMED Requirements

- FROM: `### Requirement: Only skills installed for Codex are offered, and a skill button sends its invocation`
- TO: `### Requirement: Only skills installed for the selected agent are offered, and a skill button sends its invocation`
