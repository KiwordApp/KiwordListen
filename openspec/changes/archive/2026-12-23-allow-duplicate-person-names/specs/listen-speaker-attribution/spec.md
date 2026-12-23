# Spec Delta

## ADDED Requirements

### Requirement: Ambiguous names do not trigger automatic person attribution

The system SHALL NOT bind a speaker or roster entry on the basis of a name alone when that name resolves to multiple people. This restriction SHALL NOT block a voice-profile match or clear a profile or manual binding.

#### Scenario: A roster name matches multiple people

- **WHEN** an automatic roster name matches more than one person's display name or name identifier
- **THEN** the system leaves that roster entry unresolved and does not attach it to an arbitrary person.

#### Scenario: A speaker name matches multiple people

- **WHEN** UIA supplies the only identity evidence and its name matches more than one person
- **THEN** the speaker remains unbound, or a previous UIA-only binding is revoked when the evidence is re-evaluated.

#### Scenario: Independent identity evidence exists for a repeated name

- **WHEN** two people share a display name and the speaker's voice matches one person's stored profile
- **THEN** the profile binds immediately by person ID unless a manual binding takes precedence; later ambiguous UIA evidence clears neither a profile nor a manual binding.

#### Scenario: A user explicitly selects a candidate

- **WHEN** a user selects one candidate person by ID for an ambiguous speaker
- **THEN** the speaker is bound to that selected person and not to another person with the same name.
