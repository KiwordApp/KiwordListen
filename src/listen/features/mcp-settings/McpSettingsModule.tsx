// MCP settings module (FR-16): each supported MCP client gets one row driven
// by the per-client status snapshot. A row's connect button only merges the
// kiword-listen entry into that client's own config; kiword never launches
// the MCP server itself (design §6.3). Backend writes are idempotent, so
// clicking repeatedly is always safe.
//
// The Claude Desktop restart button is an optional fallback: Claude Desktop
// only reads its config at launch, so after connecting we offer to
// force-close and relaunch it. Force-killing interrupts running
// conversations, so it always goes through an explicit confirmation dialog
// and can be cancelled.
//
// The Claude Code row registers through the `claude` CLI. Replacing a
// diverged entry and disconnecting both modify existing CLI config, so both
// require an explicit confirmation. When the CLI is missing, the row shows
// the backend-rendered manual `claude mcp add` command (design D2) so the
// copyable string always matches what the backend itself would run.

import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Check, Copy, PlugZap, RefreshCw, Unplug } from "lucide-react";
import { commands } from "@/bindings";
import type {
  ClaudeCodeError,
  ClaudeConnectError,
  ClaudeConnectResult,
  ClaudeRestartError,
  McpClientStatus,
  McpStatusSnapshot,
} from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { Modal } from "@listen/ui/components/Modal";

