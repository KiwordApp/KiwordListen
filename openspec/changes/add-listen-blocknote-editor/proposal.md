# Proposal: Replace Listen Summary & Note Editors with BlockNote

## Context

The Listen history detail view currently renders the AI summary — written by
MCP agents into `meetings.enhanced_summary` as a `[{title, content}]` JSON
array — as a plain read-only section list, and edits the user note
(`meetings.user_scratchpad`) through a bare `<textarea>` with a save button.
Neither has structure (headings, lists, bold, checklists), and the user cannot
correct or,

- No forking or vendoring BlockNote source.
