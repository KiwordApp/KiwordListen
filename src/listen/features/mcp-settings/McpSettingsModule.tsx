import {
  Check,
  ChevronDown,
  Circle,
  Layers,
  RefreshCw,
  Unplug,
} from "lucide-react";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands, type McpStatusSnapshot } from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordCard } from "@listen/ui/components/KiwordCard";
import { KiwordDropdownMenu } from "@listen/ui/components/KiwordDropdownMenu";
import { Modal } from "@listen/ui/components/Modal";

const clients = ["codex", "claudeCode", "claudeDesktop"] as const;
type Client = (typeof clients)[number];
const names = {
  codex: "clientCodex",
  claudeCode: "clientClaudeCode",
  claudeDesktop: "clientClaudeDesktop",
};

export function McpSettingsModule({
  initialClient = "codex",
  invocation,
}: {
  initialClient?: Client;
  invocation?: string;
}) {
  const { t } = useTranslation();
  const name = (c: Client) => t(`listen.skills.${names[c]}`);
  const [client, setClient] = useState(initialClient);
  const [status, setStatus] = useState<McpStatusSnapshot>();
  const [menu, setMenu] = useState(false);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<"repair" | "disconnect" | "restart">();
  const [feedback, setFeedback] = useState("");
  const [manual, setManual] = useState("");
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let active = true;
    setStatus(undefined);
    void commands
      .getMcpStatus()
      .then((result) => {
        if (!active) return;
        setStatus(
          result.status === "ok"
            ? result.data
            : {
                codex: "unavailable",
                claudeCode: "unavailable",
                claudeDesktop: "unavailable",
              },
        );
      })
      .catch(() => {
        if (active)
          setStatus({
            codex: "unavailable",
            claudeCode: "unavailable",
            claudeDesktop: "unavailable",
          });
      });
    return () => {
      active = false;
    };
  }, [revision]);
  const refresh = () => {
    setStatus(undefined);
    setRevision((v) => v + 1);
  };
  const state = status?.[client];
  const missing = clients.filter((c) => status?.[c] === "not-installed");
  const label = (c: Client) =>
    t(`listen.mcp.state.${status?.[c] ?? "checking"}`);
  const doWork = async (work: () => Promise<void>) => {
    setFeedback("");
    setManual("");
    setConfirm(undefined);
    setBusy(true);
    try {
      await work();
    } catch (e) {
      setFeedback(String(e));
    } finally {
      refresh();
      setBusy(false);
    }
  };
  async function configure(targets: readonly Client[], replace = false) {
    await doWork(async () => {
      const messages: string[] = [];
      for (const target of targets) {
        try {
          const result =
            target === "codex"
              ? await commands.connectListenCodex(replace)
              : target === "claudeCode"
                ? await commands.connectListenClaudeCode(replace)
                : await commands.connectListenClaudeDesktop(replace);
          if (result.status === "error") {
            const e = result.error;
            if (e.kind === "cliUnavailable") setManual(e.detail.manual_command);
            const reason =
              e.kind === "missingServerExecutable"
                ? t("listen.mcp.errorMissingServerExecutable", {
                    exePath: e.detail.exe_path,
                  })
                : "message" in e.detail
                  ? e.detail.message
                  : t("listen.mcp.state.unavailable");
            messages.push(`${name(target)}: ${reason}`);
          } else {
            messages.push(
              `${name(target)}: ${t(target === "claudeDesktop" ? "listen.mcp.desktopReady" : "listen.mcp.sessionReady")}`,
            );
          }
        } catch (e) {
          messages.push(`${name(target)}: ${String(e)}`);
        }
      }
      setFeedback(messages.join("\n"));
    });
  }
  async function manage() {
    if (confirm === "repair") return configure([client], true);
    await doWork(async () => {
      if (confirm === "restart") {
        const r = await commands.restartListenClaudeDesktop();
        if (r.status === "error")
          throw new Error(t("listen.mcp.restartWarningManual"));
        setFeedback(
          t(
            r.data.launched
              ? "listen.mcp.restarted"
              : "listen.mcp.restartNotRunning",
          ),
        );
      } else {
        const r =
          client === "codex"
            ? await commands.disconnectListenCodex()
            : client === "claudeDesktop"
              ? await commands.disconnectListenClaudeDesktop()
              : await commands.disconnectListenClaudeCode();
        if (r.status === "error") {
          if (typeof r.error === "string") throw new Error(r.error);
          if (r.error.kind === "cliUnavailable")
            setManual(r.error.detail.manual_command);
          throw new Error(
            "message" in r.error.detail
              ? r.error.detail.message
              : t("listen.mcp.state.unavailable"),
          );
        }
      }
    });
  }
  const select = (c: Client) => {
    setClient(c);
    setFeedback("");
    setManual("");
  };
  return (
    <KiwordCard className="mx-6 mt-4 shrink-0 p-4">
      <div
        className="flex flex-wrap items-center gap-2"
        aria-busy={busy || !status}
      >
        <div className="min-w-0 flex-1">
          <h3 className="font-semibold">{t("listen.mcp.heading")}</h3>
          <p aria-live="polite" className="text-xs text-kw-text-secondary">
            {name(client)} · {label(client)}
          </p>
        </div>
        <KiwordButton
          size="sm"
          variant="ghost"
          aria-label={t("listen.skills.detect")}
          disabled={busy || !status}
          onClick={refresh}
        >
          <RefreshCw size={15} />
        </KiwordButton>
        <KiwordButton
          size="sm"
          disabled={
            busy ||
            !state ||
            state === "installed" ||
            (state === "unavailable" && client === "claudeDesktop")
          }
          onClick={() =>
            state === "diverged"
              ? setConfirm("repair")
              : void configure([client])
          }
        >
          {state === "installed" ? <Check size={15} /> : null}
          {state === "installed"
            ? label(client)
            : t(
                state === "diverged"
                  ? "listen.mcp.repair"
                  : "listen.mcp.configure",
                { agent: name(client) },
              )}
        </KiwordButton>
        <div className="relative">
          <KiwordButton
            size="sm"
            variant="outline"
            aria-expanded={menu}
            aria-label={t("listen.mcp.targets")}
            disabled={busy || !status}
            onClick={() => setMenu((v) => !v)}
          >
            <ChevronDown size={16} />
          </KiwordButton>
          <KiwordDropdownMenu
            isOpen={menu}
            onClose={() => setMenu(false)}
            align="bottom-end"
            groups={[
              {
                items: clients.map((c) => ({
                  id: c,
                  icon: status?.[c] === "installed" ? Check : Circle,
                  label: `${name(c)} · ${label(c)}`,
                  onClick: () => select(c),
                })),
              },
              {
                items: missing.length
                  ? [
                      {
                        id: "all",
                        icon: Layers,
                        label: t("listen.mcp.configureAll", {
                          count: missing.length,
                        }),
                        onClick: () => void configure(missing),
                      },
                    ]
                  : [],
              },
              {
                items:
                  state === "installed" || state === "diverged"
                    ? [
                        {
                          id: "disconnect",
                          icon: Unplug,
                          label: t("listen.mcp.disconnect"),
                          onClick: () => setConfirm("disconnect"),
                        },
                        ...(client === "claudeDesktop"
                          ? [
                              {
                                id: "restart",
                                icon: RefreshCw,
                                label: t("listen.mcp.restart"),
                                onClick: () => setConfirm("restart"),
                              },
                            ]
                          : []),
                      ]
                    : [],
              },
            ].filter((group) => group.items.length > 0)}
          />
        </div>
      </div>
      {feedback && (
        <p
          role="status"
          className="mt-2 whitespace-pre-line break-words text-xs"
        >
          {feedback}
        </p>
      )}
      {manual && (
        <KiwordButton
          variant="outline"
          onClick={() =>
            void navigator.clipboard
              .writeText(manual)
              .catch(() => setFeedback(manual))
          }
        >
          {t("listen.mcp.copyManual")}
        </KiwordButton>
      )}
      {invocation && state === "installed" && client === initialClient && (
        <KiwordButton
          size="sm"
          variant="outline"
          onClick={() => {
            void navigator.clipboard
              .writeText(invocation)
              .then(() => setFeedback(t("listen.skills.promptCopied")))
              .catch(() => setFeedback(invocation));
          }}
        >
          {t("listen.mcp.copyInvocation")}
        </KiwordButton>
      )}
      <Modal
        isOpen={!!confirm}
        label={t("listen.mcp.heading")}
        onClose={() => setConfirm(undefined)}
        className="w-96 max-w-[90vw] p-5"
      >
        <p>
          {t(
            confirm === "restart"
              ? "listen.mcp.restartWarning"
              : confirm === "repair"
                ? "listen.mcp.confirmRepair"
                : "listen.mcp.confirmDisconnect",
            { agent: name(client) },
          )}
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <KiwordButton
            size="sm"
            variant="outline"
            onClick={() => setConfirm(undefined)}
          >
            {t("listen.mcp.cancel")}
          </KiwordButton>
          <KiwordButton size="sm" onClick={() => void manage()}>
            {t(
              confirm === "restart"
                ? "listen.mcp.restartConfirm"
                : confirm === "repair"
                  ? "listen.mcp.repair"
                  : "listen.mcp.disconnect",
              { agent: name(client) },
            )}
          </KiwordButton>
        </div>
      </Modal>
    </KiwordCard>
  );
}