// Shared per-client status → i18n key mapping for both client rows.
const STATUS_KEYS: Record<McpClientStatus, string> = {
  "not-installed": "listen.mcp.statusNotInstalled",
  installed: "listen.mcp.statusInstalled",
  diverged: "listen.mcp.statusDiverged",
  unavailable: "listen.mcp.statusUnavailable",
};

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
  // Shared per-client status snapshot both rows render from.
  const [status, setStatus] = useState<McpStatusSnapshot | null>(null);
  // Claude Code row state.
  const [ccBusy, setCcBusy] = useState(false);
  const [ccError, setCcError] = useState<string | null>(null);
  const [ccManual, setCcManual] = useState<string | null>(null);
  const [ccConfirm, setCcConfirm] = useState<"connect" | "disconnect" | null>(
    null,
  );
  const [copied, setCopied] = useState(false);

  const refreshStatus = useCallback(async () => {
    const res = await commands.getMcpStatus();
    if (res.status === "ok") setStatus(res.data);
  }, []);
  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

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
    void refreshStatus();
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

  // Map a ClaudeCodeError to localized guidance. The CLI-unavailable case is
  // not an error line: it switches the row to the manual-guidance view
  // showing the backend-rendered command verbatim (design D2).
  const ccFail = (err: ClaudeCodeError) => {
    setCcManual(null);
    switch (err.kind) {
      case "missingServerExecutable":
        setCcError(
          t("listen.mcp.errorMissingServerExecutable", {
            exePath: err.detail.exe_path,
          }),
        );
        break;
      case "cliUnavailable":
        setCcError(null);
        setCcManual(err.detail.manual_command);
        break;
      case "cliFailed":
        setCcError(
          t("listen.mcp.errorCliFailed", {
            operation: err.detail.operation,
            message: err.detail.message,
          }),
        );
        break;
      case "unexpected":
        setCcError(t("listen.mcp.errorUnexpected", { message: err.detail.message }));
        break;
    }
  };

  const ccConnect = async () => {
    setCcBusy(true);
    setCcError(null);
    setCcManual(null);
    const res = await commands.connectListenClaudeCode();
    setCcBusy(false);
    if (res.status === "error") {
      ccFail(res.error);
      return;
    }
    void refreshStatus();
  };

  const ccDisconnect = async () => {
    setCcConfirm(null);
    setCcBusy(true);
    setCcError(null);
    setCcManual(null);
    const res = await commands.disconnectListenClaudeCode();
    setCcBusy(false);
    if (res.status === "error") {
      ccFail(res.error);
      return;
    }
    void refreshStatus();
  };

  // A diverged entry is only ever replaced after an explicit confirmation.
  const ccConnectClicked = () => {
    if (status?.claudeCode === "diverged") {
      setCcConfirm("connect");
      return;
    }
    void ccConnect();
  };

  const copyManual = async () => {
    if (!ccManual) return;
    await navigator.clipboard.writeText(ccManual);
    setCopied(true);
    window.setTimeout(() => setCopied(false), 2000);
  };

  const ccStatus = status?.claudeCode ?? null;
  const ccRegistered = ccStatus === "installed" || ccStatus === "diverged";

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
          {status && (
            <p className="mt-2 text-xs text-kw-text-secondary">
              {t(STATUS_KEYS[status.claudeDesktop])}
            </p>
          )}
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

      <div className="my-4 border-t border-kw-border" />

      {/* Claude Code row: registers through the claude CLI and shows the
          backend-rendered manual command when the CLI is unavailable. */}
      <div className="flex items-center gap-4" aria-busy={ccBusy}>
        <div className="min-w-0 flex-1">
          <h3 className="font-kw-display text-sm font-semibold text-kw-text-primary">
            {t("listen.mcp.claudeCodeTitle")}
          </h3>
          <p className="mt-1 text-xs text-kw-text-secondary">
            {t("listen.mcp.claudeCodeDescription")}
          </p>
          {ccStatus && (
            <p className="mt-2 text-xs text-kw-text-secondary">
              {t(STATUS_KEYS[ccStatus])}
            </p>
          )}
          {ccError && (
            <p role="alert" className="mt-2 text-xs text-kw-error">
              {ccError}
            </p>
          )}
          {ccManual && (
            <div className="mt-2 text-xs text-kw-text-secondary">
              <p>{t("listen.mcp.manualIntro")}</p>
              <div className="mt-1 flex items-start gap-2">
                <code className="min-w-0 flex-1 break-all rounded-kw-md bg-kw-bg-page px-2 py-1 text-kw-text-primary">
                  {ccManual}
                </code>
                <KiwordButton
                  className="shrink-0"
                  size="sm"
                  variant="outline"
                  onClick={() => void copyManual()}
                >
                  <Copy className="h-4 w-4" aria-hidden="true" />
                  {copied ? t("listen.mcp.copied") : t("listen.mcp.copy")}
                </KiwordButton>
              </div>
            </div>
          )}
        </div>
        <div className="flex shrink-0 gap-2">
          {ccRegistered && (
            <KiwordButton
              variant="outline"
              onClick={() => setCcConfirm("disconnect")}
              disabled={ccBusy}
            >
              <Unplug className="h-4 w-4" aria-hidden="true" />
              {t("listen.mcp.claudeCodeDisconnect")}
            </KiwordButton>
          )}
          {ccStatus !== "installed" && (
            <KiwordButton
              onClick={ccConnectClicked}
              disabled={ccBusy || ccStatus === null}
            >
              <PlugZap className="h-4 w-4" aria-hidden="true" />
              {t("listen.mcp.claudeCodeConnect")}
            </KiwordButton>
          )}
        </div>
      </div>

      {/* Force-close confirmation: interrupting conversations must be an
          explicit user decision, never a side effect of clicking restart. */}
      <Modal
        isOpen={confirming}
        label={t("listen.mcp.restart")}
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

      {/* Claude Code confirmations: replacing a diverged entry and removing
          our registration both destroy existing CLI config, so both are
          explicit user decisions. */}
      <Modal
        isOpen={ccConfirm !== null}
        label={t(
          ccConfirm === "disconnect"
            ? "listen.mcp.claudeCodeDisconnect"
            : "listen.mcp.claudeCodeReconnect",
        )}
        onClose={() => setCcConfirm(null)}
        className="w-96 max-w-[90vw] p-5"
      >
        <h4 className="font-kw-display pr-6 text-sm font-semibold text-kw-text-primary">
          {t(
            ccConfirm === "disconnect"
              ? "listen.mcp.claudeCodeDisconnect"
              : "listen.mcp.claudeCodeReconnect",
          )}
        </h4>
        <p className="mt-2 text-xs text-kw-text-secondary">
          {ccConfirm === "disconnect"
            ? t("listen.mcp.claudeCodeDisconnectWarning")
            : t("listen.mcp.claudeCodeDivergedWarning")}
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <KiwordButton
            size="sm"
            variant="outline"
            onClick={() => setCcConfirm(null)}
          >
            {t("listen.mcp.cancel")}
          </KiwordButton>
          {ccConfirm === "disconnect" ? (
            <KiwordButton size="sm" onClick={() => void ccDisconnect()}>
              {t("listen.mcp.claudeCodeDisconnect")}
            </KiwordButton>
          ) : (
            <KiwordButton
              size="sm"
              onClick={() => {
                setCcConfirm(null);
                void ccConnect();
              }}
            >
              {t("listen.mcp.claudeCodeReconnect")}
            </KiwordButton>
          )}
        </div>
      </Modal>
    </KiwordCard>
  );
}
