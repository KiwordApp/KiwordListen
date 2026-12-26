// Agent Chat store (openspec: add-listen-agent-chat, tasks 6.1).
//
// Owns the agent catalog snapshot, the conversation list, per-conversation
// messages, running/unread flags, staged agent picks, and the single
// `ListenAgentChatEvent` subscription that folds streamed turns into the
// transcript. `listen.db` stays the source of truth: events patch the loaded
// messages in place, and reopening a conversation reloads it from storage.

import { useSyncExternalStore } from "react";
import { commands, events } from "@/bindings";
import type {
  AgentAttachment,
  AgentCatalogItem,
  AgentModelOption,
  AgentPermissionMode,
  AgentSession,
  ListenAgentChatEvent,
  SendOutcome,
  StoredAgentMessage,
} from "@/bindings";

const LAST_AGENT_KEY = "kiword.listen.agentChat.lastAgent";
const LAST_SESSION_KEY = "kiword.listen.agentChat.lastSession";

export type LoadStatus = "idle" | "loading" | "ready" | "error";

export interface AgentChatState {
  catalog: AgentCatalogItem[];
  catalogStatus: LoadStatus;
  sessions: AgentSession[];
  sessionsStatus: LoadStatus;
  activeSessionId: string | null;
  messages: Record<string, StoredAgentMessage[]>;
  messagesStatus: LoadStatus;
  running: Record<string, boolean>;
  /** Permission ids whose answer command is in flight (`sessionId:permissionId`). */
  answering: Record<string, boolean>;
  /** Staged agent pick per conversation, applied on the next send (design D6). */
  draftAgent: Record<string, string>;
  /** Selectable models per agent, fetched on demand (empty = agent default only). */
  models: Record<string, AgentModelOption[]>;
  modelStatus: Record<string, LoadStatus>;
  /** Staged model pick per conversation for the effective agent. */
  draftModel: Record<string, string>;
  /** Permission mode per conversation, applied on the next send. */
  draftPermission: Record<string, AgentPermissionMode>;
  /** Local files staged for the next message, in attachment order. */
  draftAttachments: Record<string, AgentAttachment[]>;
}

let state: AgentChatState = {
  catalog: [],
  catalogStatus: "idle",
  sessions: [],
  sessionsStatus: "idle",
  activeSessionId: null,
  messages: {},
  messagesStatus: "idle",
  running: {},
  answering: {},
  draftAgent: {},
  models: {},
  modelStatus: {},
  draftModel: {},
  draftPermission: {},
  draftAttachments: {},
};

const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => listeners.delete(listener);
};

function publish(patch: Partial<AgentChatState>) {
  state = { ...state, ...patch };
  listeners.forEach((listener) => listener());
}

export function useAgentChat(): AgentChatState {
  return useSyncExternalStore(subscribe, () => state);
}

/** How many Agent Chat pages are mounted; 0 means the user is elsewhere. */
let attachedCount = 0;
let eventsStarted = false;

function readStorage(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStorage(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Storage can be unavailable; remembering the pick is only a convenience.
  }
}

function removeStorage(key: string) {
  try {
    localStorage.removeItem(key);
  } catch {
    // Storage can be unavailable; clearing the remembered pick is best-effort.
  }
}

function modelStorageKey(agentId: string): string {
  return `kiword.listen.agentChat.model.${agentId}`;
}

function permissionStorageKey(sessionId: string): string {
  return `kiword.listen.agentChat.permission.${sessionId}`;
}

const PERMISSION_MODES: AgentPermissionMode[] = [
  "ask",
  "accept-edits",
  "auto",
  "full-access",
];

function isPermissionMode(value: string): value is AgentPermissionMode {
  return PERMISSION_MODES.some((mode) => mode === value);
}

/** Permission modes the catalog agent supports; unknown agents get ask only. */
export function supportedPermissionModes(
  catalog: AgentCatalogItem[],
  agentId: string,
): AgentPermissionMode[] {
  const modes = catalog.find((item) => item.entry.id === agentId)?.entry
    .permissionModes;
  return modes && modes.length > 0 ? modes : ["ask"];
}

