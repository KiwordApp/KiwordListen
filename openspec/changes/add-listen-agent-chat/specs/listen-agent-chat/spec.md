# Spec Delta

## Purpose

Lets a Listen user chat with locally installed coding agents inside the app,
stream replies and tool activity, manage persisted conversations, and switch
between agents mid-conversation.

## ADDED Requirements

### Requirement: Agent Chat is a standalone page

Listen SHALL provide an Agent Chat page reachable from the main navigation,
with a session list, a transcript area, and a message composer. It SHALL be
independent of the existing send-only agent command bars, which keep working as
before.

#### Scenario: Opening Agent Chat
- **WHEN** the user selects the Agent Chat entry in the main navigation
- **THEN** the page shows the session list, the transcript (or an empty state when no session is selected), and the composer

#### Scenario: No agents installed
- **WHEN** no supported agent is installed on the machine
- **THEN** the page explains that an agent is required and shows installation guidance instead of a broken composer

### Requirement: Agent catalog reflects local installation

The page SHALL present a catalog of supported agents — at minimum Claude Code,
Codex, and any installed ACP-compatible agents — and show each agent's
availability. Only an installed and usable agent SHALL be selectable; an
unavailable agent SHALL be disabled with the reason shown.

#### Scenario: Installed agents are selectable
- **WHEN** Claude Code is installed on the machine
- **THEN** Claude Code appears as selectable in the agent picker

#### Scenario: Missing CLI is disabled with guidance
- **WHEN** an agent's CLI is not found on the machine
- **THEN** that agent appears disabled with an install-guidance message, and the user cannot start a turn with it

#### Scenario: An ACP-compatible agent appears without an app update
- **WHEN** a configured ACP-compatible agent CLI is installed on the machine
- **THEN** it is listed in the catalog with its name and availability

### Requirement: A message produces a streamed agent turn

The composer SHALL send a user message to the selected agent and append its
reply to the transcript incrementally as the agent streams output. The send
action SHALL be disabled while the input is empty or a turn is running without
queueing. A failed turn SHALL surface an error while keeping the user's message
visible and the draft recoverable.

#### Scenario: Streaming reply
- **WHEN** the user sends a message and the agent emits incremental text
- **THEN** the assistant's message appears in the transcript and grows as deltas arrive, then is marked complete when the turn ends

#### Scenario: Empty input
- **WHEN** the composer is empty
- **THEN** the send action is disabled

#### Scenario: Turn failure
- **WHEN** the agent process exits unexpectedly or reports an error
- **THEN** the transcript shows an actionable error for that turn, and the user can retry or send a new message

### Requirement: The user can stop a running turn

While a turn is running, the composer SHALL offer a stop action. Stopping
SHALL terminate the active turn without deleting the messages already shown.

#### Scenario: Stopping mid-turn
- **WHEN** the user activates stop while the agent is replying
- **THEN** the turn ends promptly, the transcript marks it as stopped, and the user can send a new message

### Requirement: Tool calls and permission requests are visible and answerable

The transcript SHALL show tool calls and their outcomes as distinct items with
collapsible detail. When the agent requests permission for an action, the
transcript SHALL show the request and let the user allow or deny it; the
decision SHALL be delivered to the agent, and an unanswered request SHALL keep
the turn waiting until answered or stopped.

#### Scenario: Tool call item
- **WHEN** the agent invokes a tool
- **THEN** the transcript shows a tool item with the tool name and status, expandable to its input and output

#### Scenario: Permission request
- **WHEN** the agent pauses for approval of an action
- **THEN** the transcript shows the request with allow and deny actions, and the turn continues or ends according to the user's choice

### Requirement: Sessions run in a chosen working directory

When creating a session the user SHALL be able to choose the working directory
an agent runs in, defaulting to a sensible local folder. The chosen directory
SHALL be shown with the session and used for every turn in that conversation,
including after switching agents; it MUST NOT change silently.

#### Scenario: Choosing a working directory
- **WHEN** the user creates a new session and picks a folder
- **THEN** subsequent turns run with that folder as the agent's working directory and the session header shows it

