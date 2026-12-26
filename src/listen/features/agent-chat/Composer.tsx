// Message composer (openspec: add-listen-agent-chat, tasks 7.1 / 7.2; layout
// follows the reference composer: prompt on top, a tool row with the skills
// menu, the permission picker and the current agent picker, and a footer with
// the working folder).
//
// Enter sends, Shift+Enter inserts a newline; send is disabled while the input
// is empty, a turn is running, or a request is in flight. A failed send keeps
// the draft and shows an actionable error. Picking another agent while a turn
// runs only stages it; the staged agent answers the next message and the
// notice says so until then. Typing `@` offers the current agent's installed
// skills; picking one (or using the Skills menu) inserts the agent's own
// invocation syntax into the draft.

import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import {
  ArrowRightLeft,
  ArrowUp,
  Folder,
  Paperclip,
  Square,
  X,
} from "lucide-react";
import type { AgentCatalogItem, AgentSession } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { cn } from "@listen/ui/utils/cn";
import {
  useSkillCatalog,
  warmSkillCatalog,
} from "@listen/features/skills/skillCatalogStore";
import {
  addAttachments,
  agentName,
  pickModelForAgent,
  pickPermissionForAgent,
  removeAttachment,
  sendMessage,
  setDraftAgent,
  setDraftModel,
  setDraftPermission,
  stopTurn,
  supportedPermissionModes,
  useAgentChat,
} from "./agentChatStore";
import {
  agentSkillSyntax,
  findSkillMention,
  insertSkillInvocation,
  installedSkillsForAgent,
  invokeSkill,
  matchSkills,
  type AgentSkill,
  type SkillMention,
} from "./agentSkills";
import { AgentSwitcher } from "./AgentSwitcher";
import { PermissionSwitcher } from "./PermissionSwitcher";
import { SkillMenu } from "./SkillMenu";

interface ComposerProps {
  sessionId: string;
  session: AgentSession;
  catalog: AgentCatalogItem[];
  running: boolean;
  draft: string;
  onDraftChange: (value: string) => void;
  /** Opens the Skills plaza from the empty skills menu. */
  onOpenSkills?: () => void;
  /** Whether dropped files attach here; a hidden drawer disables this so
   *  drops still reach whatever is visible. */
  dropEnabled?: boolean;
}

type ComposerError = "sendFailed" | "stopFailed" | "attachFailed" | null;

