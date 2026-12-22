# listen-meeting-calendar Specification

## Purpose

Lets users locate a past meeting by date through a month-grid calendar in the History
module, instead of scrolling an undifferentiated list.

## Requirements

### Requirement: History offers a month-grid calendar
The History module SHALL present a month-grid calendar within its search area, and the
user SHALL be able to move between months.

#### Scenario: Calendar is reachable from History search
- **WHEN** the user is on the History list view
- **THEN** a calendar control is offered next to the text search and opens a month-grid calendar

#### Scenario: Moving between months
- **WHEN** the user navigates to the previous or next month
- **THEN** the grid shows that month

#### Scenario: Returning to the current month
- **WHEN** the user activates the calendar's "today" control
- **THEN** the grid shows the current month, and the selected date is left unchanged

### Requirement: Days with meetings are marked
The calendar SHALL visibly mark every day that has at least one meeting.

#### Scenario: A day with meetings is marked
- **WHEN** the calendar shows a month that contains meetings
- **THEN** each day with meetings is marked as having meetings

#### Scenario: A day without meetings is unmarked
- **WHEN** a day has no meetings
- **THEN** that day carries no meeting mark

### Requirement: Selecting a day narrows the list to that day
The system SHALL, when the user selects a day, show only the meetings that started on
that day in the user's local time zone.

#### Scenario: Selecting a day with meetings
- **WHEN** the user selects a day that has meetings
- **THEN** the list shows only the meetings started on that day

#### Scenario: Selecting a day with no meetings
- **WHEN** the user selects a day that has no meetings
- **THEN** the list shows a dedicated empty-day message rather than the "no sessions yet" state

### Requirement: The date filter can be cleared
The system SHALL let the user clear the selected date and SHALL then show the unfiltered
list again.

#### Scenario: Clearing the date filter
- **WHEN** the user clears the selected date
- **THEN** the full meeting list is shown again

### Requirement: The date filter composes with the text search
When both a selected date and a text query are active, the system SHALL show only the
meetings that satisfy both (matching either transcript text or title, and starting on
the selected local day).

#### Scenario: Date plus text query
- **WHEN** a date is selected and a text query is entered
- **THEN** the list shows only that day's meetings that match the query

### Requirement: History groups sessions by local day
The History list SHALL group its rows under a heading for the local day each
session started on, and a row SHALL show its start time rather than a full date.

#### Scenario: Rows are grouped under a day heading
- **WHEN** the list holds sessions from more than one day
- **THEN** each day's sessions appear under one heading naming that day, newest day first

#### Scenario: A row shows its start time
- **WHEN** a row is rendered inside a day group
- **THEN** it shows the session's start time, and the heading carries the date

#### Scenario: A day heading selects that day
- **WHEN** the user activates a day heading
- **THEN** the date filter selects that day, exactly as choosing it in the calendar does
