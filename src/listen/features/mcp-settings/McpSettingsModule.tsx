// MCP settings module (FR-16): the one-click connect button's ONLY job is to
// merge the kiword-listen entry into Claude Desktop's config file; kiword
// never launches the MCP server itself (design §6.3). The backend write is
// idempotent, so clicking repeatedly is always safe.
//
// The restart button is an optional fallback: Claude Desktop only reads its
// config at launch, so after connecting we offer to force-close and relaunch
// it. Force-killing interrupts running conversations, so it always goes
// through an explicit confirmation dialog and can be cancelled.

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, PlugZap, RefreshCw } from "lucide-react";
import { commands } from "@/bindings";
import type {
  ClaudeConnectError,
  ClaudeConnectResult,
  ClaudeRestartError,
} from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";

// Map each failure kind to its localized recovery guidance so the user gets
// an actionable message instead of a raw backend dump.
function useConnectErrorMessage() {
  const { t } = useTranslation();
  return (err: ClaudeConnectError): string => {
    switch (err.kind) {
      case "missingServerExecutable":
        return t("listen.mcp.errorMissingServerExecutable", {
          exePath: err.detail.exe_path,
        });
      case "invalidConfig":
        return t("listen.mcp.errorInvalidConfig", {
          configPath: err.detail.config_path,
          message: err.detail.message,
        });
      case "configWriteFailed":
        return t("listen.mcp.errorConfigWriteFailed", {
          configPath: err.detail.config_path,
          message: err.detail.message,
        });
      case "unexpected":
        return t("listen.mcp.errorUnexpected", { message: err.detail.message });
    }
  };
}

// Map restart failure kinds to localized guidance (manual steps as fallback).
function useRestartErrorMessage() {
  const { t } = useTranslation();
  return (err: ClaudeRestartError): string => {
    switch (err.kind) {
      case "killFailed":
        return t("listen.mcp.errorRestartKill", { message: err.detail.message });
      case "launchFailed":
        return t("listen.mcp.errorRestartLaunch", {
          message: err.detail.message,
        });
      case "unsupported":
        return t("listen.mcp.errorRestartUnsupported");
    }
  };
}

// Outcome tones for the inline restart feedback line.
type RestartTone = "success" | "info" | "error";

export function McpSettingsModule() {
  const { t } = useTranslation();
  const formatError = useConnectErrorMessage();
  const formatRestartError = useRestartErrorMessage();
  const [pending, setPending] = useState(false);
  const [result, setResult] = useState<ClaudeConnectResult | null>(null);
  const [error, setError] = useState<ClaudeConnectError | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [restarting, setRestarting] = useState(false);
  const [restartMessage, setRestartMessage] = useState<{
    tone: RestartTone;
    message: string;
  } | null>(null);

  const connect = async () => {
    setPending(true);
    setError(null);
    setRestartMessage(null);
    const res = await commands.connectListenClaudeDesktop();
    setPending(false);
    if (res.status === "error") {
      setError(res.error);
      return;
    }
    setResult(res.data);
  };

  // Called after the user explicitly confirms the force-close in the dialog.
  const restart = async () => {
    setConfirming(false);
    setRestarting(true);
    const res = await commands.restartListenClaudeDesktop();
    setRestarting(false);
    if (res.status === "error") {
      setRestartMessage({
        tone: "error",
        message: formatRestartError(res.error),
      });
      return;
    }
    setRestartMessage(
      res.data.launched
        ? { tone: "success", message: t("listen.mcp.restarted") }
        : { tone: "info", message: t("listen.mcp.restartNotRunning") },
    );
  };

  const toneClass =
    restartMessage?.tone === "error"
      ? "text-kw-error"
      : restartMessage?.tone === "info"
        ? "text-kw-text-secondary"
        : "text-kw-success";

  return (
    <KiwordCard className="mx-6 mt-4 shrink-0 p-4">
      <div
        className="flex items-center gap-4"
        aria-busy={pending || restarting}
        aria-live="polite"
      >
        <div className="min-w-0 flex-1">
          <h3 className="font-kw-display text-sm font-semibold text-kw-text-primary">
            {t("listen.mcp.title")}
          </h3>
          <p className="mt-1 text-xs text-kw-text-secondary">
            {t("listen.mcp.description")}
          </p>
          {error && (
            <p role="alert" className="mt-2 text-xs text-kw-error">
              {formatError(error)}
            </p>
          )}
          {result && !error && (
            <div className="mt-2 text-xs text-kw-success">
              <p>{t("listen.mcp.connected")}</p>
              <p className="mt-1 text-kw-text-secondary">
                {t("listen.mcp.configPath", { path: result.configPath })}
              </p>
              <div className="mt-2">
                <KiwordButton
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    setRestartMessage(null);
                    setConfirming(true);
                  }}
                  disabled={restarting}
                >
                  <RefreshCw
                    className={`h-4 w-4${restarting ? " animate-spin" : ""}`}
                    aria-hidden="true"
                  />
                  {restarting
                    ? t("listen.mcp.restartPending")
                    : t("listen.mcp.restart")}
                </KiwordButton>
              </div>
              {restartMessage && (
                <p
                  role={restartMessage.tone === "error" ? "alert" : "status"}
                  className={`mt-2 ${toneClass}`}
                >
                  {restartMessage.message}
                </p>
              )}
            </div>
          )}
        </div>
        <KiwordButton
          className="shrink-0"
          onClick={() => void connect()}
          disabled={pending}
        >
          {result ? (
            <Check className="h-4 w-4" aria-hidden="true" />
          ) : (
            <PlugZap className="h-4 w-4" aria-hidden="true" />
          )}
          {t("listen.mcp.action")}
        </KiwordButton>
      </div>

      {/* Force-close confirmation: interrupting conversations must be an
          explicit user decision, never a side effect of clicking restart. */}
      <Modal
        isOpen={confirming}
        onClose={() => setConfirming(false)}
        className="w-96 max-w-[90vw] p-5"
      >
        <h4 className="font-kw-display pr-6 text-sm font-semibold text-kw-text-primary">
          {t("listen.mcp.restart")}
        </h4>
        <p className="mt-2 text-xs text-kw-text-secondary">
          {t("listen.mcp.restartWarning")}
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <KiwordButton
            size="sm"
            variant="outline"
            onClick={() => setConfirming(false)}
          >
            {t("listen.mcp.cancel")}
          </KiwordButton>
          <KiwordButton size="sm" onClick={() => void restart()}>
            {t("listen.mcp.restartConfirm")}
          </KiwordButton>
        </div>
      </Modal>
    </KiwordCard>
  );
}