#### Scenario: Switching agents keeps the directory
- **WHEN** the user switches to another agent in the same conversation
- **THEN** the new agent runs in the same working directory as the session

### Requirement: Sessions persist and can be managed

Conversations SHALL be stored locally and survive an app restart. The user
SHALL be able to create, rename, pin, resume, and delete sessions. The session
list SHALL show each session's title, agent, and recency. Deleting a session
SHALL remove its stored messages and stop any process serving it.

#### Scenario: Reopening a session after restart
- **WHEN** the user restarts Listen and selects a previously used session
- **THEN** its stored messages are restored and the user can continue the conversation

#### Scenario: Renaming and pinning
- **WHEN** the user renames or pins a session
- **THEN** the new title or pinned position is reflected immediately and persists after restart

#### Scenario: Deleting a session
- **WHEN** the user deletes a session
- **THEN** it disappears from the list, its messages are removed, and a running turn belonging to it is stopped

### Requirement: A running turn completes in the background

A turn SHALL keep running when the user switches to another session or page.
The session list SHALL indicate a running turn and mark the session when its
turn finishes so the user can notice the result.

#### Scenario: Switching away during a turn
- **WHEN** a turn is running and the user opens another session or page
- **THEN** the turn continues, the original session shows an active indicator, and it shows a completion/unread marker once the turn ends

### Requirement: The agent can be switched within a conversation

The composer SHALL provide an agent switcher. Picking another agent SHALL
apply to the next message, preserve the existing transcript with a visible
switch boundary, and remember the pick for the next message. When an agent
supports resuming its own native session, switching back SHALL resume that
native session so prior context is retained. A fresh agent SHALL receive a
bounded excerpt of this conversation's prior transcript until it completes a
reply; when there is no usable prior content the conversation SHALL continue
without claiming prior context was carried over.

#### Scenario: Switching agents mid-conversation
- **WHEN** the user picks another installed agent in the composer and sends the next message
- **THEN** the message is sent to the newly picked agent, the earlier transcript remains visible, and a switch boundary marks where the agent changed

#### Scenario: Remembering the picked agent
- **WHEN** the user picked an agent and creates another session
- **THEN** the newly picked agent is preselected for that session

#### Scenario: Switching back resumes native context when supported
- **WHEN** the user switches back to an agent whose native session was kept for this conversation
- **THEN** that agent's native session is resumed and the transcript notes that the earlier session was continued

#### Scenario: Switching to a fresh agent carries prior context
- **WHEN** the user switches to an agent with no native session for this conversation and sends the next message
- **THEN** the agent receives a bounded excerpt of the conversation's prior transcript, and the boundary notes that context was carried over

#### Scenario: Switching while a turn is running
- **WHEN** the user picks another agent while a turn is still running
- **THEN** the pick is staged and takes effect on the next message after the running turn ends, and the UI shows that the switch is pending

### Requirement: Chat content is stored and handled locally

Conversation messages SHALL be stored only in Listen's local storage. Listen
SHALL send only the user's submitted message, the agent's own resumed context
where applicable, and — when switching to an agent without a native session —
a bounded excerpt of this conversation's own visible transcript. Listen MUST
NOT attach meeting transcripts, recordings, content from other conversations,
or other app data without explicit user action. Message bodies MUST NOT be
written to logs, telemetry, or error diagnostics.

#### Scenario: Sending a message with meetings present
- **WHEN** the user sends a chat message while recordings exist
- **THEN** the message sent to the agent contains only what the user submitted, with no meeting content attached

#### Scenario: Switching agents shares only this conversation
- **WHEN** the user switches agents in a conversation while other conversations and meetings exist
- **THEN** the handoff excerpt contains only prior content from this conversation and never includes meetings, recordings, or other conversations

#### Scenario: Agent echoes input in an error
- **WHEN** an agent CLI error message contains the user's text
- **THEN** the visible error is actionable and the raw echoed message body is not written to diagnostics or logs
