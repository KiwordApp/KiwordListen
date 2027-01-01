// Composer agent and model picker (openspec: add-listen-agent-chat, task 7.2;
// layout modeled on the reference picker).
//
// The dropdown is a two-pane picker: a slim rail lists every catalog agent,
// and the right pane lists the highlighted agent's selectable models (fetched
// on demand). Picking a model selects that agent for the next send and stages
// the model. Unavailable agents stay selectable in the rail; choosing one
// closes the picker and opens a CTA dialog with install/sign-in guidance.

import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { Check, ChevronDown, Copy, RefreshCw } from "lucide-react";
import type {
  AgentAvailability,
  AgentCatalogEntry,
  AgentCatalogItem,
} from "@/bindings";
import { KiwordButton } from "@listen/ui/components/KiwordButton";
import { KiwordDropdownMenu } from "@listen/ui/components/KiwordDropdownMenu";
import { Modal } from "@listen/ui/components/Modal";
import { cn } from "@listen/ui/utils/cn";
import {
  agentName,
  loadCatalog,
  loadModels,
  modelLabelFor,
  useAgentChat,
} from "./agentChatStore";
import { AgentBrandIcon } from "./AgentBrandIcon";

/** Why an unavailable catalog entry cannot be used, localized. */
export function unavailableReasonText(
  t: TFunction,
  availability: AgentAvailability,
): string {
  switch (availability.reason) {
    case "versionTooOld":
      return t("listen.agentChat.reason.versionTooOld", {
        minimum: availability.minimumVersion ?? "",
        installed: availability.installedVersion ?? "",
      });
    case "versionUnreadable":
      return t("listen.agentChat.reason.versionUnreadable");
    case "notInstalled":
    default:
      return t("listen.agentChat.reason.notInstalled");
  }
}

/** Install and sign-in commands for one catalog entry, with copy buttons. */
export function AgentGuidance({ entry }: { entry: AgentCatalogEntry }) {
  const { t } = useTranslation();
  const [copied, setCopied] = useState<string | null>(null);

  const copy = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(key);
    } catch {
      // Copying is a convenience; the command stays selectable on screen.
    }
  };

  const rows: Array<{ key: string; label: string; command: string }> = [
    {
      key: "install",
      label: t("listen.agentChat.noAgents.install"),
      command: entry.installGuidance,
    },
    {
      key: "login",
      label: t("listen.agentChat.noAgents.login"),
      command: entry.loginGuidance,
    },
  ];

  return (
    <div className="space-y-1.5 text-xs">
      {rows.map((row) => (
        <div key={row.key} className="flex items-start gap-2">
          <span className="w-14 shrink-0 pt-1 text-kw-text-secondary">
            {row.label}
          </span>
          <code className="min-w-0 flex-1 whitespace-pre-wrap break-all rounded-kw-md border border-kw-border-subtle bg-kw-bg-page px-2 py-1 font-mono text-[11px] text-kw-text-primary">
            {row.command}
          </code>
          <KiwordButton
            type="button"
            variant="ghost"
            size="icon"
            aria-label={
              copied === row.key
                ? t("listen.agentChat.noAgents.copied")
                : t("listen.agentChat.noAgents.copy")
            }
            onClick={() => void copy(row.key, row.command)}
            className="h-7 w-7 shrink-0"
          >
            {copied === row.key ? (
              <Check
                className="h-3.5 w-3.5 text-kw-success"
                aria-hidden="true"
              />
            ) : (
              <Copy className="h-3.5 w-3.5" aria-hidden="true" />
            )}
          </KiwordButton>
        </div>
      ))}
    </div>
  );
}

interface AgentSwitcherProps {
  catalog: AgentCatalogItem[];
  /** The agent the next message will use: staged pick, else the last one. */
  value: string;
  /** The model the next message will use for `value` ("" when unknown). */
  model: string;
  onPickAgent: (agentId: string) => void;
  onPickModel: (agentId: string, modelId: string) => void;
}

