// Agent Chat drawer on Home.
//
// The drawer docks to the right of Home and an open meeting's transcript
// detail. Its session title and window controls (new chat, maximize, collapse)
// live in the shared page title bar next to History, so the conversation gets
// the full height below it. The divider doubles as a resize handle: drag to
// resize, drag to the far edge to maximize, double-click to collapse. Width
// and collapsed state are remembered across launches.

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { KeyboardEvent, PointerEvent, RefObject } from "react";
import { useTranslation } from "react-i18next";
import { homeDir } from "@tauri-apps/api/path";
import {
  Bot,
  ChevronDown,
  Loader2,
  Maximize2,
  MessageSquarePlus,
  MessageSquareText,
  Minimize2,
  PanelRightClose,
  PanelRightOpen,
  RefreshCw,
} from "lucide-react";
import type { AgentCatalogItem } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import {
  KiwordDropdownMenu,
  type KiwordDropdownMenuItem,
} from "@listen/ui/components/KiwordDropdownMenu";
import { cn } from "@listen/ui/utils/cn";
import {
  agentName,
  attachAgentChat,
  availableAgents,
  createSession,
  loadCatalog,
  loadModels,
  openSession,
  preferredAgent,
  useAgentChat,
} from "@listen/features/agent-chat/agentChatStore";
import {
  AgentGuidance,
  unavailableReasonText,
} from "@listen/features/agent-chat/AgentSwitcher";
import { Composer } from "@listen/features/agent-chat/Composer";
import { Transcript } from "@listen/features/agent-chat/Transcript";

export type AgentDrawerMode = "collapsed" | "normal" | "maximized";

const DRAWER_STORAGE_KEY = "kiword.listen.agentChat.drawer";
const DEFAULT_WIDTH = 384;
const MIN_WIDTH = 320;
/** Width the Home content keeps before the drawer stops growing. */
const MIN_CONTENT_WIDTH = 420;
const KEYBOARD_STEP = 24;
/** Distance from the Home area's left edge that snaps the drawer to maximized. */
const MAXIMIZE_SNAP = 24;

interface StoredDrawer {
  width: number;
  collapsed: boolean;
}

function readStoredDrawer(): StoredDrawer {
  try {
    const raw = localStorage.getItem(DRAWER_STORAGE_KEY);
    if (!raw) return { width: DEFAULT_WIDTH, collapsed: false };
    const parsed = JSON.parse(raw) as Partial<StoredDrawer>;
    const width =
      typeof parsed.width === "number" && Number.isFinite(parsed.width)
        ? Math.max(Math.round(parsed.width), MIN_WIDTH)
        : DEFAULT_WIDTH;
    return { width, collapsed: parsed.collapsed === true };
  } catch {
    return { width: DEFAULT_WIDTH, collapsed: false };
  }
}

type ResizeHandleHandlers = {
  onPointerDown: (event: PointerEvent<HTMLElement>) => void;
  onPointerMove: (event: PointerEvent<HTMLElement>) => void;
  onPointerUp: (event: PointerEvent<HTMLElement>) => void;
  onPointerCancel: (event: PointerEvent<HTMLElement>) => void;
  onDoubleClick: () => void;
  onKeyDown: (event: KeyboardEvent<HTMLElement>) => void;
};

export interface AgentDrawerLayout {
  /** Attach to the Home area so resize clamping knows the available width. */
  containerRef: RefObject<HTMLDivElement>;
  mode: AgentDrawerMode;
  /** Rendered drawer width in px; 0 when collapsed. */
  width: number;
  dragging: boolean;
  minWidth: number;
  maxWidth: number;
  expand: () => void;
  collapse: () => void;
  toggleMaximize: () => void;
  resizeHandle: ResizeHandleHandlers;
}

/**
 * Width/collapse/maximize model for the Home drawer. Drag the divider to
 * resize, drag it to the Home area's left edge to maximize, double-click it
 * to collapse; the latest normal width and collapsed state persist.
 */
