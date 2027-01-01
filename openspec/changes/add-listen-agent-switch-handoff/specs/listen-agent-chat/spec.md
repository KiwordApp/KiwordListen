# Spec Delta

## ADDED Requirements

### Requirement: Prior context is handed over when switching to a fresh agent

When a turn switches to a different agent that has no native session to resume
in this conversation, Listen SHALL prepend a bounded excerpt of this
conversation's own prior transcript to the prompt sent to that agent, wrapped
in framing that marks it as background context rather than a new request. The
excerpt MUST NOT be written into the stored user message or shown as a new
message.

#### Scenario: First turn on a fresh agent carries prior context

- **WHEN** the user switches from Agent A to Agent B, Agent B has no native
  session for this conversation, and the user sends a message
- **THEN** the prompt Agent B receives contains a bounded excerpt of the
  conversation's prior transcript as background context, while the stored user
  message and visible transcript contain only what the user typed

#### Scenario: Resumed agent receives no excerpt

- **WHEN** the user switches back to an agent whose native session is resumed
  for this conversation
- **THEN** the prompt sent to that agent does not include a transcript excerpt

#### Scenario: First turn of a new conversation carries no excerpt

- **WHEN** the conversation has no prior user or assistant content before the
  switch
- **THEN** the new agent receives only the user's message, and the switch
  boundary does not claim context was shared

### Requirement: The handoff excerpt contains only allowed conversation content

The excerpt SHALL include prior user and assistant text, prior tool-call names
and outcomes without their arguments or outputs, and names of attached local
files. It MUST NOT include content from other conversations, meetings,
recordings, switch boundaries, permission details, or errors.

#### Scenario: Tool calls are summarized without payloads

- **WHEN** the prior transcript contains a tool call with arguments and output
- **THEN** the excerpt mentions the tool name and whether it succeeded, and
  contains neither its arguments nor its output

#### Scenario: No data beyond this conversation

- **WHEN** the user switches agents while other conversations and meetings
  exist
- **THEN** the handoff excerpt contains only prior content from this
  conversation and never includes meetings, recordings, or other conversations

### Requirement: The handoff excerpt is bounded and prioritized

The excerpt SHALL stay within a fixed character budget of 24,000 characters.
When the prior history exceeds it, the excerpt SHALL keep the first user
message, the latest user message, and the latest assistant reply first, then
add remaining messages newest first, truncating long messages from the middle
with an omission marker.

#### Scenario: Oversized history is bounded

- **WHEN** the prior transcript is longer than the handoff budget
- **THEN** the excerpt stays within the character limit, includes the first
  user message and the latest exchange, and ends with an omission marker

#### Scenario: Long single message is truncated from the middle

- **WHEN** one prior message is longer than its per-message allowance
- **THEN** the excerpt keeps its beginning and end and inserts an omission
  marker between them

### Requirement: A fresh agent receives handoff until it completes a reply

After a switch to a fresh agent, each prompt sent to that agent SHALL carry the
excerpt until the agent produces a completed reply. If the switch turn fails
before a completed reply, the next message SHALL include the excerpt again;
after a completed reply, follow-up messages MUST NOT include it.

#### Scenario: Failed switch turn retries with context

- **WHEN** the switch turn fails before the target agent produces a completed
  reply, and the user sends another message to that agent
- **THEN** that next prompt again includes the bounded excerpt

#### Scenario: Handoff is consumed after a completed reply

- **WHEN** the target agent produces a completed reply on the switch turn and
  the user sends a follow-up message
- **THEN** the follow-up prompt does not include the transcript excerpt

### Requirement: The switch boundary discloses whether prior context was shared

The persisted switch boundary SHALL record whether prior conversation context
was handed over to the target agent. The transcript SHALL label a boundary
whose fresh agent received context differently from one that started with no
prior context, while boundaries stored by older builds without this record
SHALL render as before.

#### Scenario: Boundary shows context carried over

- **WHEN** a switch hands a transcript excerpt to the new agent
- **THEN** the switch boundary in the transcript indicates that prior context
  was carried over

#### Scenario: Boundary shows a clean start

- **WHEN** a switch targets a fresh agent with no prior content to hand over
- **THEN** the switch boundary indicates the agent started fresh with no prior
  context

#### Scenario: Legacy boundary without the record

- **WHEN** a conversation contains a switch boundary stored before this change
- **THEN** it renders as before without claiming context was carried over

### Requirement: Agent switch commit is atomic

Appending the switch boundary and updating the conversation's current agent
SHALL happen in one storage transaction. A crash or restart MUST NOT leave a
switch boundary without the updated current agent, an updated current agent
without its boundary, or a duplicated boundary for the same switch.

#### Scenario: Crash during switch commit

- **WHEN** the app terminates while committing a switch
- **THEN** after restart the conversation either keeps the previous agent with
  no new boundary or shows the switch boundary with the new agent, never a
  mixed or duplicated state