/** The permission mode the next message will use; unsupported picks fall back to ask. */
export function pickPermissionForAgent(
  catalog: AgentCatalogItem[],
  draftPermission: Record<string, AgentPermissionMode>,
  sessionId: string,
  agentId: string,
): AgentPermissionMode {
  const allowed = supportedPermissionModes(catalog, agentId);
  const candidate =
    draftPermission[sessionId] ??
    readStorage(permissionStorageKey(sessionId)) ??
    "";
  if (isPermissionMode(candidate) && allowed.includes(candidate)) {
    return candidate;
  }
  return "ask";
}

export function setDraftPermission(
  sessionId: string,
  permissionMode: AgentPermissionMode,
) {
  writeStorage(permissionStorageKey(sessionId), permissionMode);
  publish({
    draftPermission: { ...state.draftPermission, [sessionId]: permissionMode },
  });
}

/** Copies picked or dropped files into the session's attachments and stages them. */
export async function addAttachments(
  sessionId: string,
  paths: string[],
): Promise<boolean> {
  if (paths.length === 0) return true;
  const result = await commands.listenAgentSaveAttachments(sessionId, paths);
  if (result.status === "error") return false;
  publish({
    draftAttachments: {
      ...state.draftAttachments,
      [sessionId]: [
        ...(state.draftAttachments[sessionId] ?? []),
        ...result.data,
      ],
    },
  });
  return true;
}

/** Removes one staged attachment before the message is sent. */
export function removeAttachment(sessionId: string, fileName: string) {
  const current = state.draftAttachments[sessionId] ?? [];
  publish({
    draftAttachments: {
      ...state.draftAttachments,
      [sessionId]: current.filter((item) => item.fileName !== fileName),
    },
  });
  void commands.listenAgentRemoveAttachment(sessionId, fileName);
}

export function defaultModelId(models: AgentModelOption[]): string {
  return models.find((model) => model.isDefault)?.id ?? models[0]?.id ?? "";
}

/** The model the next message will use for the given agent in a conversation. */
export function pickModelForAgent(
  models: Record<string, AgentModelOption[]>,
  draftModel: Record<string, string>,
  sessionId: string,
  agentId: string,
): string {
  const list = models[agentId] ?? [];
  if (list.length === 0) return "";
  const draft = draftModel[sessionId];
  if (draft && list.some((model) => model.id === draft)) return draft;
  const remembered = readStorage(modelStorageKey(agentId));
  if (remembered && list.some((model) => model.id === remembered)) {
    return remembered;
  }
  return defaultModelId(list);
}

export function modelLabelFor(
  models: Record<string, AgentModelOption[]>,
  agentId: string,
  modelId: string,
): string {
  return models[agentId]?.find((model) => model.id === modelId)?.label ?? "";
}

export async function loadModels(
  agentId: string,
  refresh = false,
): Promise<void> {
  const status = state.modelStatus[agentId];
  if (!refresh && (status === "loading" || status === "ready")) return;
  publish({ modelStatus: { ...state.modelStatus, [agentId]: "loading" } });
  const result = await commands.listenAgentListModels(agentId);
  if (result.status === "error") {
    publish({ modelStatus: { ...state.modelStatus, [agentId]: "error" } });
    return;
  }
  publish({
    models: { ...state.models, [agentId]: result.data },
    modelStatus: { ...state.modelStatus, [agentId]: "ready" },
  });
}

export function setDraftModel(
  sessionId: string,
  agentId: string,
  modelId: string,
) {
  writeStorage(modelStorageKey(agentId), modelId);
  publish({ draftModel: { ...state.draftModel, [sessionId]: modelId } });
}

export function agentName(catalog: AgentCatalogItem[], id: string): string {
  return catalog.find((item) => item.entry.id === id)?.entry.displayName ?? id;
}

export function availableAgents(catalog: AgentCatalogItem[]): AgentCatalogItem[] {
  return catalog.filter((item) => item.availability.available);
}

/** The agent preselected for new conversations: the last pick if still usable. */
export function preferredAgent(catalog: AgentCatalogItem[]): string | null {
  const remembered = readStorage(LAST_AGENT_KEY);
  const available = availableAgents(catalog);
  if (remembered && available.some((item) => item.entry.id === remembered)) {
    return remembered;
  }
  return available[0]?.entry.id ?? null;
}

export async function loadCatalog(refresh = false): Promise<void> {
  publish({ catalogStatus: "loading" });
  const result = refresh
    ? await commands.listenAgentRefreshCatalog()
    : await commands.listenAgentListCatalog();
  if (result.status === "error") {
    publish({ catalogStatus: "error" });
    return;
  }
  publish({ catalog: result.data, catalogStatus: "ready" });
}