export function useAgentDrawerLayout(): AgentDrawerLayout {
  const containerRef = useRef<HTMLDivElement>(null);
  const [stored] = useState(readStoredDrawer);
  const [mode, setMode] = useState<AgentDrawerMode>(
    stored.collapsed ? "collapsed" : "normal",
  );
  const [width, setWidth] = useState(stored.width);
  const [containerWidth, setContainerWidth] = useState(0);
  const [dragging, setDragging] = useState(false);
  const dragRef = useRef<{
    pointerId: number;
    startX: number;
    startWidth: number;
  } | null>(null);

  useLayoutEffect(() => {
    const element = containerRef.current;
    if (!element) return;
    const measure = () =>
      setContainerWidth(element.getBoundingClientRect().width);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  // The widest the drawer may grow while the Home content stays usable.
  const maxNormalWidth = Math.max(
    MIN_WIDTH,
    containerWidth - MIN_CONTENT_WIDTH,
  );
  const normalWidth = Math.min(Math.max(width, MIN_WIDTH), maxNormalWidth);
  const renderedWidth =
    mode === "collapsed"
      ? 0
      : mode === "maximized"
        ? Math.max(containerWidth, normalWidth)
        : normalWidth;
  const maxWidth = Math.max(MIN_WIDTH, containerWidth);

  useEffect(() => {
    if (dragging) return;
    try {
      localStorage.setItem(
        DRAWER_STORAGE_KEY,
        JSON.stringify({ width, collapsed: mode === "collapsed" }),
      );
    } catch {
      // Storage can be unavailable; remembering the layout is a convenience.
    }
  }, [width, mode, dragging]);

  // Keep the resize cursor and suppress text selection while dragging.
  useEffect(() => {
    if (!dragging) return;
    const { body } = document;
    const previousCursor = body.style.cursor;
    const previousSelect = body.style.userSelect;
    body.style.cursor = "col-resize";
    body.style.userSelect = "none";
    return () => {
      body.style.cursor = previousCursor;
      body.style.userSelect = previousSelect;
    };
  }, [dragging]);

  const expand = () => setMode("normal");
  const collapse = () => setMode("collapsed");
  const toggleMaximize = () =>
    setMode((previous) => (previous === "maximized" ? "normal" : "maximized"));

  const setNormalWidth = (next: number) => {
    setMode("normal");
    setWidth(Math.min(Math.max(Math.round(next), MIN_WIDTH), maxNormalWidth));
  };

  const resizeHandle: ResizeHandleHandlers = {
    onPointerDown: (event) => {
      if (event.button !== 0 || containerWidth === 0) return;
      event.preventDefault();
      event.currentTarget.setPointerCapture(event.pointerId);
      dragRef.current = {
        pointerId: event.pointerId,
        startX: event.clientX,
        // A maximized drawer restores as the pointer leaves the edge instead
        // of tracking from the full width.
        startWidth: mode === "maximized" ? containerWidth : normalWidth,
      };
      setDragging(true);
    },
    onPointerMove: (event) => {
      const drag = dragRef.current;
      const container = containerRef.current;
      if (!drag || drag.pointerId !== event.pointerId || !container) return;
      const rect = container.getBoundingClientRect();
      if (event.clientX <= rect.left + MAXIMIZE_SNAP) {
        setMode("maximized");
        return;
      }
      setNormalWidth(drag.startWidth + (drag.startX - event.clientX));
    },
    onPointerUp: (event) => {
      const drag = dragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      dragRef.current = null;
      setDragging(false);
    },
    onPointerCancel: (event) => {
      const drag = dragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      dragRef.current = null;
      setDragging(false);
    },
    onDoubleClick: () => setMode("collapsed"),
    onKeyDown: (event) => {
      const baseWidth = mode === "maximized" ? maxNormalWidth : normalWidth;
      switch (event.key) {
        case "ArrowLeft":
          event.preventDefault();
          setNormalWidth(baseWidth + KEYBOARD_STEP);
          break;
        case "ArrowRight":
          event.preventDefault();
          setNormalWidth(baseWidth - KEYBOARD_STEP);
          break;
        case "Home":
          event.preventDefault();
          setNormalWidth(MIN_WIDTH);
          break;
        case "End":
          event.preventDefault();
          setMode("maximized");
          break;
        case "Enter":
        case " ":
          event.preventDefault();
          toggleMaximize();
          break;
        case "Escape":
          event.preventDefault();
          setMode("collapsed");
          break;
        default:
          break;
      }
    },
  };

  return {
    containerRef,
    mode,
    width: renderedWidth,
    dragging,
    minWidth: MIN_WIDTH,
    maxWidth,
    expand,
    collapse,
    toggleMaximize,
    resizeHandle,
  };
}

/** The vertical divider between Home content and the drawer. */
export function AgentDrawerResizeHandle({
  layout,
}: {
  layout: AgentDrawerLayout;
}) {
  const { t } = useTranslation();
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={t("listen.agentChat.floating.resize")}
      aria-valuemin={layout.minWidth}
      aria-valuemax={Math.round(layout.maxWidth)}
      aria-valuenow={Math.round(layout.width)}
      tabIndex={0}
      title={t("listen.agentChat.floating.resizeHint")}
      {...layout.resizeHandle}
      className={cn(
        "absolute inset-y-0 left-0 z-20 w-1.5 -translate-x-1/2 cursor-col-resize touch-none outline-none",
        "after:absolute after:inset-y-0 after:left-1/2 after:w-px after:-translate-x-1/2 after:bg-transparent after:transition-colors",
        "hover:after:bg-kw-primary-400 focus-visible:after:bg-kw-primary-500",
        layout.dragging && "after:bg-kw-primary-500",
      )}
    />
  );
}

/**
 * Creates a conversation in the home directory for the switch-to agent. The
 * Home drawer has no folder picker, so it reuses the user's preferred agent.
 */
async function createHomeChat(catalog: AgentCatalogItem[]): Promise<boolean> {
  const agent = preferredAgent(catalog);
  if (!agent) return false;
  try {
    const cwd = await homeDir();
    const session = await createSession(cwd, agent);
    return session !== null;
  } catch {
    return false;
  }
}

/**
 * Title-bar cluster for the drawer: session switcher, new chat, maximize and
 * collapse. Collapsed, it shrinks to the single reopen button.
 */
export function AgentDrawerHeader({
  mode,
  layout,
}: {
  mode: AgentDrawerMode;
  layout: AgentDrawerLayout;
}) {
  const { t } = useTranslation();
  const { catalog, sessions, activeSessionId, running } = useAgentChat();
  const [creating, setCreating] = useState(false);
  const [sessionMenuOpen, setSessionMenuOpen] = useState(false);

  const available = availableAgents(catalog);
  const activeSession =
    sessions.find((session) => session.id === activeSessionId) ?? null;
  const activeRunning =
    activeSessionId !== null && running[activeSessionId] === true;

  if (mode === "collapsed") {
    return (
      <KiwordButton
        type="button"
        variant="ghost"
        size="icon"
        onClick={layout.expand}
        aria-label={t("listen.agentChat.floating.expand")}
        title={t("listen.agentChat.floating.expand")}
        className="h-9 w-9 shrink-0"
      >
        {activeRunning ? (
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
        ) : (
          <PanelRightOpen className="h-4 w-4" aria-hidden="true" />
        )}
      </KiwordButton>
    );
  }

  const sessionItems: KiwordDropdownMenuItem[] = sessions
    .slice(0, 20)
    .map((session) => ({
      id: session.id,
      icon: MessageSquareText,
      label: session.title.trim() || t("listen.agentChat.untitled"),
      description: agentName(catalog, session.lastAgent),
      checked: session.id === activeSessionId,
      onClick: () => void openSession(session.id),
    }));

  const handleNewChat = async () => {
    if (creating || available.length === 0) return;
    setCreating(true);
    try {
      await createHomeChat(catalog);
    } finally {
      setCreating(false);
    }
  };

  const maximized = mode === "maximized";

  return (
    <div className="flex min-w-0 flex-1 items-center gap-1 px-2">
      <MessageSquareText
        className="h-4 w-4 shrink-0 text-kw-primary-600"
        aria-hidden="true"
      />
      {sessions.length > 0 ? (
        <div className="relative min-w-0 flex-1">
          <KiwordButton
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => setSessionMenuOpen((prev) => !prev)}
            onMouseDown={(event) => event.stopPropagation()}
            aria-label={t("listen.agentChat.sessions.ariaLabel")}
            aria-haspopup="menu"
            aria-expanded={sessionMenuOpen}
            className="max-w-full gap-1 px-1.5"
          >
            <span className="truncate text-sm font-semibold text-kw-text-primary">
              {activeSession
                ? activeSession.title.trim() || t("listen.agentChat.untitled")
                : t("listen.agentChat.floating.label")}
            </span>
            <ChevronDown className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          </KiwordButton>
          <KiwordDropdownMenu
            isOpen={sessionMenuOpen}
            onClose={() => setSessionMenuOpen(false)}
            align="bottom-end"
            className="max-h-72 w-64 overflow-y-auto"
            groups={[{ items: sessionItems }]}
          />
        </div>
      ) : (
        <span className="min-w-0 flex-1 truncate text-sm font-semibold text-kw-text-primary">
          {t("listen.agentChat.floating.label")}
        </span>
      )}
      <KiwordButton
        type="button"
        variant="ghost"
        size="icon"
        onClick={() => void handleNewChat()}
        disabled={creating || available.length === 0}
        aria-label={t("listen.agentChat.newChat")}
        title={t("listen.agentChat.newChat")}
        className="h-8 w-8 shrink-0"
      >
        <MessageSquarePlus className="h-4 w-4" aria-hidden="true" />
      </KiwordButton>
      <KiwordButton
        type="button"
        variant="ghost"
        size="icon"
        onClick={layout.toggleMaximize}
        aria-label={t(
          maximized
            ? "listen.agentChat.floating.restore"
            : "listen.agentChat.floating.maximize",
        )}
        title={t(
          maximized
            ? "listen.agentChat.floating.restore"
            : "listen.agentChat.floating.maximize",
        )}
        className="h-8 w-8 shrink-0"
      >
        {maximized ? (
          <Minimize2 className="h-4 w-4" aria-hidden="true" />
        ) : (
          <Maximize2 className="h-4 w-4" aria-hidden="true" />
        )}
      </KiwordButton>
      <KiwordButton
        type="button"
        variant="ghost"
        size="icon"
        onClick={layout.collapse}
        aria-label={t("listen.agentChat.floating.collapse")}
        title={t("listen.agentChat.floating.collapse")}
        className="h-8 w-8 shrink-0"
      >
        <PanelRightClose className="h-4 w-4" aria-hidden="true" />
      </KiwordButton>
    </div>
  );
}