export function AgentSwitcher({
  catalog,
  value,
  model,
  onPickAgent,
  onPickModel,
}: AgentSwitcherProps) {
  const { t } = useTranslation();
  const { models, modelStatus } = useAgentChat();
  const [open, setOpen] = useState(false);
  const [highlighted, setHighlighted] = useState(value);
  const [ctaItem, setCtaItem] = useState<AgentCatalogItem | null>(null);

  useEffect(() => {
    if (open) {
      setHighlighted(value);
      void loadModels(value);
    }
  }, [open, value]);

  useEffect(() => {
    if (!open) return;
    const item = catalog.find((entry) => entry.entry.id === highlighted);
    if (item?.availability.available) void loadModels(highlighted);
  }, [open, highlighted, catalog]);

  const currentEntry = catalog.find((item) => item.entry.id === value);
  const currentIconKey = currentEntry?.entry.iconKey ?? "";
  const currentModelLabel = modelLabelFor(models, value, model);
  const currentAgentName = agentName(catalog, value);
  const triggerLabel = currentModelLabel || currentAgentName;
  const triggerTitle = currentModelLabel
    ? `${currentAgentName} · ${currentModelLabel}`
    : currentAgentName;

  const highlightedItem =
    catalog.find((item) => item.entry.id === highlighted) ?? null;
  const highlightedModels = models[highlighted] ?? [];
  const highlightedStatus = modelStatus[highlighted] ?? "idle";

  const close = () => setOpen(false);

  const handleRailClick = (item: AgentCatalogItem) => {
    if (!item.availability.available) {
      close();
      setCtaItem(item);
      return;
    }
    setHighlighted(item.entry.id);
  };

  const handlePickModel = (agentId: string, modelId: string) => {
    close();
    onPickModel(agentId, modelId);
  };

  const handleUseAgent = (agentId: string) => {
    close();
    onPickAgent(agentId);
  };

  return (
    <>
      <div className="relative min-w-0">
        <KiwordButton
          type="button"
          variant="ghost"
          size="sm"
          onClick={() => setOpen((prev) => !prev)}
          onMouseDown={(event) => event.stopPropagation()}
          aria-label={`${t("listen.agentChat.switcher.label")}: ${triggerTitle}`}
          aria-haspopup="menu"
          aria-expanded={open}
          title={triggerTitle}
          className="max-w-full gap-1.5 px-2 text-kw-text-secondary hover:bg-kw-bg-hover hover:text-kw-text-primary"
        >
          <AgentBrandIcon iconKey={currentIconKey} className="h-4 w-4" />
          <span className="hidden max-w-[10rem] truncate text-sm font-medium text-kw-text-primary @xl:block">
            {triggerLabel}
          </span>
          <ChevronDown
            className="hidden h-3.5 w-3.5 shrink-0 @xl:block"
            aria-hidden="true"
          />
        </KiwordButton>
        <KiwordDropdownMenu
          isOpen={open}
          onClose={close}
          align="top-end"
          className="w-[24rem] p-0"
        >
          <div className="flex">
            <div
              role="group"
              aria-label={t("listen.agentChat.switcher.label")}
              className="flex max-h-72 w-12 shrink-0 flex-col items-center gap-1 overflow-y-auto border-e border-kw-border p-1.5"
            >
              {catalog.map((item) => {
                const selected = item.entry.id === highlighted;
                const available = item.availability.available;
                return (
                  <KiwordButton
                    key={item.entry.id}
                    type="button"
                    variant="ghost"
                    size="icon"
                    onClick={() => handleRailClick(item)}
                    aria-label={
                      available
                        ? item.entry.displayName
                        : `${item.entry.displayName} · ${unavailableReasonText(
                            t,
                            item.availability,
                          )}`
                    }
                    title={item.entry.displayName}
                    aria-pressed={selected}
                    className={cn(
                      "h-9 w-9 shrink-0",
                      selected &&
                        "bg-kw-bg-hover text-kw-primary-600 dark:text-kw-primary-400",
                      !available && "opacity-50",
                    )}
                  >
                    <AgentBrandIcon
                      iconKey={item.entry.iconKey}
                      className="h-5 w-5"
                    />
                  </KiwordButton>
                );
              })}
            </div>
            <div className="min-w-0 flex-1 p-1.5">
              {highlightedItem !== null && (
                <>
                  <div className="flex items-center gap-1.5 px-2 pb-1 pt-0.5 text-xs font-semibold text-kw-text-secondary">
                    <AgentBrandIcon
                      iconKey={highlightedItem.entry.iconKey}
                      className="h-3.5 w-3.5"
                    />
                    <span>{highlightedItem.entry.displayName}</span>
                  </div>
                  {highlightedStatus === "loading" ? (
                    <div className="px-2 py-4 text-center text-xs text-kw-text-muted">
                      {t("listen.agentChat.switcher.modelsLoading")}
                    </div>
                  ) : highlightedStatus === "error" ? (
                    <div className="flex flex-col items-center gap-2 px-2 py-3 text-center text-xs">
                      <span role="alert" className="text-kw-error">
                        {t("listen.agentChat.switcher.modelsError")}
                      </span>
                      <KiwordButton
                        type="button"
                        variant="outline"
                        size="sm"
                        onClick={() => void loadModels(highlighted, true)}
                      >
                        {t("listen.agentChat.retry")}
                      </KiwordButton>
                    </div>
                  ) : highlightedModels.length > 0 ? (
                    <div className="flex max-h-72 flex-col gap-0.5 overflow-y-auto">
                      {highlightedModels.map((option) => {
                        const selected =
                          highlighted === value && option.id === model;
                        return (
                          <KiwordButton
                            key={option.id}
                            type="button"
                            variant="ghost"
                            size="sm"
                            onClick={() =>
                              handlePickModel(highlighted, option.id)
                            }
                            aria-pressed={selected}
                            title={option.description ?? option.label}
                            className="w-full justify-start gap-2 px-2 py-2 font-normal"
                          >
                            <span
                              className={cn(
                                "min-w-0 flex-1 truncate text-left",
                                selected &&
                                  "font-semibold text-kw-text-primary",
                              )}
                            >
                              {option.label}
                            </span>
                            {selected && (
                              <Check
                                className="h-4 w-4 shrink-0 text-kw-primary-600"
                                aria-hidden="true"
                              />
                            )}
                          </KiwordButton>
                        );
                      })}
                    </div>
                  ) : (
                    <div className="flex flex-col items-center gap-2 px-2 py-3 text-center text-xs text-kw-text-muted">
                      <span>{t("listen.agentChat.switcher.noModels")}</span>
                      <KiwordButton
                        type="button"
                        variant="outline"
                        size="sm"
                        onClick={() => handleUseAgent(highlighted)}
                      >
                        {t("listen.agentChat.switcher.useAgent", {
                          agent: highlightedItem.entry.displayName,
                        })}
                      </KiwordButton>
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
        </KiwordDropdownMenu>
      </div>

      <Modal
        isOpen={ctaItem !== null}
        onClose={() => setCtaItem(null)}
        label={t("listen.agentChat.cta.title", {
          agent: ctaItem?.entry.displayName ?? "",
        })}
        className="w-full max-w-md"
      >
        {ctaItem !== null && (
          <div className="p-6">
            <h3 className="font-kw-display text-lg font-semibold text-kw-text-primary">
              {t("listen.agentChat.cta.title", {
                agent: ctaItem.entry.displayName,
              })}
            </h3>
            <p className="mt-1 text-sm text-kw-text-secondary">
              {t("listen.agentChat.cta.body")}
            </p>
            <p className="mt-2 text-xs text-kw-text-muted">
              {unavailableReasonText(t, ctaItem.availability)}
            </p>
            <div className="mt-4">
              <AgentGuidance entry={ctaItem.entry} />
            </div>
            <div className="mt-6 flex justify-end gap-2">
              <KiwordButton
                type="button"
                variant="outline"
                onClick={() => {
                  setCtaItem(null);
                  void loadCatalog(true);
                }}
                className="gap-1.5"
              >
                <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
                {t("listen.agentChat.refreshAgents")}
              </KiwordButton>
              <KiwordButton type="button" onClick={() => setCtaItem(null)}>
                {t("listen.agentChat.cta.close")}
              </KiwordButton>
            </div>
          </div>
        )}
      </Modal>
    </>
  );
}