function folderName(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

/** Shortens the user's home prefix to `~` for the footer line. */
function abbreviateHome(path: string): string {
  return path
    .replace(/^[A-Za-z]:\\Users\\[^\\]+/, "~")
    .replace(/^\/home\/[^/]+/, "~")
    .replace(/^\/Users\/[^/]+/, "~");
}

export function Composer({
  sessionId,
  session,
  catalog,
  running,
  draft,
  onDraftChange,
  onOpenSkills,
  dropEnabled = true,
}: ComposerProps) {
  const { t } = useTranslation();
  const { draftAgent, models, draftModel, draftPermission, draftAttachments } =
    useAgentChat();
  const { snapshot } = useSkillCatalog();
  const [sending, setSending] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [error, setError] = useState<ComposerError>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const pendingCaret = useRef<number | null>(null);
  const mentionListId = useId();
  const [mention, setMention] = useState<SkillMention | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [mentionDismissed, setMentionDismissed] = useState(false);

  const staged = draftAgent[sessionId];
  const effectiveAgent = staged ?? session.lastAgent;
  const selectedModel = pickModelForAgent(
    models,
    draftModel,
    sessionId,
    effectiveAgent,
  );
  const permissionModes = supportedPermissionModes(catalog, effectiveAgent);
  const permissionMode = pickPermissionForAgent(
    catalog,
    draftPermission,
    sessionId,
    effectiveAgent,
  );
  const skillSyntax = agentSkillSyntax(effectiveAgent);
  const skills = installedSkillsForAgent(snapshot, effectiveAgent);
  const mentionMatches = mention ? matchSkills(skills, mention.query) : [];
  const mentionOpen =
    mention !== null &&
    !mentionDismissed &&
    skillSyntax !== null &&
    skills.length > 0;
  const activeMentionIndex = Math.min(
    mentionIndex,
    Math.max(mentionMatches.length - 1, 0),
  );
  const highlightedSkill = mentionOpen
    ? mentionMatches[activeMentionIndex]
    : undefined;
  const attachments = draftAttachments[sessionId] ?? [];
  const pendingSwitch = staged !== undefined && staged !== session.lastAgent;
  const canSend =
    (draft.trim() !== "" || attachments.length > 0) && !running && !sending;

  useEffect(() => {
    if (skillSyntax) void warmSkillCatalog();
  }, [skillSyntax]);

  // While Agent Chat is open, dropped files attach to the composer instead of
  // Listen's audio-import overlay (ListenApp hides that overlay on this page).
  useEffect(() => {
    if (!dropEnabled) {
      setDragging(false);
      return;
    }
    const unlisten = getCurrentWebview().onDragDropEvent((event) => {
      const { payload } = event;
      if (payload.type === "enter") {
        setDragging(payload.paths.length > 0);
      } else if (payload.type === "leave") {
        setDragging(false);
      } else if (payload.type === "drop") {
        setDragging(false);
        if (payload.paths.length > 0) {
          setError(null);
          void addAttachments(sessionId, payload.paths).then((ok) => {
            if (!ok) setError("attachFailed");
          });
        }
      }
    });
    return () => {
      void unlisten.then((dispose) => dispose());
    };
  }, [sessionId, dropEnabled]);

  const handlePickFiles = async () => {
    if (sending) return;
    try {
      const picked = await openDialog({ multiple: true, directory: false });
      const paths = Array.isArray(picked) ? picked : picked ? [picked] : [];
      if (paths.length === 0) return;
      setError(null);
      const ok = await addAttachments(sessionId, paths);
      if (!ok) setError("attachFailed");
    } catch {
      setError("attachFailed");
    }
  };

  // Restores focus and caret after an invocation is inserted into the draft.
  useEffect(() => {
    const textarea = textareaRef.current;
    const caret = pendingCaret.current;
    if (caret === null || !textarea) return;
    pendingCaret.current = null;
    textarea.focus();
    textarea.setSelectionRange(caret, caret);
  });

  const syncMention = (textarea: HTMLTextAreaElement | null) => {
    if (!textarea || !skillSyntax) {
      if (mention !== null) setMention(null);
      return;
    }
    const next = findSkillMention(textarea.value, textarea.selectionStart);
    if (next?.start === mention?.start && next?.query === mention?.query) {
      return;
    }
    setMention(next);
    setMentionIndex(0);
    setMentionDismissed(false);
  };

  const applySkill = (
    skill: AgentSkill,
    activeMention: SkillMention | null,
  ) => {
    const textarea = textareaRef.current;
    const focused = textarea !== null && document.activeElement === textarea;
    const caret = focused
      ? (textarea?.selectionStart ?? draft.length)
      : draft.length;
    const insertion = insertSkillInvocation(
      draft,
      caret,
      effectiveAgent,
      skill.id,
      activeMention,
    );
    pendingCaret.current = insertion.caret;
    onDraftChange(insertion.value);
    setMention(null);
    setMentionIndex(0);
    setMentionDismissed(false);
  };

  const handleSend = async () => {
    if (!canSend) return;
    setSending(true);
    setError(null);
    const ok = await sendMessage(sessionId, draft);
    setSending(false);
    if (ok) {
      onDraftChange("");
      setMention(null);
      setMentionIndex(0);
      setMentionDismissed(false);
    } else {
      setError("sendFailed");
    }
  };

  const handleStop = async () => {
    if (stopping) return;
    setStopping(true);
    setError(null);
    const ok = await stopTurn(sessionId);
    setStopping(false);
    if (!ok) setError("stopFailed");
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (mentionOpen) {
      if (event.key === "Escape") {
        event.preventDefault();
        setMentionDismissed(true);
        return;
      }
      if (mentionMatches.length > 0) {
        if (event.key === "ArrowDown") {
          event.preventDefault();
          setMentionIndex((index) =>
            Math.min(index + 1, mentionMatches.length - 1),
          );
          return;
        }
        if (event.key === "ArrowUp") {
          event.preventDefault();
          setMentionIndex((index) => Math.max(index - 1, 0));
          return;
        }
        if (event.key === "Enter" || event.key === "Tab") {
          event.preventDefault();
          if (highlightedSkill) applySkill(highlightedSkill, mention);
          return;
        }
      } else if (event.key === "Enter" || event.key === "Tab") {
        // Keep a half-typed mention in the draft instead of sending it.
        event.preventDefault();
        return;
      }
    }
    if (event.key !== "Enter" || event.shiftKey) return;
    event.preventDefault();
    void handleSend();
  };

  return (
    <div className="border-t border-kw-border bg-kw-bg-card px-4 py-3">
      {dragging && (
        <div className="pointer-events-none fixed inset-0 z-50 bg-kw-bg-page/85 p-3">
          <div className="flex h-full w-full flex-col items-center justify-center gap-2 rounded-kw-lg border-2 border-dashed border-kw-primary-600 text-center">
            <Paperclip
              className="h-11 w-11 text-kw-primary-600"
              aria-hidden="true"
            />
            <p className="font-kw-body text-base font-semibold text-kw-text-primary">
              {t("listen.agentChat.attachments.dropTitle")}
            </p>
            <p className="text-sm text-kw-text-secondary">
              {t("listen.agentChat.attachments.dropDescription")}
            </p>
          </div>
        </div>
      )}
      <div className="@container mx-auto flex max-w-3xl flex-col gap-2">
        {pendingSwitch && staged !== undefined && (
          <div className="flex items-center gap-1.5 px-1 text-xs text-kw-text-secondary">
            <ArrowRightLeft
              className="h-3.5 w-3.5 shrink-0"
              aria-hidden="true"
            />
            <span>
              {running
                ? t("listen.agentChat.composer.switchPending", {
                    agent: agentName(catalog, staged),
                  })
                : t("listen.agentChat.composer.switchIdle", {
                    agent: agentName(catalog, staged),
                  })}
            </span>
          </div>
        )}
        <div className="relative rounded-kw-2xl border border-kw-border bg-kw-bg-input px-3 pb-2 pt-3 focus-within:border-kw-primary-500 focus-within:ring-2 focus-within:ring-kw-primary-500/30">
          {attachments.length > 0 && (
            <div className="mb-2 flex flex-wrap gap-1.5">
              {attachments.map((attachment) => (
                <span
                  key={attachment.fileName}
                  title={attachment.name}
                  className="inline-flex max-w-[16rem] items-center gap-1 rounded-kw-lg border border-kw-border bg-kw-bg-card px-2 py-1 text-xs text-kw-text-secondary"
                >
                  <Paperclip className="h-3 w-3 shrink-0" aria-hidden="true" />
                  <span className="truncate">{attachment.name}</span>
                  <button
                    type="button"
                    onClick={() =>
                      removeAttachment(sessionId, attachment.fileName)
                    }
                    aria-label={t("listen.agentChat.attachments.remove", {
                      name: attachment.name,
                    })}
                    title={t("listen.agentChat.attachments.remove", {
                      name: attachment.name,
                    })}
                    className="ms-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-kw-full text-kw-text-muted transition-colors hover:bg-kw-bg-hover hover:text-kw-text-primary"
                  >
                    <X className="h-3 w-3" aria-hidden="true" />
                  </button>
                </span>
              ))}
            </div>
          )}
          {mentionOpen && (
            <div
              id={mentionListId}
              role="listbox"
              aria-label={t("listen.agentChat.skills.label")}
              className="absolute inset-x-0 bottom-full z-30 mb-2 max-h-64 overflow-y-auto rounded-kw-xl border border-kw-border bg-kw-bg-card p-1.5 shadow-kw-lg"
              onMouseDown={(event) => event.preventDefault()}
            >
              {mentionMatches.length === 0 ? (
                <p className="px-3 py-2 text-xs text-kw-text-muted">
                  {t("listen.agentChat.skills.noMatch")}
                </p>
              ) : (
                mentionMatches.map((skill, index) => {
                  const invocation = invokeSkill(effectiveAgent, skill.id);
                  return (
                    <button
                      key={skill.id}
                      id={`${mentionListId}-${index}`}
                      type="button"
                      role="option"
                      aria-selected={index === activeMentionIndex}
                      onMouseEnter={() => setMentionIndex(index)}
                      onClick={() => applySkill(skill, mention)}
                      className={cn(
                        "flex w-full flex-col items-start gap-0.5 rounded-kw-lg px-3 py-2 text-left transition-colors",
                        index === activeMentionIndex
                          ? "bg-kw-bg-hover"
                          : "hover:bg-kw-bg-hover",
                      )}
                    >
                      <span className="flex w-full items-center justify-between gap-2">
                        <span className="truncate text-sm font-medium text-kw-text-primary">
                          {skill.name}
                        </span>
                        {skill.name !== invocation && (
                          <code className="shrink-0 font-mono text-[11px] text-kw-text-muted">
                            {invocation}
                          </code>
                        )}
                      </span>
                      {skill.description && (
                        <span className="w-full truncate text-xs text-kw-text-secondary">
                          {skill.description}
                        </span>
                      )}
                    </button>
                  );
                })
              )}
            </div>
          )}
          <textarea
            ref={textareaRef}
            value={draft}
            onChange={(event) => {
              onDraftChange(event.target.value);
              syncMention(event.target);
            }}
            onSelect={(event) => syncMention(event.currentTarget)}
            onKeyDown={handleKeyDown}
            rows={2}
            role="combobox"
            aria-expanded={mentionOpen}
            aria-controls={mentionOpen ? mentionListId : undefined}
            aria-autocomplete="list"
            aria-activedescendant={
              mentionOpen && highlightedSkill
                ? `${mentionListId}-${activeMentionIndex}`
                : undefined
            }
            aria-label={t("listen.agentChat.composer.inputLabel")}
            placeholder={t("listen.agentChat.composer.placeholder")}
            className="max-h-48 min-h-[3rem] w-full resize-none bg-transparent px-1 text-sm text-kw-text-primary placeholder:text-kw-text-muted focus:outline-none"
          />
          <div className="mt-1 flex flex-wrap items-center justify-between gap-2">
            <div className="flex min-w-0 items-center gap-1">
              <KiwordButton
                type="button"
                variant="ghost"
                size="icon"
                onClick={() => void handlePickFiles()}
                disabled={sending}
                aria-label={t("listen.agentChat.attachments.add")}
                title={t("listen.agentChat.attachments.add")}
                className="h-8 w-8 shrink-0"
              >
                <Paperclip className="h-4 w-4" aria-hidden="true" />
              </KiwordButton>
              {skillSyntax && (
                <SkillMenu
                  agentId={effectiveAgent}
                  agentName={agentName(catalog, effectiveAgent)}
                  skills={skills}
                  onPick={(skill) => applySkill(skill, null)}
                  onOpenSkills={onOpenSkills}
                />
              )}
              <PermissionSwitcher
                modes={permissionModes}
                value={permissionMode}
                onChange={(mode) => setDraftPermission(sessionId, mode)}
              />
            </div>
            <div className="flex min-w-0 items-center gap-1.5">
              <AgentSwitcher
                catalog={catalog}
                value={effectiveAgent}
                model={selectedModel}
                onPickAgent={(agentId) => setDraftAgent(sessionId, agentId)}
                onPickModel={(agentId, modelId) => {
                  if (agentId !== effectiveAgent) {
                    setDraftAgent(sessionId, agentId);
                  }
                  setDraftModel(sessionId, agentId, modelId);
                }}
              />
              {running ? (
                <KiwordButton
                  type="button"
                  variant="outline"
                  size="icon"
                  onClick={() => void handleStop()}
                  disabled={stopping}
                  aria-label={t("listen.agentChat.composer.stop")}
                  title={t("listen.agentChat.composer.stop")}
                  className="h-9 w-9 shrink-0 rounded-kw-full"
                >
                  <Square className="h-4 w-4" aria-hidden="true" />
                </KiwordButton>
              ) : (
                <KiwordButton
                  type="button"
                  size="icon"
                  onClick={() => void handleSend()}
                  disabled={!canSend}
                  aria-label={t("listen.agentChat.composer.send")}
                  title={t("listen.agentChat.composer.send")}
                  className="h-9 w-9 shrink-0 rounded-kw-full"
                >
                  <ArrowUp className="h-4 w-4" aria-hidden="true" />
                </KiwordButton>
              )}
            </div>
          </div>
        </div>
        <div className="flex items-center justify-between gap-3 px-1 text-xs">
          <span
            className="inline-flex min-w-0 items-center gap-1.5 text-kw-text-muted"
            title={session.cwd}
          >
            <Folder className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
            <span className="shrink-0 font-medium text-kw-text-secondary">
              {folderName(session.cwd)}
            </span>
            <span className="truncate">{abbreviateHome(session.cwd)}</span>
          </span>
          {error ? (
            <span role="alert" className="shrink-0 text-kw-error">
              {t(`listen.agentChat.composer.${error}`)}
            </span>
          ) : (
            <span className="hidden shrink-0 text-kw-text-muted @xl:inline">
              {t("listen.agentChat.composer.hint")}
            </span>
          )}
        </div>
      </div>
    </div>
  );
}