/**
 * Drawer content below the shared title bar: the active conversation and its
 * composer, with the same loading/error/empty states as the Agent Chat page.
 */
export function AgentDrawerBody({
  onOpenSkills,
  active = true,
}: {
  /** Opens the Skills plaza from the composer. */
  onOpenSkills?: () => void;
  /** Whether the drawer is expanded; collapsed drawers must not capture
   *  file drops meant for the Home page. */
  active?: boolean;
}) {
  const { t } = useTranslation();
  const {
    catalog,
    catalogStatus,
    sessions,
    sessionsStatus,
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
  const activeAgent =
    activeSession !== null
      ? (draftAgent[activeSession.id] ?? activeSession.lastAgent)
      : "";
  const activeMessages =
    activeSessionId !== null ? (messages[activeSessionId] ?? []) : [];

  useEffect(() => {
    if (!activeAgent) return;
    const item = catalog.find((entry) => entry.entry.id === activeAgent);
    if (item?.availability.available) void loadModels(activeAgent);
  }, [activeAgent, catalog]);

  // Show the most recent conversation when none is selected yet.
  useEffect(() => {
    if (
      activeSessionId !== null ||
      sessionsStatus !== "ready" ||
      sessions.length === 0
    ) {
      return;
    }
    void openSession(sessions[0].id);
  }, [activeSessionId, sessionsStatus, sessions]);

  // The active conversation may be set without its messages having been read.
  useEffect(() => {
    if (
      activeSession === null ||
      messagesStatus !== "idle" ||
      messages[activeSession.id] !== undefined
    ) {
      return;
    }
    void openSession(activeSession.id);
  }, [activeSession, messages, messagesStatus]);

  const handleNewChat = async () => {
    if (creating || available.length === 0) return;
    setCreating(true);
    setCreateError(false);
    try {
      const created = await createHomeChat(catalog);
      if (!created) setCreateError(true);
    } finally {
      setCreating(false);
    }
  };

  return (
    <div
      role="region"
      aria-label={t("listen.agentChat.floating.label")}
      className="flex h-full min-h-0 flex-1 flex-col"
    >
      {catalogStatus === "idle" || catalogStatus === "loading" ? (
        <div className="flex flex-1 items-center justify-center px-6 text-sm text-kw-text-secondary">
          {t("listen.agentChat.loadingCatalog")}
        </div>
      ) : catalogStatus === "error" ? (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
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
      ) : available.length === 0 ? (
        <div className="min-h-0 flex-1 overflow-y-auto p-4">
          <div className="flex items-start justify-between gap-2">
            <div>
              <p className="text-sm font-semibold text-kw-text-primary">
                {t("listen.agentChat.noAgents.title")}
              </p>
              <p className="mt-0.5 text-xs text-kw-text-secondary">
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
          <div className="mt-3 space-y-2">
            {catalog.map(({ entry, availability }) => (
              <div
                key={entry.id}
                className="rounded-kw-lg border border-kw-border-subtle p-2.5"
              >
                <div className="flex items-center justify-between gap-2 text-xs">
                  <span className="font-semibold text-kw-text-primary">
                    {entry.displayName}
                  </span>
                  <span className="text-kw-text-muted">
                    {unavailableReasonText(t, availability)}
                  </span>
                </div>
                <div className="mt-1.5">
                  <AgentGuidance entry={entry} />
                </div>
              </div>
            ))}
          </div>
        </div>
      ) : sessionsStatus === "loading" && sessions.length === 0 ? (
        <div className="flex flex-1 items-center justify-center px-6 text-sm text-kw-text-secondary">
          {t("listen.agentChat.loading")}
        </div>
      ) : activeSession !== null ? (
        <>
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
            dropEnabled={active}
          />
        </>
      ) : sessions.length > 0 ? (
        <div className="flex flex-1 items-center justify-center px-6 text-sm text-kw-text-secondary">
          {t("listen.agentChat.loading")}
        </div>
      ) : (
        <div className="flex flex-1 flex-col items-center justify-center gap-2 px-6 text-center">
          <Bot className="h-8 w-8 text-kw-text-muted" aria-hidden="true" />
          <p className="text-sm text-kw-text-secondary">
            {t("listen.agentChat.empty.body")}
          </p>
          <KiwordButton
            type="button"
            size="sm"
            onClick={() => void handleNewChat()}
            disabled={creating}
            className="gap-1.5"
          >
            <MessageSquarePlus className="h-4 w-4" aria-hidden="true" />
            {t("listen.agentChat.newChat")}
          </KiwordButton>
          {createError && (
            <p role="alert" className="text-xs text-kw-error">
              {t("listen.agentChat.sessions.actionFailed")}
            </p>
          )}
        </div>
      )}
    </div>
  );
}
