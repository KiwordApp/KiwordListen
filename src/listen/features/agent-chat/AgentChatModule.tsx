// Agent Chat page (openspec: add-listen-agent-chat, task 6.2).
//
// Three panes: the conversation list, the active transcript, and the composer.
// With no installed agent the page explains what is needed and shows the
// catalog's installation and sign-in guidance; a new conversation picks its
// working folder first (defaulting to the home directory) and uses the
// remembered agent.

import { useEffect, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { homeDir } from "@tauri-apps/api/path";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import {
  Bot,
  Folder,
  MessageSquarePlus,
  RefreshCw,
} from "lucide-react";
import type { AgentCatalogItem } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import {
  agentName,
  attachAgentChat,
  availableAgents,
  createSession,
  loadCatalog,
  loadModels,
  loadSessions,
  openSession,
  preferredAgent,
  useAgentChat,
} from "./agentChatStore";
import { AgentGuidance, unavailableReasonText } from "./AgentSwitcher";
import { Composer } from "./Composer";
import { SessionList } from "./SessionList";
import { Transcript } from "./Transcript";

function NoAgentsGuide({ catalog }: { catalog: AgentCatalogItem[] }) {
  const { t } = useTranslation();

  return (
    <div className="flex h-full items-start justify-center overflow-y-auto p-6">
      <KiwordCard className="w-full max-w-2xl p-6">
        <div className="flex items-start justify-between gap-3">
          <div>
            <h2 className="font-kw-display text-lg font-semibold text-kw-text-primary">
              {t("listen.agentChat.noAgents.title")}
            </h2>
            <p className="mt-1 text-sm text-kw-text-secondary">
              {t("listen.agentChat.noAgents.body")}
            </p>
          </div>
          <KiwordButton
            type="button"
            variant="outline"
            size="sm"
            onClick={() => void loadCatalog(true)}
            className="shrink-0 gap-1.5"
          >
            <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
            {t("listen.agentChat.refreshAgents")}
          </KiwordButton>
        </div>
        <div className="mt-4 space-y-3">
          {catalog.map(({ entry, availability }) => (
            <div
              key={entry.id}
              className="rounded-kw-lg border border-kw-border-subtle p-3"
            >
              <div className="flex items-center justify-between gap-2">
                <span className="text-sm font-semibold text-kw-text-primary">
                  {entry.displayName}
                </span>
                <span className="text-xs text-kw-text-muted">
                  {unavailableReasonText(t, availability)}
                </span>
              </div>
              <div className="mt-2">
                <AgentGuidance entry={entry} />
              </div>
            </div>
          ))}
        </div>
      </KiwordCard>
    </div>
  );
}

function CenteredMessage({ children }: { children: ReactNode }) {
  return (
    <div className="flex h-full items-center justify-center px-6 text-sm text-kw-text-secondary">
      {children}
    </div>
  );
}

export function AgentChatModule({
  onOpenSkills,
}: {
  /** Opens the Skills plaza from the composer's empty skills menu. */
  onOpenSkills?: () => void;
}) {
  const { t } = useTranslation();
  const {
    catalog,
    catalogStatus,
    sessionsStatus,
    sessions,
    activeSessionId,
    messages,
    messagesStatus,
    running,
    answering,
    draftAgent,
  } = useAgentChat();
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState(false);

  useEffect(() => attachAgentChat(), []);

  const available = availableAgents(catalog);
  const activeSession =
    sessions.find((session) => session.id === activeSessionId) ?? null;
  const activeMessages =
    activeSessionId !== null ? (messages[activeSessionId] ?? []) : [];
  const activeAgent =
    activeSession !== null
      ? (draftAgent[activeSession.id] ?? activeSession.lastAgent)
      : "";

  useEffect(() => {
    if (!activeAgent) return;
    const item = catalog.find((entry) => entry.entry.id === activeAgent);
    if (item?.availability.available) void loadModels(activeAgent);
  }, [activeAgent, catalog]);

  const handleNewChat = async () => {
    if (creating || available.length === 0) return;
    setCreating(true);
    setCreateError(false);
    try {
      let defaultPath: string | undefined;
      try {
        defaultPath = await homeDir();
      } catch {
        defaultPath = undefined;
      }
      const picked = await openDialog({
        directory: true,
        multiple: false,
        defaultPath,
      });
      if (typeof picked !== "string" || picked.length === 0) return;
      const agent = preferredAgent(catalog);
      if (!agent) return;
      const session = await createSession(picked, agent);
      if (!session) setCreateError(true);
    } catch {
      setCreateError(true);
    } finally {
      setCreating(false);
    }
  };

  if (catalogStatus === "idle" || catalogStatus === "loading") {
    return (
      <CenteredMessage>{t("listen.agentChat.loadingCatalog")}</CenteredMessage>
    );
  }

  if (catalogStatus === "error") {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-3 px-6 text-center">
        <p role="alert" className="text-sm text-kw-error">
          {t("listen.agentChat.catalogError")}
        </p>
        <KiwordButton
          type="button"
          variant="outline"
          size="sm"
          onClick={() => void loadCatalog()}
        >
          {t("listen.agentChat.retry")}
        </KiwordButton>
      </div>
    );
  }

  if (available.length === 0) {
    return <NoAgentsGuide catalog={catalog} />;
  }

  return (
    <div className="flex h-full min-h-0">
      <aside className="flex w-64 shrink-0 flex-col border-e border-kw-border bg-kw-bg-card">
        <div className="flex items-center justify-between gap-2 px-3 py-3">
          <h2 className="truncate font-kw-display text-sm font-semibold text-kw-text-primary">
            {t("listen.agentChat.title")}
          </h2>
          <KiwordButton
            type="button"
            size="sm"
            onClick={() => void handleNewChat()}
            disabled={creating}
            className="shrink-0 gap-1.5"
          >
            <MessageSquarePlus className="h-4 w-4" aria-hidden="true" />
            {t("listen.agentChat.newChat")}
          </KiwordButton>
        </div>
        {createError && (
          <p role="alert" className="px-3 pb-2 text-xs text-kw-error">
            {t("listen.agentChat.folderPickerFailed")}
          </p>
        )}
        {sessionsStatus === "loading" && sessions.length === 0 ? (
          <div className="p-3 text-xs text-kw-text-secondary">
            {t("listen.agentChat.loading")}
          </div>
        ) : sessionsStatus === "error" && sessions.length === 0 ? (
          <div className="flex flex-col items-start gap-2 p-3 text-xs">
            <p role="alert" className="text-kw-error">
              {t("listen.agentChat.sessions.loadError")}
            </p>
            <KiwordButton
              type="button"
              variant="outline"
              size="sm"
              onClick={() => void loadSessions()}
            >
              {t("listen.agentChat.retry")}
            </KiwordButton>
          </div>
        ) : (
          <SessionList />
        )}
      </aside>
      <section className="flex min-w-0 flex-1 flex-col">
        {activeSession !== null ? (
          <>
            <header className="flex items-start justify-between gap-3 border-b border-kw-border px-4 py-3">
              <div className="min-w-0">
                <h3 className="truncate font-kw-display text-base font-semibold text-kw-text-primary">
                  {activeSession.title.trim() || t("listen.agentChat.untitled")}
                </h3>
                <div
                  className="mt-1 flex items-center gap-1.5 text-xs text-kw-text-secondary"
                  title={activeSession.cwd}
                >
                  <Folder className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span className="truncate">{activeSession.cwd}</span>
                </div>
              </div>
              <span className="shrink-0 rounded-kw-full bg-kw-primary-500/10 px-2 py-0.5 text-xs text-kw-primary-600">
                {agentName(catalog, activeAgent)}
              </span>
            </header>
            <Transcript
              sessionId={activeSession.id}
              messages={activeMessages}
              catalog={catalog}
              answering={answering}
              loading={messagesStatus === "loading"}
              error={messagesStatus === "error"}
              onRetry={() => void openSession(activeSession.id)}
            />
            <Composer
              key={activeSession.id}
              sessionId={activeSession.id}
              session={activeSession}
              catalog={catalog}
              running={running[activeSession.id] === true}
              draft={drafts[activeSession.id] ?? ""}
              onDraftChange={(value) =>
                setDrafts((prev) => ({ ...prev, [activeSession.id]: value }))
              }
              onOpenSkills={onOpenSkills}
            />
          </>
        ) : (
          <div className="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center">
            <Bot className="h-8 w-8 text-kw-text-muted" aria-hidden="true" />
            <h3 className="font-kw-display text-base font-semibold text-kw-text-primary">
              {t("listen.agentChat.empty.title")}
            </h3>
            <p className="max-w-sm text-sm text-kw-text-secondary">
              {t("listen.agentChat.empty.body")}
            </p>
          </div>
        )}
      </section>
    </div>
  );
}