function sortSessions(sessions: AgentSession[]): AgentSession[] {
  return [...sessions].sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    if (a.updatedAt !== b.updatedAt) return b.updatedAt - a.updatedAt;
    if (a.createdAt !== b.createdAt) return b.createdAt - a.createdAt;
    return a.id.localeCompare(b.id);
  });
}

export async function loadSessions(): Promise<void> {
  if (state.sessionsStatus !== "ready") publish({ sessionsStatus: "loading" });
  const result = await commands.listenAgentListSessions();
  if (result.status === "error") {
    if (state.sessionsStatus !== "ready") publish({ sessionsStatus: "error" });
    return;
  }
  publish({ sessions: sortSessions(result.data), sessionsStatus: "ready" });
  if (state.activeSessionId === null) {
    const remembered = readStorage(LAST_SESSION_KEY);
    if (remembered && state.sessions.some((s) => s.id === remembered)) {
      void openSession(remembered);
    }
  }
}

/** Messages of a conversation sorted by their persisted sequence. */
function sortedMessages(rows: StoredAgentMessage[]): StoredAgentMessage[] {
  return [...rows].sort((a, b) => a.seq - b.seq);
}

export async function openSession(sessionId: string): Promise<void> {
  writeStorage(LAST_SESSION_KEY, sessionId);
  const existing = state.messages[sessionId];
  const activeTurn = state.running[sessionId] === true;
  const session = state.sessions.find((s) => s.id === sessionId);
  publish({
    activeSessionId: sessionId,
    messagesStatus: existing ? "ready" : "loading",
  });
  if (session?.unread) {
    publish({
      sessions: state.sessions.map((s) =>
        s.id === sessionId ? { ...s, unread: false } : s,
      ),
    });
    void commands.listenAgentSetSessionUnread(sessionId, false);
  }
  if (existing && activeTurn) {
    // Keep the live transcript: a running turn's blocks live in memory until
    // its assistant row is finalized in storage.
    publish({ messagesStatus: "ready" });
    return;
  }
  const result = await commands.listenAgentSessionMessages(sessionId);
  if (state.activeSessionId !== sessionId) return;
  if (result.status === "error") {
    publish({ messagesStatus: "error" });
    return;
  }
  publish({
    messages: { ...state.messages, [sessionId]: sortedMessages(result.data) },
    messagesStatus: "ready",
  });
}

export async function createSession(
  cwd: string,
  agent: string,
): Promise<AgentSession | null> {
  const result = await commands.listenAgentCreateSession(cwd, agent);
  if (result.status === "error") return null;
  const session = result.data;
  writeStorage(LAST_AGENT_KEY, agent);
  writeStorage(LAST_SESSION_KEY, session.id);
  publish({
    sessions: sortSessions([...state.sessions, session]),
    messages: { ...state.messages, [session.id]: [] },
    messagesStatus: "ready",
    activeSessionId: session.id,
  });
  return session;
}

export async function renameSession(
  sessionId: string,
  title: string,
): Promise<boolean> {
  const result = await commands.listenAgentRenameSession(sessionId, title);
  if (result.status === "error") return false;
  const trimmed = title.trim();
  publish({
    sessions: state.sessions.map((s) =>
      s.id === sessionId ? { ...s, title: trimmed } : s,
    ),
  });
  return true;
}

export async function setSessionPinned(
  sessionId: string,
  pinned: boolean,
): Promise<boolean> {
  const result = await commands.listenAgentSetSessionPinned(sessionId, pinned);
  if (result.status === "error") return false;
  publish({
    sessions: sortSessions(
      state.sessions.map((s) => (s.id === sessionId ? { ...s, pinned } : s)),
    ),
  });
  return true;
}

