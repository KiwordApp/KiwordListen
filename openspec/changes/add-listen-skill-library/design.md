# Design

## Context

The MCP server already exposes meeting listing, overviews and transcript segments alongside live tools and write tools. The application already has a release-backed catalog, ownership-aware management and agent-specific UI. The catalog is maintained in a separate worktree with uncommitted changes.

## Goals / Non-Goals

**Goals:** Reconcile the original seven workflows with the current catalog and verify existing installation safeguards.

**Non-Goals:** Replace existing MCP APIs, remove tools, overwrite unrelated catalog edits, or claim that Claude Desktop automatically reads Claude Code's local skill directory.

## Decisions

- Reuse current MCP tools instead of adding aliases and a competing read-only server. Existing clients retain compatibility.
- Reuse the catalog and manager rather than introduce seven embedded copies and a parallel installer. Claude Desktop retains its export flow; Claude Code uses its supported local registration flow.
- Detect modified installations through existing ownership and integrity checks rather than relying solely on a marker.

## Risks / Trade-offs

- [Catalog publication is separate] → Validate packages locally; a merged catalog change is needed to publish a release.
- [Live agent validation depends on installed clients and real recordings] → Run automated checks and record manual verification separately.

## Migration Plan

Publish catalog changes through its documented pull request workflow. Revert catalog changes through the same workflow if needed; existing clients and tools remain supported.
