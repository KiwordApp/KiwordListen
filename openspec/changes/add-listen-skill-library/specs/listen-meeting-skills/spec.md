# Listen meeting skills

## Purpose

Help users discover meeting workflows that draw grounded answers from their Listen recordings.

## ADDED Requirements

### Requirement: Seven meeting workflows are discoverable
The catalog SHALL provide the seven original meeting skills: suggest topics, explain a term, suggest questions, identify missed discussion, prepare a contribution, collect recent tasks, and identify key decisions.

#### Scenario: Browse the catalog
- **WHEN** the user refreshes the available skill catalog
- **THEN** the seven workflows are discoverable with their names, descriptions, and meeting groups.

### Requirement: Skills use available evidence
The seven skills SHALL use currently available Listen MCP tools and instruct the agent to distinguish evidence from uncertainty and cite relevant recordings when available.

#### Scenario: Historical meeting request
- **WHEN** a workflow requires prior meeting content
- **THEN** its instructions guide the agent to retrieve relevant meeting data and ground its response in that data.

### Requirement: Existing agent flows remain available
The library SHALL retain the existing supported agent installation and export flows and protect externally modified or unowned files from removal.

#### Scenario: Modified managed installation
- **WHEN** a managed skill has been modified outside the application and the user attempts removal
- **THEN** the application preserves the modified content and reports the problem.

### Requirement: MCP compatibility is preserved
Existing MCP tools SHALL remain available; meeting skills SHALL NOT require removal of existing read or write tools.

#### Scenario: Existing MCP client
- **WHEN** an existing client lists MCP tools after this change
- **THEN** the previously available tools remain available.