export async function deleteSession(sessionId: string): Promise<boolean> {
  const result = await commands.listenAgentDeleteSession(sessionId);
  if (result.status === "error") return false;
  const messages = { ...state.messages };
  delete messages[sessionId];
  const running = { ...state.running };
  delete running[sessionId];
  const draftAgent = { ...state.draftAgent };
  delete draftAgent[sessionId];
  const draftModel = { ...state.draftModel };
  delete draftModel[sessionId];
  const draftPermission = { ...state.draftPermission };
  delete draftPermission[sessionId];
  const draftAttachments = { ...state.draftAttachments };
  delete draftAttachments[sessionId];
  removeStorage(permissionStorageKey(sessionId));
  const answering: Record<string, boolean> = {};
  for (const [key, value] of Object.entries(state.answering)) {
    if (!key.startsWith(`${sessionId}:`)) answering[key] = value;
  }
  const activeCleared = state.activeSessionId === sessionId;
  publish({
    sessions: state.sessions.filter((s) => s.id !== sessionId),
    messages,
    running,
    draftAgent,
    draftModel,
    draftPermission,
    draftAttachments,
    answering,
    activeSessionId: activeCleared ? null : state.activeSessionId,
    messagesStatus: activeCleared ? "idle" : state.messagesStatus,
  });
  return true;
}

/** Stages the agent picked in the composer; it takes effect on the next send. */
export function setDraftAgent(sessionId: string, agentId: string) {
  writeStorage(LAST_AGENT_KEY, agentId);
  const draftModel = { ...state.draftModel };
  delete draftModel[sessionId];
  publish({
    draftAgent: { ...state.draftAgent, [sessionId]: agentId },
    draftModel,
  });
  void loadModels(agentId);
}

function mergeRow(
  existing: StoredAgentMessage,
  incoming: StoredAgentMessage,
): StoredAgentMessage {
  return {
    ...existing,
    ...incoming,
    blocks: existing.blocks.length > 0 ? existing.blocks : incoming.blocks,
    status: existing.status === "streaming" ? incoming.status : existing.status,
  };
}

function applySendOutcome(sessionId: string, outcome: SendOutcome) {
  const rows = state.messages[sessionId];
  if (!rows) return;
  const next = [...rows];
  const upsert = (message: StoredAgentMessage) => {
    const byId = next.findIndex((row) => row.id === message.id);
    if (byId >= 0) {
      next[byId] = mergeRow(next[byId], message);
      return;
    }
    if (message.role === "assistant" && message.turnId) {
      const byTurn = next.findIndex(
        (row) => row.role === "assistant" && row.turnId === message.turnId,
      );
      if (byTurn >= 0) {
        next[byTurn] = mergeRow(next[byTurn], message);
        return;
      }
    }
    next.push(message);
  };
  if (outcome.switchMessage) upsert(outcome.switchMessage);
  upsert(outcome.userMessage);
  upsert({
    id: outcome.assistantMessageId,
    sessionId,
    seq: outcome.assistantMessageSeq,
    turnId: outcome.turnId,
    agent: outcome.agent,
    role: "assistant",
    blocks: [],
    status: "streaming",
    createdAt: outcome.userMessage.createdAt,
  });
  publish({ messages: { ...state.messages, [sessionId]: sortedMessages(next) } });
}

export async function sendMessage(
  sessionId: string,
  prompt: string,
): Promise<boolean> {
  const session = state.sessions.find((s) => s.id === sessionId);
  const staged = state.draftAgent[sessionId];
  const agent = staged ?? session?.lastAgent ?? null;
  const model = pickModelForAgent(
    state.models,
    state.draftModel,
    sessionId,
    agent ?? "",
  );
  const permissionMode = pickPermissionForAgent(
    state.catalog,
    state.draftPermission,
    sessionId,
    agent ?? "",
  );
  const attachments = state.draftAttachments[sessionId] ?? [];
  const result = await commands.listenAgentSendMessage(
    sessionId,
    prompt,
    agent,
    model === "" ? null : model,
    permissionMode,
    attachments.map((attachment) => attachment.fileName),
  );
  if (result.status === "error") return false;
  const outcome = result.data;
  if (attachments.length > 0) {
    const draftAttachments = { ...state.draftAttachments };
    delete draftAttachments[sessionId];
    publish({ draftAttachments });
  }
  if (staged !== undefined) {
    const draftAgent = { ...state.draftAgent };
    delete draftAgent[sessionId];
    publish({ draftAgent });
  }
  if (model !== "") writeStorage(modelStorageKey(outcome.agent), model);
  writeStorage(LAST_AGENT_KEY, outcome.agent);
  publish({
    sessions: sortSessions(
      state.sessions.map((s) =>
        s.id === sessionId
          ? { ...s, lastAgent: outcome.agent, updatedAt: Date.now() }
          : s,
      ),
    ),
  });
  applySendOutcome(sessionId, outcome);
  // Events for a fast turn can land before the invoke resolves; never
  // re-arm the running flag for a turn that already ended.
  const assistant = state.messages[sessionId]?.find(
    (message) => message.id === outcome.assistantMessageId,
  );
  const stillStreaming = assistant === undefined || assistant.status === "streaming";
  publish({ running: { ...state.running, [sessionId]: stillStreaming } });
  // Pick up the derived title and the persisted ordering.
  void loadSessions();
  return true;
}

