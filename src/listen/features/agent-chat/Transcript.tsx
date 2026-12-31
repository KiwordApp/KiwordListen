// Transcript rendering (openspec: add-listen-agent-chat, tasks 8.1 / 8.2).
//
// Renders persisted message rows and their typed blocks: user prompts, streamed
// assistant markdown with a caret while streaming, collapsible tool calls,
// answerable permission cards, switch boundaries, notices, and localized
// error rows. The transcript sticks to the bottom while new output arrives and
// stops following once the user scrolls up.

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import ReactMarkdown, { type Components } from "react-markdown";
import {
  AlertCircle,
  ArrowRightLeft,
  ChevronDown,
  ChevronRight,
  Info,
  Loader2,
  Paperclip,
  ShieldAlert,
  Square,
  Wrench,
} from "lucide-react";
import type {
  AgentCatalogItem,
  MessageBlock,
  PermissionOption,
  StoredAgentMessage,
} from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { cn } from "@listen/ui/utils/cn";
import { agentName, answerPermission } from "./agentChatStore";

/** Shared deny option id every adapter accepts (event::PERMISSION_DENY_OPTION). */
const DENY_OPTION = "deny";

const markdownComponents: Components = {
  p: ({ children }) => <p className="whitespace-pre-wrap">{children}</p>,
  a: ({ href, children }) => (
    <a
      href={href}
      target="_blank"
      rel="noreferrer"
      className="text-kw-primary-600 underline"
    >
      {children}
    </a>
  ),
  ul: ({ children }) => <ul className="list-disc space-y-1 pl-5">{children}</ul>,
  ol: ({ children }) => (
    <ol className="list-decimal space-y-1 pl-5">{children}</ol>
  ),
  li: ({ children }) => <li className="leading-relaxed">{children}</li>,
  h1: ({ children }) => (
    <h1 className="text-base font-semibold">{children}</h1>
  ),
  h2: ({ children }) => (
    <h2 className="text-base font-semibold">{children}</h2>
  ),
  h3: ({ children }) => (
    <h3 className="text-sm font-semibold">{children}</h3>
  ),
  blockquote: ({ children }) => (
    <blockquote className="border-l-2 border-kw-border pl-3 text-kw-text-secondary">
      {children}
    </blockquote>
  ),
  pre: ({ children }) => (
    <pre className="overflow-x-auto rounded-kw-md border border-kw-border bg-kw-bg-page p-3 font-mono text-xs">
      {children}
    </pre>
  ),
  code: ({ className, children }) =>
    className?.includes("language-") ? (
      <code className="font-mono text-xs">{children}</code>
    ) : (
      <code className="rounded-kw-sm bg-kw-bg-page px-1 py-0.5 font-mono text-[0.85em]">
        {children}
      </code>
    ),
};

const KNOWN_ERROR_CODES = new Set([
  "agentUnavailable",
  "spawnFailed",
  "protocolError",
  "processExited",
  "turnFailed",
  "authFailed",
  "rateLimited",
]);

const KNOWN_NOTICE_CODES = new Set(["conservativePermissions"]);

/** Maps common protocol option ids to localized labels; others keep the
 *  agent-provided label. */
function permissionOptionKey(id: string): string | null {
  switch (id) {
    case "accept":
    case "allow_once":
    case "allow-once":
      return "listen.agentChat.permissionOptions.allowOnce";
    case "acceptForSession":
    case "allow_always":
    case "allow-always":
      return "listen.agentChat.permissionOptions.allowSession";
    case "decline":
    case "deny":
    case "reject_once":
    case "reject-once":
      return "listen.agentChat.permissionOptions.deny";
    case "reject_always":
    case "reject-always":
      return "listen.agentChat.permissionOptions.denyAlways";
    case "cancel":
      return "listen.agentChat.permissionOptions.cancel";
    default:
      return null;
  }
}

function isDenyOption(id: string): boolean {
  return (
    id === DENY_OPTION ||
    id === "decline" ||
    id === "cancel" ||
    id.startsWith("reject")
  );
}

function MarkdownText({
  text,
  streaming,
}: {
  text: string;
  streaming: boolean;
}) {
  // The caret rides at the end of the streamed text so it sits inline with
  // the last paragraph as deltas arrive.
  const content = streaming ? `${text}▍` : text;
  return (
    <div className="space-y-2 text-sm leading-relaxed text-kw-text-primary [&>*:first-child]:mt-0 [&>*:last-child]:mb-0">
      <ReactMarkdown components={markdownComponents}>
        {content}
      </ReactMarkdown>
    </div>
  );
}

