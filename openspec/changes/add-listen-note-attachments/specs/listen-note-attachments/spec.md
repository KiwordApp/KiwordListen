# Spec Delta

## Purpose

Lets a user attach local images (whiteboard photos, slide screenshots) to a meeting
note, keeps those files in a local attachment directory, and lets a connected agent
read them from disk by path.

## ADDED Requirements

### Requirement: Insert an image into a meeting note
The meeting note editor SHALL let the user add a local image by pasting it from the
clipboard or by choosing a file, and SHALL refuse a file that is not a supported image.

#### Scenario: Paste an image from the clipboard
- **WHEN** the user pastes an image into the note
- **THEN** the image is added at the caret position and rendered inline

#### Scenario: Choose an image file
- **WHEN** the user adds an image and picks a supported image file
- **THEN** the image is added to the note and rendered inline

#### Scenario: Reject a non-image
- **WHEN** the user attempts to add a file that is not a supported image
- **THEN** the note is unchanged and the user is told the file is not a supported image

### Requirement: Images are copied into the local attachment directory
Each inserted image SHALL be copied into the app data directory under a per-meeting
attachment directory with a file name that is a randomly generated UUID plus the
original file's extension, and the note SHALL reference that copy by a stable relative
path.

#### Scenario: Image copied on insert
- **WHEN** an image is added to a note
- **THEN** a copy of it exists in the meeting's attachment directory

#### Scenario: File name is a UUID
- **WHEN** an image is added to a note
- **THEN** the stored file is named as a UUID plus the original extension and never uses the original file name

#### Scenario: Stored reference is relative
- **WHEN** a note with an image is saved
- **THEN** the stored note references the image relative to the attachment root and contains no absolute filesystem path

### Requirement: Note images render from the local copy
The editor SHALL display a note's image from its local copy, and a reference with no
file SHALL NOT prevent the rest of the note from opening.

#### Scenario: Render from the local copy
- **WHEN** a note containing an image reference is opened
- **THEN** the image is displayed from the meeting's attachment directory

#### Scenario: Missing file
- **WHEN** a note references an image whose file no longer exists
- **THEN** the editor still shows the rest of the note

### Requirement: Image insertion requires a known meeting
While no meeting id is known, the editor SHALL refuse image insertion with a message
instead of writing a file that no meeting owns.

#### Scenario: Insert before a meeting exists
- **WHEN** the user inserts an image while no meeting id is known
- **THEN** the insertion is refused with a message and no attachment file is written

### Requirement: Attachment references stay inside the attachment directory
Resolving an attachment reference SHALL read only inside the attachment directory, and
SHALL reject a reference that resolves outside it.

#### Scenario: Traversal reference rejected
- **WHEN** a note contains a reference that resolves outside the attachment directory
- **THEN** the reference is rejected and nothing outside the attachment directory is read

### Requirement: Agents read attachments as local file paths
When a meeting is read through the MCP server, its note SHALL be returned with
attachment references resolved to absolute local file paths and the meeting's
attachment files SHALL be listed. No image bytes SHALL be transferred.

#### Scenario: Note references resolved for the agent
- **WHEN** an agent reads a meeting whose note contains images
- **THEN** the returned note text contains absolute local paths for those images

#### Scenario: Attachment files listed
- **WHEN** an agent reads a meeting that has attachments
- **THEN** the result lists the meeting's attachment files with their absolute local paths

#### Scenario: Paths only, no bytes
- **WHEN** an agent reads a meeting that has attachments
- **THEN** only paths are returned and no image content is transferred

### Requirement: Attachments follow the meeting lifecycle
Deleting a meeting SHALL delete that meeting's attachment directory and SHALL NOT
affect any other meeting's attachments.

#### Scenario: Delete removes attachments
- **WHEN** a meeting with attachments is deleted
- **THEN** its attachment directory is removed

#### Scenario: Other meetings unaffected
- **WHEN** a meeting is deleted
- **THEN** the attachment directories of other meetings are unchanged