export async function stopTurn(sessionId: string): Promise<boolean> {
  const result = await commands.listenAgentStopTurn(sessionId);
  return result.status === "ok";
}

export async function answerPermission(
  sessionId: string,
  permissionId: string,
  optionId: string,
): Promise<boolean> {
  const key = `${sessionId}:${permissionId}`;
  publish({ answering: { ...state.answering, [key]: true } });
  const result = await commands.listenAgentAnswerPermission(
    sessionId,
    permissionId,
    optionId,
  );
  if (result.status === "error") {
    const answering = { ...state.answering };
    delete answering[key];
    publish({ answering });
    return false;
  }
  return true;
}

// --- Event folding -------------------------------------------------------

/** Turn keys whose open text block accepts deltas; cleared on block changes. */
const openText = new Set<string>();

function turnKey(sessionId: string, turnId: string | null): string {
  return `${sessionId}:${turnId ?? ""}`;
}

function assistantRowIndex(
  rows: StoredAgentMessage[],
  turnId: string | null,
): number {
  if (!turnId) return -1;
  return rows.findIndex(
    (row) => row.role === "assistant" && row.turnId === turnId,
  );
}

function updateTurnMessage(
  sessionId: string,
  turnId: string | null,
  update: (message: StoredAgentMessage) => StoredAgentMessage,
) {
  const rows = state.messages[sessionId];
  if (!rows) return;
  const index = assistantRowIndex(rows, turnId);
  if (index < 0) return;
  const next = [...rows];
  next[index] = update(rows[index]);
  publish({ messages: { ...state.messages, [sessionId]: next } });
}

function ensureAssistantRow(
  sessionId: string,
  turnId: string | null,
  messageId: number,
  messageSeq: number,
) {
  const rows = state.messages[sessionId];
  if (!rows) return;
  const index = rows.findIndex(
    (row) =>
      row.id === messageId ||
      (row.role === "assistant" && row.turnId === turnId),
  );
  if (index >= 0) {
    const existing = rows[index];
    if (existing.id === messageId) return;
    const next = [...rows];
    next[index] = { ...existing, id: messageId, seq: messageSeq, turnId };
    publish({
      messages: { ...state.messages, [sessionId]: sortedMessages(next) },
    });
    return;
  }
  const session = state.sessions.find((s) => s.id === sessionId);
  const agent = state.draftAgent[sessionId] ?? session?.lastAgent ?? "";
  const row: StoredAgentMessage = {
    id: messageId,
    sessionId,
    seq: messageSeq,
    turnId,
    agent,
    role: "assistant",
    blocks: [],
    status: "streaming",
    createdAt: Date.now(),
  };
  publish({
    messages: {
      ...state.messages,
      [sessionId]: sortedMessages([...rows, row]),
    },
  });
}

function finishTurn(sessionId: string, turnId: string | null) {
  openText.delete(turnKey(sessionId, turnId));
  const answering = { ...state.answering };
  for (const key of Object.keys(answering)) {
    if (key.startsWith(`${sessionId}:`)) delete answering[key];
  }
  const running = { ...state.running, [sessionId]: false };
  const onScreen = attachedCount > 0 && state.activeSessionId === sessionId;
  const session = state.sessions.find((s) => s.id === sessionId);
  let sessions = state.sessions;
  if (session) {
    sessions = sortSessions(
      state.sessions.map((s) =>
        s.id === sessionId
          ? {
              ...s,
              updatedAt: Date.now(),
              unread: onScreen ? s.unread : true,
            }
          : s,
      ),
    );
    if (!onScreen) {
      void commands.listenAgentSetSessionUnread(sessionId, true);
    }
  }
  publish({ running, answering, sessions });
}