function ToolCallCard({
  block,
}: {
  block: Extract<MessageBlock, { type: "toolCall" }>;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const status = block.completed
    ? block.isError
      ? t("listen.agentChat.transcript.toolFailed")
      : t("listen.agentChat.transcript.toolDone")
    : t("listen.agentChat.transcript.toolRunning");

  return (
    <KiwordCard
      className={cn("overflow-hidden", block.isError && "border-kw-error/50")}
    >
      <KiwordButton
        type="button"
        variant="ghost"
        size="sm"
        onClick={() => setOpen((prev) => !prev)}
        aria-expanded={open}
        className="w-full justify-start gap-2 rounded-kw-xl px-3 py-2 text-kw-text-secondary hover:bg-kw-bg-hover"
      >
        {open ? (
          <ChevronDown className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
        ) : (
          <ChevronRight className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
        )}
        <Wrench className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
        <span className="truncate font-mono text-xs text-kw-text-primary">
          {block.name}
        </span>
        <span
          className={cn(
            "ms-auto inline-flex shrink-0 items-center gap-1 text-xs",
            block.isError
              ? "text-kw-error"
              : block.completed
                ? "text-kw-success"
                : "text-kw-text-secondary",
          )}
        >
          {!block.completed && (
            <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />
          )}
          {status}
        </span>
      </KiwordButton>
      {open && (
        <div className="space-y-2 border-t border-kw-border-subtle px-3 py-2">
          <div>
            <div className="text-[11px] font-semibold uppercase tracking-wide text-kw-text-muted">
              {t("listen.agentChat.transcript.toolInput")}
            </div>
            <pre className="mt-1 max-h-64 overflow-auto whitespace-pre-wrap break-all rounded-kw-md bg-kw-bg-page p-2 font-mono text-xs text-kw-text-primary">
              {block.input}
            </pre>
          </div>
          {block.output !== null && (
            <div>
              <div className="text-[11px] font-semibold uppercase tracking-wide text-kw-text-muted">
                {t("listen.agentChat.transcript.toolOutput")}
              </div>
              <pre
                className={cn(
                  "mt-1 max-h-64 overflow-auto whitespace-pre-wrap break-all rounded-kw-md bg-kw-bg-page p-2 font-mono text-xs",
                  block.isError ? "text-kw-error" : "text-kw-text-primary",
                )}
              >
                {block.output}
              </pre>
            </div>
          )}
        </div>
      )}
    </KiwordCard>
  );
}

function PermissionCard({
  sessionId,
  block,
  active,
  answering,
}: {
  sessionId: string;
  block: Extract<MessageBlock, { type: "permission" }>;
  /** The owning turn is still running, so the request can still be answered. */
  active: boolean;
  answering: Record<string, boolean>;
}) {
  const { t } = useTranslation();
  const [failed, setFailed] = useState(false);
  const busy = answering[`${sessionId}:${block.id}`] === true;

  const labelFor = (option: PermissionOption) => {
    const key = permissionOptionKey(option.id);
    return key ? t(key) : option.label;
  };
  const resolvedOption = block.options.find(
    (option) => option.id === block.resolution,
  );
  const resolvedLabel =
    block.resolution === null
      ? null
      : resolvedOption
        ? labelFor(resolvedOption)
        : (() => {
            const key = permissionOptionKey(block.resolution);
            return key ? t(key) : block.resolution;
          })();

  const handleAnswer = async (optionId: string) => {
    setFailed(false);
    const ok = await answerPermission(sessionId, block.id, optionId);
    if (!ok) setFailed(true);
  };

  return (
    <KiwordCard
      className={cn(
        "p-3",
        block.resolution === null && active && "border-kw-primary-500/40",
      )}
    >
      <div className="flex items-start gap-2">
        <ShieldAlert
          className="mt-0.5 h-4 w-4 shrink-0 text-kw-primary-600"
          aria-hidden="true"
        />
        <div className="min-w-0 flex-1 space-y-2">
          <div className="text-sm font-semibold text-kw-text-primary">
            {block.title}
          </div>
          {block.detail && (
            <pre className="max-h-48 overflow-auto whitespace-pre-wrap break-all rounded-kw-md bg-kw-bg-page p-2 font-mono text-xs text-kw-text-secondary">
              {block.detail}
            </pre>
          )}
          {block.resolution !== null ? (
            <div className="flex items-center gap-2 text-xs text-kw-text-secondary">
              <span>{t("listen.agentChat.transcript.permissionAnswered")}</span>
              <span className="font-semibold text-kw-text-primary">
                {resolvedLabel}
              </span>
            </div>
          ) : active ? (
            <>
              <div className="text-xs text-kw-text-secondary">
                {busy
                  ? t("listen.agentChat.transcript.permissionWaiting")
                  : t("listen.agentChat.transcript.permissionPending")}
              </div>
              <div className="flex flex-wrap gap-2">
                {block.options.map((option) => (
                  <KiwordButton
                    key={option.id}
                    type="button"
                    size="sm"
                    variant={isDenyOption(option.id) ? "outline" : "default"}
                    disabled={busy}
                    onClick={() => void handleAnswer(option.id)}
                  >
                    {labelFor(option)}
                  </KiwordButton>
                ))}
              </div>
              {failed && (
                <p role="alert" className="text-xs text-kw-error">
                  {t("listen.agentChat.composer.answerFailed")}
                </p>
              )}
            </>
          ) : (
            <div className="text-xs text-kw-text-muted">
              {t("listen.agentChat.transcript.permissionUnresolved")}
            </div>
          )}
        </div>
      </div>
    </KiwordCard>
  );
}

function NoticeRow({ code }: { code: string }) {
  const { t } = useTranslation();
  if (!KNOWN_NOTICE_CODES.has(code)) return null;
  return (
    <div className="flex items-start gap-2 rounded-kw-lg border border-kw-border-subtle bg-kw-bg-card px-3 py-2 text-xs text-kw-text-secondary">
      <Info className="mt-0.5 h-3.5 w-3.5 shrink-0" aria-hidden="true" />
      <span>{t("listen.agentChat.notice.conservativePermissions")}</span>
    </div>
  );
}

function ErrorRow({ code }: { code: string }) {
  const { t } = useTranslation();
  const key = KNOWN_ERROR_CODES.has(code)
    ? `listen.agentChat.errors.${code}`
    : "listen.agentChat.errors.generic";
  return (
    <div
      role="alert"
      className="flex items-start gap-2 rounded-kw-lg border border-kw-error/40 bg-kw-error/5 px-3 py-2 text-sm text-kw-error"
    >
      <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
      <span>{t(key)}</span>
    </div>
  );
}

function SwitchBoundary({
  block,
  catalog,
}: {
  block: Extract<MessageBlock, { type: "switch" }>;
  catalog: AgentCatalogItem[];
}) {
  const { t } = useTranslation();
  const to = agentName(catalog, block.toAgent);
  const head = block.fromAgent
    ? t("listen.agentChat.transcript.switchBoundary", {
        from: agentName(catalog, block.fromAgent),
        to,
      })
    : t("listen.agentChat.transcript.switchTo", { to });
  const tail = block.resumed
    ? t("listen.agentChat.transcript.switchResumed")
    : block.handoff
      ? t("listen.agentChat.transcript.switchHandoff")
      : t("listen.agentChat.transcript.switchFresh");
  const label = `${head} · ${tail}`;
  return (
    <div className="flex items-center gap-3 py-1" role="separator">
      <span className="h-px flex-1 bg-kw-border-subtle" />
      <span className="inline-flex items-center gap-1.5 text-xs text-kw-text-muted">
        <ArrowRightLeft className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
        {label}
      </span>
      <span className="h-px flex-1 bg-kw-border-subtle" />
    </div>
  );
}

function MessageRow({
  sessionId,
  message,
  catalog,
  answering,
}: {
  sessionId: string;
  message: StoredAgentMessage;
  catalog: AgentCatalogItem[];
  answering: Record<string, boolean>;
}) {
  const { t } = useTranslation();
  const streaming = message.status === "streaming";

  if (message.blocks.length === 1 && message.blocks[0].type === "switch") {
    return <SwitchBoundary block={message.blocks[0]} catalog={catalog} />;
  }

  if (message.role === "user") {
    const text = message.blocks
      .flatMap((block) => (block.type === "text" ? [block.text] : []))
      .join("\n\n");
    const attachments = message.blocks.flatMap((block) =>
      block.type === "attachment" ? [block] : [],
    );
    return (
      <div className="flex flex-col items-end gap-1.5">
        {text !== "" && (
          <div className="max-w-[85%] whitespace-pre-wrap break-words rounded-kw-2xl rounded-br-kw-md bg-kw-primary-500 px-4 py-2.5 text-sm text-kw-white">
            {text}
          </div>
        )}
        {attachments.length > 0 && (
          <div className="flex max-w-[85%] flex-wrap justify-end gap-1.5">
            {attachments.map((block, index) => (
              <span
                key={`${block.path}-${index}`}
                title={block.path}
                className="inline-flex max-w-[16rem] items-center gap-1 rounded-kw-lg border border-kw-border bg-kw-bg-card px-2 py-1 text-xs text-kw-text-secondary"
              >
                <Paperclip className="h-3 w-3 shrink-0" aria-hidden="true" />
                <span className="truncate">{block.name}</span>
              </span>
            ))}
          </div>
        )}
      </div>
    );
  }

  const lastBlock = message.blocks[message.blocks.length - 1];
  const showStreamingRow =
    streaming && (lastBlock === undefined || lastBlock.type !== "text");
  const hasErrorBlock = message.blocks.some((block) => block.type === "error");

  return (
    <div className="w-full space-y-3">
      {message.blocks.map((block, index) => {
        switch (block.type) {
          case "text":
            return (
              <MarkdownText
                key={`text-${index}`}
                text={block.text}
                streaming={streaming && index === message.blocks.length - 1}
              />
            );
          case "toolCall":
            return <ToolCallCard key={`tool-${block.id}-${index}`} block={block} />;
          case "permission":
            return (
              <PermissionCard
                key={`permission-${block.id}-${index}`}
                sessionId={sessionId}
                block={block}
                active={streaming}
                answering={answering}
              />
            );
          case "notice":
            return <NoticeRow key={`notice-${index}`} code={block.code} />;
          case "error":
            return <ErrorRow key={`error-${index}`} code={block.code} />;
          case "switch":
            return (
              <SwitchBoundary
                key={`switch-${index}`}
                block={block}
                catalog={catalog}
              />
            );
          case "attachment":
            return null;
        }
      })}
      {showStreamingRow && (
        <div className="flex items-center gap-2 text-xs text-kw-text-secondary">
          <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
          <span>{t("listen.agentChat.transcript.streaming")}</span>
        </div>
      )}
      {message.status === "stopped" && (
        <div className="flex items-center gap-1.5 text-xs text-kw-text-muted">
          <Square className="h-3 w-3" aria-hidden="true" />
          <span>{t("listen.agentChat.transcript.stopped")}</span>
        </div>
      )}
      {message.status === "failed" && !hasErrorBlock && (
        <ErrorRow code="" />
      )}
    </div>
  );
}

interface TranscriptProps {
  sessionId: string;
  messages: StoredAgentMessage[];
  catalog: AgentCatalogItem[];
  answering: Record<string, boolean>;
  loading: boolean;
  error: boolean;
  onRetry: () => void;
}

export function Transcript({
  sessionId,
  messages,
  catalog,
  answering,
  loading,
  error,
  onRetry,
}: TranscriptProps) {
  const { t } = useTranslation();
  const containerRef = useRef<HTMLDivElement>(null);
  const stickRef = useRef(true);

  useEffect(() => {
    stickRef.current = true;
  }, [sessionId]);

  useEffect(() => {
    const element = containerRef.current;
    if (element && stickRef.current) {
      element.scrollTop = element.scrollHeight;
    }
  }, [messages, sessionId]);

  const handleScroll = () => {
    const element = containerRef.current;
    if (!element) return;
    stickRef.current =
      element.scrollHeight - element.scrollTop - element.clientHeight < 48;
  };

  if (loading) {
    return (
      <div className="flex flex-1 items-center justify-center text-sm text-kw-text-secondary">
        {t("listen.agentChat.header.loadingMessages")}
      </div>
    );
  }
  if (error) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center">
        <p role="alert" className="text-sm text-kw-error">
          {t("listen.agentChat.header.openError")}
        </p>
        <KiwordButton type="button" variant="outline" size="sm" onClick={onRetry}>
          {t("listen.agentChat.retry")}
        </KiwordButton>
      </div>
    );
  }
  if (messages.length === 0) {
    return (
      <div className="flex flex-1 items-center justify-center px-6 text-sm text-kw-text-secondary">
        {t("listen.agentChat.transcript.empty")}
      </div>
    );
  }
  return (
    <div
      ref={containerRef}
      onScroll={handleScroll}
      className="min-h-0 flex-1 overflow-y-auto px-4 py-6"
    >
      <div className="mx-auto flex max-w-3xl flex-col gap-6">
        {messages.map((message) => (
          <MessageRow
            key={message.id}
            sessionId={sessionId}
            message={message}
            catalog={catalog}
            answering={answering}
          />
        ))}
      </div>
    </div>
  );
}
