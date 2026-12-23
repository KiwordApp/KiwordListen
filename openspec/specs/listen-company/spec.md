# listen-company Specification

## Purpose

Give meetings a company dimension: a company is a first-class, editable entity derived
automatically from the email domains of the people in meetings, so users and agents can
see everything about a company in one place.

## Requirements

### Requirement: Company is a first-class entity keyed by email domain

The system SHALL store each company as a record with a unique, canonical (lowercase) email
domain, a display name, and notes, and SHALL keep company records independent of any single
person or meeting.

#### Scenario: A company is created once per domain

- **WHEN** two different people share the same non-public email domain
- **THEN** both resolve to the same single company record.

#### Scenario: Public mail domains are not companies

- **WHEN** a person's only email is at a public mail domain
- **THEN** no company is created for that person.

### Requirement: Companies are derived from participants' emails

The system SHALL derive companies from the non-public email domains of people who appear in
meetings, creating the company record automatically when a new domain first appears, with no
manual entry required.

#### Scenario: A new domain creates a company

- **WHEN** a person with a non-public email is added to a meeting
- **THEN** a company for that domain exists and is linked to that person.

#### Scenario: The default display name is the domain

- **WHEN** a company is auto-created
- **THEN** its display name defaults to its domain until a user edits it.

### Requirement: Adding a person's email links them to their company

The system SHALL link a person to a company when an email is added to that person, whether
added by hand or imported, and SHALL create the company if it does not yet exist.

#### Scenario: Manual email add links the company

- **WHEN** a user adds a work email to a person
- **THEN** that person shows the matching company, and the company shows that person.

#### Scenario: Removing an email unlinks the company

- **WHEN** a user removes the only email that linked a person to a company
- **THEN** the person no longer shows that company unless another of their emails matches it.

### Requirement: A company shows its people, meetings and open items

The system SHALL present, for a company, the people linked to it, the meetings that
included those people, and the open action items assigned to those people.

#### Scenario: Viewing a company

- **WHEN** a user opens a company
- **THEN** the view lists its people, its meetings, and its open action items.

### Requirement: Company display name and notes are editable

The system SHALL let a user edit a company's display name and notes, and SHALL preserve the
underlying domain so the automatic derivation keeps working.

#### Scenario: Renaming a company keeps its links

- **WHEN** a user changes a company's display name
- **THEN** the new name is shown everywhere the company appears and its people and meetings
  stay linked.

### Requirement: Agents can read a company

The system SHALL expose a `get_company` tool over MCP that returns a company's name, domain,
people, meetings and open action items; the person tool SHALL report companies as records
with both name and domain.

#### Scenario: An agent reads a company

- **WHEN** an agent calls `get_company` for a company
- **THEN** it receives that company's people, meetings and open action items.

#### Scenario: Person output remains usable

- **WHEN** an agent calls `get_person`
- **THEN** the person's companies include each company's name and domain.
