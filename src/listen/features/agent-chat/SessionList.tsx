// Conversation list and its management dialogs (openspec:
// add-listen-agent-chat, tasks 9.1 / 9.2).
//
// Pinned conversations stay first, then most recently updated. Each row shows
// the title, agent badge, last update. A running turn shows a spinner, and a
// conversation that changed while the user looked elsewhere shows an unread
// dot; opening the conversation clears it. Rename, pin, and delete live in the
// row menu; deleting warns that messages and the running turn are removed.

import { useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import {
  Loader2,
  MoreHorizontal,
  Pencil,
  Pin,
  PinOff,
  Trash2,
} from "lucide-react";
import type { AgentSession } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordDropdownMenu } from "@listen/ui/components/KiwordDropdownMenu";
import { Modal } from "@listen/ui/components/Modal";
import { cn } from "@listen/ui/utils/cn";
import {
  agentName,
  deleteSession,
  openSession,
  renameSession,
  setSessionPinned,
  useAgentChat,
} from "./agentChatStore";

function formatTimestamp(ms: number): string {
  return new Date(ms).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function SessionList() {
  const { t } = useTranslation();
  const { catalog, sessions, activeSessionId, running } = useAgentChat();
  const [menuId, setMenuId] = useState<string | null>(null);

  const [renameTarget, setRenameTarget] = useState<AgentSession | null>(null);
  const [renameValue, setRenameValue] = useState("");
  const [renameError, setRenameError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const [deleteTarget, setDeleteTarget] = useState<AgentSession | null>(null);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);

  const titleOf = (session: AgentSession) =>
    session.title.trim() || t("listen.agentChat.untitled");

  const openRename = (session: AgentSession) => {
    setRenameTarget(session);
    setRenameValue(session.title.trim());
    setRenameError(null);
  };

  const submitRename = async () => {
    if (renameTarget === null || saving) return;
    if (renameValue.trim() === "") {
      setRenameError("listen.agentChat.sessions.titleRequired");
      return;
    }
    setSaving(true);
    const ok = await renameSession(renameTarget.id, renameValue);
    setSaving(false);
    if (!ok) {
      setRenameError("listen.agentChat.sessions.actionFailed");
      return;
    }
    setRenameTarget(null);
    setRenameError(null);
  };

  const confirmDelete = async () => {
    if (deleteTarget === null || deleting) return;
    setDeleting(true);
    const ok = await deleteSession(deleteTarget.id);
    setDeleting(false);
    if (!ok) {
      setDeleteError("listen.agentChat.sessions.actionFailed");
      return;
    }
    setDeleteTarget(null);
    setDeleteError(null);
  };

  return (
    <>
      <ul
        aria-label={t("listen.agentChat.sessions.ariaLabel")}
        className="flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto p-2"
      >
        {sessions.map((session) => {
          const title = titleOf(session);
          const active = session.id === activeSessionId;
          const isRunning = running[session.id] === true;
          return (
            <li key={session.id} className="relative">
              <div className="flex items-center">
                <KiwordButton
                  type="button"
                  variant="ghost"
                  aria-current={active ? "page" : undefined}
                  onClick={() => void openSession(session.id)}
                  className={cn(
                    // h-auto overrides the default h-10 size variant; the
                    // two-line row content needs more height than 40px.
                    "h-auto min-h-10 min-w-0 flex-1 flex-col items-start justify-start gap-1 whitespace-normal rounded-kw-md px-3 py-2 text-left",
                    active
                      ? "bg-kw-bg-hover text-kw-primary-600 dark:text-kw-primary-400"
                      : "text-kw-text-primary",
                  )}
                >
                  <span className="flex w-full items-center gap-1.5">
                    <span
                      className={cn(
                        "truncate text-sm",
                        active && "font-semibold",
                      )}
                    >
                      {title}
                    </span>
                    {isRunning && (
                      <Loader2
                        role="img"
                        aria-label={t("listen.agentChat.sessions.running")}
                        className="h-3.5 w-3.5 shrink-0 animate-spin text-kw-primary-500"
                      />
                    )}
                    {session.unread && !isRunning && (
                      <span
                        role="img"
                        aria-label={t("listen.agentChat.sessions.unread")}
                        className="h-2 w-2 shrink-0 rounded-kw-full bg-kw-primary-500"
                      />
                    )}
                  </span>
                  <span className="flex w-full items-center gap-1.5 text-xs font-normal text-kw-text-secondary">
                    <span className="shrink-0 rounded-kw-full bg-kw-primary-500/10 px-1.5 text-[11px] text-kw-primary-600 dark:text-kw-primary-400">
                      {agentName(catalog, session.lastAgent)}
                    </span>
                    <span className="truncate">
                      {formatTimestamp(session.updatedAt)}
                    </span>
                  </span>
                </KiwordButton>
                <KiwordButton
                  type="button"
                  variant="ghost"
                  size="icon"
                  aria-label={t("listen.agentChat.sessions.actions", { title })}
                  aria-haspopup="menu"
                  aria-expanded={menuId === session.id}
                  onClick={() =>
                    setMenuId((prev) =>
                      prev === session.id ? null : session.id,
                    )
                  }
                  onMouseDown={(event) => event.stopPropagation()}
                  className="h-7 w-7 shrink-0 text-kw-text-secondary"
                >
                  <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
                </KiwordButton>
                <KiwordDropdownMenu
                  isOpen={menuId === session.id}
                  onClose={() => setMenuId(null)}
                  align="bottom-end"
                  groups={[
                    {
                      items: [
                        {
                          id: "pin",
                          icon: session.pinned ? PinOff : Pin,
                          label: session.pinned
                            ? t("listen.agentChat.sessions.unpin")
                            : t("listen.agentChat.sessions.pin"),
                          onClick: () => {
                            void setSessionPinned(session.id, !session.pinned);
                          },
                        },
                        {
                          id: "rename",
                          icon: Pencil,
                          label: t("listen.agentChat.sessions.rename"),
                          onClick: () => openRename(session),
                        },
                        {
                          id: "delete",
                          icon: Trash2,
                          label: t("listen.agentChat.sessions.delete"),
                          variant: "danger",
                          onClick: () => {
                            setDeleteError(null);
                            setDeleteTarget(session);
                          },
                        },
                      ],
                    },
                  ]}
                />
              </div>
            </li>
          );
        })}
      </ul>

      <Modal
        isOpen={renameTarget !== null}
        onClose={() => {
          setRenameTarget(null);
          setRenameError(null);
        }}
        label={t("listen.agentChat.sessions.renameTitle")}
        className="w-full max-w-sm"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.agentChat.sessions.renameTitle")}
          </h3>
          <input
            type="text"
            value={renameValue}
            onChange={(event) => setRenameValue(event.target.value)}
            placeholder={t("listen.agentChat.sessions.renamePlaceholder")}
            aria-label={t("listen.agentChat.sessions.renamePlaceholder")}
            onKeyDown={(event: KeyboardEvent<HTMLInputElement>) => {
              if (event.key === "Enter") void submitRename();
            }}
            className="mt-4 h-10 w-full rounded-kw-md border border-kw-border bg-kw-bg-page px-3 text-sm text-kw-text-primary placeholder:text-kw-text-secondary focus:outline-none focus:ring-2 focus:ring-kw-primary-500"
          />
          {renameError && (
            <p role="alert" className="mt-2 text-sm text-kw-error">
              {t(renameError)}
            </p>
          )}
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              type="button"
              variant="outline"
              onClick={() => {
                setRenameTarget(null);
                setRenameError(null);
              }}
            >
              {t("listen.agentChat.sessions.cancel")}
            </KiwordButton>
            <KiwordButton
              type="button"
              disabled={saving}
              onClick={() => void submitRename()}
            >
              {t("listen.agentChat.sessions.save")}
            </KiwordButton>
          </div>
        </div>
      </Modal>

      <Modal
        isOpen={deleteTarget !== null}
        onClose={() => {
          setDeleteTarget(null);
          setDeleteError(null);
        }}
        label={t("listen.agentChat.sessions.deleteTitle")}
        className="w-full max-w-md"
      >
        <div className="p-6">
          <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
            {t("listen.agentChat.sessions.deleteTitle")}
          </h3>
          <p className="mt-2 text-sm text-kw-text-secondary">
            {t("listen.agentChat.sessions.deleteBody", {
              title: deleteTarget ? titleOf(deleteTarget) : "",
            })}
          </p>
          {deleteError && (
            <p role="alert" className="mt-2 text-sm text-kw-error">
              {t(deleteError)}
            </p>
          )}
          <div className="mt-6 flex justify-end gap-2">
            <KiwordButton
              type="button"
              variant="outline"
              onClick={() => {
                setDeleteTarget(null);
                setDeleteError(null);
              }}
            >
              {t("listen.agentChat.sessions.cancel")}
            </KiwordButton>
            <KiwordButton
              type="button"
              variant="danger"
              disabled={deleting}
              onClick={() => void confirmDelete()}
            >
              {t("listen.agentChat.sessions.deleteConfirm")}
            </KiwordButton>
          </div>
        </div>
      </Modal>
    </>
  );
}