function handleAgentChatEvent(payload: ListenAgentChatEvent) {
  const { sessionId, turnId, event } = payload;
  switch (event.type) {
    case "turnStarted": {
      publish({ running: { ...state.running, [sessionId]: true } });
      ensureAssistantRow(
        sessionId,
        turnId,
        event.messageId,
        event.messageSeq,
      );
      return;
    }
    case "textDelta": {
      const key = turnKey(sessionId, turnId);
      updateTurnMessage(sessionId, turnId, (message) => {
        const blocks = [...message.blocks];
        const last = blocks[blocks.length - 1];
        if (last?.type === "text" && openText.has(key)) {
          blocks[blocks.length - 1] = {
            type: "text",
            text: last.text + event.text,
          };
        } else {
          blocks.push({ type: "text", text: event.text });
          openText.add(key);
        }
        return { ...message, blocks };
      });
      return;
    }
    case "messageCompleted": {
      openText.delete(turnKey(sessionId, turnId));
      return;
    }
    case "toolCallStarted": {
      openText.delete(turnKey(sessionId, turnId));
      updateTurnMessage(sessionId, turnId, (message) => ({
        ...message,
        blocks: [
          ...message.blocks,
          {
            type: "toolCall",
            id: event.id,
            name: event.name,
            input: event.input,
            output: null,
            isError: false,
            completed: false,
          },
        ],
      }));
      return;
    }
    case "toolCallCompleted": {
      updateTurnMessage(sessionId, turnId, (message) => ({
        ...message,
        blocks: message.blocks.map((block) =>
          block.type === "toolCall" && block.id === event.id
            ? {
                ...block,
                output: event.output,
                isError: event.isError,
                completed: true,
              }
            : block,
        ),
      }));
      return;
    }
    case "permissionRequested": {
      openText.delete(turnKey(sessionId, turnId));
      updateTurnMessage(sessionId, turnId, (message) => ({
        ...message,
        blocks: [
          ...message.blocks,
          {
            type: "permission",
            id: event.id,
            title: event.title,
            detail: event.detail,
            options: event.options,
            resolution: null,
          },
        ],
      }));
      return;
    }
    case "permissionResolved": {
      const answeringKey = `${sessionId}:${event.id}`;
      if (state.answering[answeringKey]) {
        const answering = { ...state.answering };
        delete answering[answeringKey];
        publish({ answering });
      }
      updateTurnMessage(sessionId, turnId, (message) => ({
        ...message,
        blocks: message.blocks.map((block) =>
          block.type === "permission" && block.id === event.id
            ? { ...block, resolution: event.optionId }
            : block,
        ),
      }));
      return;
    }
    case "notice": {
      openText.delete(turnKey(sessionId, turnId));
      updateTurnMessage(sessionId, turnId, (message) => ({
        ...message,
        blocks: [...message.blocks, { type: "notice", code: event.code }],
      }));
      return;
    }
    case "turnCompleted": {
      updateTurnMessage(sessionId, turnId, (message) =>
        message.status === "streaming"
          ? { ...message, status: "complete" }
          : message,
      );
      finishTurn(sessionId, turnId);
      return;
    }
    case "turnFailed": {
      openText.delete(turnKey(sessionId, turnId));
      updateTurnMessage(sessionId, turnId, (message) => ({
        ...message,
        blocks: [...message.blocks, { type: "error", code: event.code }],
        status: "failed",
      }));
      finishTurn(sessionId, turnId);
      return;
    }
    case "turnStopped": {
      updateTurnMessage(sessionId, turnId, (message) =>
        message.status === "streaming"
          ? { ...message, status: "stopped" }
          : message,
      );
      finishTurn(sessionId, turnId);
      return;
    }
    case "processExited":
    case "sessionNativeId":
      return;
  }
}

/** Keeps the event subscription alive for the app lifetime and tracks pages. */
export function attachAgentChat(): () => void {
  attachedCount += 1;
  if (!eventsStarted) {
    eventsStarted = true;
    void events.listenAgentChatEvent.listen((event) =>
      handleAgentChatEvent(event.payload),
    );
  }
  if (state.catalogStatus === "idle" || state.catalogStatus === "error") {
    void loadCatalog();
  }
  if (state.sessionsStatus === "idle" || state.sessionsStatus === "error") {
    void loadSessions();
  }
  return () => {
    attachedCount = Math.max(0, attachedCount - 1);
  };
}
